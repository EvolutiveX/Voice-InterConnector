// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0.
// If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2026 Cristián Rojas Arredondo.
// SPDX-License-Identifier: MPL-2.0

//! Módulo `pipeline.rs` — limpieza de un archivo, WAV o MP4, de principio a fin.
//!
//! El sonido se lee a 48 kHz, se limpia canal a canal mientras se mide su
//! sonoridad y su pico, y el WAV temporal limpio se escribe con la ganancia ya
//! medida. En un MP4 la imagen se copia tal como está; en un WAV sale otro WAV
//! con el mismo número de canales y la misma duración.
//!
//! El trabajo se hace por bloques y se escribe en un archivo aparte, que solo
//! toma el nombre de la salida cuando está completo y verificado. `progress_cb`
//! recibe el porcentaje: 0 al abrir, 5-80 la limpieza, 81-95 la escritura y 100 al
//! terminar.

use evolutivex_voice_interconnector_video::Movie;

use crate::df::DpdfCleaner;
use crate::errors::E;
use crate::files::{
    apply_gain_wav, encode_mp4_sound, probe, Kind, LoudnessMeter, Mp4In, SoundSource, WavIn,
    WavOut, RATE,
};
use crate::models::DpdfModel;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// Estado de procesamiento de un elemento.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessStatus {
    Ok,
    Skipped,
}

/// Parámetros para procesar un medio individual.
pub struct PipelineParams<'a> {
    pub input: &'a Path,
    pub output: &'a Path,
    /// Verifica y carga el modelo provisionado.
    pub resolve_model: fn() -> Result<DpdfModel, E>,
    pub overwrite: bool,
    pub skip_existing: bool,
    /// Conserva los temporales para depurar.
    pub verbose: bool,
    pub cancel_flag: &'a AtomicBool,
}

impl PipelineParams<'_> {
    fn ensure_not_cancelled(&self) -> Result<(), E> {
        if self.cancel_flag.load(Ordering::SeqCst) {
            return Err(E::ECancelled);
        }
        Ok(())
    }
}

/// Borra los archivos temporales al soltarse, haya salido bien o mal el trabajo,
/// salvo que se pida conservarlos.
struct TempCleaner {
    paths: Vec<PathBuf>,
    preserve: bool,
}

impl Drop for TempCleaner {
    fn drop(&mut self) {
        if !self.preserve {
            for p in &self.paths {
                let _ = fs::remove_file(p);
            }
        }
    }
}

/// Limpia una fuente de sonido a 48 kHz y escribe la voz limpia en `output`, con
/// los mismos canales y la misma duración. Cada canal se limpia por separado.
///
/// Lee y limpia por bloques de medio segundo, avisando de la fracción hecha y
/// mirando `cancel_flag` entre bloques: con la bandera puesta termina en
/// `ECancelled`. Mientras limpia mide la ganancia sobre lo ya limpio, sin
/// guardar el audio entero ni releer el temporal. Devuelve esa ganancia.
fn clean_sound(
    source: &mut dyn SoundSource,
    output: &Path,
    model: &DpdfModel,
    progress: &dyn Fn(f64),
    cancel_flag: &AtomicBool,
) -> Result<f32, E> {
    let channels = source.channels().max(1);
    let total = source.secs();
    let mut cleaners: Vec<DpdfCleaner> = (0..channels).map(|_| DpdfCleaner::new(model)).collect();
    let mut writer = WavOut::create(output, channels)?;
    let mut meter = Meter::new(channels);
    let mut frames_done: u64 = 0;

    let clean_block = |block: &[f32],
                       cleaners: &mut [DpdfCleaner],
                       writer: &mut WavOut,
                       meter: &mut Meter|
     -> Result<(), E> {
        let mut cleaned: Vec<Vec<f32>> = Vec::with_capacity(channels);
        for (channel, cleaner) in cleaners.iter_mut().enumerate() {
            let mono: Vec<f32> = block
                .iter()
                .skip(channel)
                .step_by(channels)
                .copied()
                .collect();
            cleaned.push(cleaner.push(&mono).voice);
        }
        let frames = cleaned.iter().map(Vec::len).min().unwrap_or(0);
        let mut interleaved = Vec::with_capacity(frames * channels);
        for frame in 0..frames {
            for channel in &cleaned {
                interleaved.push(channel[frame]);
            }
        }
        meter.push_block(&interleaved);
        writer.push(&interleaved)
    };

    loop {
        if cancel_flag.load(Ordering::SeqCst) {
            return Err(E::ECancelled);
        }
        let Some(block) = source.read_block()? else {
            break;
        };
        clean_block(&block, &mut cleaners, &mut writer, &mut meter)?;
        frames_done += (block.len() / channels) as u64;
        if total > 0.0 {
            let done = frames_done as f64 / f64::from(RATE);
            progress((done / total).clamp(0.0, 1.0));
        }
    }
    let tail = source.finish()?;
    if !tail.is_empty() {
        clean_block(&tail, &mut cleaners, &mut writer, &mut meter)?;
    }
    // Cierre de los limpiadores: cada canal retiene lo mismo, y se entrelaza igual.
    let mut closing: Vec<Vec<f32>> = Vec::with_capacity(channels);
    for cleaner in cleaners {
        closing.push(cleaner.finish().voice);
    }
    let frames = closing.iter().map(Vec::len).min().unwrap_or(0);
    let mut interleaved = Vec::with_capacity(frames * channels);
    for frame in 0..frames {
        for channel in &closing {
            interleaved.push(channel[frame]);
        }
    }
    meter.push_block(&interleaved);
    writer.push(&interleaved)?;
    writer.finish()?;
    Ok(meter.gain())
}

