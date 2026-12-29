// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0.
// If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2026 Cristián Rojas Arredondo.
// SPDX-License-Identifier: MPL-2.0

//! Grabaciones de prueba con la misma forma que las del navegador: Matroska con
//! imagen H.264 separada por marcas y sonido Opus en paquetes de 60 ms.
//!
//! La imagen tiene la estructura de H.264, pero no representa nada: el programa la
//! copia sin descomprimirla.

use std::path::Path;

use rusty_opus::{Application, OpusEncoder};

/// Fotogramas por segundo de las grabaciones de prueba.
pub const FRAMES_PER_SECOND: u32 = 10;
/// Cada cuántos fotogramas hay uno completo.
pub const KEY_EVERY: u32 = 10;

const OPUS_PACKET: usize = 2_880;

/// Tono de 440 Hz a 48 kHz.
pub fn tone(samples: usize) -> Vec<i16> {
    (0..samples)
        .map(|i| (12_000.0 * (i as f64 * 440.0 * std::f64::consts::TAU / 48_000.0).sin()) as i16)
        .collect()
}

/// Fotograma número `index` tal como lo escribe el navegador.
pub fn frame(index: u32) -> Vec<u8> {
    let mut bytes = Vec::new();
    if index.is_multiple_of(KEY_EVERY) {
        bytes.extend([0, 0, 0, 1, 0x67, 0x64, 0, 0x1f, 0xac, 0xd9]);
        bytes.extend([0, 0, 0, 1, 0x68, 0xeb, 0xef]);
        bytes.extend([0, 0, 1, 0x65]);
    } else {
        bytes.extend([0, 0, 0, 1, 0x61]);
    }
    bytes.extend(index.to_be_bytes().map(|byte| byte | 0x80));
    bytes.extend((0..50 + index % 7).map(|i| (i as u8) | 0x40));
    bytes
}

/// Escribe una grabación de `secs` segundos con el sonido `sound`, mono a 48 kHz,
/// que empieza `sound_start_ms` después que la imagen.
pub fn write_capture(path: &Path, secs: f64, sound: &[i16], sound_start_ms: u32) {
    let mut blocks: Vec<(u32, u8, bool, Vec<u8>)> = (0..(secs * f64::from(FRAMES_PER_SECOND))
        as u32)
        .map(|index| {
            let time = index * 1_000 / FRAMES_PER_SECOND;
            (time, 1, index % KEY_EVERY == 0, frame(index))
        })
        .collect();
    let mut encoder = OpusEncoder::new(48_000, 2, Application::Audio).unwrap();
    encoder.bitrate_bps = 128_000;
    for (index, packet) in (0..).zip(sound.chunks(OPUS_PACKET)) {
        let mut stereo: Vec<f32> = packet
            .iter()
            .flat_map(|sample| [f32::from(*sample) / 32_768.0; 2])
            .collect();
        stereo.resize(OPUS_PACKET * 2, 0.0);
        let mut encoded = vec![0; 4_000];
        let size = encoder.encode(&stereo, OPUS_PACKET, &mut encoded).unwrap();
        encoded.truncate(size);
        blocks.push((sound_start_ms + index * 60, 2, true, encoded));
    }
    blocks.sort_by_key(|(time, ..)| *time);

    let mut file = element(
        &[0x1A, 0x45, 0xDF, 0xA3],
        &element(&[0x42, 0x82], b"matroska"),
    );
    file.extend([0x18, 0x53, 0x80, 0x67]);
    file.extend(UNKNOWN_SIZE);
    let scale = element(&[0x2A, 0xD7, 0xB1], &[0x0f, 0x42, 0x40]);
    file.extend(element(&[0x15, 0x49, 0xA9, 0x66], &scale));
    let size = [element(&[0xB0], &[0, 64]), element(&[0xBA], &[0, 48])].concat();
    let picture = [
        element(&[0xD7], &[1]),
        element(&[0x86], b"V_MPEG4/ISO/AVC"),
        element(&[0xE0], &size),
    ]
    .concat();
    let sound = [
        element(&[0xD7], &[2]),
        element(&[0x86], b"A_OPUS"),
        element(&[0xE1], &element(&[0x9F], &[2])),
    ]
    .concat();
    let tracks = [element(&[0xAE], &picture), element(&[0xAE], &sound)].concat();
    file.extend(element(&[0x16, 0x54, 0xAE, 0x6B], &tracks));
    let mut cluster = None;
    for (time, track, key, data) in blocks {
        let start = time / 1_000 * 1_000;
        if cluster != Some(start) {
            cluster = Some(start);
            file.extend([0x1F, 0x43, 0xB6, 0x75]);
            file.extend(UNKNOWN_SIZE);
            file.extend(element(&[0xE7], &start.to_be_bytes()));
        }
        let mut block = vec![0x80 | track];
        block.extend(((time - start) as i16).to_be_bytes());
        block.push(if key { 0x80 } else { 0 });
        block.extend(data);
        file.extend(element(&[0xA3], &block));
    }
    std::fs::write(path, file).unwrap();
}

/// Tamaño que escribe el navegador en los elementos que aún no ha terminado.
const UNKNOWN_SIZE: [u8; 8] = [0x01, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff];

fn element(id: &[u8], body: &[u8]) -> Vec<u8> {
    let mut size = (body.len() as u32).to_be_bytes();
    size[0] |= 0x10;
    [id, &size, body].concat()
}
