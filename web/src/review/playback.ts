// Reproducción de la revisión: el vídeo lleva el audio y la línea temporal lo
// sigue. Los dos comparten reloj, el de la voz, que es donde se marcan tomas y
// fragmentos.

import type { RefObject } from "preact";
import { useCallback, useEffect, useRef, useState } from "preact/hooks";

export interface Playback {
  /** Posición actual, en segundos. */
  position: number;
  playing: boolean;
  seek: (secs: number) => void;
  /** Reproduce o pausa desde la posición actual, hasta el final. */
  toggle: () => void;
  /** Reproduce solo un intervalo y vuelve a su inicio al terminar. */
  playRange: (startSecs: number, endSecs: number) => void;
}

export function usePlayback(
  videoRef: RefObject<HTMLVideoElement | null>,
  durationSecs: number,
): Playback {
  const [position, setPosition] = useState(0);
  const [playing, setPlaying] = useState(false);
  const range = useRef<{ start: number; end: number } | null>(null);

  const seek = useCallback(
    (secs: number) => {
      const target = Math.min(Math.max(0, secs), durationSecs);
      range.current = null;
      setPosition(target);
      if (videoRef.current) videoRef.current.currentTime = target;
    },
    [durationSecs, videoRef],
  );

  const play = useCallback(() => {
    // Una pausa antes de que arranque rechaza la promesa: no es un fallo.
    videoRef.current?.play().then(
      () => setPlaying(true),
      () => setPlaying(false),
    );
  }, [videoRef]);

  const toggle = useCallback(() => {
    if (playing) {
      videoRef.current?.pause();
      setPlaying(false);
      return;
    }
    if (position >= durationSecs - 0.05) seek(0);
    range.current = null;
    play();
  }, [durationSecs, play, playing, position, seek, videoRef]);

  const playRange = useCallback(
    (start: number, end: number) => {
      seek(start);
      range.current = { start, end };
      play();
    },
    [play, seek],
  );

  useEffect(() => {
    if (!playing) return;
    let frame = 0;
    const follow = () => {
      const video = videoRef.current;
      if (!video) return;
      const now = Math.min(video.currentTime, durationSecs);
      const limit = range.current?.end ?? durationSecs;
      if (now >= limit || video.ended) {
        video.pause();
        setPlaying(false);
        if (range.current) seek(range.current.start);
        else setPosition(limit);
        return;
      }
      setPosition(now);
      frame = requestAnimationFrame(follow);
    };
    frame = requestAnimationFrame(follow);
    return () => cancelAnimationFrame(frame);
  }, [durationSecs, playing, seek, videoRef]);

  return { position, playing, seek, toggle, playRange };
}
