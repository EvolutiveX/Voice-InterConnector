// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0.
// If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2026 Cristián Rojas Arredondo.
// SPDX-License-Identifier: MPL-2.0

//! Escritura de MP4: copia la imagen de un vídeo abierto y le pone un sonido.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::ops::Range;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::sound::RATE;
use crate::{invalid, matroska, AacSound, AacWriter, Edit, Movie, Picture, Result, VideoError};

/// Escala de tiempo de la imagen de un corte, la habitual en vídeo.
const PICTURE_SCALE: u32 = 90_000;
/// Escala de tiempo de la película de un corte: milisegundos.
const MOVIE_SCALE: u32 = 1_000;
/// Muestras de un paquete AAC. Es también lo que se retrasa el sonido al pasar por
/// el codificador, que la lista de edición oculta.
const AAC_PACKET: u32 = 1_024;
/// Segundos de imagen y de sonido que se alternan en el archivo, para que un
/// reproductor no tenga que saltar de un lado a otro.
const CHUNK_SECS: f64 = 0.5;
/// Bits por segundo de la voz de un corte.
const VOICE_BITS_PER_SECOND: u32 = 192_000;

/// Tramo de un vídeo en el reloj de la sesión, que es el de su voz.
///
/// Un instante del vídeo corresponde en la sesión a `vídeo × speed + offset_secs`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Cut {
    /// Inicio del tramo en la sesión.
    pub start_secs: f64,
    pub length_secs: f64,
    pub offset_secs: f64,
    pub speed: f64,
}

/// Una pista tal como quedará en el archivo.
struct Layout {
    timescale: u32,
    durations: Vec<u32>,
    shifts: Vec<i32>,
    sizes: Vec<u32>,
    /// Números de los fotogramas clave, desde 1; falta si lo son todos.
    keys: Option<Vec<u32>>,
    edits: Vec<Edit>,
    description: Vec<u8>,
    geometry: [u8; 44],
    is_picture: bool,
}

