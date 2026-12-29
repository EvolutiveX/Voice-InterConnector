// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0.
// If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2026 Cristián Rojas Arredondo.
// SPDX-License-Identifier: MPL-2.0

//! Sonido de los vídeos: decodifica AAC y Opus y codifica AAC.

use rusty_aac::{AacDecoder, AacEncoder, AacEncoderConfig};
use rusty_opus::OpusDecoder;

use crate::{invalid, Movie, Result, SoundCodec, Track};

/// Frecuencia del sonido que se escribe, y a la que se decodifica Opus.
pub(crate) const RATE: u32 = 48_000;
/// Muestras por canal del paquete Opus más largo, de 120 ms.
const LONGEST_OPUS_PACKET: usize = 5_760;

enum Decoder {
    Aac(Box<AacDecoder>),
    Opus(Box<OpusDecoder>, Vec<f32>),
}

/// Sonido decodificado de un paquete, con los canales entrelazados.
struct Decoded {
    samples: Vec<f32>,
    rate: u32,
    channels: usize,
}

impl Decoder {
    fn new(codec: &SoundCodec) -> Result<Self> {
        match codec {
            SoundCodec::Aac(config) => AacDecoder::with_config_bytes(config)
                .map(|decoder| Self::Aac(Box::new(decoder)))
                .map_err(|e| invalid(format!("El sonido AAC del vídeo no es compatible: {e}."))),
            SoundCodec::Opus { channels } => OpusDecoder::new(RATE as i32, *channels)
                .map(|decoder| {
                    let buffer = vec![0.0; LONGEST_OPUS_PACKET * channels];
                    Self::Opus(Box::new(decoder), buffer)
                })
                .map_err(|e| invalid(format!("El sonido Opus del vídeo no es compatible: {e:?}."))),
            SoundCodec::Other(name) => Err(invalid(format!(
                "El sonido del vídeo usa «{name}», que no es compatible; se admiten AAC y Opus."
            ))),
        }
    }

    /// Decodifica un paquete, o nada si está dañado.
    fn decode(&mut self, packet: &[u8]) -> Option<Decoded> {
        match self {
            Self::Aac(decoder) => decoder.decode(packet, None).ok().map(|audio| Decoded {
                samples: audio.samples,
                rate: audio.sample_rate,
                channels: usize::from(audio.channels),
            }),
            Self::Opus(decoder, buffer) => {
                let channels = buffer.len() / LONGEST_OPUS_PACKET;
                let frames = decoder.decode(packet, LONGEST_OPUS_PACKET, buffer).ok()?;
                Some(Decoded {
                    samples: buffer[..frames * channels].to_vec(),
                    rate: RATE,
                    channels,
                })
            }
        }
    }
}

/// Lee el sonido de un vídeo por bloques, seguido y desde su primera muestra: los
/// huecos y los paquetes dañados son silencio, y lo que se solapa se descarta.
pub struct SoundReader<'a> {
    movie: &'a Movie,
    track: &'a Track,
    decoder: Decoder,
    next: usize,
    /// Primer bloque, que se decodifica al abrir para conocer el formato.
    ahead: Option<Vec<f32>>,
    /// Muestras por canal entregadas.
    delivered: i64,
    buffer: Vec<u8>,
    rate: u32,
    channels: usize,
}

impl Movie {
    /// Abre el sonido. Falla si el vídeo no tiene o si no se sabe decodificar.
    pub fn sound_reader(&self) -> Result<SoundReader<'_>> {
        let sound = self
            .sound
            .as_ref()
            .ok_or_else(|| invalid("El vídeo no tiene sonido."))?;
        let mut reader = SoundReader {
            movie: self,
            track: &sound.track,
            decoder: Decoder::new(&sound.codec)?,
            next: 0,
            ahead: None,
            delivered: 0,
            buffer: Vec::new(),
            rate: 0,
            channels: 0,
        };
        reader.ahead = reader.advance()?;
        if reader.ahead.is_none() {
            return Err(invalid("El sonido del vídeo está dañado."));
        }
        Ok(reader)
    }

    /// Segundo de la película en el que está la primera muestra del sonido; es
    /// negativo si la lista de edición oculta el principio.
    pub fn sound_start_secs(&self) -> f64 {
        self.sound.as_ref().map_or(0.0, |sound| {
            sound.track.secs(sound.track.samples[0].time) - self.origin_secs(&sound.track)
        })
    }
}

impl SoundReader<'_> {
    pub fn rate(&self) -> u32 {
        self.rate
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Duración aproximada del sonido, en segundos.
    pub fn secs(&self) -> f64 {
        self.track.secs(self.track.end) - self.track.secs(self.track.samples[0].time)
    }

    /// Siguiente bloque, con los canales entrelazados; nada al terminar.
    pub fn read(&mut self) -> Result<Option<Vec<f32>>> {
        match self.ahead.take() {
            Some(block) => Ok(Some(block)),
            None => self.advance(),
        }
    }

    fn advance(&mut self) -> Result<Option<Vec<f32>>> {
        while let Some(sample) = self.track.samples.get(self.next) {
            self.next += 1;
            self.movie.read_sample(sample, &mut self.buffer)?;
            let Some(mut decoded) = self.decoder.decode(&self.buffer) else {
                continue;
            };
            if self.channels == 0 {
                (self.rate, self.channels) = (decoded.rate, decoded.channels);
            }
            if (decoded.rate, decoded.channels) != (self.rate, self.channels) {
                return Err(invalid("El sonido del vídeo cambia de formato a la mitad."));
            }
            let elapsed = self.track.secs(sample.time - self.track.samples[0].time);
            let missing = (elapsed * f64::from(self.rate)).round() as i64 - self.delivered;
            // Hasta 10 ms son el redondeo de los tiempos del archivo, no un hueco.
            if missing.unsigned_abs() > u64::from(self.rate / 100) {
                if missing > 0 {
                    let silence = vec![0.0; missing as usize * self.channels];
                    decoded.samples.splice(..0, silence);
                } else {
                    let repeated = missing.unsigned_abs() as usize * self.channels;
                    decoded.samples.drain(..repeated.min(decoded.samples.len()));
                }
            }
            self.delivered += (decoded.samples.len() / self.channels) as i64;
            if !decoded.samples.is_empty() {
                return Ok(Some(decoded.samples));
            }
        }
        Ok(None)
    }
}

