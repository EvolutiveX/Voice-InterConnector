// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0.
// If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2026 Cristián Rojas Arredondo.
// SPDX-License-Identifier: MPL-2.0

//! Entrada y salida de `speech denoise`: WAV con cualquier número de canales y
//! MP4 con su imagen intacta. El sonido se trabaja a 48 kHz, canal a canal.
//!
//! El volumen de salida se ajusta a −16 LUFS con un pico de −1,5 dBTP, que es el
//! nivel habitual de la voz en la web: se busca una sola ganancia que cumpla las
//! dos cosas, o la mayor que quepa sin pasar el pico.

use evolutivex_voice_interconnector_audio::AntialiasStreamResampler;
use evolutivex_voice_interconnector_video::{AacSound, AacWriter, Movie, SoundReader, VideoError};
use hound::{WavReader, WavSpec, WavWriter};
use std::collections::VecDeque;
use std::path::Path;

use crate::errors::E;

/// Frecuencia a la que se trabaja todo el sonido.
pub const RATE: u32 = 48_000;
/// Objetivo de sonoridad integrada, en LUFS.
const TARGET_LUFS: f64 = -16.0;
/// Pico máximo admisible, en dBFS.
const MAX_PEAK_DB: f64 = -1.5;
/// Bitrate del AAC de un MP4 de salida.
const MP4_BITRATE: u32 = 320_000;
/// Tramas de 400 ms a 48 kHz: el bloque de la sonoridad integrada.
const BLOCK_FRAMES: usize = 19_200;
/// Paso entre bloques solapados (75 %): se toma uno de cada cuatro.
const BLOCK_STEP: usize = 4_800;

/// Qué clase de archivo se limpia, y con qué sale.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Wav,
    Mp4,
}

impl Kind {
    /// Extensión con la que sale un archivo de esta clase.
    pub fn extension(self) -> &'static str {
        match self {
            Kind::Wav => "wav",
            Kind::Mp4 => "mp4",
        }
    }
}

/// Resultado de abrir una entrada: su clase y cuánto dura, en segundos.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Probe {
    pub kind: Kind,
    pub secs: f64,
}

fn invalid(message: impl Into<String>) -> E {
    E::EInvalidInput(message.into())
}

pub(crate) fn from_video(error: VideoError) -> E {
    match error {
        VideoError::Invalid(message) => invalid(message),
        VideoError::Io(error) => E::EIo(error),
        VideoError::Cancelled => E::ECancelled,
    }
}

/// Sonido que se puede leer por bloques a 48 kHz, con los canales entrelazados.
pub trait SoundSource {
    fn channels(&self) -> usize;
    fn secs(&self) -> f64;
    /// Siguiente bloque, o nada al terminar.
    fn read_block(&mut self) -> Result<Option<Vec<f32>>, E>;
    /// Cola que el remuestreador retiene al cerrar, a 48 kHz.
    fn finish(&mut self) -> Result<Vec<f32>, E>;
}

/// Pasa muestras entrelazadas por un remuestreador por canal, o las deja igual si
/// ya están a 48 kHz. Cada remuestreador mantiene su propio estado: se alimenta
/// un canal en cada llamada, así que hay que llamarlo una vez por canal y bloque.
fn convert(
    interleaved: &[f32],
    channels: usize,
    resamplers: &mut [Option<AntialiasStreamResampler>],
    finish: bool,
) -> Result<Vec<f32>, E> {
    debug_assert_eq!(resamplers.len(), channels);
    let mut converted: Vec<Vec<f32>> = Vec::with_capacity(channels);
    for (channel, resampler) in resamplers.iter_mut().enumerate() {
        let mono: Vec<f32> = interleaved
            .iter()
            .skip(channel)
            .step_by(channels)
            .copied()
            .collect();
        converted.push(match resampler {
            None => mono,
            Some(resampler) => {
                let output = if finish {
                    resampler.finish()
                } else {
                    resampler.push(&mono)
                };
                output.map_err(|e| invalid(format!("No se pudo leer el audio: {e}")))?
            }
        });
    }
    let frames = converted.iter().map(Vec::len).min().unwrap_or(0);
    let mut out = Vec::with_capacity(frames * channels);
    for frame in 0..frames {
        for channel in &converted {
            out.push(channel[frame]);
        }
    }
    Ok(out)
}

