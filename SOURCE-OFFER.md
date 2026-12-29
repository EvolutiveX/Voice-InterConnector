# Disponibilidad del código fuente (MPL-2.0 §3.2)

**EvolutiveX Voice-InterConnector 0.54.0** se distribuye bajo la licencia
**MPL-2.0** (ver `LICENSE`). Conforme a la sección 3.2 de la MPL-2.0,
el código fuente correspondiente a esta versión exacta está disponible en:

- **Código fuente (tarball del tag):**
  <https://github.com/EvolutiveX/Voice-InterConnector/archive/refs/tags/v0.54.0.tar.gz>
- **Release v0.54.0 (artefactos y notas):**
  <https://github.com/EvolutiveX/Voice-InterConnector/releases/tag/v0.54.0>
- **Repositorio:** <https://github.com/EvolutiveX/Voice-InterConnector>

Las atribuciones de las dependencias redistribuidas están en
`THIRD-PARTY-LICENSES.md`, junto a este archivo. Los pesos de los modelos no se
empaquetan en el binario: se descargan con `setup` y conservan sus licencias:
Qwen3-TTS (Base) y DPDFNet, Apache-2.0; Parakeet TDT 0.6B v3
(ONNX) y los derivados int8 de OPUS-MT tc-big, CC-BY-4.0; Silero VAD v6.3, MIT.

## Crates de terceros bajo MPL-2.0

El binario enlaza estos crates de terceros, también bajo MPL-2.0; su código fuente exacto se publica en crates.io:

- `audio_thread_priority` 0.35.1: <https://crates.io/crates/audio_thread_priority/0.35.1>
- `colored` 3.1.1: <https://crates.io/crates/colored/3.1.1>
- `option-ext` 0.2.0: <https://crates.io/crates/option-ext/0.2.0>
- `symphonia` 0.6.1: <https://crates.io/crates/symphonia/0.6.1>
- `symphonia-bundle-flac` 0.6.1: <https://crates.io/crates/symphonia-bundle-flac/0.6.1>
- `symphonia-bundle-mp3` 0.6.1: <https://crates.io/crates/symphonia-bundle-mp3/0.6.1>
- `symphonia-codec-aac` 0.6.1: <https://crates.io/crates/symphonia-codec-aac/0.6.1>
- `symphonia-codec-alac` 0.6.1: <https://crates.io/crates/symphonia-codec-alac/0.6.1>
- `symphonia-codec-pcm` 0.6.1: <https://crates.io/crates/symphonia-codec-pcm/0.6.1>
- `symphonia-codec-vorbis` 0.6.1: <https://crates.io/crates/symphonia-codec-vorbis/0.6.1>
- `symphonia-common` 0.6.1: <https://crates.io/crates/symphonia-common/0.6.1>
- `symphonia-core` 0.6.1: <https://crates.io/crates/symphonia-core/0.6.1>
- `symphonia-format-isomp4` 0.6.1: <https://crates.io/crates/symphonia-format-isomp4/0.6.1>
- `symphonia-format-ogg` 0.6.1: <https://crates.io/crates/symphonia-format-ogg/0.6.1>
- `symphonia-format-riff` 0.6.1: <https://crates.io/crates/symphonia-format-riff/0.6.1>
- `symphonia-metadata` 0.6.1: <https://crates.io/crates/symphonia-metadata/0.6.1>

## EvolutiveX Voice Engine 1.0.0

El paquete incluye el motor de síntesis de voz **EvolutiveX Voice Engine
1.0.0** (`evolutivex-voice-engine`) como ejecutable independiente: la
aplicación lo invoca como proceso y no lo enlaza. No es software libre: su
licencia permite usarlo y redistribuirlo sin modificar, y su código fuente no se
publica ni forma parte de esta oferta. Sus binarios están en
<https://github.com/EvolutiveX/Voice-Engine-releases/releases/tag/v1.0.0>.

Su `LICENSE`, su `NOTICE` y su `THIRD-PARTY-LICENSES.md` se reproducen en
`THIRD-PARTY-LICENSES.md`. El `NOTICE` indica dónde obtener el código fuente de
los componentes MPL-2.0 que el motor incluye.

## Solicitud del código fuente

Si necesitas el árbol de fuentes exacto de un build, incluidas las bibliotecas
que enlaza, o recibiste este binario sin acceso a las URLs anteriores, solicítalo
abriendo un issue en <https://github.com/EvolutiveX/Voice-InterConnector/issues>. La oferta se mantiene
durante al menos tres años desde la entrega del binario.
