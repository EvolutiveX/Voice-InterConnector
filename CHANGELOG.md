# Changelog

Todos los cambios notables de EvolutiveX Voice-InterConnector se documentan en este archivo.

El formato se basa en [Keep a Changelog](https://keepachangelog.com/es-ES/1.1.0/)
y el proyecto adhiere a [Versionado Semántico](https://semver.org/lang/es/), con la
[política de versionado](docs/RELEASING.md#política-de-versionado) que fija qué cambio es incompatible.

## Tabla de contenidos

- [1.0.0 — 2026-12-28](#100--2026-12-28)

## [1.0.0] — 2026-12-28

Trabajar con voz suele obligar a enviar grabaciones a un servicio en la nube, pagar por uso o tener una tarjeta gráfica. EvolutiveX Voice-InterConnector lo hace todo en tu equipo y con el procesador: transcribe, traduce, habla con tu voz y dobla en vivo, en español e inglés. Tras descargar los modelos funciona sin conexión.

Es la primera versión publicada con la marca EvolutiveX y continúa el desarrollo de AI Voice-InterConnector. Desde aquí, un cambio incompatible solo llega con una versión mayor.

### Añadido

- **Doblaje en vivo.** `app` abre una interfaz en el navegador: hablas ante la cámara y te escuchas con otra voz o en el otro idioma. Al terminar puedes revisar la sesión y guardarla como vídeo MP4.
- **Clonación de voz.** `voice clone` crea una voz con unos diez segundos de audio, de un archivo o del micrófono; al grabar en vivo, la interfaz muestra un texto guía con puntuación variada para leer con naturalidad. Con ella puedes hablar en español y en inglés.
- **Síntesis.** `speech say` lee un texto en voz alta y `speech synthesize` lo guarda como audio. Hay una voz incluida, `default`.
- **Transcripción y traducción.** `speech transcribe` pasa la voz a texto, con el tiempo de cada palabra si lo pides, y `translate` traduce textos.
- **Doblaje de archivos.** `speech dub` transcribe una grabación, la traduce y la dice con la voz que elijas.
- **Limpieza de ruido.** Todo lo que se transcribe, se dobla o se clona se limpia antes de forma automática. `speech denoise` limpia archivos WAV y la pista de audio de archivos MP4.
- **Uso desde otros programas.** Todas las órdenes admiten `--json`, con códigos de salida documentados, y un daemon opcional mantiene los modelos cargados.
- **Instalación en una línea** en Windows x64, Linux x64 y ARM64 y macOS con Apple Silicon, sin permisos de administrador. `self update` actualiza el programa, `self uninstall` lo retira sin dejar restos y `doctor` comprueba que todo funciona.

### Notas de release

- **Si usas AI Voice-InterConnector 0.54.0 o anterior,** esa instalación no se actualiza sola a esta versión y no comparte nada con ella. Para cambiar:
  1. Guarda como vídeo las sesiones que quieras conservar: al desinstalar se borran, junto con tus voces y audios. Los vídeos exportados se quedan en su carpeta.
  2. Desinstala la versión anterior con `ai-voice-interconnector self uninstall`, o con `brew uninstall --cask --zap ai-voice-interconnector` si la instalaste con Homebrew.
  3. Instala esta versión como se explica en el [README](https://github.com/EvolutiveX/Voice-InterConnector#instalación).
  4. Vuelve a clonar tu voz.
- **Si la usas desde scripts,** cambia el comando a `evolutivex-voice-interconnector` y el comienzo de las variables de entorno, de `AVI_` a `EVOLUTIVEX_VOICE_INTERCONNECTOR_`. Las opciones, los códigos de salida y la forma del JSON son los mismos.
- **Procesador:** hace falta un x86-64 con AVX2, FMA y F16C (Intel Haswell, AMD Zen o posterior) o un ARM64 con `dotprod`, como Apple Silicon. El instalador lo comprueba antes de cambiar nada.
- **Espacio:** los modelos ocupan unos 3,7 GB y se descargan una sola vez.
- La voz la genera EvolutiveX Voice Engine 1.0.0, un programa aparte con licencia propietaria que se puede usar y redistribuir sin modificar.
- **Sin FFmpeg.** El programa ya no trae ni necesita FFmpeg: la grabación, la exportación de sesiones y `speech denoise` usan código propio. Por eso `speech denoise` solo admite archivos WAV y MP4; la clonación de voces conserva WAV, MP3, M4A, FLAC y OGG.

[1.0.0]: https://github.com/EvolutiveX/Voice-InterConnector/releases/tag/v1.0.0
