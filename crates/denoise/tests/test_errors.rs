// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0.
// If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2026 Cristián Rojas Arredondo.
// SPDX-License-Identifier: MPL-2.0

#![allow(clippy::disallowed_methods)]

//! Errores de `speech denoise` y su código de salida (sin red ni modelo).
//!
//! Los vídeos de prueba se fabrican con el generador del crate de vídeo: uno sin
//! sonido, para el caso `ENoAudio`, y otro solo con sonido, para comprobar que un
//! MP4 sin imagen también se acepta como MP4.

use denoise::cli::{
    expand_inputs, process_batch, resolve_outputs, BatchOutcome, BatchParams, ResolvedItem,
};
use denoise::errors::E;
use denoise::files::{encode_mp4_sound, probe, Kind, WavOut};
use evolutivex_voice_interconnector_video::test_capture::{tone, write_capture};
use evolutivex_voice_interconnector_video::Movie;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

/// Escribe un WAV temporal con el tono indicado y lo codifica a AAC.
fn aac_sound(
    dir: &Path,
    name: &str,
    samples: &[i16],
) -> evolutivex_voice_interconnector_video::AacSound {
    let wav = dir.join(name);
    let mut writer = WavOut::create(&wav, 1).expect("crear el WAV del sonido");
    for &sample in samples {
        writer
            .push(&[f32::from(sample) / 32_768.0])
            .expect("escribir la muestra");
    }
    writer.finish().expect("cerrar el WAV del sonido");
    encode_mp4_sound(&wav, 1.0).expect("codificar el sonido a AAC")
}

/// Fabrica una grabación de Matroska con imagen y sonido, y devuelve su ruta.
/// Con `with_sound = false` la grabación no lleva pista de sonido.
fn fixture_capture(dir: &Path, name: &str, secs: f64, with_sound: bool) -> PathBuf {
    let samples = if with_sound {
        (secs * 48_000.0) as usize
    } else {
        0
    };
    let out = dir.join(format!("{name}.mkv"));
    write_capture(&out, secs, &tone(samples), 0);
    out
}

#[test]
fn test_no_audio_error() {
    let dir = tempfile::tempdir().unwrap();
    let video_no_audio = fixture_capture(dir.path(), "silent", 1.0, false);

    let res = probe(&video_no_audio);
    assert!(res.is_err());
    match res.unwrap_err() {
        E::ENoAudio => {}
        err => panic!("Esperado ENoAudio, obtenido: {:?}", err),
    }
}

#[test]
fn test_invalid_input_error() {
    let dir = tempfile::tempdir().unwrap();
    let tmp_dir = dir.path();

    // 1. Archivo 0B
    let zero_file = tmp_dir.join("empty.mp4");
    File::create(&zero_file).unwrap();
    let res_zero = probe(&zero_file);
    assert!(res_zero.is_err());
    let zero_error = res_zero.unwrap_err().to_cli_error();
    assert_eq!(zero_error.reason, "invalid_audio");
    assert_eq!(zero_error.code.code(), 2);

    // 2. Ruta inexistente: `audio_not_found` con código 3, como en `transcribe` y `dub`.
    let non_existent = tmp_dir.join("missing.mp4");
    let res_missing = expand_inputs(&[non_existent], false, None, "_denoised", false, tmp_dir);
    assert!(res_missing.is_err());
    let missing_error = res_missing.unwrap_err().to_cli_error();
    assert_eq!(missing_error.reason, "audio_not_found");
    assert_eq!(missing_error.code.code(), 3);

    // 3. Extensión no soportada
    let unsupported = tmp_dir.join("document.pdf");
    File::create(&unsupported).unwrap();
    let res_unsupp = expand_inputs(&[unsupported], false, None, "_denoised", false, tmp_dir);
    assert!(res_unsupp.is_err());
    let unsupported_error = res_unsupp.unwrap_err().to_cli_error();
    assert_eq!(unsupported_error.reason, "invalid_audio");
    assert_eq!(unsupported_error.code.code(), 2);

    // 4. Archivo corrupto (sin streams de medios) con extensión soportada
    let corrupt = tmp_dir.join("corrupt.mp4");
    fs::write(&corrupt, b"esto no es un contenedor de medios").unwrap();
    let res_corrupt = probe(&corrupt);
    assert!(res_corrupt.is_err());
    match res_corrupt.unwrap_err() {
        E::EInvalidInput(_) => {}
        err => panic!("Esperado EInvalidInput para corrupto, obtenido: {:?}", err),
    }
}

