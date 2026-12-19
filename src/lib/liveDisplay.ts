import type { DisplayCaptureItem, DisplayMatchItem } from '../types';

export const DISPLAY_CAMERA_STORAGE_KEY = 'absensi_live_display_camera_id';
export const DISPLAY_TTS_COOLDOWN_MS = 60_000;
export const DISPLAY_TTS_MIN_GAP_MS = 3_000;

export function parseDisplayCameraId(params: {
  search?: string;
  storedValue?: string | null;
  availableCameraIds: number[];
}): number | null {
  const validSet = new Set(params.availableCameraIds.filter((id) => Number.isFinite(id) && id > 0));
  if (validSet.size === 0) return null;

  if (params.search) {
    const q = new URLSearchParams(params.search.startsWith('?') ? params.search.slice(1) : params.search);
    const fromUrl = Number(q.get('camera_id'));
    if (Number.isInteger(fromUrl) && validSet.has(fromUrl)) {
      return fromUrl;
    }
  }

  if (params.storedValue) {
    const fromStorage = Number(params.storedValue);
    if (Number.isInteger(fromStorage) && validSet.has(fromStorage)) {
      return fromStorage;
    }
  }

  return null;
}

export function shouldAcceptCameraEvent(
  selectedCameraId: number | null | undefined,
  payloadCameraId: unknown
): boolean {
  if (!selectedCameraId || !Number.isInteger(selectedCameraId) || selectedCameraId <= 0) {
    return false;
  }
  const incomingId = Number(payloadCameraId);
  if (!Number.isInteger(incomingId) || incomingId <= 0) {
    return false;
  }
  return incomingId === selectedCameraId;
}

export function buildDisplayAnnouncementText(params: {
  nama: string;
  kelas?: string | null;
  gateName?: string | null;
}): string {
  const cleanName = String(params.nama || '').trim() || 'Siswa';
  const cleanKelas = String(params.kelas || '').trim();
  const cleanGate = String(params.gateName || '').trim() || 'Gerbang Sekolah';

  if (cleanKelas && cleanKelas !== '-') {
    return `Perhatian, ${cleanName}, kelas ${cleanKelas}, telah hadir di ${cleanGate}.`;
  }
  return `Perhatian, ${cleanName}, telah hadir di ${cleanGate}.`;
}

export function shouldQueueTtsForStudent(params: {
  studentKey: string;
  nowMs: number;
  lastSpokenMap: Map<string, number>;
  cooldownMs?: number;
}): boolean {
  const { studentKey, nowMs, lastSpokenMap, cooldownMs = DISPLAY_TTS_COOLDOWN_MS } = params;
  if (!studentKey) return false;
  const prev = lastSpokenMap.get(studentKey);
  if (prev !== undefined && nowMs - prev < cooldownMs) {
    return false;
  }
  lastSpokenMap.set(studentKey, nowMs);
  if (lastSpokenMap.size > 500) {
    for (const [k, ts] of lastSpokenMap.entries()) {
      if (nowMs - ts >= cooldownMs * 2) {
        lastSpokenMap.delete(k);
      }
    }
  }
  return true;
}

export function formatSimilarityPercent(score: number | null | undefined): string {
  if (score === null || score === undefined || !Number.isFinite(Number(score))) {
    return '-';
  }
  const num = Number(score);
  if (num <= 0) return '-';
  const pct = num <= 1.0 ? num * 100 : Math.min(100, num);
  return `${pct.toFixed(1)}%`;
}

export function extractTimeHhMmSs(timestamp: string | null | undefined): string {
  const raw = String(timestamp || '').trim();
  if (!raw) return '--:--:--';
  const tMatch = raw.match(/(\d{2}:\d{2}:\d{2})/);
  if (tMatch) return tMatch[1];
  return raw.slice(0, 8);
}

export function prependDisplayMatch(
  existing: DisplayMatchItem[],
  incoming: DisplayMatchItem,
  maxItems = 10
): DisplayMatchItem[] {
  const filtered = existing.filter((item) => item.key !== incoming.key);
  return [incoming, ...filtered].slice(0, maxItems);
}

export function prependDisplayCapture(
  existing: DisplayCaptureItem[],
  incoming: DisplayCaptureItem,
  maxItems = 20
): DisplayCaptureItem[] {
  const filtered = existing.filter((item) => item.id !== incoming.id);
  return [incoming, ...filtered].slice(0, maxItems);
}

export function computeBoundingBoxPercent(
  bbox: unknown,
  frameWidth: number,
  frameHeight: number
): { leftPct: number; topPct: number; widthPct: number; heightPct: number } | null {
  if (!Array.isArray(bbox) || bbox.length !== 4) return null;
  const nums = bbox.map(Number);
  if (nums.some((n) => !Number.isFinite(n))) return null;
  const [x1, y1, x2, y2] = nums;
  const safeW = Math.max(1, Number(frameWidth) || 1920);
  const safeH = Math.max(1, Number(frameHeight) || 1080);

  const clampedX1 = Math.max(0, Math.min(safeW, x1));
  const clampedY1 = Math.max(0, Math.min(safeH, y1));
  const clampedX2 = Math.max(clampedX1, Math.min(safeW, x2));
  const clampedY2 = Math.max(clampedY1, Math.min(safeH, y2));

  const widthPct = ((clampedX2 - clampedX1) / safeW) * 100;
  const heightPct = ((clampedY2 - clampedY1) / safeH) * 100;
  if (widthPct <= 0.5 || heightPct <= 0.5) return null;

  return {
    leftPct: Math.round(((clampedX1 / safeW) * 100) * 100) / 100,
    topPct: Math.round(((clampedY1 / safeH) * 100) * 100) / 100,
    widthPct: Math.round(widthPct * 100) / 100,
    heightPct: Math.round(heightPct * 100) / 100,
  };
}
