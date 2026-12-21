import test from 'node:test';
import assert from 'node:assert/strict';
import {
  buildDisplayAnnouncementText,
  computeBoundingBoxPercent,
  computeStreamRetryDelayMs,
  extractJpegFramesFromBuffer,
  extractTimeHhMmSs,
  formatSimilarityPercent,
  getJakartaDateKey,
  mergeDisplayCaptures,
  mergeDisplayMatches,
  parseDisplayCameraId,
  prependDisplayCapture,
  prependDisplayMatch,
  shouldAcceptCameraEvent,
  shouldQueueTtsForStudent,
} from './liveDisplay';
import type { DisplayCaptureItem, DisplayMatchItem } from '../types';

test('parseDisplayCameraId resolves URL param first, then localStorage, rejecting invalid cameras', () => {
  assert.equal(
    parseDisplayCameraId({
      search: '?camera_id=2',
      storedValue: '1',
      availableCameraIds: [1, 2, 3],
    }),
    2
  );
  assert.equal(
    parseDisplayCameraId({
      search: '?camera_id=99',
      storedValue: '3',
      availableCameraIds: [1, 2, 3],
    }),
    3
  );
  assert.equal(
    parseDisplayCameraId({
      search: '',
      storedValue: '999',
      availableCameraIds: [1, 2, 3],
    }),
    null
  );
});

test('shouldAcceptCameraEvent enforces strict single-camera isolation', () => {
  assert.equal(shouldAcceptCameraEvent(1, 1), true);
  assert.equal(shouldAcceptCameraEvent(1, '1'), true);
  assert.equal(shouldAcceptCameraEvent(1, 2), false);
  assert.equal(shouldAcceptCameraEvent(1, null), false);
  assert.equal(shouldAcceptCameraEvent(null, 1), false);
  assert.equal(shouldAcceptCameraEvent(0, 1), false);
});

test('buildDisplayAnnouncementText builds Indonesian gate call sentence', () => {
  assert.equal(
    buildDisplayAnnouncementText({
      nama: 'Ahmad Fauzan',
      kelas: 'XI TKJ 1',
      gateName: 'Gerbang Utama',
    }),
    'Perhatian, Ahmad Fauzan, kelas XI TKJ 1, telah hadir di Gerbang Utama.'
  );
  assert.equal(
    buildDisplayAnnouncementText({
      nama: 'Siti Aminah',
      kelas: '',
      gateName: 'Gerbang Timur',
    }),
    'Perhatian, Siti Aminah, telah hadir di Gerbang Timur.'
  );
});

test('shouldQueueTtsForStudent suppresses duplicate calls inside cooldown window', () => {
  const map = new Map<string, number>();
  assert.equal(shouldQueueTtsForStudent({ studentKey: 'stu-10', nowMs: 100_000, lastSpokenMap: map }), true);
  assert.equal(shouldQueueTtsForStudent({ studentKey: 'stu-10', nowMs: 130_000, lastSpokenMap: map }), false);
  assert.equal(shouldQueueTtsForStudent({ studentKey: 'stu-11', nowMs: 130_000, lastSpokenMap: map }), true);
  assert.equal(shouldQueueTtsForStudent({ studentKey: 'stu-10', nowMs: 165_000, lastSpokenMap: map }), true);
});

test('prependDisplayMatch & prependDisplayCapture deduplicate by key/id and enforce cap', () => {
  const baseMatch = (i: number): DisplayMatchItem => ({
    key: `m-${i}`,
    detection_id: `DET-${i}`,
    camera_id: 1,
    gate_id: 1,
    student_id: i,
    nama: `Siswa ${i}`,
    nickname: `S${i}`,
    nisn: `00${i}`,
    kelas: 'X RPL 1',
    tipe: 'MASUK',
    status: 'HADIR',
    similarity: 0.92,
    confidence: 0.95,
    snapshot_path: null,
    foto_ref: null,
    timestamp: '07:01:00',
    verified: true,
  });

  let matches: DisplayMatchItem[] = [];
  for (let i = 1; i <= 12; i++) {
    matches = prependDisplayMatch(matches, baseMatch(i), 10);
  }
  assert.equal(matches.length, 10);
  assert.equal(matches[0].student_id, 12);

  matches = prependDisplayMatch(matches, baseMatch(10), 10);
  assert.equal(matches.length, 10);
  assert.equal(matches[0].student_id, 10);

  let captures: DisplayCaptureItem[] = [];
  for (let i = 1; i <= 25; i++) {
    captures = prependDisplayCapture(
      captures,
      {
        id: `cap-${i}`,
        camera_id: 1,
        student_id: i,
        nama: `Siswa ${i}`,
        kelas: 'X RPL 1',
        status: 'HADIR',
        similarity: 0.9,
        snapshot_path: `/data/snapshots/c${i}.jpg`,
        timestamp: '07:01:00',
        anonymous: false,
      },
      20
    );
  }
  assert.equal(captures.length, 20);
  assert.equal(captures[0].id, 'cap-25');
});

