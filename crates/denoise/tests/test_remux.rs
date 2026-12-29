// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0.
// If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2026 Cristián Rojas Arredondo.
// SPDX-License-Identifier: MPL-2.0

#![allow(clippy::disallowed_methods)]

//! Cambiar el sonido de un MP4 conserva la imagen, sus tiempos y su duración.
//!
//! La entrada se fabrica con el generador de grabaciones del crate de vídeo: una
//! imagen H.264 de prueba y un sonido en Opus, a la que se le pone después un
//! sonido en AAC para obtener un MP4 con la misma forma que el que limpia
//! `speech denoise`.

use denoise::files::{encode_mp4_sound, probe, Kind, WavOut};
use evolutivex_voice_interconnector_video::test_capture::{tone, write_capture};
use evolutivex_voice_interconnector_video::Movie;
use std::path::Path;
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

/// Fabrica un MP4 de `secs` segundos, con el sonido empezando `sound_start_ms`
/// después que la imagen, y devuelve su ruta.
fn fixture_mp4(dir: &Path, name: &str, secs: f64, sound_start_ms: u32) -> std::path::PathBuf {
    let samples = (secs * 48_000.0) as usize;
    let capture = dir.join(format!("{name}.mkv"));
    write_capture(&capture, secs, &tone(samples), sound_start_ms);
    let sound = aac_sound(dir, &format!("{name}_sound.wav"), &tone(samples));
    let out = dir.join(format!("{name}.mp4"));
    Movie::open(&capture)
        .expect("abrir la grabación de prueba")
        .write_with_sound(&out, &sound, &AtomicBool::new(false), &|_| ())
        .expect("escribir el MP4 de prueba");
    out
}

/// Sustituye el sonido de `input` por otro, con `encode_mp4_sound` y
/// `write_with_sound`, igual que hace la limpieza de un MP4.
fn replace_sound(input: &Path, dir: &Path, out_name: &str, secs: f64) -> std::path::PathBuf {
    let samples = (secs * 48_000.0) as usize;
    let sound = aac_sound(dir, &format!("{out_name}_clean.wav"), &tone(samples));
    let out = dir.join(out_name);
    Movie::open(input)
        .expect("abrir el MP4 de entrada")
        .write_with_sound(&out, &sound, &AtomicBool::new(false), &|_| ())
        .expect("escribir el MP4 con el sonido nuevo");
    out
}

#[test]
fn remux_copies_the_picture_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let input = fixture_mp4(dir.path(), "entrada", 3.0, 0);
    let out = replace_sound(&input, dir.path(), "salida.mp4", 3.0);

    let source = Movie::open(&input).unwrap();
    let written = Movie::open(&out).unwrap();
    assert!(source.has_picture() && written.has_picture());
    assert!(written.has_sound());
    // La imagen copiada es, byte a byte, la del final de la entrada.
    assert!(source.ends_with_picture_of(&written).unwrap());
    assert!((written.picture_secs() - source.picture_secs()).abs() < 0.05);
}

#[test]
fn remux_keeps_the_container_duration() {
    let dir = tempfile::tempdir().unwrap();
    let input = fixture_mp4(dir.path(), "entrada", 2.0, 0);
    let out = replace_sound(&input, dir.path(), "salida.mp4", 2.0);

    let probe_in = probe(&input).expect("Probe de entrada");
    assert_eq!(probe_in.kind, Kind::Mp4);
    assert!((probe_in.secs - 2.0).abs() < 0.5, "{}", probe_in.secs);

    let probe_out = probe(&out).expect("Probe de salida");
    assert_eq!(probe_out.kind, Kind::Mp4);
    assert!(
        (probe_out.secs - probe_in.secs).abs() < 0.5,
        "Salida debe coincidir con la duración del contenedor: {} frente a {}",
        probe_out.secs,
        probe_in.secs
    );
}

#[test]
fn remux_keeps_the_sound_start_offset() {
    let dir = tempfile::tempdir().unwrap();
    // El sonido empieza 120 ms después que la imagen, como en una grabación real.
    let input = fixture_mp4(dir.path(), "entrada", 3.0, 120);
    let out = replace_sound(&input, dir.path(), "salida.mp4", 3.0);

    let source = Movie::open(&input).unwrap();
    let written = Movie::open(&out).unwrap();
    assert!(source.ends_with_picture_of(&written).unwrap());
    let offset = written.sound_start_secs() - source.sound_start_secs();
    assert!(offset.abs() < 0.03, "desfase {offset} s");
    let reader = written.sound_reader().unwrap();
    assert_eq!(reader.rate(), 48_000);
    assert!(reader.secs() > 2.5, "{}", reader.secs());
}