impl Movie {
    /// Escribe en `output` un tramo con la voz indicada, mono a 48 kHz.
    ///
    /// La imagen se copia desde el fotograma clave anterior al corte y la lista de
    /// edición oculta lo que sobra; la voz lleva el mismo margen por delante, de
    /// modo que un reproductor que ignore la lista las mantiene a la par. Si el
    /// tramo empieza antes que la imagen o termina después, el primer o el último
    /// fotograma se queda fijo. La voz se completa con silencio.
    pub fn write_cut(
        &self,
        output: &Path,
        cut: &Cut,
        voice: &[i16],
        cancel: &AtomicBool,
        report: &dyn Fn(f64),
    ) -> Result<()> {
        let picture = self
            .picture
            .as_ref()
            .ok_or_else(|| invalid("El vídeo no tiene imagen."))?;
        let samples = &picture.track.samples;
        let origin = self.origin_secs(&picture.track);
        let ticks = |index: usize| {
            let secs = picture.track.secs(samples[index].time) - origin;
            ((secs * cut.speed + cut.offset_secs - cut.start_secs) * f64::from(PICTURE_SCALE))
                .round() as i64
        };
        let length = (cut.length_secs * f64::from(PICTURE_SCALE)).round() as i64;
        let first_key = samples
            .iter()
            .position(|sample| sample.key)
            .ok_or_else(|| invalid("El vídeo no tiene ningún fotograma completo."))?;
        // Fotograma que se ve al empezar el tramo, o el primero si la imagen llega
        // más tarde.
        let shown = (first_key..samples.len())
            .take_while(|index| ticks(*index) <= 0)
            .last()
            .unwrap_or(first_key);
        let from = (first_key..=shown)
            .rfind(|index| samples[*index].key)
            .unwrap_or(first_key);
        let to = (shown + 1..samples.len())
            .find(|index| ticks(*index) >= length)
            .unwrap_or(samples.len());
        let margin = if from < shown { -ticks(from) } else { 0 };
        // El fotograma que se ve empieza justo con el tramo: los reproductores
        // adelantan toda la imagen hasta el primer fotograma que empieza dentro,
        // y si no coincidieran quedaría desplazada respecto a la voz.
        let at = |index: usize| {
            if index == shown {
                margin
            } else {
                ticks(index) + margin
            }
        };
        let durations = (from..to)
            .map(|index| {
                let next = if index + 1 < to {
                    at(index + 1)
                } else {
                    length + margin
                };
                u32::try_from((next - at(index)).max(1))
                    .map_err(|_| invalid("El vídeo es demasiado largo."))
            })
            .collect::<Result<_>>()?;
        let duration = (cut.length_secs * f64::from(MOVIE_SCALE)).round() as u64;
        let picture_layout = Layout {
            durations,
            shifts: Vec::new(),
            timescale: PICTURE_SCALE,
            edits: vec![Edit {
                duration,
                media_time: margin,
            }],
            ..picture.layout(from..to)
        };

        let margin_frames =
            (margin as f64 * f64::from(RATE) / f64::from(PICTURE_SCALE)).round() as usize;
        let frames = (cut.length_secs * f64::from(RATE)).round() as usize;
        let voice = &voice[..voice.len().min(frames)];
        let mut writer = AacWriter::new(1, VOICE_BITS_PER_SECOND);
        writer.push(&vec![0.0; margin_frames])?;
        for block in voice.chunks(RATE as usize) {
            if cancel.load(Ordering::SeqCst) {
                return Err(VideoError::Cancelled);
            }
            let block: Vec<f32> = block.iter().map(|s| f32::from(*s) / 32_768.0).collect();
            writer.push(&block)?;
        }
        writer.push(&vec![0.0; frames - voice.len()])?;
        let sound = writer.finish();
        let sound_layout = sound.layout(vec![Edit {
            duration,
            media_time: i64::from(AAC_PACKET) + margin_frames as i64,
        }]);
        self.write(
            output,
            MOVIE_SCALE,
            &[],
            Some((picture, from..to, picture_layout)),
            (&sound, sound_layout),
            cancel,
            report,
        )
    }

    /// Escribe en `output` el mismo vídeo con otro sonido, que empieza donde
    /// empezaba el suyo. La imagen, sus tiempos y los metadatos no cambian.
    pub fn write_with_sound(
        &self,
        output: &Path,
        sound: &AacSound,
        cancel: &AtomicBool,
        report: &dyn Fn(f64),
    ) -> Result<()> {
        let picture = self.picture.as_ref().map(|picture| {
            let track = &picture.track;
            let all = 0..track.samples.len();
            let layout = Layout {
                edits: rebase(
                    &track.edits,
                    self.timescale,
                    track.samples[0].time,
                    track.end,
                    (track.timescale, track.timescale),
                    0,
                ),
                ..picture.layout(all.clone())
            };
            (picture, all, layout)
        });
        let old = &self
            .sound
            .as_ref()
            .ok_or_else(|| invalid("El vídeo no tiene sonido."))?
            .track;
        let edits = rebase(
            &old.edits,
            self.timescale,
            old.samples[0].time,
            old.end,
            (old.timescale, RATE),
            AAC_PACKET,
        );
        self.write(
            output,
            self.timescale,
            &self.metadata,
            picture,
            (sound, sound.layout(edits)),
            cancel,
            report,
        )
    }