test('computeBoundingBoxPercent converts pixel coordinates cleanly and handles formatting helpers', () => {
  assert.deepEqual(computeBoundingBoxPercent([480, 270, 960, 810], 1920, 1080), {
    leftPct: 25,
    topPct: 25,
    widthPct: 25,
    heightPct: 50,
  });
  assert.equal(computeBoundingBoxPercent([0, 0, 0, 0], 1920, 1080), null);
  assert.equal(formatSimilarityPercent(0.946), '94.6%');
  assert.equal(formatSimilarityPercent(null), '-');
  assert.equal(extractTimeHhMmSs('2026-12-18T07:05:12'), '07:05:12');
});

test('extractJpegFramesFromBuffer parses split, multi-frame, noisy chunks, and protects against overflow', () => {
  const frame1 = new Uint8Array([0xff, 0xd8, 0x01, 0x02, 0xff, 0xd9]);
  const frame2 = new Uint8Array([0xff, 0xd8, 0xaa, 0xbb, 0xcc, 0xff, 0xd9]);
  const header = new TextEncoder().encode('--ffmpegframe\r\nContent-Type: image/jpeg\r\n\r\n');

  // Split marker SOI across two chunks
  const partA = new Uint8Array([...header, 0xff]);
  const partB = new Uint8Array([0xd8, 0x01, 0x02, 0xff, 0xd9, 0x0d, 0x0a, ...frame2]);
  const r1 = extractJpegFramesFromBuffer(new Uint8Array(0), partA);
  assert.equal(r1.frames.length, 0);
  assert.equal(r1.remainder.length, 1);

  const r2 = extractJpegFramesFromBuffer(r1.remainder, partB);
  assert.equal(r2.frames.length, 2);
  assert.deepEqual(r2.frames[0], frame1);
  assert.deepEqual(r2.frames[1], frame2);
  assert.equal(r2.remainder.length, 0);

  // Overflow guard resets buffer instead of growing unbounded
  const huge = new Uint8Array(20);
  const ovf = extractJpegFramesFromBuffer(new Uint8Array(0), huge, 10);
  assert.equal(ovf.frames.length, 0);
  assert.equal(ovf.remainder.length, 0);
});

test('computeStreamRetryDelayMs reconnects immediately after clean EOF and backs off on errors', () => {
  assert.equal(computeStreamRetryDelayMs({ gotFrameInSession: true, consecutiveFailures: 0 }), 300);
  assert.equal(computeStreamRetryDelayMs({ gotFrameInSession: false, consecutiveFailures: 0 }), 1000);
  assert.equal(computeStreamRetryDelayMs({ gotFrameInSession: false, consecutiveFailures: 1 }), 1600);
  assert.equal(computeStreamRetryDelayMs({ gotFrameInSession: false, consecutiveFailures: 10 }), 5000);
});

test('mergeDisplayMatches and mergeDisplayCaptures deduplicate live WS vs SQLite entries and sort overnight properly', () => {
  const wsItem: DisplayMatchItem = {
    key: 'live-1-7-00:05:10',
    detection_id: 'DET-7',
    camera_id: 1,
    gate_id: 1,
    student_id: 7,
    nama: 'Budi',
    nickname: 'Budi',
    nisn: '123',
    kelas: 'XI RPL 1',
    tipe: 'MASUK',
    status: 'HADIR',
    similarity: 0.91,
    confidence: 0.91,
    snapshot_path: null,
    foto_ref: null,
    timestamp: '2026-12-21T00:05:10',
    verified: true,
  };
  const dbSame: DisplayMatchItem = {
    ...wsItem,
    key: 'log-99',
    id: 99,
    snapshot_path: '/data/snapshots/budi.jpg',
    timestamp: '2026-12-21 00:05:10',
  };
  const prevDay: DisplayMatchItem = {
    ...wsItem,
    key: 'log-80',
    id: 80,
    student_id: 8,
    nama: 'Sari',
    timestamp: '2026-12-20 23:59:50',
  };

  const merged = mergeDisplayMatches([wsItem], [dbSame, prevDay], 10);
  assert.equal(merged.length, 2);
  assert.equal(merged[0].student_id, 7);
  assert.equal(merged[0].snapshot_path, '/data/snapshots/budi.jpg');
  assert.equal(merged[1].student_id, 8);

  const capMerged = mergeDisplayCaptures(
    [
      {
        id: 'cap-live-1',
        camera_id: 1,
        student_id: 7,
        nama: 'Budi',
        kelas: 'XI RPL 1',
        status: 'HADIR',
        similarity: 0.9,
        snapshot_path: null,
        timestamp: '2026-12-21T00:05:10',
        anonymous: false,
      },
    ],
    [
      {
        id: 'match-99',
        camera_id: 1,
        student_id: 7,
        nama: 'Budi',
        kelas: 'XI RPL 1',
        status: 'HADIR',
        similarity: 0.92,
        snapshot_path: '/data/snapshots/budi.jpg',
        timestamp: '2026-12-21 00:05:10',
        anonymous: false,
      },
    ],
    20
  );
  assert.equal(capMerged.length, 1);
  assert.equal(capMerged[0].snapshot_path, '/data/snapshots/budi.jpg');
  assert.match(getJakartaDateKey(new Date('2026-12-20T18:00:00Z')), /^\d{4}-\d{2}-\d{2}$/);
  assert.equal(getJakartaDateKey(new Date('2026-12-20T18:00:00Z')), '2026-12-21');
});

