// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0.
// If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2026 Cristián Rojas Arredondo.
// SPDX-License-Identifier: MPL-2.0

//! Vídeo sin recodificar: lee la grabación del navegador (Matroska) y los MP4, y
//! escribe MP4 copiando la imagen tal como está y poniéndole otro sonido.
//!
//! La imagen nunca se descomprime, así que no pierde calidad y cortar o cambiar
//! el sonido cuesta lo que tarda en copiarse. Un corte empieza en el fotograma
//! completo anterior y la lista de edición del MP4 oculta lo que sobra.

mod matroska;
mod mp4;
mod sound;
#[cfg(any(test, feature = "test-support"))]
pub mod test_capture;
mod write;

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

pub use sound::{AacSound, AacWriter, SoundReader};
pub use write::Cut;

/// Fallo al leer o escribir un vídeo.
#[derive(Debug, thiserror::Error)]
pub enum VideoError {
    /// El archivo está dañado o usa algo que no se admite; el texto lo explica.
    #[error("{0}")]
    Invalid(String),
    #[error("No se pudo leer o escribir el vídeo.")]
    Io(#[from] std::io::Error),
    #[error("Se interrumpió la escritura del vídeo.")]
    Cancelled,
}

pub type Result<T> = std::result::Result<T, VideoError>;

fn invalid(message: impl Into<String>) -> VideoError {
    VideoError::Invalid(message.into())
}

/// Trozo de una pista que se lee de una vez: un fotograma o un paquete de sonido.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Sample {
    /// Posición en el archivo.
    offset: u64,
    /// Bytes que ocupa en el archivo.
    size: u32,
    /// Instante de decodificación, en la escala de la pista.
    time: i64,
    /// Lo que se retrasa su presentación respecto a `time`.
    shift: i32,
    /// Se puede decodificar sin los anteriores.
    key: bool,
}

/// Tramo de la lista de edición de un MP4.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Edit {
    /// Duración, en la escala de la película.
    duration: u64,
    /// Instante de la pista desde el que se presenta, o −1 si el tramo está vacío.
    media_time: i64,
}

#[derive(Debug, Clone, Default)]
struct Track {
    /// Unidades por segundo de los tiempos de la pista.
    timescale: u32,
    samples: Vec<Sample>,
    /// Instante en el que termina la última muestra.
    end: i64,
    edits: Vec<Edit>,
}

#[derive(Debug, Clone)]
struct Picture {
    track: Track,
    /// Contenido de la caja `stsd`: describe el códec al reproductor.
    description: Vec<u8>,
    /// Giro y tamaño con los que se presenta, como en la caja `tkhd`.
    geometry: [u8; 44],
    /// Tamaño de cada fotograma una vez en el formato del MP4, si en el archivo
    /// viene separado por marcas (Annex B) y hay que convertirlo al copiarlo.
    converted_sizes: Option<Vec<u32>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SoundCodec {
    /// Con su `AudioSpecificConfig`.
    Aac(Vec<u8>),
    Opus {
        channels: usize,
    },
    /// Uno que no se sabe decodificar, con su nombre en el contenedor.
    Other(String),
}

#[derive(Debug, Clone)]
struct Sound {
    track: Track,
    codec: SoundCodec,
}

/// Lo que se averigua de un vídeo al leer sus cabeceras.
#[derive(Debug)]
struct Contents {
    /// Unidades por segundo de la película.
    timescale: u32,
    picture: Option<Picture>,
    sound: Option<Sound>,
    /// Cajas de `moov` con los metadatos (título, lugar, aparato), sin interpretar.
    metadata: Vec<u8>,
}

/// Vídeo abierto: la situación de cada trozo de imagen y de sonido. Los datos se
/// quedan en el disco hasta que se copian.
#[derive(Debug)]
pub struct Movie {
    file: File,
    timescale: u32,
    picture: Option<Picture>,
    sound: Option<Sound>,
    metadata: Vec<u8>,
}

impl Movie {
    /// Abre una grabación del navegador en Matroska o un MP4, según su contenido.
    /// Si el archivo está cortado, conserva lo que se pueda leer.
    pub fn open(path: &Path) -> Result<Self> {
        let mut file = File::open(path)?;
        let mut start = [0u8; 4];
        let read = file.read(&mut start)?;
        file.seek(SeekFrom::Start(0))?;
        let length = file.metadata()?.len();
        let contents = if read == 4 && u32::from_be_bytes(start) == matroska::EBML {
            matroska::read(BufReader::with_capacity(1 << 16, &file), length)?
        } else {
            mp4::read(&file, length)?
        };
        Ok(Self {
            file,
            timescale: contents.timescale,
            picture: contents.picture,
            sound: contents.sound,
            metadata: contents.metadata,
        })
    }

    pub fn has_picture(&self) -> bool {
        self.picture.is_some()
    }

    pub fn has_sound(&self) -> bool {
        self.sound.is_some()
    }

    /// Segundos en los que se presenta la imagen, contados desde su inicio.
    pub fn picture_secs(&self) -> f64 {
        self.picture.as_ref().map_or(0.0, |picture| {
            picture.track.secs(picture.track.end) - self.origin_secs(&picture.track)
        })
    }

    /// Instante de una pista, en segundos, que se presenta al empezar la película.
    fn origin_secs(&self, track: &Track) -> f64 {
        let mut empty = 0;
        for edit in &track.edits {
            if edit.media_time >= 0 {
                return track.secs(edit.media_time) - empty as f64 / f64::from(self.timescale);
            }
            empty += edit.duration;
        }
        0.0
    }

    fn read_sample(&self, sample: &Sample, buffer: &mut Vec<u8>) -> Result<()> {
        buffer.resize(sample.size as usize, 0);
        let mut file = &self.file;
        file.seek(SeekFrom::Start(sample.offset))?;
        Ok(file.read_exact(buffer)?)
    }
}

impl Track {
    fn secs(&self, time: i64) -> f64 {
        time as f64 / f64::from(self.timescale)
    }
}

/// Lee un entero de 32 bits de `bytes`, si cabe en `at`.
fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    let slice = bytes.get(at..at.checked_add(4)?)?;
    Some(u32::from_be_bytes(slice.try_into().ok()?))
}

/// Lee un entero de 64 bits de `bytes`, si cabe en `at`.
fn u64_at(bytes: &[u8], at: usize) -> Option<u64> {
    let slice = bytes.get(at..at.checked_add(8)?)?;
    Some(u64::from_be_bytes(slice.try_into().ok()?))
}
