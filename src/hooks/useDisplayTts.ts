import { useCallback, useEffect, useRef, useState } from 'react';
import {
  buildDisplayAnnouncementText,
  DISPLAY_TTS_COOLDOWN_MS,
  DISPLAY_TTS_MIN_GAP_MS,
  shouldQueueTtsForStudent,
} from '../lib/liveDisplay';

interface TtsQueueItem {
  key: string;
  text: string;
  onStart?: () => void;
  onEnd?: () => void;
}

const MUTE_STORAGE_KEY = 'absensi_live_display_muted';

export function useDisplayTts() {
  const [unlocked, setUnlocked] = useState(false);
  const [muted, setMuted] = useState<boolean>(() => {
    try {
      return window.localStorage.getItem(MUTE_STORAGE_KEY) === '1';
    } catch {
      return false;
    }
  });
  const [speakingKey, setSpeakingKey] = useState<string | null>(null);
  const [lastSpokenText, setLastSpokenText] = useState<string>('');
  const [queueLength, setQueueLength] = useState(0);

  const unlockedRef = useRef(unlocked);
  const mutedRef = useRef(muted);
  const queueRef = useRef<TtsQueueItem[]>([]);
  const speakingRef = useRef(false);
  const lastFinishedAtRef = useRef<number>(0);
  const gapTimerRef = useRef<number | null>(null);
  const safetyTimerRef = useRef<number | null>(null);
  const lastSpokenStudentMapRef = useRef<Map<string, number>>(new Map());
  const mountedRef = useRef(true);

  useEffect(() => {
    unlockedRef.current = unlocked;
  }, [unlocked]);

  useEffect(() => {
    mutedRef.current = muted;
    try {
      window.localStorage.setItem(MUTE_STORAGE_KEY, muted ? '1' : '0');
    } catch {
      // ignore storage failure
    }
    if (muted && typeof window !== 'undefined' && 'speechSynthesis' in window) {
      try {
        window.speechSynthesis.cancel();
      } catch {
        // ignore
      }
      queueRef.current = [];
      setQueueLength(0);
      speakingRef.current = false;
      setSpeakingKey(null);
    }
  }, [muted]);

  const clearAllTimers = useCallback(() => {
    if (gapTimerRef.current) {
      window.clearTimeout(gapTimerRef.current);
      gapTimerRef.current = null;
    }
    if (safetyTimerRef.current) {
      window.clearTimeout(safetyTimerRef.current);
      safetyTimerRef.current = null;
    }
  }, []);

  const pickIndonesianVoice = (): SpeechSynthesisVoice | null => {
    if (typeof window === 'undefined' || !('speechSynthesis' in window)) return null;
    try {
      const voices = window.speechSynthesis.getVoices();
      if (!voices || voices.length === 0) return null;
      return (
        voices.find((v) => v.lang.toLowerCase().startsWith('id-id')) ??
        voices.find((v) => v.lang.toLowerCase().startsWith('id')) ??
        voices.find((v) => v.name.toLowerCase().includes('indonesia')) ??
        null
      );
    } catch {
      return null;
    }
  };

  const pumpQueueRef = useRef<() => void>(() => {});

  const scheduleNextPump = useCallback(() => {
    if (!mountedRef.current || queueRef.current.length === 0 || speakingRef.current) return;
    const elapsedSinceLast = Date.now() - lastFinishedAtRef.current;
    const waitMs = lastFinishedAtRef.current === 0 ? 0 : Math.max(0, DISPLAY_TTS_MIN_GAP_MS - elapsedSinceLast);

    if (gapTimerRef.current) {
      window.clearTimeout(gapTimerRef.current);
      gapTimerRef.current = null;
    }
    if (waitMs > 0) {
      gapTimerRef.current = window.setTimeout(() => {
        gapTimerRef.current = null;
        pumpQueueRef.current();
      }, waitMs);
    } else {
      pumpQueueRef.current();
    }
  }, []);

  const finishUtterance = useCallback(
    (item: TtsQueueItem) => {
      if (safetyTimerRef.current) {
        window.clearTimeout(safetyTimerRef.current);
        safetyTimerRef.current = null;
      }
      speakingRef.current = false;
      lastFinishedAtRef.current = Date.now();
      if (mountedRef.current) {
        setSpeakingKey((prev) => (prev === item.key ? null : prev));
        setQueueLength(queueRef.current.length);
      }
      item.onEnd?.();
      scheduleNextPump();
    },
    [scheduleNextPump]
  );

  pumpQueueRef.current = () => {
    if (!mountedRef.current || speakingRef.current) return;
    if (!unlockedRef.current || mutedRef.current) {
      queueRef.current = [];
      setQueueLength(0);
      return;
    }
    const nextItem = queueRef.current.shift();
    if (!nextItem) {
      setQueueLength(0);
      return;
    }
    setQueueLength(queueRef.current.length);
    speakingRef.current = true;
    setSpeakingKey(nextItem.key);
    setLastSpokenText(nextItem.text);
    nextItem.onStart?.();

    const canSpeak = typeof window !== 'undefined' && 'speechSynthesis' in window && typeof SpeechSynthesisUtterance !== 'undefined';
    if (!canSpeak) {
      // Fallback visual timer agar highlight tetap berjalan meski browser headless tanpa speechSynthesis
      safetyTimerRef.current = window.setTimeout(() => finishUtterance(nextItem), 1500);
      return;
    }

    try {
      const utter = new SpeechSynthesisUtterance(nextItem.text);
      utter.lang = 'id-ID';
      utter.rate = 0.98;
      utter.pitch = 1.0;
      const voice = pickIndonesianVoice();
      if (voice) {
        utter.voice = voice;
      }
      let settled = false;
      const doneOnce = () => {
        if (settled) return;
        settled = true;
        finishUtterance(nextItem);
      };
      utter.onend = doneOnce;
      utter.onerror = doneOnce;
      // Guard jika browser gagal menembak onend (Chrome bug klasik)
      safetyTimerRef.current = window.setTimeout(doneOnce, 12_000);
      window.speechSynthesis.speak(utter);
    } catch {
      finishUtterance(nextItem);
    }
  };

  const unlockDisplay = useCallback(() => {
    setUnlocked(true);
    unlockedRef.current = true;
    if (typeof window !== 'undefined' && 'speechSynthesis' in window && typeof SpeechSynthesisUtterance !== 'undefined') {
      try {
        window.speechSynthesis.getVoices();
        const warm = new SpeechSynthesisUtterance('');
        warm.volume = 0;
        window.speechSynthesis.speak(warm);
      } catch {
        // ignore warm-up error
      }
    }
  }, []);

  const resetQueueAndCooldowns = useCallback(() => {
    clearAllTimers();
    queueRef.current = [];
    setQueueLength(0);
    speakingRef.current = false;
    setSpeakingKey(null);
    lastFinishedAtRef.current = 0;
    lastSpokenStudentMapRef.current.clear();
    if (typeof window !== 'undefined' && 'speechSynthesis' in window) {
      try {
        window.speechSynthesis.cancel();
      } catch {
        // ignore
      }
    }
  }, [clearAllTimers]);

  const enqueueStudentCall = useCallback(
    (params: {
      key: string;
      studentKey: string;
      nama: string;
      kelas?: string | null;
      gateName?: string | null;
      bypassCooldown?: boolean;
      onStart?: () => void;
      onEnd?: () => void;
    }): boolean => {
      if (!unlockedRef.current || mutedRef.current) return false;
      const nowMs = Date.now();
      if (!params.bypassCooldown) {
        const ok = shouldQueueTtsForStudent({
          studentKey: params.studentKey,
          nowMs,
          lastSpokenMap: lastSpokenStudentMapRef.current,
          cooldownMs: DISPLAY_TTS_COOLDOWN_MS,
        });
        if (!ok) return false;
      } else {
        lastSpokenStudentMapRef.current.set(params.studentKey, nowMs);
      }

      const text = buildDisplayAnnouncementText({
        nama: params.nama,
        kelas: params.kelas,
        gateName: params.gateName,
      });

      queueRef.current.push({
        key: params.key,
        text,
        onStart: params.onStart,
        onEnd: params.onEnd,
      });
      setQueueLength(queueRef.current.length);
      scheduleNextPump();
      return true;
    },
    [scheduleNextPump]
  );

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      clearAllTimers();
      if (typeof window !== 'undefined' && 'speechSynthesis' in window) {
        try {
          window.speechSynthesis.cancel();
        } catch {
          // ignore
        }
      }
    };
  }, [clearAllTimers]);

  return {
    unlocked,
    muted,
    speakingKey,
    lastSpokenText,
    queueLength,
    unlockDisplay,
    toggleMute: () => setMuted((prev) => !prev),
    enqueueStudentCall,
    resetQueueAndCooldowns,
  };
}
