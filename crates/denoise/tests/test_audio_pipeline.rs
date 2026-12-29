// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0.
// If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2026 Cristián Rojas Arredondo.
// SPDX-License-Identifier: MPL-2.0

#![allow(clippy::disallowed_methods)]

//! Pipeline completo de `speech denoise` sobre audio real (`#[ignore]`):
//! requiere el modelo DPDFNet provisionado por `setup`.
//! Ejecutar con `cargo test --release --test test_audio_pipeline -- --ignored`.

use denoise::errors::E;
use denoise::files::{probe, Kind, WavOut};
use denoise::models::resolve_model;
use denoise::pipeline::{clean_file, PipelineParams, ProcessStatus};
use hound::WavReader;
use std::cell::Cell;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

/// Parámetros de las pruebas, que sobrescriben la salida.
fn params<'a>(
    input: &'a Path,
    output: &'a Path,
    cancel_flag: &'a AtomicBool,
) -> PipelineParams<'a> {
    PipelineParams {
        input,
        output,
        resolve_model,
        overwrite: true,
        skip_existing: false,
        verbose: false,
        cancel_flag,
    }
}

/// Escribe `channels` canales con la voz solo en el primero; el resto, mudos.
fn write_channels(path: &Path, channels: usize) {
    let mut reader = WavReader::open("tests/data/voz_noisy.wav").expect("leer la muestra de voz");
    let samples: Vec<i16> = reader.samples::<i16>().map(Result::unwrap).collect();
    let mut writer = WavOut::create(path, channels).expect("crear el WAV de canales");
    for &sample in &samples {
        for channel in 0..channels {
            writer
                .push(&[if channel == 0 {
                    f32::from(sample) / 32_768.0
                } else {
                    0.0
                }])
                .expect("escribir la trama");
        }
    }
    writer.finish().expect("cerrar el WAV de canales");
}

#[test]
#[ignore = "requiere el modelo DPDFNet aprovisionado"]
fn test_audio_wav_pipeline_e2e() {
    let input = Path::new("tests/data/voz_noisy.wav");
    assert!(
        input.exists(),
        "tests/data/voz_noisy.wav debe existir (ver tests/data/README.md)"
    );

    let tmp_dir = std::env::temp_dir().join("denoise_audio_e2e");
    let _ = fs::remove_dir_all(&tmp_dir);
    fs::create_dir_all(&tmp_dir).expect("Crear directorio temporal del test");
    let output = tmp_dir.join("voz_denoised.wav");

    let probe_in = probe(input).expect("Probe del WAV de entrada");
    assert_eq!(probe_in.kind, Kind::Wav);

    let running = AtomicBool::new(false);
    // `clean_file` recibe un `Fn`: el avance se guarda en una celda.
    let last_pct = Cell::new(0);
    let status = clean_file(&params(input, &output, &running), |pct| {
        assert!(pct >= last_pct.get(), "el progreso no retrocede");
        last_pct.set(pct);
    })
    .expect("El pipeline de audio debe completarse");

    assert_eq!(status, ProcessStatus::Ok);
    assert_eq!(last_pct.get(), 100, "El progreso debe alcanzar 100%");

    // Salida WAV válida, reproducible y con la duración esperada
    let meta = fs::metadata(&output).expect("La salida WAV debe existir");
    assert!(meta.len() > 0, "La salida WAV no puede estar vacía");

    let mut reader = WavReader::open(&output).expect("La salida debe ser un WAV legible por hound");
    let spec = reader.spec();
    assert_eq!(spec.channels, 1);
    assert_eq!(spec.sample_rate, 48_000);
    assert_eq!(spec.bits_per_sample, 16);

    let out_duration = reader.duration() as f64 / spec.sample_rate as f64;
    assert!(
        (out_duration - probe_in.secs).abs() <= 0.5,
        "Duración de salida {:.3}s debe coincidir con la entrada {:.3}s (±0.5s)",
        out_duration,
        probe_in.secs
    );

    let samples: Vec<i16> = reader
        .samples::<i16>()
        .collect::<Result<Vec<_>, _>>()
        .expect("Leer muestras PCM16 de la salida");
    assert!(!samples.is_empty(), "La salida no puede tener 0 muestras");

    // La propia limpieza ya verificó la salida al escribirla.
    // Sin temporales ni parciales huérfanos junto a la salida
    let leftovers: Vec<String> = fs::read_dir(&tmp_dir)
        .expect("Listar directorio de salida")
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains(".part.") || name.contains(".tmp."))
        .collect();
    assert!(
        leftovers.is_empty(),
        "No deben quedar temporales ni parciales: {:?}",
        leftovers
    );

    let _ = fs::remove_dir_all(&tmp_dir);
}

