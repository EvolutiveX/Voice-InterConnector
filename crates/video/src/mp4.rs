// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0.
// If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2026 Cristián Rojas Arredondo.
// SPDX-License-Identifier: MPL-2.0

//! Lectura de MP4, tanto el normal, con una tabla de todo el archivo, como el
//! dividido en fragmentos que escriben los programas que graban en directo.
//!
//! Solo se leen las cabeceras. Un archivo dañado nunca hace fallar el programa ni
//! reservar más memoria que su propio tamaño.

use std::io::{Read, Seek, SeekFrom};

use crate::{
    invalid, u32_at, u64_at, Contents, Edit, Picture, Result, Sample, Sound, SoundCodec, Track,
};

type Kind = [u8; 4];

/// Fotograma que depende de otros, en las marcas de una muestra de fragmento.
const NOT_KEY: u32 = 0x10000;

/// Valores que valen para las muestras de un fragmento que no traen los suyos.
#[derive(Clone, Copy, Default)]
struct Defaults {
    duration: u32,
    size: u32,
    flags: u32,
}

struct Draft {
    id: u32,
    handler: Kind,
    track: Track,
    description: Vec<u8>,
    geometry: [u8; 44],
    defaults: Defaults,
}

/// Lee un MP4 de `length` bytes.
pub(crate) fn read(mut file: impl Read + Seek, length: u64) -> Result<Contents> {
    let mut drafts: Vec<Draft> = Vec::new();
    let mut timescale = 0;
    let mut metadata = Vec::new();
    let mut position = 0;
    while let Some((kind, start, end)) = next_box(&mut file, position, length)? {
        // Una caja que promete más de lo que hay es el corte de una grabación
        // interrumpida: lo anterior sirve.
        if end > length {
            break;
        }
        if &kind == b"moov" || &kind == b"moof" {
            let mut body = vec![0; (end - start) as usize];
            file.seek(SeekFrom::Start(start))?;
            file.read_exact(&mut body)?;
            if &kind == b"moov" {
                (timescale, drafts) =
                    movie(&body, length).ok_or_else(|| invalid("El vídeo está dañado."))?;
                metadata = raw_boxes(&body, &[b"udta", b"meta"]);
            } else if fragment(&body, position, length, &mut drafts).is_none() {
                break;
            }
        }
        position = end;
    }
    if timescale == 0 {
        return Err(invalid("El archivo está dañado o no es un MP4."));
    }
    // En un archivo cortado, la tabla puede hablar de datos que ya no están.
    for draft in &mut drafts {
        let samples = &mut draft.track.samples;
        if let Some(lost) = samples
            .iter()
            .position(|sample| sample.offset.saturating_add(u64::from(sample.size)) > length)
        {
            draft.track.end = samples[lost].time;
            samples.truncate(lost);
        }
    }
    drafts.retain(|draft| !draft.track.samples.is_empty());
    let mut picture = None;
    let mut sound = None;
    for draft in drafts {
        if &draft.handler == b"vide" && picture.is_none() {
            picture = Some(Picture {
                track: draft.track,
                description: draft.description,
                geometry: draft.geometry,
                converted_sizes: None,
            });
        } else if &draft.handler == b"soun" && sound.is_none() {
            sound = Some(Sound {
                codec: sound_codec(&draft.description),
                track: draft.track,
            });
        }
    }
    Ok(Contents {
        timescale,
        picture,
        sound,
        metadata,
    })
}

/// Tipo, inicio y fin del contenido de la caja que empieza en `position`.
fn next_box(
    file: &mut (impl Read + Seek),
    position: u64,
    length: u64,
) -> Result<Option<(Kind, u64, u64)>> {
    if position + 8 > length {
        return Ok(None);
    }
    let mut header = [0; 8];
    file.seek(SeekFrom::Start(position))?;
    file.read_exact(&mut header)?;
    let kind = [header[4], header[5], header[6], header[7]];
    let (header_len, size) = match u32_at(&header, 0).unwrap_or(0) {
        0 => (8, length - position),
        1 if position + 16 <= length => {
            file.read_exact(&mut header)?;
            (16, u64::from_be_bytes(header))
        }
        size => (8, u64::from(size)),
    };
    if size < header_len {
        return Ok(None);
    }
    let end = position.saturating_add(size);
    Ok(Some((kind, position + header_len, end)))
}