/// Sonido AAC a 48 kHz listo para escribirse en un MP4.
pub struct AacSound {
    pub(crate) channels: usize,
    pub(crate) bits_per_second: u32,
    /// Muestras por canal que se codificaron.
    pub(crate) frames: u64,
    pub(crate) sizes: Vec<u32>,
    pub(crate) data: Vec<u8>,
}

/// Codifica AAC por bloques: en memoria solo queda el resultado comprimido.
pub struct AacWriter {
    encoder: AacEncoder,
    sound: AacSound,
}

impl AacWriter {
    /// Prepara la codificación de sonido a 48 kHz.
    pub fn new(channels: usize, bits_per_second: u32) -> Self {
        let mut encoder = AacEncoder::new(AacEncoderConfig {
            bitrate_bps: bits_per_second,
            ..Default::default()
        });
        encoder.set_streaming(true);
        Self {
            encoder,
            sound: AacSound {
                channels,
                bits_per_second,
                frames: 0,
                sizes: Vec::new(),
                data: Vec::new(),
            },
        }
    }

    /// Añade muestras a 48 kHz con los canales entrelazados.
    pub fn push(&mut self, samples: &[f32]) -> Result<()> {
        self.encoder
            .push_pcm(samples, self.sound.channels as u16, RATE)
            .map_err(|e| invalid(format!("No se pudo codificar el sonido: {e}.")))?;
        self.sound.frames += (samples.len() / self.sound.channels) as u64;
        self.collect();
        Ok(())
    }

    pub fn finish(mut self) -> AacSound {
        self.encoder.finish();
        self.collect();
        self.sound
    }

    fn collect(&mut self) {
        while let Ok(packet) = self.encoder.next_packet() {
            self.sound.sizes.push(packet.data.len() as u32);
            self.sound.data.extend(packet.data);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_capture::{tone, write_capture};

    /// Diferencia RMS entre dos señales.
    fn error(found: &[f32], expected: &[f32]) -> f64 {
        let sum: f64 = found
            .iter()
            .zip(expected)
            .map(|(a, b)| f64::from(a - b).powi(2))
            .sum();
        (sum / expected.len() as f64).sqrt()
    }

    #[test]
    fn aac_comes_back_one_frame_later() {
        let samples: Vec<f32> = tone(48_000)
            .iter()
            .map(|s| f32::from(*s) / 32_768.0)
            .collect();
        let mut writer = AacWriter::new(1, 192_000);
        for block in samples.chunks(700) {
            writer.push(block).unwrap();
        }
        let sound = writer.finish();
        assert_eq!(sound.frames, 48_000);
        assert_eq!(sound.sizes.iter().sum::<u32>() as usize, sound.data.len());

        let config = rusty_aac::audio_specific_config_bytes(RATE, 1);
        let mut decoder = Decoder::new(&SoundCodec::Aac(config)).unwrap();
        let mut decoded = Vec::new();
        let mut at = 0;
        for size in &sound.sizes {
            let end = at + *size as usize;
            decoded.extend(decoder.decode(&sound.data[at..end]).unwrap().samples);
            at = end;
        }
        assert!(error(&decoded[1024..], &samples) < 0.002);
    }

    #[test]
    fn gaps_are_silence_and_the_rest_keeps_its_place() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("capture.mkv");
        let samples = tone(96_000);
        write_capture(&path, 2.0, &samples, 0);
        let mut movie = Movie::open(&path).unwrap();
        // Falta un tramo de medio segundo a mitad de la grabación.
        let track = &mut movie.sound.as_mut().unwrap().track;
        track
            .samples
            .retain(|sample| !(600..1_080).contains(&sample.time));
        let mut reader = movie.sound_reader().unwrap();
        assert_eq!((reader.rate(), reader.channels()), (48_000, 2));
        let mut left = Vec::new();
        while let Some(block) = reader.read().unwrap() {
            left.extend(block.iter().step_by(2).copied());
        }
        assert!(left.len().abs_diff(96_000) <= 2_880, "{}", left.len());
        assert!(left[29_000..51_000].iter().all(|s| s.abs() < 0.001));
        let loud = |range: std::ops::Range<usize>| left[range].iter().any(|s| s.abs() > 0.1);
        assert!(loud(24_000..28_000) && loud(54_000..58_000));
    }

    #[test]
    fn an_unknown_codec_is_named() {
        let error = Decoder::new(&SoundCodec::Other("ac-3".into()))
            .err()
            .unwrap();
        assert!(error.to_string().contains("«ac-3»"), "{error}");
    }
}