/// `f32` a PCM de 16 bits con redondeo: es la conversión de referencia del
/// producto y la que se usa al escribir cualquier salida.
pub fn f32_to_i16(sample: f32) -> i16 {
    (sample * 32_768.0).round().clamp(-32_768.0, 32_767.0) as i16
}

/// Lee un WAV PCM de 16 bits y lo devuelve a 48 kHz por el remuestreador
/// antialias, con los canales entrelazados en bloques de medio segundo. Un WAV
/// cortado se acepta con las muestras que contiene: `hound` no distingue el fin
/// del archivo de un WAV truncado, así que cualquier error de lectura a mitad de
/// un bloque se trata como el final del audio.
pub struct WavIn {
    samples: hound::WavIntoSamples<std::io::BufReader<std::fs::File>, i16>,
    /// Un remuestreador por canal: el estado del filtro es de una sola señal.
    resamplers: Vec<Option<AntialiasStreamResampler>>,
    channels: usize,
    /// Tramas que declara la cabecera.
    frames: u64,
    /// Frecuencia del archivo, antes de remuestrear.
    orig_rate: u32,
}

impl WavIn {
    pub fn open(path: &Path) -> Result<Self, E> {
        let reader =
            WavReader::open(path).map_err(|e| invalid(format!("No se pudo leer el audio: {e}")))?;
        if reader.spec().sample_format != hound::SampleFormat::Int
            || reader.spec().bits_per_sample != 16
        {
            return Err(invalid(format!(
                "El archivo «{}» no es un WAV PCM de 16 bits.",
                path.display()
            )));
        }
        let from_rate = reader.spec().sample_rate;
        let channels = usize::from(reader.spec().channels);
        let frames = reader.duration();
        if frames == 0 || channels == 0 || from_rate == 0 {
            return Err(invalid("El audio está vacío.".to_string()));
        }
        let mut resamplers = Vec::with_capacity(channels);
        for _ in 0..channels {
            resamplers.push(if from_rate == RATE {
                None
            } else {
                Some(
                    AntialiasStreamResampler::new(from_rate, RATE)
                        .map_err(|e| invalid(format!("No se pudo leer el audio: {e}")))?,
                )
            });
        }
        Ok(Self {
            samples: reader.into_samples::<i16>(),
            resamplers,
            channels,
            frames: u64::from(frames),
            orig_rate: from_rate,
        })
    }
}

impl SoundSource for WavIn {
    fn channels(&self) -> usize {
        self.channels
    }

    fn secs(&self) -> f64 {
        self.frames as f64 / f64::from(self.orig_rate.max(1))
    }

    fn read_block(&mut self) -> Result<Option<Vec<f32>>, E> {
        let channels = self.channels;
        // Se lee por la frecuencia original: medio segundo de archivo.
        let take = (self.orig_rate as usize / 2).max(1) * channels;
        let mut block = Vec::with_capacity(take);
        for sample in self.samples.by_ref().take(take) {
            match sample {
                Ok(value) => block.push(value),
                Err(_) => break,
            }
        }
        // Un bloque que no completa una trama se descarta entero.
        block.truncate(block.len() / channels * channels);
        if block.is_empty() {
            return Ok(None);
        }
        let interleaved: Vec<f32> = block.iter().map(|s| f32::from(*s) / 32_768.0).collect();
        let converted = convert(&interleaved, channels, &mut self.resamplers, false)?;
        Ok((!converted.is_empty()).then_some(converted))
    }

    fn finish(&mut self) -> Result<Vec<f32>, E> {
        convert(&[], self.channels, &mut self.resamplers, true)
    }
}