    /// Dice si la imagen de `copy` es, byte a byte, el final de la de este vídeo.
    pub fn ends_with_picture_of(&self, copy: &Movie) -> Result<bool> {
        let (Some(own), Some(other)) = (&self.picture, &copy.picture) else {
            return Ok(false);
        };
        let Some(skipped) = own
            .track
            .samples
            .len()
            .checked_sub(other.track.samples.len())
        else {
            return Ok(false);
        };
        let (mut mine, mut theirs, mut raw) = (Vec::new(), Vec::new(), Vec::new());
        for (index, sample) in other.track.samples.iter().enumerate() {
            self.read_frame(own, skipped + index, &mut raw, &mut mine)?;
            copy.read_sample(sample, &mut theirs)?;
            if mine != theirs {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Lee un fotograma en el formato del MP4.
    fn read_frame(
        &self,
        picture: &Picture,
        index: usize,
        raw: &mut Vec<u8>,
        frame: &mut Vec<u8>,
    ) -> Result<()> {
        let sample = &picture.track.samples[index];
        if picture.converted_sizes.is_none() {
            return self.read_sample(sample, frame);
        }
        self.read_sample(sample, raw)?;
        matroska::convert(raw, frame);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn write(
        &self,
        output: &Path,
        timescale: u32,
        metadata: &[u8],
        picture: Option<(&Picture, Range<usize>, Layout)>,
        (sound, sound_layout): (&AacSound, Layout),
        cancel: &AtomicBool,
        report: &dyn Fn(f64),
    ) -> Result<()> {
        let plan = interleave(picture.as_ref().map(|(_, _, layout)| layout), &sound_layout);
        let layouts: Vec<&Layout> = picture
            .iter()
            .map(|(_, _, layout)| layout)
            .chain([&sound_layout])
            .collect();
        let body: u64 = layouts
            .iter()
            .flat_map(|layout| &layout.sizes)
            .map(|size| u64::from(*size))
            .sum();
        let kind = boxed(b"ftyp", &[b"isom", &be(&[512]), b"isomiso2avc1mp41"]);
        // El tamaño de la cabecera no depende de dónde caigan los datos: se escribe
        // una vez para saberlo y otra con las posiciones buenas.
        let draft = header(timescale, metadata, &layouts, &plan, 0);
        let data_start = (kind.len() + draft.len() + 16) as u64;
        let header = header(timescale, metadata, &layouts, &plan, data_start);

        let mut file = BufWriter::with_capacity(1 << 20, File::create(output)?);
        file.write_all(&kind)?;
        file.write_all(&header)?;
        file.write_all(&be(&[1]))?;
        file.write_all(b"mdat")?;
        file.write_all(&(body + 16).to_be_bytes())?;
        let (mut raw, mut frame) = (Vec::new(), Vec::new());
        let mut written = 0u64;
        let mut sound_at = 0;
        for chunk in &plan {
            if cancel.load(Ordering::SeqCst) {
                return Err(VideoError::Cancelled);
            }
            match &picture {
                Some((source, range, _)) if chunk.is_picture => {
                    for index in chunk.samples.clone() {
                        self.read_frame(source, range.start + index, &mut raw, &mut frame)?;
                        file.write_all(&frame)?;
                        written += frame.len() as u64;
                    }
                }
                _ => {
                    let size: u32 = sound.sizes[chunk.samples.clone()].iter().sum();
                    let end = sound_at + size as usize;
                    file.write_all(&sound.data[sound_at..end])?;
                    sound_at = end;
                    written += u64::from(size);
                }
            }
            report(written as f64 / body.max(1) as f64);
        }
        file.flush()?;
        file.get_ref().sync_all()?;
        Ok(())
    }
}

impl Picture {
    /// Los fotogramas de `range` con sus tiempos originales.
    fn layout(&self, range: Range<usize>) -> Layout {
        let track = &self.track;
        let samples = &track.samples[range.clone()];
        let end = track
            .samples
            .get(range.end)
            .map_or(track.end, |sample| sample.time);
        let ends = samples
            .iter()
            .skip(1)
            .map(|sample| sample.time)
            .chain([end]);
        let keys: Vec<u32> = (1..)
            .zip(samples)
            .filter(|(_, sample)| sample.key)
            .map(|(number, _)| number)
            .collect();
        Layout {
            timescale: track.timescale,
            durations: samples
                .iter()
                .zip(ends)
                .map(|(sample, end)| (end - sample.time).clamp(0, i64::from(u32::MAX)) as u32)
                .collect(),
            shifts: samples.iter().map(|sample| sample.shift).collect(),
            sizes: match &self.converted_sizes {
                Some(sizes) => sizes[range].to_vec(),
                None => samples.iter().map(|sample| sample.size).collect(),
            },
            keys: (keys.len() < samples.len()).then_some(keys),
            edits: Vec::new(),
            description: self.description.clone(),
            geometry: self.geometry,
            is_picture: true,
        }
    }
}

impl AacSound {
    fn layout(&self, edits: Vec<Edit>) -> Layout {
        let mut entry = vec![0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0];
        entry.extend((self.channels as u16).to_be_bytes());
        entry.extend([0, 16, 0, 0, 0, 0]);
        entry.extend((RATE << 16).to_be_bytes());
        entry.extend(self.stream_description());
        let mut description = be(&[0, 1]);
        description.extend(boxed(b"mp4a", &[&entry]));
        let mut geometry = [0; 44];
        for (at, value) in [(0, 0x10000u32), (16, 0x10000), (32, 0x4000_0000)] {
            geometry[at..at + 4].copy_from_slice(&value.to_be_bytes());
        }
        Layout {
            timescale: RATE,
            durations: vec![AAC_PACKET; self.sizes.len()],
            shifts: Vec::new(),
            sizes: self.sizes.clone(),
            keys: None,
            edits,
            description,
            geometry,
            is_picture: false,
        }
    }

    /// Caja `esds` con los parámetros del códec.
    fn stream_description(&self) -> Vec<u8> {
        let config = rusty_aac::audio_specific_config_bytes(RATE, self.channels as u16);
        let descriptor = |tag: u8, body: &[&[u8]]| {
            let body = body.concat();
            // Todos caben en un solo byte de longitud.
            [&[tag, body.len() as u8], body.as_slice()].concat()
        };
        let decoder = descriptor(
            4,
            &[
                &[0x40, 0x15, 0, 0, 0],
                &be(&[self.bits_per_second, self.bits_per_second]),
                &descriptor(5, &[&config]),
            ],
        );
        let stream = descriptor(3, &[&[0, 1, 0], &decoder, &descriptor(6, &[&[2]])]);
        boxed(b"esds", &[&be(&[0]), &stream])
    }
}

/// Adapta una lista de edición a una pista cuyas muestras se numeran desde cero:
/// `first` y `end` son los instantes en que empieza y termina la original, `scales`
/// su escala y la nueva, y `delay` lo que se retrasa el contenido de la nueva.
fn rebase(
    edits: &[Edit],
    movie_scale: u32,
    first: i64,
    end: i64,
    scales: (u32, u32),
    delay: u32,
) -> Vec<Edit> {
    let convert = |time: i64, from: u32, to: u32| {
        (time as i128 * i128::from(to) / i128::from(from.max(1))) as i64
    };
    let whole = [Edit {
        duration: convert(end, scales.0, movie_scale).max(0) as u64,
        media_time: 0,
    }];
    if edits.is_empty() && first == 0 && delay == 0 {
        return Vec::new();
    }
    let edits = if edits.is_empty() { &whole } else { edits };
    let mut rebased = Vec::new();
    for edit in edits {
        let start = edit.media_time - first;
        if edit.media_time < 0 {
            rebased.push(*edit);
        } else if start >= 0 {
            rebased.push(Edit {
                duration: edit.duration,
                media_time: convert(start, scales.0, scales.1) + i64::from(delay),
            });
        } else {
            let empty = (convert(-start, scales.0, movie_scale) as u64).min(edit.duration);
            rebased.push(Edit {
                duration: empty,
                media_time: -1,
            });
            rebased.push(Edit {
                duration: edit.duration - empty,
                media_time: i64::from(delay),
            });
        }
    }
    rebased
}

/// Muestras seguidas de una misma pista.
struct Chunk {
    is_picture: bool,
    samples: Range<usize>,
}

/// Orden de los datos en el archivo: medio segundo de imagen y medio de sonido.
fn interleave(picture: Option<&Layout>, sound: &Layout) -> Vec<Chunk> {
    let tracks: Vec<&Layout> = picture.into_iter().chain([sound]).collect();
    let mut at: Vec<(usize, u64)> = vec![(0, 0); tracks.len()];
    let mut chunks = Vec::new();
    let mut limit = 0.0;
    while tracks
        .iter()
        .zip(&at)
        .any(|(track, (index, _))| *index < track.durations.len())
    {
        limit += CHUNK_SECS;
        for (track, (index, time)) in tracks.iter().zip(&mut at) {
            let start = *index;
            while *index < track.durations.len()
                && (*time as f64) < limit * f64::from(track.timescale)
            {
                *time += u64::from(track.durations[*index]);
                *index += 1;
            }
            if *index > start {
                chunks.push(Chunk {
                    is_picture: track.is_picture,
                    samples: start..*index,
                });
            }
        }
    }
    chunks
}

fn be(values: &[u32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_be_bytes()).collect()
}

/// Caja de un MP4 con las partes indicadas.
pub(crate) fn boxed(kind: &[u8; 4], parts: &[&[u8]]) -> Vec<u8> {
    let size = 8 + parts.iter().map(|part| part.len()).sum::<usize>();
    let mut bytes = Vec::with_capacity(size);
    bytes.extend((size as u32).to_be_bytes());
    bytes.extend(kind);
    for part in parts {
        bytes.extend(*part);
    }
    bytes
}

/// Caja `moov`: todas las tablas. Los datos empiezan en `data_start`.
fn header(
    timescale: u32,
    metadata: &[u8],
    layouts: &[&Layout],
    plan: &[Chunk],
    data_start: u64,
) -> Vec<u8> {
    let presented = |layout: &Layout| -> u32 {
        let duration = if layout.edits.is_empty() {
            layout.media_length() * u64::from(timescale) / u64::from(layout.timescale)
        } else {
            layout.edits.iter().map(|edit| edit.duration).sum()
        };
        duration.min(u64::from(u32::MAX)) as u32
    };
    let mut offsets: Vec<Vec<(u32, u64)>> = vec![Vec::new(); layouts.len()];
    let mut offset = data_start;
    for chunk in plan {
        let track = layouts
            .iter()
            .position(|layout| layout.is_picture == chunk.is_picture)
            .expect("cada tramo es de una de las pistas");
        offsets[track].push((chunk.samples.len() as u32, offset));
        offset += layouts[track].sizes[chunk.samples.clone()]
            .iter()
            .map(|size| u64::from(*size))
            .sum::<u64>();
    }
    let duration = layouts.iter().map(|l| presented(l)).max().unwrap_or(0);
    let movie = boxed(
        b"mvhd",
        &[
            &be(&[0, 0, 0, timescale, duration, 0x10000, 0x0100_0000, 0, 0]),
            &be(&[0x10000, 0, 0, 0, 0x10000, 0, 0, 0, 0x4000_0000]),
            &[0; 24],
            &be(&[layouts.len() as u32 + 1]),
        ],
    );
    let tracks: Vec<u8> = (1..)
        .zip(layouts)
        .zip(&offsets)
        .flat_map(|((id, layout), chunks)| layout.track(id, presented(layout), chunks))
        .collect();
    boxed(b"moov", &[&movie, &tracks, metadata])
}

impl Layout {
    fn media_length(&self) -> u64 {
        self.durations.iter().map(|d| u64::from(*d)).sum()
    }

    /// Caja `trak`. `chunks` lleva cuántas muestras hay en cada bloque y dónde.
    fn track(&self, id: u32, duration: u32, chunks: &[(u32, u64)]) -> Vec<u8> {
        let volume = if self.is_picture { 0 } else { 0x0100_0000 };
        let presentation = boxed(
            b"tkhd",
            &[
                &be(&[3, 0, 0, id, 0, duration, 0, 0, 0, volume]),
                &self.geometry,
            ],
        );
        let edits = if self.edits.is_empty() {
            Vec::new()
        } else {
            let mut list = be(&[0, self.edits.len() as u32]);
            for edit in &self.edits {
                list.extend(be(&[edit.duration as u32, edit.media_time as u32, 0x10000]));
            }
            boxed(b"edts", &[&boxed(b"elst", &[&list])])
        };
        let length = self.media_length().min(u64::from(u32::MAX)) as u32;
        // 0x55c4 es «idioma sin indicar».
        let media = boxed(
            b"mdhd",
            &[&be(&[0, 0, 0, self.timescale, length, 0x55c4_0000])],
        );
        let (handler, own_header) = if self.is_picture {
            (b"vide", boxed(b"vmhd", &[&be(&[1, 0, 0])]))
        } else {
            (b"soun", boxed(b"smhd", &[&be(&[0, 0])]))
        };
        let handler = boxed(b"hdlr", &[&be(&[0, 0]), handler, &[0; 13]]);
        let location = boxed(b"url ", &[&be(&[1])]);
        let data = boxed(b"dinf", &[&boxed(b"dref", &[&be(&[0, 1]), &location])]);
        let table = self.sample_table(chunks);
        let information = boxed(b"minf", &[&own_header, &data, &table]);
        let media = boxed(b"mdia", &[&media, &handler, &information]);
        boxed(b"trak", &[&presentation, &edits, &media])
    }

    fn sample_table(&self, chunks: &[(u32, u64)]) -> Vec<u8> {
        let mut table = boxed(b"stsd", &[&self.description]);
        table.extend(boxed(b"stts", &[&be(&[0]), &runs(&self.durations)]));
        if self.shifts.iter().any(|shift| *shift != 0) {
            // La versión 1 admite adelantos, que la 0 no.
            let version = if self.shifts.iter().any(|shift| *shift < 0) {
                0x0100_0000
            } else {
                0
            };
            let shifts: Vec<u32> = self.shifts.iter().map(|shift| *shift as u32).collect();
            table.extend(boxed(b"ctts", &[&be(&[version]), &runs(&shifts)]));
        }
        if let Some(keys) = &self.keys {
            table.extend(boxed(b"stss", &[&be(&[0, keys.len() as u32]), &be(keys)]));
        }
        let mut groups: Vec<[u32; 3]> = Vec::new();
        let mut positions = be(&[0, chunks.len() as u32]);
        for (number, (count, offset)) in (1..).zip(chunks) {
            if groups.last().is_none_or(|group| group[1] != *count) {
                groups.push([number, *count, 1]);
            }
            positions.extend(offset.to_be_bytes());
        }
        table.extend(boxed(
            b"stsc",
            &[&be(&[0, groups.len() as u32]), &be(groups.as_flattened())],
        ));
        table.extend(boxed(
            b"stsz",
            &[&be(&[0, 0, self.sizes.len() as u32]), &be(&self.sizes)],
        ));
        table.extend(boxed(b"co64", &[&positions]));
        boxed(b"stbl", &[&table])
    }
}

/// Tabla de valores repetidos en parejas «cuántas veces, valor», con su número de
/// parejas delante.
fn runs(values: &[u32]) -> Vec<u8> {
    let mut pairs: Vec<[u32; 2]> = Vec::new();
    for value in values {
        match pairs.last_mut() {
            Some(pair) if pair[1] == *value => pair[0] += 1,
            _ => pairs.push([1, *value]),
        }
    }
    let mut bytes = be(&[pairs.len() as u32]);
    bytes.extend(be(pairs.as_flattened()));
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_capture::{frame, tone, write_capture};
    use tempfile::TempDir;

    /// Voz que solo contiene un pulso corto en `at`, a 48 kHz.
    fn pulse(length: usize, at: usize) -> Vec<i16> {
        let mut voice = vec![0; length];
        for (slot, value) in voice[at..].iter_mut().zip(tone(2_400)) {
            *slot = value;
        }
        voice
    }

    /// Instante, contado en la película, en que empieza a oírse algo.
    fn first_sound_secs(movie: &Movie) -> f64 {
        let mut reader = movie.sound_reader().unwrap();
        let (rate, channels) = (reader.rate(), reader.channels());
        let mut heard = 0;
        while let Some(block) = reader.read().unwrap() {
            if let Some(at) = block.iter().position(|sample| sample.abs() > 0.05) {
                let frames = heard + at / channels;
                return movie.sound_start_secs() + frames as f64 / f64::from(rate);
            }
            heard += block.len() / channels;
        }
        panic!("no se oye nada");
    }

    fn write_cut(cut: Cut, voice: &[i16]) -> (TempDir, Movie, Movie) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("capture.mkv");
        write_capture(&path, 6.0, &tone(48_000), 0);
        let source = Movie::open(&path).unwrap();
        let output = dir.path().join("output.mp4");
        let last = std::cell::Cell::new(0.0);
        source
            .write_cut(&output, &cut, voice, &AtomicBool::new(false), &|part| {
                assert!(part >= last.get());
                last.set(part);
            })
            .unwrap();
        assert!((last.get() - 1.0).abs() < 1e-9);
        let written = Movie::open(&output).unwrap();
        (dir, source, written)
    }

    /// Instantes en que se presentan los fotogramas, en milisegundos.
    fn presented(movie: &Movie) -> Vec<i64> {
        let track = &movie.picture.as_ref().unwrap().track;
        let origin = movie.origin_secs(track);
        let millis = |secs: f64| (secs * 1_000.0).round() as i64;
        track
            .samples
            .iter()
            .map(|sample| millis(track.secs(sample.time) - origin))
            .collect()
    }

    fn frames(movie: &Movie) -> Vec<Vec<u8>> {
        let mut frame = Vec::new();
        let samples = &movie.picture.as_ref().unwrap().track.samples;
        samples
            .iter()
            .map(|sample| {
                movie.read_sample(sample, &mut frame).unwrap();
                frame.clone()
            })
            .collect()
    }

    fn converted(index: u32) -> Vec<u8> {
        let mut output = Vec::new();
        matroska::convert(&frame(index), &mut output);
        output
    }

    #[test]
    fn a_cut_starts_at_the_previous_whole_frame_and_hides_it() {
        let cut = Cut {
            start_secs: 2.35,
            length_secs: 2.0,
            offset_secs: 0.0,
            speed: 1.0,
        };
        let (_dir, _, written) = write_cut(cut, &pulse(96_000, 24_000));
        let shown = presented(&written);
        // El fotograma clave está en el segundo 2; el tramo llega hasta el 4,35.
        // El fotograma que se ve al empezar, el del segundo 2,3, empieza con el tramo.
        assert_eq!(shown[..5], [-350, -250, -150, 0, 50]);
        assert_eq!(shown.last(), Some(&1_950));
        assert_eq!(shown.len(), 24);
        assert!((written.picture_secs() - 2.0).abs() < 0.001);
        let expected: Vec<Vec<u8>> = (20..44).map(converted).collect();
        assert_eq!(frames(&written), expected);
        let picture = written.picture.as_ref().unwrap();
        let keys: Vec<usize> = (0..24).filter(|i| picture.track.samples[*i].key).collect();
        assert_eq!(keys, [0, 10, 20]);
        // El pulso está a medio segundo, y la voz lleva el mismo margen oculto.
        assert!((first_sound_secs(&written) - 0.5).abs() < 0.002);
        assert!((written.sound_start_secs() + 0.35 + 1_024.0 / 48_000.0).abs() < 0.001);
    }

    #[test]
    fn the_first_and_last_frames_stay_when_the_picture_is_shorter() {
        // La imagen empieza 0,3 s después que la sesión y la voz dura 1 s más.
        let cut = Cut {
            start_secs: 0.0,
            length_secs: 7.3,
            offset_secs: 0.3,
            speed: 1.0,
        };
        let (_dir, source, written) = write_cut(cut, &pulse(48_000, 9_600));
        let shown = presented(&written);
        assert_eq!(shown[..3], [0, 400, 500]);
        assert_eq!(shown.last(), Some(&6_200));
        assert!((written.picture_secs() - 7.3).abs() < 0.001);
        assert!((first_sound_secs(&written) - 0.2).abs() < 0.002);
        assert!(source.ends_with_picture_of(&written).unwrap());
    }

    #[test]
    fn the_picture_follows_the_clock_of_the_voice() {
        let cut = Cut {
            start_secs: 0.0,
            length_secs: 5.0,
            offset_secs: -0.25,
            speed: 1.01,
        };
        let (_dir, source, written) = write_cut(cut, &[]);
        let expected: Vec<i64> = (0..52).map(|i| i * 101 - 250).collect();
        let shown = presented(&written);
        assert_eq!(shown[..3], [-250, -149, 0]);
        assert_eq!(shown[3..], expected[3..]);
        assert!(!source.ends_with_picture_of(&written).unwrap());
    }

    /// Un corte de un corte: el vídeo de la sesión se vuelve a recortar al exportar.
    #[test]
    fn a_written_video_can_be_cut_again() {
        let whole = Cut {
            start_secs: 0.0,
            length_secs: 6.0,
            offset_secs: -0.25,
            speed: 1.0,
        };
        let (dir, _, session) = write_cut(whole, &[]);
        let output = dir.path().join("again.mp4");
        let part = Cut {
            start_secs: 3.0,
            length_secs: 1.0,
            offset_secs: 0.0,
            speed: 1.0,
        };
        session
            .write_cut(&output, &part, &[], &AtomicBool::new(false), &|_| ())
            .unwrap();
        let written = Movie::open(&output).unwrap();
        let shown = presented(&written);
        assert_eq!(shown[..4], [-250, -150, 0, 50]);
        assert_eq!(shown.last(), Some(&950));
        assert_eq!(frames(&written)[0], converted(30));
    }

    #[test]
    fn a_cancelled_cut_stops() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("capture.mkv");
        write_capture(&path, 1.0, &tone(4_800), 0);
        let source = Movie::open(&path).unwrap();
        let cut = Cut {
            start_secs: 0.0,
            length_secs: 1.0,
            offset_secs: 0.0,
            speed: 1.0,
        };
        let output = dir.path().join("output.mp4");
        let result = source.write_cut(&output, &cut, &[1; 9], &AtomicBool::new(true), &|_| ());
        assert!(matches!(result, Err(VideoError::Cancelled)));
    }

    #[test]
    fn edits_move_with_the_numbering_and_the_delay() {
        let shown = |duration, media_time| Edit {
            duration,
            media_time,
        };
        // Sin lista ni retraso no hace falta ninguna.
        assert_eq!(rebase(&[], 1_000, 0, 48_000, (48_000, 48_000), 0), []);
        assert_eq!(
            rebase(&[], 1_000, 0, 48_000, (48_000, 48_000), 1_024),
            [shown(1_000, 1_024)]
        );
        // El principio oculto de la pista original se conserva.
        assert_eq!(
            rebase(
                &[shown(900, 2_112)],
                1_000,
                0,
                48_000,
                (44_100, 48_000),
                1_024
            ),
            [shown(900, 2_112 * 48_000 / 44_100 + 1_024)]
        );
        // Una pista que empieza más tarde deja un hueco al principio.
        assert_eq!(
            rebase(&[], 1_000, 12_000, 60_000, (48_000, 48_000), 1_024),
            [shown(250, -1), shown(1_000, 1_024)]
        );
        assert_eq!(
            rebase(
                &[shown(300, -1), shown(700, 0)],
                1_000,
                0,
                33_600,
                (48_000, 48_000),
                1_024
            ),
            [shown(300, -1), shown(700, 1_024)]
        );
    }
}