/// Cajas contenidas en `data`, con su posición; se detiene en la primera rota.
fn boxes(data: &[u8]) -> impl Iterator<Item = (Kind, &[u8], &[u8])> {
    let mut rest = data;
    std::iter::from_fn(move || {
        let kind: Kind = rest.get(4..8)?.try_into().ok()?;
        let (header, size) = match u32_at(rest, 0)? {
            1 => (16, usize::try_from(u64_at(rest, 8)?).ok()?),
            size => (8, size as usize),
        };
        let whole = rest.get(..size).filter(|_| size >= header)?;
        rest = &rest[size..];
        Some((kind, &whole[header..], whole))
    })
}

fn find<'a>(data: &'a [u8], path: &[&Kind]) -> Option<&'a [u8]> {
    path.iter().try_fold(data, |data, wanted| {
        boxes(data)
            .find(|(kind, ..)| &kind == wanted)
            .map(|(_, body, _)| body)
    })
}

/// Copia literal de las cajas de `data` de los tipos indicados.
fn raw_boxes(data: &[u8], kinds: &[&Kind]) -> Vec<u8> {
    boxes(data)
        .filter(|(kind, ..)| kinds.contains(&kind))
        .flat_map(|(_, _, whole)| whole.iter().copied())
        .collect()
}

/// Escala de tiempo que declara una caja `mvhd` o `mdhd`.
fn timescale_of(header: &[u8]) -> Option<u32> {
    let at = if *header.first()? == 1 { 20 } else { 12 };
    u32_at(header, at).filter(|scale| *scale > 0)
}

fn movie(moov: &[u8], length: u64) -> Option<(u32, Vec<Draft>)> {
    let timescale = timescale_of(find(moov, &[b"mvhd"])?)?;
    let mut drafts = Vec::new();
    for (_, body, _) in boxes(moov).filter(|(kind, ..)| kind == b"trak") {
        // Una pista que no se entiende (subtítulos, datos) no impide leer las demás.
        drafts.extend(track(body, length));
    }
    if let Some(extended) = find(moov, &[b"mvex"]) {
        for (_, body, _) in boxes(extended).filter(|(kind, ..)| kind == b"trex") {
            let id = u32_at(body, 4)?;
            for draft in drafts.iter_mut().filter(|draft| draft.id == id) {
                draft.defaults = Defaults {
                    duration: u32_at(body, 12)?,
                    size: u32_at(body, 16)?,
                    flags: u32_at(body, 20)?,
                };
            }
        }
    }
    Some((timescale, drafts))
}

fn track(trak: &[u8], length: u64) -> Option<Draft> {
    let header = find(trak, &[b"tkhd"])?;
    let id = u32_at(header, if *header.first()? == 1 { 20 } else { 12 })?;
    let geometry = header.get(header.len().checked_sub(44)?..)?;
    let table = find(trak, &[b"mdia", b"minf", b"stbl"])?;
    let (samples, end) = sample_table(table, length)?;
    let edits = find(trak, &[b"edts", b"elst"]).map_or(Some(Vec::new()), edit_list)?;
    Some(Draft {
        id,
        handler: find(trak, &[b"mdia", b"hdlr"])?
            .get(8..12)?
            .try_into()
            .ok()?,
        track: Track {
            timescale: timescale_of(find(trak, &[b"mdia", b"mdhd"])?)?,
            samples,
            end,
            edits,
        },
        description: find(table, &[b"stsd"])?.to_vec(),
        geometry: geometry.try_into().ok()?,
        defaults: Defaults::default(),
    })
}

fn edit_list(body: &[u8]) -> Option<Vec<Edit>> {
    let long = *body.first()? == 1;
    let entry = if long { 20 } else { 12 };
    body.get(8..)?
        .chunks_exact(entry)
        .take(u32_at(body, 4)? as usize)
        .map(|edit| {
            Some(if long {
                Edit {
                    duration: u64_at(edit, 0)?,
                    media_time: u64_at(edit, 8)? as i64,
                }
            } else {
                Edit {
                    duration: u64::from(u32_at(edit, 0)?),
                    media_time: i64::from(u32_at(edit, 4)? as i32),
                }
            })
        })
        .collect()
}

/// Repite cada valor de una tabla comprimida en parejas «cuántas veces, valor».
fn repeated(body: &[u8]) -> impl Iterator<Item = u32> + '_ {
    body.get(8..)
        .unwrap_or(&[])
        .chunks_exact(8)
        .flat_map(|pair| {
            let value = u32_at(pair, 4).unwrap_or(0);
            (0..u32_at(pair, 0).unwrap_or(0)).map(move |_| value)
        })
}

