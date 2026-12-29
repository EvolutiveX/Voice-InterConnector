// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0.
// If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2026 Cristián Rojas Arredondo.
// SPDX-License-Identifier: MPL-2.0

//! Lectura de la grabación de Chrome y Edge: Matroska con imagen H.264 y sonido
//! Opus, tal como lo escribe `MediaRecorder`.
//!
//! Se usa Matroska y no el MP4 del propio navegador porque ese MP4 pone a cero
//! el inicio de la imagen y el del sonido por separado, y con ello se pierde
//! cuánto empezó uno antes que el otro.

use std::io::{Read, Seek};

use crate::{invalid, Contents, Picture, Result, Sample, Sound, SoundCodec, Track};

/// Identificador con el que empieza todo archivo Matroska.
pub(crate) const EBML: u32 = 0x1A45_DFA3;

const SEGMENT: u32 = 0x1853_8067;
const INFO: u32 = 0x1549_A966;
const TIMESTAMP_SCALE: u32 = 0x2A_D7B1;
const TRACKS: u32 = 0x1654_AE6B;
const TRACK_ENTRY: u32 = 0xAE;
const TRACK_NUMBER: u32 = 0xD7;
const CODEC_ID: u32 = 0x86;
const VIDEO: u32 = 0xE0;
const PIXEL_WIDTH: u32 = 0xB0;
const PIXEL_HEIGHT: u32 = 0xBA;
const AUDIO: u32 = 0xE1;
const CHANNELS: u32 = 0x9F;
const CLUSTER: u32 = 0x1F43_B675;
const CLUSTER_TIME: u32 = 0xE7;
const BLOCK_GROUP: u32 = 0xA0;
const BLOCK: u32 = 0xA1;
const SIMPLE_BLOCK: u32 = 0xA3;
const REFERENCE: u32 = 0xFB;

/// Escala de los tiempos si el archivo no la declara: milisegundos.
const DEFAULT_SCALE_NS: u64 = 1_000_000;

#[derive(Default)]
struct Entry {
    number: u64,
    codec: String,
    width: u16,
    height: u16,
    channels: usize,
    samples: Vec<Sample>,
}

/// Lee una grabación de `length` bytes.
pub(crate) fn read(file: impl Read + Seek, length: u64) -> Result<Contents> {
    let mut reader = Elements {
        file,
        position: 0,
        length,
    };
    let mut scale_ns = DEFAULT_SCALE_NS;
    let mut entries: Vec<Entry> = Vec::new();
    let mut cluster_time = 0;
    let mut frames = H264::default();
    let mut block = Vec::new();
    while let Some((id, size)) = reader.next()? {
        match id {
            // Se recorre su contenido como si estuviera suelto: el navegador
            // escribe estos elementos sin tamaño porque aún no lo sabe.
            SEGMENT | INFO | TRACKS | VIDEO | AUDIO | CLUSTER | BLOCK_GROUP => continue,
            TRACK_ENTRY => {
                entries.push(Entry::default());
                continue;
            }
            _ => {}
        }
        // El último trozo puede haber quedado a medias: lo anterior sirve.
        let Some(size) = size.filter(|size| reader.position + size <= reader.length) else {
            break;
        };
        let current = entries.last_mut();
        match (id, current) {
            (TIMESTAMP_SCALE, _) => scale_ns = reader.integer(size)?.max(1),
            (CLUSTER_TIME, _) => cluster_time = reader.integer(size)? as i64,
            (TRACK_NUMBER, Some(entry)) => entry.number = reader.integer(size)?,
            (CODEC_ID, Some(entry)) => {
                reader.bytes(size, &mut block)?;
                entry.codec = String::from_utf8_lossy(&block).into_owned();
            }
            (PIXEL_WIDTH, Some(entry)) => entry.width = reader.integer(size)? as u16,
            (PIXEL_HEIGHT, Some(entry)) => entry.height = reader.integer(size)? as u16,
            (CHANNELS, Some(entry)) => entry.channels = reader.integer(size)? as usize,
            (BLOCK | SIMPLE_BLOCK, Some(_)) => {
                let start = reader.position;
                reader.bytes(size, &mut block)?;
                let Some((number, header)) = vint(&block) else {
                    break;
                };
                let (Some(entry), Some(&[high, low, flags])) = (
                    entries.iter_mut().find(|entry| entry.number == number),
                    block.get(header..header + 3),
                ) else {
                    continue;
                };
                let data = &block[header + 3..];
                if entry.codec == "V_MPEG4/ISO/AVC" {
                    frames.push(data);
                }
                entry.samples.push(Sample {
                    offset: start + header as u64 + 3,
                    size: data.len() as u32,
                    time: cluster_time + i64::from(i16::from_be_bytes([high, low])),
                    shift: 0,
                    // Un bloque agrupado es clave salvo que cite a otro.
                    key: id == BLOCK || flags & 0x80 != 0,
                });
            }
            (REFERENCE, Some(_)) => {
                reader.skip(size)?;
                let newest = entries
                    .iter_mut()
                    .filter_map(|entry| entry.samples.last_mut())
                    .max_by_key(|sample| sample.offset);
                if let Some(sample) = newest {
                    sample.key = false;
                }
            }
            _ => reader.skip(size)?,
        }
    }

    let timescale = (1_000_000_000 / scale_ns).max(1) as u32;
    let mut picture = None;
    let mut sound = None;
    for entry in entries {
        if entry.samples.is_empty() {
            continue;
        }
        if entry.codec == "V_MPEG4/ISO/AVC" && picture.is_none() {
            picture = Some(Picture {
                description: frames.description(entry.width, entry.height)?,
                geometry: upright(entry.width, entry.height),
                converted_sizes: Some(std::mem::take(&mut frames.sizes)),
                track: track(timescale, entry.samples),
            });
        } else if entry.codec.starts_with("V_") {
            return Err(invalid(format!(
                "La imagen de la grabación usa «{}», que no es compatible.",
                entry.codec
            )));
        } else if entry.codec.starts_with("A_") && sound.is_none() {
            sound = Some(Sound {
                codec: if entry.codec == "A_OPUS" && (1..=2).contains(&entry.channels) {
                    SoundCodec::Opus {
                        channels: entry.channels,
                    }
                } else {
                    SoundCodec::Other(entry.codec)
                },
                track: track(timescale, entry.samples),
            });
        }
    }
    if picture.is_none() && sound.is_none() {
        return Err(invalid("La grabación no contiene imagen ni sonido."));
    }
    Ok(Contents {
        timescale,
        picture,
        sound,
        metadata: Vec::new(),
    })
}

