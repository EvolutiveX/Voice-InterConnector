// Grabación de vídeo de la sesión sobre el flujo combinado ya abierto.
//
// Arranca solo tras recibir `session.ready` —para que exista `session_id`
// que declarar en `video.start`— con trozos de 1000 ms entregados al cliente
// de vídeo. El cierre es único e invocado por la parada de `capture.ts` en
// el instante de detener la cámara: espera el trozo final asíncrono de
// `stop()`, lo encola y llama a `finish()` para que el envío de `video.end`
// llegue tras las confirmaciones y ningún trozo posterior se acepte.
//
// La imagen se graba ya en H.264, que es como se exporta: el servicio la copia
// sin recodificarla, así que su calidad es la que se decide aquí.

import type { VideoUploader } from "../protocol/videoUploader";

const VIDEO_CODEC = "avc1.64001F";

/**
 * Lo que se graba. Es Matroska y no MP4 porque el MP4 de Chrome no anota cuánto
 * empezó el sonido después que la imagen, y sin eso no se pueden sincronizar.
 */
export const RECORDING_TYPE = `video/x-matroska;codecs=${VIDEO_CODEC},opus`;

const TIMESLICE_MS = 1000;
/** Un fragmento exportado empieza en un fotograma completo: hay uno cada 3 s. */
const KEY_FRAME_INTERVAL_MS = 3000;
/** Tasa con la que la imagen de 720p conserva la calidad sin ocupar de más. */
const VIDEO_BITS_PER_SECOND = 2_500_000;
/**
 * Lo que se pide si el equipo no codifica por hardware: el codificador de Chrome
 * entrega entonces la mitad de lo pedido y necesita más para la misma calidad.
 */
const SOFTWARE_VIDEO_BITS_PER_SECOND = 10_000_000;

async function videoBitsPerSecond(stream: MediaStream): Promise<number> {
  const settings = stream.getVideoTracks()[0]?.getSettings();
  const { supported } = await VideoEncoder.isConfigSupported({
    codec: VIDEO_CODEC,
    width: settings?.width ?? 1280,
    height: settings?.height ?? 720,
    framerate: settings?.frameRate ?? 30,
    bitrate: VIDEO_BITS_PER_SECOND,
    hardwareAcceleration: "prefer-hardware",
  });
  return supported ? VIDEO_BITS_PER_SECOND : SOFTWARE_VIDEO_BITS_PER_SECOND;
}

export class VideoRecorder {
  private recorder: MediaRecorder | null = null;
  private enqueueChain: Promise<void> = Promise.resolve();

  constructor(private readonly uploader: VideoUploader) {}

  async start(
    stream: MediaStream,
    sessionId: string,
    canReopen: () => boolean,
  ): Promise<void> {
    const options = {
      mimeType: RECORDING_TYPE,
      videoBitsPerSecond: await videoBitsPerSecond(stream),
      videoKeyFrameIntervalDuration: KEY_FRAME_INTERVAL_MS,
    };
    await this.uploader.start({ sessionId, mimeType: RECORDING_TYPE }, canReopen);
    const recorder = new MediaRecorder(stream, options);
    this.recorder = recorder;
    recorder.ondataavailable = (event) => {
      if (event.data.size === 0) return;
      const data = event.data;
      this.enqueueChain = this.enqueueChain.then(async () => {
        const bytes = new Uint8Array(await data.arrayBuffer());
        this.uploader.enqueue(bytes);
      });
    };
    recorder.start(TIMESLICE_MS);
  }

  /**
   * Detiene la grabación, espera el trozo final, lo encola tras los
   * anteriores y cierra el canal. Rechaza si el cierre del canal vence su
   * propio tope (lo confirma `VideoUploader.finish`).
   */
  async stop(): Promise<void> {
    const recorder = this.recorder;
    this.recorder = null;
    if (recorder && recorder.state !== "inactive") {
      await new Promise<void>((resolve) => {
        recorder.onstop = () => resolve();
        recorder.stop();
      });
    }
    await this.enqueueChain;
    await this.uploader.finish();
  }
}