/// Muestras de la tabla `stbl` y el instante en que termina la última. La tabla
/// está vacía en un archivo dividido en fragmentos.
fn sample_table(table: &[u8], length: u64) -> Option<(Vec<Sample>, i64)> {
    let sizes = find(table, &[b"stsz"])?;
    let uniform = u32_at(sizes, 4)?;
    let count = u32_at(sizes, 8)? as usize;
    if count == 0 {
        return Some((Vec::new(), 0));
    }
    let listed = sizes.get(12..)?;
    let fits = if uniform > 0 {
        u64::from(uniform) * count as u64 <= length
    } else {
        listed.len() / 4 >= count
    };
    if !fits {
        return None;
    }

    let mut durations = repeated(find(table, &[b"stts"])?);
    let mut shifts = find(table, &[b"ctts"]).map(repeated);
    let sync = find(table, &[b"stss"]);
    let long = find(table, &[b"co64"]);
    let chunks = long.or_else(|| find(table, &[b"stco"]))?;
    let chunk_at = |index: usize| {
        if long.is_some() {
            u64_at(chunks, 8 + index * 8)
        } else {
            u32_at(chunks, 8 + index * 4).map(u64::from)
        }
    };
    // Cada entrada dice desde qué bloque vale y cuántas muestras lleva cada uno.
    let mut groups = find(table, &[b"stsc"])?
        .get(8..)?
        .chunks_exact(12)
        .filter_map(|entry| Some((u32_at(entry, 0)?, u32_at(entry, 4)?)))
        .peekable();

    let mut samples = Vec::with_capacity(count);
    let mut time = 0i64;
    let mut duration = 0;
    let (mut chunk, mut per_chunk) = (0usize, 0);
    while samples.len() < count {
        while let Some(&(first, group)) = groups.peek() {
            if first as usize > chunk + 1 {
                break;
            }
            per_chunk = group;
            groups.next();
        }
        if per_chunk == 0 {
            return None;
        }
        let mut offset = chunk_at(chunk)?;
        for _ in 0..per_chunk {
            let index = samples.len();
            if index == count {
                break;
            }
            let size = if uniform > 0 {
                uniform
            } else {
                u32_at(listed, index * 4)?
            };
            samples.push(Sample {
                offset,
                size,
                time,
                shift: shifts
                    .as_mut()
                    .and_then(Iterator::next)
                    .map_or(0, |v| v as i32),
                key: sync.is_none(),
            });
            offset = offset.checked_add(u64::from(size))?;
            duration = durations.next().unwrap_or(duration);
            time += i64::from(duration);
        }
        chunk += 1;
    }
    if let Some(sync) = sync {
        for entry in sync.get(8..)?.chunks_exact(4) {
            let number = u32_at(entry, 0)? as usize;
            if let Some(sample) = number.checked_sub(1).and_then(|i| samples.get_mut(i)) {
                sample.key = true;
            }
        }
    }
    Some((samples, time))
}

