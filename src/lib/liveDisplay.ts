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

export const MJPEG_MAX_BUFFER_BYTES = 4 * 1024 * 1024;

function findJpegMarker(data: Uint8Array, byte1: number, byte2: number, startIdx = 0): number {
  const limit = data.length - 1;
  for (let i = startIdx; i < limit; i += 1) {
    if (data[i] === byte1 && data[i + 1] === byte2) {
      return i;
    }
  }
  return -1;
}

export function extractJpegFramesFromBuffer(
  existing: Uint8Array,
  chunk: Uint8Array,
  maxBufferBytes = MJPEG_MAX_BUFFER_BYTES
): { frames: Uint8Array[]; remainder: Uint8Array } {
  const totalLen = existing.length + chunk.length;
  if (totalLen === 0) {
    return { frames: [], remainder: new Uint8Array(0) };
  }
  if (totalLen > maxBufferBytes) {
    return { frames: [], remainder: new Uint8Array(0) };
  }

  const buf = new Uint8Array(totalLen);
  if (existing.length > 0) buf.set(existing, 0);
  if (chunk.length > 0) buf.set(chunk, existing.length);

  const frames: Uint8Array[] = [];
  let offset = 0;

  while (offset + 1 < buf.length) {
    const soiIdx = findJpegMarker(buf, 0xff, 0xd8, offset);
    if (soiIdx === -1) {
      // Simpan 1 byte terakhir bila bernilai 0xFF agar marker SOI yang terbelah antar chunk tetap terbaca
      const tail = buf[buf.length - 1] === 0xff ? buf.slice(buf.length - 1) : new Uint8Array(0);
      return { frames, remainder: tail };
    }
    const eoiIdx = soiIdx + 3 < buf.length ? findJpegMarker(buf, 0xff, 0xd9, soiIdx + 2) : -1;
    if (eoiIdx === -1) {
      return { frames, remainder: buf.slice(soiIdx) };
    }
    frames.push(buf.slice(soiIdx, eoiIdx + 2));
    offset = eoiIdx + 2;
  }

  const remainder = offset < buf.length ? buf.slice(offset) : new Uint8Array(0);
  return { frames, remainder };
}

export function computeStreamRetryDelayMs(params: {
  gotFrameInSession: boolean;
  consecutiveFailures: number;
}): number {
  if (params.gotFrameInSession) {
    // Reconnect cepat agar grace window hub server tetap menjaga ffmpeg tetap hidup tanpa jeda
    return 300;
  }
  const n = Math.max(0, Math.floor(params.consecutiveFailures));
  return Math.min(5000, 1000 * Math.pow(1.6, Math.min(n, 4)));
}

function matchIdentityKey(item: DisplayMatchItem): string {
  const hhmmss = extractTimeHhMmSs(item.timestamp);
  return `${item.camera_id}|${item.student_id}|${hhmmss}`;
}

function compareDisplayTimestampsDesc(a: string | null | undefined, b: string | null | undefined): number {
  const ta = String(a || '').trim();
  const tb = String(b || '').trim();
  const dateA = ta.match(/^(\d{4}-\d{2}-\d{2})/)?.[1] ?? '';
  const dateB = tb.match(/^(\d{4}-\d{2}-\d{2})/)?.[1] ?? '';
  if (dateA && dateB && dateA !== dateB) {
    return dateB.localeCompare(dateA);
  }
  const timeCmp = extractTimeHhMmSs(tb).localeCompare(extractTimeHhMmSs(ta));
  if (timeCmp !== 0) return timeCmp;
  if (ta.length !== tb.length) return tb.length - ta.length;
  return tb.localeCompare(ta);
}

export function mergeDisplayMatches(
  existing: DisplayMatchItem[],
  incoming: DisplayMatchItem[],
  maxItems = 10
): DisplayMatchItem[] {
  const result: DisplayMatchItem[] = [];
  const seenKeys = new Set<string>();
  const seenByIdentity = new Map<string, number>();

  const pushOrMerge = (item: DisplayMatchItem) => {
    if (seenKeys.has(item.key)) return;
    const idKey = matchIdentityKey(item);
    const existingIdx = seenByIdentity.get(idKey);
    if (existingIdx !== undefined) {
      const prev = result[existingIdx];
      // Gabungkan field yang kosong tanpa membuat kartu duplikat antara event WS & row SQLite
      result[existingIdx] = {
        ...prev,
        id: prev.id ?? item.id,
        snapshot_path: prev.snapshot_path || item.snapshot_path,
        foto_ref: prev.foto_ref || item.foto_ref,
        similarity: prev.similarity ?? item.similarity,
        confidence: prev.confidence ?? item.confidence,
      };
      seenKeys.add(item.key);
      return;
    }
    seenKeys.add(item.key);
    seenByIdentity.set(idKey, result.length);
    result.push(item);
  };

  for (const item of existing) pushOrMerge(item);
  for (const item of incoming) pushOrMerge(item);

  result.sort((a, b) => {
    const cmp = compareDisplayTimestampsDesc(a.timestamp, b.timestamp);
    if (cmp !== 0) return cmp;
    return (b.id ?? 0) - (a.id ?? 0);
  });

  return result.slice(0, maxItems);
}

function captureIdentityKey(item: DisplayCaptureItem): string {
  const hhmmss = extractTimeHhMmSs(item.timestamp);
  return `${item.camera_id}|${item.anonymous ? 'A' : 'S'}|${item.student_id ?? 'x'}|${hhmmss}`;
}

export function mergeDisplayCaptures(
  existing: DisplayCaptureItem[],
  incoming: DisplayCaptureItem[],
  maxItems = 20
): DisplayCaptureItem[] {
  const result: DisplayCaptureItem[] = [];
  const seenIds = new Set<string>();
  const seenByIdentity = new Map<string, number>();

  const pushOrMerge = (item: DisplayCaptureItem) => {
    if (seenIds.has(item.id)) return;
    const idKey = captureIdentityKey(item);
    const existingIdx = seenByIdentity.get(idKey);
    if (existingIdx !== undefined) {
      const prev = result[existingIdx];
      result[existingIdx] = {
        ...prev,
        snapshot_path: prev.snapshot_path || item.snapshot_path,
        similarity: prev.similarity ?? item.similarity,
      };
      seenIds.add(item.id);
      return;
    }
    seenIds.add(item.id);
    seenByIdentity.set(idKey, result.length);
    result.push(item);
  };

  for (const item of existing) pushOrMerge(item);
  for (const item of incoming) pushOrMerge(item);

  result.sort((a, b) => compareDisplayTimestampsDesc(a.timestamp, b.timestamp));
  return result.slice(0, maxItems);
}

export function getJakartaDateKey(now: Date = new Date()): string {
  try {
    return new Intl.DateTimeFormat('en-CA', {
      timeZone: 'Asia/Jakarta',
      year: 'numeric',
      month: '2-digit',
      day: '2-digit',
    }).format(now);
  } catch {
    return now.toISOString().slice(0, 10);
  }
}

