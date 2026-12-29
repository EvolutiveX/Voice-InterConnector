// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0.
// If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2026 Cristián Rojas Arredondo.
// SPDX-License-Identifier: MPL-2.0

#![allow(clippy::disallowed_methods)]

//! Salidas de `speech denoise` sin el modelo de ruido: el WAV sale como WAV con
//! la ganancia medida, y el sonido del MP4 se codifica a AAC y se pone en un
//! vídeo copiando su imagen. La entrada se fabrica con el generador de vídeos
//! del crate de vídeo; no se ejecuta ningún programa externo.

use denoise::files::{apply_gain_wav, encode_mp4_sound, measure_gain, probe, Kind, WavOut};
use evolutivex_voice_interconnector_video::test_capture::{tone, write_capture};
use evolutivex_voice_interconnector_video::Movie;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

fn write_clean_wav(path: &Path, seconds: usize) {
    let mut writer = WavOut::create(path, 1).expect("Crear WAV limpio");
    for i in 0..(seconds * 48_000) {
        let sample = (i as f32 * 0.05).sin() * 0.3;
        writer.push(&[sample]).expect("Escribir muestra WAV");
    }
    writer.finish().expect("Finalizar WAV");
}

/// Fabrica un MP4 de `seconds` segundos con imagen y su sonido, para ponerle otro.
fn fixture_mp4(dir: &Path, name: &str, seconds: f64, sound_start_ms: u32) -> PathBuf {
    let samples = (seconds * 48_000.0) as usize;
    let capture = dir.join(format!("{name}.mkv"));
    write_capture(&capture, seconds, &tone(samples), sound_start_ms);
    let sound_wav = dir.join(format!("{name}_sound.wav"));
    write_clean_wav(&sound_wav, seconds as usize);
    let sound = encode_mp4_sound(&sound_wav, 1.0).expect("codificar el sonido a AAC");
    let out = dir.join(format!("{name}.mp4"));
    Movie::open(&capture)
        .expect("abrir la grabación de prueba")
        .write_with_sound(&out, &sound, &AtomicBool::new(false), &|_| ())
        .expect("escribir el MP4 de prueba");
    out
}

#[test]
fn wav_output_keeps_wav_with_measured_gain() {
    let dir = tempfile::tempdir().unwrap();
    let clean_wav = dir.path().join("clean.wav");
    write_clean_wav(&clean_wav, 1);

    let out = dir.path().join("audio.part.wav");
    let gain = measure_gain(&clean_wav).expect("medir la ganancia");
    apply_gain_wav(&clean_wav, &out, gain).expect("escribir el WAV con la ganancia");

    let probed = probe(&out).expect("probe de la salida WAV");
    assert_eq!(probed.kind, Kind::Wav, "La salida .wav no debe tener vídeo");
    assert!((probed.secs - 1.0).abs() <= 0.5, "{}", probed.secs);
}

#[test]
fn mp4_output_keeps_picture_and_replaces_sound() {
    let dir = tempfile::tempdir().unwrap();
    let input = fixture_mp4(dir.path(), "entrada", 2.0, 0);
    let clean_wav = dir.path().join("clean.wav");
    write_clean_wav(&clean_wav, 2);

    let out = dir.path().join("salida.mp4");
    let gain = measure_gain(&clean_wav).expect("medir la ganancia");
    let sound = encode_mp4_sound(&clean_wav, gain).expect("codificar el sonido a AAC");
    Movie::open(&input)
        .expect("abrir el MP4 de entrada")
        .write_with_sound(&out, &sound, &AtomicBool::new(false), &|_| ())
        .expect("escribir el MP4 con el sonido nuevo");

    let source = Movie::open(&input).unwrap();
    let written = Movie::open(&out).unwrap();
    assert!(source.has_picture() && written.has_picture());
    assert!(written.has_sound());
    // La imagen copiada es, byte a byte, la del final de la entrada.
    assert!(source.ends_with_picture_of(&written).unwrap());

    let probed = probe(&out).expect("probe de la salida MP4");
    assert_eq!(probed.kind, Kind::Mp4);
    assert!((probed.secs - 2.0).abs() <= 0.5, "{}", probed.secs);
}

#[test]
fn volume_is_brought_to_minus_16_lufs() {
    let dir = tempfile::tempdir().unwrap();
    let voice = Path::new("tests/data/voz65s_clean.wav");
    let output = dir.path().join("loud.wav");

    let gain = measure_gain(voice).expect("medir la ganancia de la muestra");
    apply_gain_wav(voice, &output, gain).expect("escribir con la ganancia medida");

    let before = measure_gain(voice).expect("ganancia antes");
    let after = measure_gain(&output).expect("ganancia después");
    // Sin el pico que manda, medir la salida ya ajustada tiene que dar 1 (no pide
    // más ganancia); el pico puede dejar el resultado por debajo de −16.
    assert!(
        after <= 1.01,
        "la salida sigue pidiendo ganancia: {after} (antes {before})"
    );
    assert!(
        gain > 1.0,
        "la muestra estaba baja y la ganancia debe subirla: {gain}"
    );
}