#[test]
fn test_audio_only_input_accepted() {
    let dir = tempfile::tempdir().unwrap();
    // Un MP4 solo con sonido es una entrada válida de clase MP4.
    let capture = fixture_capture(dir.path(), "audio", 1.0, true);
    let sound = aac_sound(dir.path(), "audio_sound.wav", &tone(48_000));
    let audio_only = dir.path().join("audio.mp4");
    Movie::open(&capture)
        .expect("abrir la grabación de prueba")
        .write_with_sound(&audio_only, &sound, &AtomicBool::new(false), &|_| ())
        .expect("escribir el MP4 solo con sonido");

    let res_audio = probe(&audio_only).expect("Un archivo de solo audio debe ser aceptado");
    assert_eq!(res_audio.kind, Kind::Mp4);
}

/// En lote, el error representativo es el primero que no es de la clase de
/// entrada: un archivo corrupto (`invalid_audio`, 2) seguido de uno válido sin
/// modelo (`model_missing`, 4) sale con el `reason` y el código del modelo.
#[test]
fn test_batch_exit_code_follows_the_representative_reason() {
    let dir = tempfile::tempdir().unwrap();
    let tmp_dir = dir.path();

    let corrupt = tmp_dir.join("a_corrupt.wav");
    fs::write(&corrupt, b"esto no es un contenedor de medios").unwrap();
    let valid = tmp_dir.join("b_valid.wav");
    let mut writer = WavOut::create(&valid, 1).expect("crear el WAV válido");
    for &sample in &tone(48_000) {
        writer
            .push(&[f32::from(sample) / 32_768.0])
            .expect("escribir la muestra");
    }
    writer.finish().expect("cerrar el WAV válido");

    let items: Vec<ResolvedItem> = [&corrupt, &valid]
        .into_iter()
        .map(|input| ResolvedItem {
            input: input.clone(),
            output: tmp_dir.join(format!(
                "{}_out.wav",
                input.file_stem().unwrap().to_string_lossy()
            )),
        })
        .collect();
    let params = BatchParams {
        resolve_model: || Err(E::EModelMissing("Modelo no provisionado.".to_string())),
        overwrite: false,
        skip_existing: false,
        json_mode: false,
        verbose: false,
        cancel_flag: &AtomicBool::new(false),
    };
    match process_batch(&items, &params) {
        BatchOutcome::Failed { error, summary, .. } => {
            assert_eq!(error.reason, "model_missing");
            assert_eq!(error.code.code(), 4);
            assert_eq!(summary.failed, 2);
        }
        outcome => panic!("Esperado BatchOutcome::Failed, obtenido: {:?}", outcome),
    }
}

#[test]
fn test_output_name_lot_multi_error() {
    let cwd = Path::new("/workspace");
    let inputs = vec![
        PathBuf::from("/workspace/a.mp4"),
        PathBuf::from("/workspace/b.mp4"),
    ];
    let err =
        resolve_outputs(&inputs, Some("final"), None, None, None, false, cwd, false).unwrap_err();
    assert_eq!(err.to_cli_error().code.code(), 2);
    match err {
        E::EInvalidInput(_) => {}
        _ => panic!("Esperado EInvalidInput"),
    }
}

#[test]
fn test_output_name_self_reference_error() {
    let cwd = Path::new("/workspace");
    let input = PathBuf::from("/workspace/a.mp4");
    let err =
        resolve_outputs(&[input], Some("a.mp4"), None, None, None, false, cwd, false).unwrap_err();
    assert_eq!(err.to_cli_error().code.code(), 2);
    match err {
        E::EInvalidInput(_) => {}
        _ => panic!("Esperado EInvalidInput"),
    }
}