/// Cancela tras el primer progreso real de inferencia, no entre etapas.
#[test]
#[ignore = "requiere el modelo DPDFNet aprovisionado"]
fn test_audio_wav_cancel_during_dsp_preserves_output() {
    let input = Path::new("tests/data/voz_noisy.wav");
    assert!(input.exists(), "falta tests/data/voz_noisy.wav");
    let tmp_dir = std::env::temp_dir().join(format!("denoise_cancel_e2e_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp_dir);
    fs::create_dir_all(&tmp_dir).expect("crear directorio temporal");
    let output = tmp_dir.join("voz_denoised.wav");
    let original = b"salida anterior";
    fs::write(&output, original).expect("crear salida preexistente");
    let flag = AtomicBool::new(false);
    // La inferencia informa del 6 al 80 %.
    let last_pct = Cell::new(0);
    let result = clean_file(&params(input, &output, &flag), |pct| {
        last_pct.set(pct);
        if pct > 6 {
            flag.store(true, Ordering::SeqCst);
        }
    });
    assert!(
        (7..80).contains(&last_pct.get()),
        "la señal debe activarse durante la inferencia: {} %",
        last_pct.get()
    );
    assert!(
        matches!(result, Err(E::ECancelled)),
        "el DSP debe cancelarse: {result:?}"
    );
    assert_eq!(fs::read(&output).expect("leer salida"), original);
    let leftovers: Vec<_> = fs::read_dir(&tmp_dir)
        .expect("listar temporales")
        .map(|entry| {
            entry
                .expect("leer entrada")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .filter(|name| name.contains(".part.") || name.contains(".tmp."))
        .collect();
    assert!(leftovers.is_empty(), "temporales residuales: {leftovers:?}");
    fs::remove_dir_all(&tmp_dir).expect("eliminar directorio temporal");
}

/// Un archivo estéreo o de seis canales sale con los mismos, y cada uno se
/// limpia por separado: el que no tiene sonido sigue sin él.
#[test]
#[ignore = "requiere el modelo DPDFNet aprovisionado"]
fn test_every_channel_is_kept_and_cleaned_apart() {
    let tmp_dir = std::env::temp_dir().join(format!("denoise_channels_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp_dir);
    fs::create_dir_all(&tmp_dir).expect("crear directorio temporal");
    for channels in [2usize, 6] {
        let input = tmp_dir.join(format!("entrada_{channels}.wav"));
        let output = tmp_dir.join(format!("salida_{channels}.wav"));
        write_channels(&input, channels);
        clean_file(&params(&input, &output, &AtomicBool::new(false)), |_| {})
            .expect("limpieza del archivo");
        let mut reader = WavReader::open(&output).expect("abrir la salida");
        assert_eq!(usize::from(reader.spec().channels), channels);
        let samples: Vec<i16> = reader.samples::<i16>().map(Result::unwrap).collect();
        let peak = |channel: usize| {
            let samples = samples.iter().skip(channel).step_by(channels);
            samples.map(|s| s.unsigned_abs()).max().unwrap()
        };
        assert!(peak(0) > 3_000, "el canal con voz queda a {}", peak(0));
        assert!(peak(1) < 30, "el canal mudo queda a {}", peak(1));
    }
    let _ = fs::remove_dir_all(&tmp_dir);
}
