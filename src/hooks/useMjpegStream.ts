import { useCallback, useEffect, useRef, useState } from 'react';
import { computeStreamRetryDelayMs, extractJpegFramesFromBuffer } from '../lib/liveDisplay';

export type MjpegStreamStatus = 'idle' | 'connecting' | 'active' | 'reconnecting' | 'offline';

interface UseMjpegStreamOptions {
  url: string | null;
  enabled: boolean;
  staleTimeoutMs?: number;
  onUnauthorized?: () => void;
}

export interface UseMjpegStreamResult {
  frameSrc: string | null;
  status: MjpegStreamStatus;
  frameCount: number;
  attempts: number;
  notifyFrameRendered: () => void;
  retryNow: () => void;
}

export function useMjpegStream({
  url,
  enabled,
  staleTimeoutMs = 9500,
  onUnauthorized,
}: UseMjpegStreamOptions): UseMjpegStreamResult {
  const [frameSrc, setFrameSrc] = useState<string | null>(null);
  const [status, setStatus] = useState<MjpegStreamStatus>('idle');
  const [frameCount, setFrameCount] = useState(0);
  const [attempts, setAttempts] = useState(0);
  const [retryTick, setRetryTick] = useState(0);

  const onUnauthorizedRef = useRef(onUnauthorized);
  onUnauthorizedRef.current = onUnauthorized;

  const activeUrlRef = useRef<string | null>(null);
  const prevUrlToRevokeRef = useRef<string | null>(null);
  const decodingRef = useRef(false);
  const queuedFrameRef = useRef<Uint8Array | null>(null);
  const lastFrameAtRef = useRef<number>(0);

  const revokeUrlSafe = useCallback((objectUrl: string | null) => {
    if (!objectUrl) return;
    try {
      URL.revokeObjectURL(objectUrl);
    } catch {
      // ignore revoke errors
    }
  }, []);

  const presentFrame = useCallback(
    (jpegBytes: Uint8Array) => {
      if (decodingRef.current) {
        // Simpan frame terbaru saja bila browser belum selesai merender frame sebelumnya
        queuedFrameRef.current = jpegBytes;
        return;
      }
      const copy = new Uint8Array(jpegBytes.byteLength);
      copy.set(jpegBytes);
      const blob = new Blob([copy], { type: 'image/jpeg' });
      const nextUrl = URL.createObjectURL(blob);
      const oldActive = activeUrlRef.current;
      activeUrlRef.current = nextUrl;
      if (prevUrlToRevokeRef.current && prevUrlToRevokeRef.current !== oldActive) {
        revokeUrlSafe(prevUrlToRevokeRef.current);
      }
      prevUrlToRevokeRef.current = oldActive;
      decodingRef.current = true;
      setFrameSrc(nextUrl);
      setFrameCount((c) => c + 1);
      setStatus('active');
    },
    [revokeUrlSafe]
  );

  const notifyFrameRendered = useCallback(() => {
    if (prevUrlToRevokeRef.current && prevUrlToRevokeRef.current !== activeUrlRef.current) {
      revokeUrlSafe(prevUrlToRevokeRef.current);
      prevUrlToRevokeRef.current = null;
    }
    decodingRef.current = false;
    const queued = queuedFrameRef.current;
    if (queued) {
      queuedFrameRef.current = null;
      presentFrame(queued);
    }
  }, [presentFrame, revokeUrlSafe]);

  const retryNow = useCallback(() => {
    setRetryTick((t) => t + 1);
  }, []);

  useEffect(() => {
    if (!enabled || !url) {
      decodingRef.current = false;
      queuedFrameRef.current = null;
      if (prevUrlToRevokeRef.current) {
        revokeUrlSafe(prevUrlToRevokeRef.current);
        prevUrlToRevokeRef.current = null;
      }
      if (activeUrlRef.current) {
        revokeUrlSafe(activeUrlRef.current);
        activeUrlRef.current = null;
      }
      setFrameSrc(null);
      setStatus('idle');
      return;
    }

    let disposed = false;
    let activeController: AbortController | null = null;
    let activeReader: ReadableStreamDefaultReader<Uint8Array> | null = null;
    let reconnectTimer: number | null = null;
    let watchdogTimer: number | null = null;
    let consecutiveFailures = 0;

    const cleanupTransport = () => {
      if (watchdogTimer) {
        window.clearInterval(watchdogTimer);
        watchdogTimer = null;
      }
      if (activeReader) {
        activeReader.cancel().catch(() => {});
        activeReader = null;
      }
      if (activeController) {
        activeController.abort();
        activeController = null;
      }
    };

    const scheduleReconnect = (gotFrameInSession: boolean) => {
      if (disposed) return;
      if (gotFrameInSession) {
        consecutiveFailures = 0;
      } else {
        consecutiveFailures += 1;
      }
      const delay = computeStreamRetryDelayMs({
        gotFrameInSession,
        consecutiveFailures,
      });
      setStatus('reconnecting');
      if (reconnectTimer) window.clearTimeout(reconnectTimer);
      reconnectTimer = window.setTimeout(() => {
        reconnectTimer = null;
        void runLoop();
      }, delay);
    };

    const runLoop = async () => {
      if (disposed) return;
      cleanupTransport();

      const controller = new AbortController();
      activeController = controller;
      let gotFrameInSession = false;
      let remainder: Uint8Array = new Uint8Array(0);
      const startedAt = Date.now();
      lastFrameAtRef.current = startedAt;

      setAttempts((a) => a + 1);
      setStatus((prev) => (prev === 'active' ? 'active' : 'connecting'));

      watchdogTimer = window.setInterval(() => {
        if (disposed) return;
        const idleMs = Date.now() - lastFrameAtRef.current;
        const maxIdle = gotFrameInSession ? staleTimeoutMs : Math.max(staleTimeoutMs, 14_000);
        if (idleMs > maxIdle) {
          controller.abort();
        }
      }, 2000);

      try {
        const sep = url.includes('?') ? '&' : '?';
        const res = await fetch(`${url}${sep}_r=${Date.now()}`, {
          signal: controller.signal,
          cache: 'no-store',
          credentials: 'same-origin',
        });

        if (disposed) return;
        if (res.status === 401) {
          cleanupTransport();
          setStatus('offline');
          onUnauthorizedRef.current?.();
          return;
        }
        if (!res.ok || !res.body) {
          cleanupTransport();
          scheduleReconnect(false);
          return;
        }

        const reader = res.body.getReader();
        activeReader = reader;

        while (!disposed) {
          const { done, value } = await reader.read();
          if (disposed) break;
          if (done) {
            break;
          }
          if (value && value.byteLength > 0) {
            const parsed = extractJpegFramesFromBuffer(remainder, value);
            remainder = parsed.remainder;
            if (parsed.frames.length > 0) {
              gotFrameInSession = true;
              lastFrameAtRef.current = Date.now();
              // Render hanya frame terbaru dari chunk untuk mencegah penumpukan lag
              const newest = parsed.frames[parsed.frames.length - 1];
              presentFrame(newest);
            }
          }
        }
      } catch {
        // Error jaringan, abort watchdog, atau EOF proxy akan disambung ulang otomatis
      } finally {
        cleanupTransport();
      }

      if (!disposed) {
        scheduleReconnect(gotFrameInSession);
      }
    };

    const handlePageExit = () => {
      disposed = true;
      if (reconnectTimer) {
        window.clearTimeout(reconnectTimer);
        reconnectTimer = null;
      }
      cleanupTransport();
      decodingRef.current = false;
      queuedFrameRef.current = null;
      if (prevUrlToRevokeRef.current) {
        revokeUrlSafe(prevUrlToRevokeRef.current);
        prevUrlToRevokeRef.current = null;
      }
      if (activeUrlRef.current) {
        revokeUrlSafe(activeUrlRef.current);
        activeUrlRef.current = null;
      }
    };

    window.addEventListener('pagehide', handlePageExit);
    window.addEventListener('beforeunload', handlePageExit);
    void runLoop();

    return () => {
      window.removeEventListener('pagehide', handlePageExit);
      window.removeEventListener('beforeunload', handlePageExit);
      handlePageExit();
    };
  }, [url, enabled, staleTimeoutMs, retryTick, presentFrame, revokeUrlSafe]);

  return {
    frameSrc,
    status,
    frameCount,
    attempts,
    notifyFrameRendered,
    retryNow,
  };
}