/// Añade a cada pista las muestras de un fragmento, que empieza en `position`.
fn fragment(moof: &[u8], position: u64, length: u64, drafts: &mut [Draft]) -> Option<()> {
    for (_, traf, _) in boxes(moof).filter(|(kind, ..)| kind == b"traf") {
        let header = find(traf, &[b"tfhd"])?;
        let id = u32_at(header, 4)?;
        let Some(draft) = drafts.iter_mut().find(|draft| draft.id == id) else {
            continue;
        };
        let present = u32_at(header, 0)?;
        let mut fields = Fields::new(header, 8);
        let base = if present & 0x1 != 0 {
            u64::from(fields.next()?) << 32 | u64::from(fields.next()?)
        } else {
            position
        };
        if present & 0x2 != 0 {
            fields.next()?;
        }
        let mut defaults = draft.defaults;
        for (flag, value) in [
            (0x8, &mut defaults.duration),
            (0x10, &mut defaults.size),
            (0x20, &mut defaults.flags),
        ] {
            if present & flag != 0 {
                *value = fields.next()?;
            }
        }
        let track = &mut draft.track;
        // Las duraciones no bastan: entre fragmentos hay huecos y solapes, y el
        // instante de inicio que declara cada uno es el que vale.
        let mut time = match find(traf, &[b"tfdt"]) {
            Some(body) if *body.first()? == 1 => i64::try_from(u64_at(body, 4)?).ok()?,
            Some(body) => i64::from(u32_at(body, 4)?),
            None => track.end,
        };
        let mut offset = base;
        for (_, run, _) in boxes(traf).filter(|(kind, ..)| kind == b"trun") {
            let present = u32_at(run, 0)?;
            let count = u32_at(run, 4)?;
            if u64::from(count) > length {
                return None;
            }
            let mut fields = Fields::new(run, 8);
            if present & 0x1 != 0 {
                offset = base.checked_add_signed(i64::from(fields.next()? as i32))?;
            }
            let mut first_flags = if present & 0x4 != 0 {
                Some(fields.next()?)
            } else {
                None
            };
            for _ in 0..count {
                let mut field = |flag, default| {
                    if present & flag != 0 {
                        fields.next()
                    } else {
                        Some(default)
                    }
                };
                let duration = field(0x100, defaults.duration)?;
                let size = field(0x200, defaults.size)?;
                let flags = field(0x400, defaults.flags)?;
                let shift = field(0x800, 0)? as i32;
                if offset > length {
                    return None;
                }
                track.samples.push(Sample {
                    offset,
                    size,
                    time,
                    shift,
                    key: first_flags.take().unwrap_or(flags) & NOT_KEY == 0,
                });
                offset = offset.checked_add(u64::from(size))?;
                time += i64::from(duration);
            }
        }
        track.end = time;
    }
    Some(())
}

/// Enteros de 32 bits consecutivos de una caja.
struct Fields<'a> {
    body: &'a [u8],
    at: usize,
}

impl<'a> Fields<'a> {
    fn new(body: &'a [u8], at: usize) -> Self {
        Self { body, at }
    }

    fn next(&mut self) -> Option<u32> {
        let value = u32_at(self.body, self.at)?;
        self.at += 4;
        Some(value)
    }
}

/// Códec que describe el contenido de una caja `stsd` de sonido.
fn sound_codec(description: &[u8]) -> SoundCodec {
    let entry = description.get(8..).and_then(|body| boxes(body).next());
    let Some((kind, body, _)) = entry else {
        return SoundCodec::Other("desconocido".to_string());
    };
    // Delante de las cajas propias del códec van 28 bytes comunes a todos.
    let own = body.get(28..).unwrap_or(&[]);
    let known = match &kind {
        b"mp4a" => find(own, &[b"esds"])
            .and_then(aac_config)
            .map(SoundCodec::Aac),
        b"Opus" => find(own, &[b"dOps"]).and_then(opus_config),
        _ => None,
    };
    known.unwrap_or_else(|| SoundCodec::Other(String::from_utf8_lossy(&kind).trim().to_string()))
}

/// Opus de uno o dos canales; los repartos con más canales no se admiten.
fn opus_config(body: &[u8]) -> Option<SoundCodec> {
    let channels = usize::from(*body.get(1)?);
    let single_stream = *body.get(10)? == 0;
    (single_stream && (1..=2).contains(&channels)).then_some(SoundCodec::Opus { channels })
}

/// `AudioSpecificConfig` que contiene una caja `esds`, si describe AAC.
fn aac_config(esds: &[u8]) -> Option<Vec<u8>> {
    let (tag, stream, _) = descriptor(esds.get(4..)?)?;
    if tag != 3 {
        return None;
    }
    let flags = *stream.get(2)?;
    let mut at = 3;
    if flags & 0x80 != 0 {
        at += 2;
    }
    if flags & 0x40 != 0 {
        at += 1 + usize::from(*stream.get(at)?);
    }
    if flags & 0x20 != 0 {
        at += 2;
    }
    let (tag, decoder, _) = descriptor(stream.get(at..)?)?;
    // MPEG-4 AAC y los tres perfiles de MPEG-2 AAC.
    if tag != 4 || !matches!(*decoder.first()?, 0x40 | 0x66..=0x68) {
        return None;
    }
    let (tag, config, _) = descriptor(decoder.get(13..)?)?;
    (tag == 5).then(|| config.to_vec())
}