/// Lee el sonido de un MP4 a 48 kHz con los canales entrelazados. Falla si el
/// vídeo no tiene sonido o si su códec no se sabe decodificar.
pub struct Mp4In<'a> {
    reader: SoundReader<'a>,
    /// Un remuestreador por canal.
    resamplers: Vec<Option<AntialiasStreamResampler>>,
}

impl<'a> Mp4In<'a> {
    pub fn open(movie: &'a Movie) -> Result<Self, E> {
        if !movie.has_sound() {
            return Err(E::ENoAudio);
        }
        let reader = movie.sound_reader().map_err(from_video)?;
        let mut resamplers = Vec::with_capacity(reader.channels());
        for _ in 0..reader.channels() {
            resamplers.push(if reader.rate() == RATE {
                None
            } else {
                Some(
                    AntialiasStreamResampler::new(reader.rate(), RATE)
                        .map_err(|e| invalid(format!("No se pudo leer el audio: {e}")))?,
                )
            });
        }
        Ok(Self { reader, resamplers })
    }
}

impl SoundSource for Mp4In<'_> {
    fn channels(&self) -> usize {
        self.reader.channels()
    }

    fn secs(&self) -> f64 {
        self.reader.secs()
    }

    fn read_block(&mut self) -> Result<Option<Vec<f32>>, E> {
        let Some(block) = self.reader.read().map_err(from_video)? else {
            return Ok(None);
        };
        Ok(Some(convert(
            &block,
            self.reader.channels(),
            &mut self.resamplers,
            false,
        )?))
    }

    fn finish(&mut self) -> Result<Vec<f32>, E> {
        convert(&[], self.reader.channels(), &mut self.resamplers, true)
    }
}

/// Abre una entrada y dice qué es y cuánto dura. El formato se decide por el
/// contenido, no por la extensión: un WAV se lee como WAV y un MP4 como MP4,
/// tenga la extensión que tenga.
pub fn probe(path: &Path) -> Result<Probe, E> {
    if !path.exists() {
        return Err(invalid(format!(
            "Archivo no encontrado: {}",
            path.display()
        )));
    }
    let meta = std::fs::metadata(path).map_err(E::EIo)?;
    if meta.len() == 0 {
        return Err(invalid(format!(
            "El archivo tiene 0 bytes: {}",
            path.display()
        )));
    }
    let mut head = [0u8; 4];
    let read = std::fs::File::open(path)
        .and_then(|mut file| {
            use std::io::Read;
            file.read(&mut head)
        })
        .map_err(E::EIo)?;
    if read == 4 && &head == b"RIFF" {
        let input = WavIn::open(path)?;
        return Ok(Probe {
            kind: Kind::Wav,
            secs: input.secs(),
        });
    }
    let movie = Movie::open(path).map_err(from_video)?;
    if !movie.has_sound() {
        return Err(E::ENoAudio);
    }
    let reader = movie.sound_reader().map_err(from_video)?;
    Ok(Probe {
        kind: Kind::Mp4,
        secs: reader.secs(),
    })
}

/// Escribe PCM entrelazado a 48 kHz con los canales indicados.
pub struct WavOut {
    writer: WavWriter<std::io::BufWriter<std::fs::File>>,
}