/// Pista de una grabación. El último trozo dura lo que el anterior, porque el
/// archivo solo anota cuándo empieza cada uno.
fn track(timescale: u32, samples: Vec<Sample>) -> Track {
    let end = match samples.as_slice() {
        [.., previous, last] => last.time + (last.time - previous.time).max(1),
        [only] => only.time + 1,
        [] => 0,
    };
    Track {
        timescale,
        samples,
        end,
        edits: Vec::new(),
    }
}

/// Sin giro y con el tamaño indicado, como en la caja `tkhd` de un MP4.
fn upright(width: u16, height: u16) -> [u8; 44] {
    let fields = [
        0x10000,
        0,
        0,
        0,
        0x10000,
        0,
        0,
        0,
        0x4000_0000,
        u32::from(width) << 16,
        u32::from(height) << 16,
    ];
    let mut bytes = [0; 44];
    for (slot, field) in bytes.chunks_exact_mut(4).zip(fields) {
        slot.copy_from_slice(&field.to_be_bytes());
    }
    bytes
}

/// Número de longitud variable al principio de `bytes`, y cuántos ocupa.
fn vint(bytes: &[u8]) -> Option<(u64, usize)> {
    let first = *bytes.first()?;
    let length = first.leading_zeros() as usize + 1;
    let rest = bytes.get(1..length)?;
    let start = u64::from(first) & (0x7f >> (length - 1));
    Some((
        rest.iter()
            .fold(start, |value, byte| value << 8 | u64::from(*byte)),
        length,
    ))
}

/// Recorre los elementos del archivo uno tras otro.
struct Elements<R> {
    file: R,
    position: u64,
    length: u64,
}

impl<R: Read + Seek> Elements<R> {
    /// Identificador y tamaño del siguiente elemento; el tamaño falta si el
    /// archivo no lo declara. Se queda al principio de su contenido.
    fn next(&mut self) -> Result<Option<(u32, Option<u64>)>> {
        let Some(id) = self.number(true)? else {
            return Ok(None);
        };
        let Some(size) = self.number(false)? else {
            return Ok(None);
        };
        Ok(u32::try_from(id)
            .ok()
            .map(|id| (id, (size != u64::MAX).then_some(size))))
    }