/// Etiqueta, contenido y resto de un descriptor MPEG-4, cuyo tamaño va en grupos
/// de siete bits.
fn descriptor(data: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let tag = *data.first()?;
    let mut size = 0usize;
    for at in 1..=4 {
        let byte = *data.get(at)?;
        size = size << 7 | usize::from(byte & 0x7f);
        if byte & 0x80 == 0 {
            let body = data.get(at + 1..)?;
            return Some((tag, body.get(..size)?, &body[size..]));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_capture::{tone, write_capture};
    use crate::write::boxed;
    use crate::{AacWriter, Movie};
    use std::io::Cursor;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::AtomicBool;

    fn be(values: &[u32]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_be_bytes()).collect()
    }

    /// MP4 con una pista de imagen de escala 600 y las tablas indicadas.
    fn picture_track(id: u32, table: &[u8], edits: &[u8]) -> Vec<u8> {
        let geometry = [be(&[7]), vec![0; 32], be(&[64 << 16, 48 << 16])].concat();
        let presentation = boxed(b"tkhd", &[&be(&[3, 0, 0, id, 0, 0, 0, 0, 0, 0]), &geometry]);
        let media = [
            boxed(b"mdhd", &[&be(&[0, 0, 0, 600, 0, 0])]),
            boxed(b"hdlr", &[&be(&[0, 0]), b"vide", &[0; 13]]),
            boxed(b"minf", &[&boxed(b"stbl", &[table])]),
        ]
        .concat();
        let edits = if edits.is_empty() {
            Vec::new()
        } else {
            boxed(b"edts", &[&boxed(b"elst", &[edits])])
        };
        boxed(
            b"trak",
            &[&presentation, &edits, &boxed(b"mdia", &[&media])],
        )
    }

    fn movie_box(track: &[u8], rest: &[u8]) -> Vec<u8> {
        let header = boxed(b"mvhd", &[&be(&[0, 0, 0, 1_000, 0])]);
        boxed(b"moov", &[&header, track, rest])
    }

    fn write(dir: &Path, parts: &[&[u8]]) -> PathBuf {
        let path = dir.join("video.mp4");
        std::fs::write(&path, parts.concat()).unwrap();
        path
    }

    fn description() -> Vec<u8> {
        let entry = boxed(b"hvc1", &[&[0; 78]]);
        boxed(b"stsd", &[&be(&[0, 1]), &entry])
    }

    /// Tabla con bloques de distinto número de muestras, fotogramas que se
    /// presentan en otro orden y `moov` por detrás de los datos.
    #[test]
    fn a_normal_file_is_read_from_its_tables() {
        let table = [
            description(),
            boxed(b"stts", &[&be(&[0, 2, 4, 20, 1, 40])]),
            boxed(b"ctts", &[&be(&[0, 3, 1, 40, 2, 0, 2, 60])]),
            boxed(b"stss", &[&be(&[0, 2, 1, 4])]),
            boxed(b"stsc", &[&be(&[0, 2, 1, 2, 1, 2, 1, 1])]),
            boxed(b"stsz", &[&be(&[0, 0, 5, 3, 4, 5, 6, 7])]),
            boxed(b"stco", &[&be(&[0, 4, 24, 40, 50, 60])]),
        ]
        .concat();
        let edits = be(&[0, 1, 200, 40, 0x10000]);
        let title = boxed(b"udta", &[b"titulo"]);
        let kind = boxed(b"ftyp", &[&be(&[0, 0])]);
        let data = boxed(b"mdat", &[&[9; 80]]);
        let moov = movie_box(&picture_track(1, &table, &edits), &title);
        let dir = tempfile::tempdir().unwrap();
        let movie = Movie::open(&write(dir.path(), &[&kind, &data, &moov])).unwrap();
        let picture = movie.picture.as_ref().unwrap();
        let read: Vec<_> = picture
            .track
            .samples
            .iter()
            .map(|s| (s.offset, s.size, s.time, s.shift, s.key))
            .collect();
        assert_eq!(
            read,
            [
                (24, 3, 0, 40, true),
                (27, 4, 20, 0, false),
                (40, 5, 40, 0, false),
                (50, 6, 60, 60, true),
                (60, 7, 80, 60, false),
            ]
        );
        assert_eq!(picture.track.end, 120);
        assert_eq!(movie.metadata, title);
        assert!(!movie.has_sound());
        assert_eq!(&picture.geometry[..4], &be(&[7])[..]);
        assert!((movie.picture_secs() - 80.0 / 600.0).abs() < 1e-9);
    }

    /// Dos fragmentos con un hueco en medio.
    fn fragmented() -> Vec<u8> {
        let table = [
            description(),
            boxed(b"stts", &[&be(&[0, 0])]),
            boxed(b"stsc", &[&be(&[0, 0])]),
            boxed(b"stsz", &[&be(&[0, 0, 0])]),
            boxed(b"stco", &[&be(&[0, 0])]),
        ]
        .concat();
        let extends = boxed(
            b"mvex",
            &[&boxed(b"trex", &[&be(&[0, 1, 1, 20, 4, 0x10000])])],
        );
        let fragment = |start: u32, sizes: &[u32]| {
            let run: Vec<u8> = [be(&[0x205, sizes.len() as u32, 88, 0]), be(sizes)].concat();
            let parts = [
                boxed(b"tfhd", &[&be(&[0x20000, 1])]),
                boxed(b"tfdt", &[&be(&[0, start])]),
                boxed(b"trun", &[&run]),
            ]
            .concat();
            let moof = boxed(b"moof", &[&boxed(b"traf", &[&parts])]);
            let body = vec![7; sizes.iter().sum::<u32>() as usize];
            [moof, boxed(b"mdat", &[&body])].concat()
        };
        [
            movie_box(&picture_track(1, &table, &[]), &extends),
            fragment(0, &[10, 5]),
            fragment(100, &[8, 6, 4]),
        ]
        .concat()
    }

    #[test]
    fn fragments_use_their_own_start() {
        let dir = tempfile::tempdir().unwrap();
        let movie = Movie::open(&write(dir.path(), &[&fragmented()])).unwrap();
        let track = &movie.picture.as_ref().unwrap().track;
        let read: Vec<_> = track
            .samples
            .iter()
            .map(|s| (s.size, s.time, s.key))
            .collect();
        assert_eq!(
            read,
            [
                (10, 0, true),
                (5, 20, false),
                (8, 100, true),
                (6, 120, false),
                (4, 140, false)
            ]
        );
        assert_eq!(track.end, 160);
    }

    /// Un archivo cortado o con un byte cambiado se lee o se rechaza, pero nunca
    /// hace fallar el programa.
    #[test]
    fn damaged_files_never_panic() {
        let whole = fragmented();
        // Lo que se acepta queda siempre dentro del archivo.
        let read_all = |bytes: &[u8]| {
            let length = bytes.len() as u64;
            if let Ok(contents) = read(Cursor::new(bytes), length) {
                for sample in contents.picture.iter().flat_map(|p| &p.track.samples) {
                    assert!(sample.offset + u64::from(sample.size) <= length);
                }
            }
        };
        for length in 0..whole.len() {
            read_all(&whole[..length]);
        }
        for at in 0..whole.len() {
            for value in 0..=255 {
                let mut damaged = whole.clone();
                damaged[at] = value;
                read_all(&damaged);
            }
        }
    }

    /// Cambiar el sonido conserva la imagen, sus tiempos y los metadatos.
    #[test]
    fn the_sound_is_replaced_without_touching_the_picture() {
        let dir = tempfile::tempdir().unwrap();
        let capture = dir.path().join("capture.mkv");
        write_capture(&capture, 2.0, &tone(96_000), 130);
        let source = Movie::open(&capture).unwrap();
        let mut writer = AacWriter::new(2, 320_000);
        writer.push(&vec![0.1; 96_000 * 2]).unwrap();
        let output = dir.path().join("output.mp4");
        source
            .write_with_sound(&output, &writer.finish(), &AtomicBool::new(false), &|_| ())
            .unwrap();
        let written = Movie::open(&output).unwrap();
        let (old, new) = (
            source.picture.as_ref().unwrap(),
            written.picture.as_ref().unwrap(),
        );
        let times = |picture: &Picture| -> Vec<(i64, bool)> {
            let samples = &picture.track.samples;
            samples.iter().map(|s| (s.time, s.key)).collect()
        };
        assert_eq!(times(old), times(new));
        assert_eq!(old.geometry, new.geometry);
        assert_eq!(old.description, new.description);
        assert!(source.ends_with_picture_of(&written).unwrap());
        assert_eq!(written.sound_reader().unwrap().channels(), 2);
        // La primera muestra útil va detrás del retraso del codificador.
        let start = written.sound_start_secs() + 1_024.0 / 48_000.0;
        assert!((start - 0.130).abs() < 0.001, "{start}");
    }
}