impl WavOut {
    pub fn create(path: &Path, channels: usize) -> Result<Self, E> {
        let spec = WavSpec {
            channels: channels as u16,
            sample_rate: RATE,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        Ok(Self {
            writer: WavWriter::create(path, spec).map_err(|e| E::EIo(std::io::Error::other(e)))?,
        })
    }

    pub fn push(&mut self, samples: &[f32]) -> Result<(), E> {
        for &sample in samples {
            self.writer
                .write_sample(f32_to_i16(sample))
                .map_err(|e| E::EIo(std::io::Error::other(e)))?;
        }
        Ok(())
    }

    pub fn finish(self) -> Result<(), E> {
        self.writer
            .finalize()
            .map_err(|e| E::EIo(std::io::Error::other(e)))
    }
}

/// Escribe el WAV limpio de nuevo con una ganancia ya medida.
pub fn apply_gain_wav(input: &Path, output: &Path, gain: f32) -> Result<(), E> {
    let mut reader = WavIn::open(input)?;
    let mut writer = WavOut::create(output, reader.channels())?;
    while let Some(block) = reader.read_block()? {
        let block: Vec<f32> = block.iter().map(|s| (*s * gain).clamp(-1.0, 1.0)).collect();
        writer.push(&block)?;
    }
    let tail = reader.finish()?;
    if !tail.is_empty() {
        let tail: Vec<f32> = tail.iter().map(|s| (*s * gain).clamp(-1.0, 1.0)).collect();
        writer.push(&tail)?;
    }
    writer.finish()
}

/// Codifica a AAC el WAV limpio, aplicando la ganancia al pasar.
pub fn encode_mp4_sound(input: &Path, gain: f32) -> Result<AacSound, E> {
    let mut reader = WavIn::open(input)?;
    let mut writer = AacWriter::new(reader.channels(), MP4_BITRATE);
    while let Some(block) = reader.read_block()? {
        let block: Vec<f32> = block.iter().map(|s| (*s * gain).clamp(-1.0, 1.0)).collect();
        writer
            .push(&block)
            .map_err(|e| invalid(format!("No se pudo codificar el sonido: {e}.")))?;
    }
    let tail = reader.finish()?;
    if !tail.is_empty() {
        let tail: Vec<f32> = tail.iter().map(|s| (*s * gain).clamp(-1.0, 1.0)).collect();
        writer
            .push(&tail)
            .map_err(|e| invalid(format!("No se pudo codificar el sonido: {e}.")))?;
    }
    Ok(writer.finish())
}

/// Peso de un canal en la sonoridad: los envolventes pesan más (BS.1770).
fn channel_weight(channel: usize) -> f64 {
    if matches!(channel, 3 | 4) {
        1.41
    } else {
        1.0
    }
}

/// Energía de una trama ya ponderada por canal.
fn frame_energy(frame: &[f32]) -> f64 {
    frame
        .iter()
        .enumerate()
        .map(|(channel, &sample)| channel_weight(channel) * f64::from(sample).powi(2))
        .sum()
}

/// Sonoridad integrada por bloques de 400 ms solapados al 75 % (EBU R128):
/// se guarda la energía media de cada bloque, no el audio. La puerta relativa
/// de −20 LU descarta los bloques de silencio antes de promediar.
struct Loudness {
    energies: VecDeque<f64>,
    energy_sum: f64,
    frames_seen: u64,
    total_energy: f64,
    blocks: Vec<f64>,
}

impl Loudness {
    fn new() -> Self {
        Self {
            energies: VecDeque::with_capacity(BLOCK_FRAMES),
            energy_sum: 0.0,
            frames_seen: 0,
            total_energy: 0.0,
            blocks: Vec::new(),
        }
    }

    fn push_frame(&mut self, frame: &[f32]) {
        let energy = frame_energy(frame);
        self.total_energy += energy;
        self.frames_seen += 1;
        self.energies.push_back(energy);
        self.energy_sum += energy;
        if self.energies.len() > BLOCK_FRAMES {
            self.energy_sum -= self.energies.pop_front().unwrap_or(0.0);
        }
        if self.energies.len() == BLOCK_FRAMES && self.frames_seen.is_multiple_of(BLOCK_STEP as u64)
        {
            self.blocks
                .push(block_loudness(self.energy_sum, BLOCK_FRAMES as u64));
        }
    }