    /// Lee un número de longitud variable. Un identificador conserva la marca de
    /// longitud; un tamaño con todos los bits a uno significa «desconocido» y se
    /// devuelve como `u64::MAX`.
    fn number(&mut self, keep_marker: bool) -> Result<Option<u64>> {
        if self.position >= self.length {
            return Ok(None);
        }
        let mut bytes = [0; 8];
        self.file.read_exact(&mut bytes[..1])?;
        self.position += 1;
        let length = bytes[0].leading_zeros() as usize + 1;
        if length > 8 || self.position + length as u64 - 1 > self.length {
            return Ok(None);
        }
        self.file.read_exact(&mut bytes[1..length])?;
        self.position += length as u64 - 1;
        let raw = bytes[..length]
            .iter()
            .fold(0, |value, byte| value << 8 | u64::from(*byte));
        if keep_marker {
            return Ok(Some(raw));
        }
        let mask = (1u64 << (7 * length)) - 1;
        Ok(Some(if raw & mask == mask {
            u64::MAX
        } else {
            raw & mask
        }))
    }

    fn bytes(&mut self, size: u64, buffer: &mut Vec<u8>) -> Result<()> {
        buffer.resize(size as usize, 0);
        self.file.read_exact(buffer)?;
        self.position += size;
        Ok(())
    }

    fn integer(&mut self, size: u64) -> Result<u64> {
        let mut bytes = Vec::new();
        self.bytes(size, &mut bytes)?;
        Ok(bytes
            .iter()
            .fold(0, |value, byte| value << 8 | u64::from(*byte)))
    }

    fn skip(&mut self, size: u64) -> Result<()> {
        self.file.seek_relative(size as i64)?;
        self.position += size;
        Ok(())
    }
}

/// Lo que hace falta de los fotogramas H.264 para describirlos en un MP4: el
/// tamaño que tendrán y los parámetros con los que empieza la grabación.
#[derive(Default)]
struct H264 {
    sizes: Vec<u32>,
    sequence: Vec<u8>,
    picture: Vec<u8>,
}

impl H264 {
    fn push(&mut self, frame: &[u8]) {
        let mut size = 0;
        for unit in units(frame) {
            size += 4 + unit.len() as u32;
            match unit.first().map(|header| header & 0x1f) {
                Some(7) if self.sequence.is_empty() => self.sequence = unit.to_vec(),
                Some(8) if self.picture.is_empty() => self.picture = unit.to_vec(),
                _ => {}
            }
        }
        self.sizes.push(size);
    }

    /// Contenido de la caja `stsd` de la imagen.
    fn description(&self, width: u16, height: u16) -> Result<Vec<u8>> {
        let (Some(&[profile, compatibility, level]), false) =
            (self.sequence.get(1..4), self.picture.is_empty())
        else {
            return Err(invalid(
                "La grabación no contiene los parámetros de la imagen.",
            ));
        };
        let mut config = vec![1, profile, compatibility, level, 0xff, 0xe1];
        config.extend((self.sequence.len() as u16).to_be_bytes());
        config.extend(&self.sequence);
        config.push(1);
        config.extend((self.picture.len() as u16).to_be_bytes());
        config.extend(&self.picture);
        // Los perfiles altos declaran además el color: 4:2:0 de 8 bits, el único
        // que graba el navegador.
        if profile >= 100 {
            config.extend([0xfd, 0xf8, 0xf8, 0]);
        }
        let mut entry = vec![0, 0, 0, 0, 0, 0, 0, 1];
        entry.extend([0; 16]);
        entry.extend(width.to_be_bytes());
        entry.extend(height.to_be_bytes());
        entry.extend([0, 0x48, 0, 0, 0, 0x48, 0, 0, 0, 0, 0, 0, 0, 1]);
        entry.extend([0; 32]);
        entry.extend([0, 0x18, 0xff, 0xff]);
        entry.extend(crate::write::boxed(b"avcC", &[&config]));
        let mut description = vec![0, 0, 0, 0, 0, 0, 0, 1];
        description.extend(crate::write::boxed(b"avc1", &[&entry]));
        Ok(description)
    }
}

/// Unidades de un fotograma H.264 separadas por marcas `00 00 01`.
pub(crate) fn units(frame: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut start = next_mark(frame, 0).map(|mark| mark + 3);
    std::iter::from_fn(move || {
        let from = start?;
        let end = next_mark(frame, from);
        start = end.map(|mark| mark + 3);
        let mut unit = &frame[from..end.unwrap_or(frame.len())];
        // La marca siguiente puede llevar ceros delante, que no son de la unidad.
        while let [rest @ .., 0] = unit {
            unit = rest;
        }
        Some(unit)
    })
    .filter(|unit| !unit.is_empty())
}

