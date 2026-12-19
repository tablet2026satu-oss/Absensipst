import test from 'node:test';
import assert from 'node:assert/strict';
import {
  buildDisplayAnnouncementText,
  computeBoundingBoxPercent,
  extractTimeHhMmSs,
  formatSimilarityPercent,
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