    fn integrated(&self) -> f64 {
        let blocks: Vec<f64> = if self.blocks.is_empty() {
            if self.frames_seen == 0 {
                return f64::NEG_INFINITY;
            }
            vec![block_loudness(self.total_energy, self.frames_seen)]
        } else {
            self.blocks.clone()
        };
        let energies: Vec<f64> = blocks
            .iter()
            .map(|loudness| 10f64.powf((loudness + 0.691) / 10.0))
            .collect();
        let ungated = {
            let mean = energies.iter().sum::<f64>() / energies.len() as f64;
            if mean <= 0.0 {
                return f64::NEG_INFINITY;
            }
            -0.691 + 10.0 * mean.log10()
        };
        // Puerta relativa de −20 LU y puerta absoluta de −70 LUFS: los bloques de
        // silencio no bajan la media.
        let gate = (ungated - 20.0).max(-70.0);
        let kept: Vec<f64> = energies
            .iter()
            .zip(&blocks)
            .filter(|(_, loudness)| **loudness > gate)
            .map(|(energy, _)| *energy)
            .collect();
        if kept.is_empty() {
            return ungated;
        }
        let mean = kept.iter().sum::<f64>() / kept.len() as f64;
        -0.691 + 10.0 * mean.log10()
    }
}

fn block_loudness(energy_sum: f64, frames: u64) -> f64 {
    if energy_sum <= 0.0 || frames == 0 {
        return f64::NEG_INFINITY;
    }
    -0.691 + 10.0 * (energy_sum / frames as f64).log10()
}

/// Pico verdadero estimado con interpolación cúbica entre cuatro muestras: el
/// pico que hay entre dos muestras puede superar a ambas, y es el que limita el
/// volumen. Solo retiene las últimas cuatro tramas.
struct TruePeak {
    channels: usize,
    history: VecDeque<Vec<f32>>,
    peak: f64,
}

impl TruePeak {
    fn new(channels: usize) -> Self {
        Self {
            channels,
            history: VecDeque::with_capacity(4),
            peak: 0.0,
        }
    }

    fn push_frame(&mut self, frame: &[f32]) {
        for &sample in frame {
            self.peak = self.peak.max(f64::from(sample).abs());
        }
        self.history.push_back(frame.to_vec());
        if self.history.len() == 4 {
            self.evaluate_segment();
            self.history.pop_front();
        }
    }

    /// Cierra la secuencia repitiendo la última trama, para evaluar el último
    /// segmento igual que los demás.
    fn finish(&mut self) {
        while self.history.len() < 4 && !self.history.is_empty() {
            let last = self.history.back().cloned().unwrap_or_default();
            self.history.push_back(last);
        }
        if self.history.len() == 4 {
            self.evaluate_segment();
        }
    }

    fn evaluate_segment(&mut self) {
        for channel in 0..self.channels {
            let point = |index: usize| f64::from(self.history[index][channel]);
            let (a, b, c, d) = (point(0), point(1), point(2), point(3));
            for t in [0.25, 0.5, 0.75] {
                self.peak = self.peak.max(catmull_rom(a, b, c, d, t).abs());
            }
        }
    }
}

fn catmull_rom(p0: f64, p1: f64, p2: f64, p3: f64, t: f64) -> f64 {
    let t2 = t * t;
    let t3 = t2 * t;
    0.5 * ((2.0 * p1)
        + (-p0 + p2) * t
        + (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3) * t2
        + (-p0 + 3.0 * p1 - 3.0 * p2 + p3) * t3)
}

/// Busca la ganancia que deja un WAV a −16 LUFS sin superar −1,5 dBTP de pico.
/// Si el pico manda, la ganancia es la mayor que cabe y el resultado queda por
/// debajo del objetivo.
pub fn measure_gain(path: &Path) -> Result<f32, E> {
    let mut reader = WavIn::open(path)?;
    measure_gain_from(&mut reader)
}

/// Lo mismo que [`measure_gain`], pero midiendo lo que ya se ha leído de una
/// fuente: sirve para no releer el archivo limpio entero.
pub fn measure_gain_from(source: &mut dyn SoundSource) -> Result<f32, E> {
    let mut meter = LoudnessMeter::new(source.channels().max(1));
    while let Some(block) = source.read_block()? {
        meter.push_block(&block);
    }
    let tail = source.finish()?;
    meter.push_block(&tail);
    Ok(meter.gain())
}

/// Mide sonoridad y pico verdadero de un sonido a medida que se lee, sin
/// guardarlo: es lo que hace falta para decidir la ganancia de la salida.
pub struct LoudnessMeter {
    loudness: Loudness,
    peak: TruePeak,
    channels: usize,
}

impl LoudnessMeter {
    pub fn new(channels: usize) -> Self {
        Self {
            loudness: Loudness::new(),
            peak: TruePeak::new(channels.max(1)),
            channels: channels.max(1),
        }
    }