/// Posición de la siguiente marca `00 00 01` desde `at`.
fn next_mark(frame: &[u8], mut at: usize) -> Option<usize> {
    while let Some(&[first, second, third]) = frame.get(at..at + 3) {
        if third > 1 {
            at += 3;
        } else if third == 1 {
            if first == 0 && second == 0 {
                return Some(at);
            }
            at += 3;
        } else {
            at += 1;
        }
    }
    None
}

/// Convierte un fotograma separado por marcas al formato del MP4, en el que cada
/// unidad va precedida de su tamaño.
pub(crate) fn convert(frame: &[u8], output: &mut Vec<u8>) {
    output.clear();
    for unit in units(frame) {
        output.extend((unit.len() as u32).to_be_bytes());
        output.extend(unit);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_capture::{frame, tone, write_capture};
    use crate::{u32_at, Movie};
    use std::io::Cursor;

    #[test]
    fn a_browser_recording_keeps_every_time() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("capture.mkv");
        write_capture(&path, 2.5, &tone(96_000), 170);
        let movie = Movie::open(&path).unwrap();
        let picture = movie.picture.as_ref().unwrap();
        let samples = &picture.track.samples;
        assert_eq!(picture.track.timescale, 1_000);
        let times: Vec<i64> = samples.iter().map(|sample| sample.time).collect();
        assert_eq!(times, (0..25).map(|i| i * 100).collect::<Vec<_>>());
        assert_eq!(picture.track.end, 2_500);
        let keys: Vec<usize> = (0..25).filter(|i| samples[*i].key).collect();
        assert_eq!(keys, [0, 10, 20]);
        assert!((movie.picture_secs() - 2.5).abs() < 1e-9);
        // El sonido conserva lo que tardó en empezar.
        assert!((movie.sound_start_secs() - 0.170).abs() < 1e-9);

        let mut raw = Vec::new();
        for (index, sample) in (0..).zip(samples) {
            movie.read_sample(sample, &mut raw).unwrap();
            assert_eq!(raw, frame(index));
            let mut converted = Vec::new();
            convert(&raw, &mut converted);
            let sizes = picture.converted_sizes.as_ref().unwrap();
            assert_eq!(converted.len(), sizes[index as usize] as usize);
        }
    }

    /// Una grabación puede quedar cortada en cualquier byte: nunca hace fallar el
    /// programa y se conserva lo que está completo.
    #[test]
    fn a_cut_recording_keeps_what_is_complete() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("capture.mkv");
        write_capture(&path, 0.4, &tone(2_880), 0);
        let whole = std::fs::read(&path).unwrap();
        let mut kept = 0;
        for length in 0..=whole.len() {
            let frames = read(Cursor::new(&whole[..length]), length as u64)
                .ok()
                .and_then(|contents| contents.picture)
                .map_or(0, |picture| picture.track.samples.len());
            assert!(frames == kept || frames == kept + 1, "{length}");
            kept = frames;
        }
        assert_eq!(kept, 4);
        for at in 0..whole.len() {
            for value in [0, 1, 0x40, 0x7f, 0x80, 0xff] {
                let mut damaged = whole.clone();
                damaged[at] = value;
                let _ = read(Cursor::new(&damaged), damaged.len() as u64);
            }
        }
    }

    #[test]
    fn units_are_split_at_marks_of_three_and_four_bytes() {
        let frame = [
            0, 0, 0, 1, 0x67, 9, 0, 0, 1, 0x68, 0, 0, 3, 0, 0, 0, 1, 0x65, 0, 1, 2,
        ];
        let found: Vec<&[u8]> = units(&frame).collect();
        assert_eq!(found, [&[0x67, 9][..], &[0x68, 0, 0, 3], &[0x65, 0, 1, 2]]);
        let mut converted = Vec::new();
        convert(&frame, &mut converted);
        assert_eq!(
            converted,
            [0, 0, 0, 2, 0x67, 9, 0, 0, 0, 4, 0x68, 0, 0, 3, 0, 0, 0, 4, 0x65, 0, 1, 2]
        );
        assert_eq!(units(&[0, 0, 1]).count(), 0);
        assert_eq!(units(&[5, 6, 7, 8]).count(), 0);
    }

    #[test]
    fn variable_length_numbers_follow_their_marker() {
        assert_eq!(vint(&[0x81]), Some((1, 1)));
        assert_eq!(vint(&[0x40, 0x7f]), Some((0x7f, 2)));
        assert_eq!(vint(&[0x40]), None);
        assert_eq!(vint(&[]), None);
    }

    #[test]
    fn the_geometry_ends_with_the_size() {
        let geometry = upright(1280, 720);
        assert_eq!(u32_at(&geometry, 36), Some(1280 << 16));
        assert_eq!(u32_at(&geometry, 40), Some(720 << 16));
    }
}