/// Mide sonoridad y pico de lo limpio a medida que se escribe, sin guardarlo.
struct Meter {
    loudness: LoudnessMeter,
}

impl Meter {
    fn new(channels: usize) -> Self {
        Self {
            loudness: LoudnessMeter::new(channels),
        }
    }

    fn push_block(&mut self, block: &[f32]) {
        self.loudness.push_block(block);
    }

    fn gain(&mut self) -> f32 {
        self.loudness.gain()
    }
}

/// Comprueba que `path` se puede leer y dura lo esperado (±0,5 s). Para un WAV
/// basta abrirlo; para un MP4 se comprueban su imagen y su sonido.
fn verify_output(path: &Path, kind: Kind, expected_secs: f64) -> Result<bool, E> {
    match kind {
        Kind::Wav => {
            let input = WavIn::open(path)?;
            Ok((input.secs() - expected_secs).abs() <= 0.5)
        }
        Kind::Mp4 => {
            let movie = Movie::open(path).map_err(crate::files::from_video)?;
            if !movie.has_sound() {
                return Ok(false);
            }
            if movie.has_picture() && movie.picture_secs() <= 0.0 {
                return Ok(false);
            }
            let secs = movie
                .sound_reader()
                .map_err(crate::files::from_video)?
                .secs();
            Ok((secs - expected_secs).abs() <= 0.5)
        }
    }
}

/// Procesa un único archivo (WAV o MP4) de principio a fin: apertura, limpieza,
/// ajuste de volumen, escritura en un temporal del mismo volumen y verificación.
pub fn clean_file(params: &PipelineParams, progress_cb: impl Fn(u32)) -> Result<ProcessStatus, E> {
    params.ensure_not_cancelled()?;

    if let Some(parent) = params.output.parent() {
        if !parent.exists() {
            fs::create_dir_all(parent).map_err(E::EIo)?;
        }
    }

    if params.output.exists() {
        if params.skip_existing {
            return Ok(ProcessStatus::Skipped);
        } else if !params.overwrite {
            return Err(E::EOutputExists(params.output.display().to_string()));
        }
    }

    progress_cb(0);

    let probe_res = probe(params.input)?;
    params.ensure_not_cancelled()?;
    let model = (params.resolve_model)()?;

    let out_file_name = params
        .output
        .file_name()
        .map(|f| f.to_string_lossy().into_owned())
        .unwrap_or_else(|| "out.mp4".to_string());
    let out_stem = params
        .output
        .file_stem()
        .map(|f| f.to_string_lossy().into_owned())
        .unwrap_or_else(|| "out".to_string());
    let out_ext = params
        .output
        .extension()
        .map(|f| f.to_string_lossy().into_owned())
        .unwrap_or_else(|| "mp4".to_string());

    let tmp_out_wav = params
        .output
        .with_file_name(format!("{}.tmp.out.wav", out_file_name));
    let out_part = params
        .output
        .with_file_name(format!("{}.part.{}", out_stem, out_ext));

    let _cleaner = TempCleaner {
        paths: vec![tmp_out_wav.clone(), out_part.clone()],
        preserve: params.verbose,
    };

    progress_cb(1);

    // La limpieza deja un WAV temporal a 48 kHz y mide su ganancia al pasar.
    let gain = match probe_res.kind {
        Kind::Wav => {
            let mut source = WavIn::open(params.input)?;
            clean_sound(
                &mut source,
                &tmp_out_wav,
                &model,
                &|done| progress_cb(6 + (done * 74.0).round() as u32),
                params.cancel_flag,
            )?
        }
        Kind::Mp4 => {
            let movie = Movie::open(params.input).map_err(crate::files::from_video)?;
            let mut source = Mp4In::open(&movie)?;
            clean_sound(
                &mut source,
                &tmp_out_wav,
                &model,
                &|done| progress_cb(6 + (done * 74.0).round() as u32),
                params.cancel_flag,
            )?
        }
    };
    progress_cb(80);
    params.ensure_not_cancelled()?;

    // Egresión a `<out_stem>.part.<ext>`, con la ganancia ya medida.
    progress_cb(81);
    match probe_res.kind {
        Kind::Wav => {
            apply_gain_wav(&tmp_out_wav, &out_part, gain)?;
        }
        Kind::Mp4 => {
            let movie = Movie::open(params.input).map_err(crate::files::from_video)?;
            let sound = encode_mp4_sound(&tmp_out_wav, gain)?;
            movie
                .write_with_sound(&out_part, &sound, params.cancel_flag, &|_| ())
                .map_err(crate::files::from_video)?;
        }
    }
    progress_cb(90);
    params.ensure_not_cancelled()?;

    fs::rename(&out_part, params.output).map_err(E::EIo)?;
    progress_cb(95);

    progress_cb(96);
    let verified = verify_output(params.output, probe_res.kind, probe_res.secs)?;
    if !verified {
        return Err(E::EFailed(format!(
            "La verificación de la salida falló para {}",
            params.output.display()
        )));
    }
    progress_cb(100);
    Ok(ProcessStatus::Ok)
}