    pub fn push_frame(&mut self, frame: &[f32]) {
        self.loudness.push_frame(frame);
        self.peak.push_frame(frame);
    }

    pub fn push_block(&mut self, block: &[f32]) {
        for frame in block.chunks_exact(self.channels) {
            self.push_frame(frame);
        }
    }

    /// Ganancia que deja el sonido medido a −16 LUFS sin pasar −1,5 dBTP. Un
    /// sonido en silencio se deja igual. Cierra el pico verdadero antes de leerlo,
    /// para no perder el último segmento.
    pub fn gain(&mut self) -> f32 {
        self.peak.finish();
        let integrated = self.loudness.integrated();
        if !integrated.is_finite() || self.peak.peak <= 0.0 {
            return 1.0;
        }
        let by_loudness = 10f64.powf((TARGET_LUFS - integrated) / 20.0);
        let by_peak = 10f64.powf(MAX_PEAK_DB / 20.0) / self.peak.peak;
        by_loudness.min(by_peak) as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn loudness_of(samples: &[f32], channels: usize) -> f64 {
        let mut loudness = Loudness::new();
        for frame in samples.chunks_exact(channels) {
            loudness.push_frame(frame);
        }
        loudness.integrated()
    }

    fn write_wav(path: &Path, samples: &[f32], channels: usize) {
        let mut writer = WavOut::create(path, channels).unwrap();
        writer.push(samples).unwrap();
        writer.finish().unwrap();
    }

    fn tone(amplitude: f32, seconds: usize) -> Vec<f32> {
        (0..RATE as usize * seconds)
            .map(|i| {
                amplitude
                    * (i as f64 * 440.0 * std::f64::consts::TAU / f64::from(RATE)).sin() as f32
            })
            .collect()
    }

    #[test]
    fn gain_brings_a_quiet_tone_to_the_target() {
        let dir = tempfile::tempdir().unwrap();
        let quiet = dir.path().join("quiet.wav");
        let loud = dir.path().join("loud.wav");
        write_wav(&quiet, &tone(0.02, 4), 1);
        let gain = measure_gain(&quiet).unwrap();
        apply_gain_wav(&quiet, &loud, gain).unwrap();
        let mut reader = WavIn::open(&loud).unwrap();
        let mut out = Vec::new();
        while let Some(block) = reader.read_block().unwrap() {
            out.extend(block);
        }
        out.extend(reader.finish().unwrap());
        assert!(
            (loudness_of(&out, 1) + 16.0).abs() < 0.3,
            "{}",
            loudness_of(&out, 1)
        );
        assert!(out.iter().all(|s| s.abs() <= 0.845), "pico pasado");
    }

    #[test]
    fn a_spike_caps_the_gain() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("spike.wav");
        let mut samples = tone(0.02, 4);
        samples[RATE as usize * 2] = 0.9;
        write_wav(&path, &samples, 1);
        let gain = measure_gain(&path).unwrap();
        let expected = (10f64.powf(MAX_PEAK_DB / 20.0) / 0.9) as f32;
        assert!((gain - expected).abs() < 0.05, "{gain}");
    }

    #[test]
    fn silence_keeps_unit_gain() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("silence.wav");
        write_wav(&path, &vec![0.0; RATE as usize], 1);
        assert_eq!(measure_gain(&path).unwrap(), 1.0);
    }
}
