import test from 'node:test';
import assert from 'node:assert/strict';
import {
  FACE_REJECTION_LOG_CAP,
  buildRejectionLogsCsv,
  clampRejectionLogs,
  filterRejectionLogs,
  formatMeasuredVsThreshold,
  getThresholdTuningHint,
  summarizeRejectionCauses,
} from './faceRejectionLog.ts';
import type { FaceRejectionLogEntry } from '../types.ts';

function makeEntry(
  id: number,
  overrides: Partial<FaceRejectionLogEntry> = {}
): FaceRejectionLogEntry {
  return {
    id,
    created_at: `2026-12-03 07:${String(id % 60).padStart(2, '0')}:10`,
    camera_id: 1,
    camera_name: 'Gerbang Utama 1',
    stage: 'DETECTION',
    pass_mode: 'ROI_320',
    reason_code: 'too_blurry',
    reason_label: 'Wajah Terlalu Blur',
    measured_value: 62.4,
    threshold_value: 85.0,
    operator: '<',
    unit: 'lap',
    metrics: { conf: 0.78, face_h: 118, blur: 62.4 },
    detail_text: 'Laplacian variance 62.4 < 85.0',
    ...overrides,
  };
}

test('clampRejectionLogs enforces strict 1000-entry newest-first cap', () => {
  const entries: FaceRejectionLogEntry[] = [];
  for (let i = 1; i <= 1250; i++) {
    entries.push(makeEntry(i));
  }
  const clamped = clampRejectionLogs(entries);
  assert.equal(clamped.length, FACE_REJECTION_LOG_CAP);
  assert.equal(clamped[0].id, 1250);
  assert.equal(clamped[clamped.length - 1].id, 251);
});

test('summarizeRejectionCauses computes exact stage and reason ratios + averages', () => {
  const logs: FaceRejectionLogEntry[] = [
    makeEntry(1, { stage: 'DETECTION', reason_code: 'too_blurry', measured_value: 60, threshold_value: 85 }),
    makeEntry(2, { stage: 'DETECTION', reason_code: 'too_blurry', measured_value: 70, threshold_value: 85 }),
    makeEntry(3, {
      stage: 'SNAPSHOT_GATE',
      reason_code: 'snapshot_face_h_too_small',
      reason_label: 'Tinggi Wajah < 110px',
      measured_value: 98,
      threshold_value: 110,
      unit: 'px',
    }),
    makeEntry(4, {
      stage: 'MATCHING',
      reason_code: 'match_below_threshold',
      reason_label: 'Similarity Di Bawah Threshold',
      measured_value: 0.54,
      threshold_value: 0.60,
      unit: 'cos',
    }),
    makeEntry(5, {
      stage: 'VOTING',
      reason_code: 'vote_insufficient_on_exit',
      reason_label: 'Vote Belum Cukup Saat Keluar Frame',
      measured_value: 1,
      threshold_value: 2,
      unit: 'votes',
    }),
  ];

  const summary = summarizeRejectionCauses(logs);
  assert.equal(summary.total, 5);
  assert.equal(summary.detectionAndGateCount, 3);
  assert.ok(Math.abs(summary.detectionAndGateRatio - 0.6) < 1e-6);
  assert.equal(summary.matchingAndVotingCount, 2);
  assert.ok(Math.abs(summary.matchingAndVotingRatio - 0.4) < 1e-6);
  assert.equal(summary.dominantReason?.reason_code, 'too_blurry');
  assert.equal(summary.dominantReason?.count, 2);
  assert.ok(Math.abs((summary.dominantReason?.ratio ?? 0) - 0.4) < 1e-6);
  assert.ok(Math.abs((summary.dominantReason?.avg_measured ?? 0) - 65) < 1e-6);
});

test('filterRejectionLogs filters by stage, camera, reason_code, and text query', () => {
  const logs: FaceRejectionLogEntry[] = [
    makeEntry(1, { camera_id: 1, stage: 'DETECTION', reason_code: 'too_blurry' }),
    makeEntry(2, {
      camera_id: 2,
      camera_name: 'Gerbang Selatan',
      stage: 'MATCHING',
      reason_code: 'match_ambiguous_margin',
      reason_label: 'Margin Top-1 & Top-2 Terlalu Rapat',
      measured_value: 0.04,
      threshold_value: 0.09,
      unit: 'cos',
      detail_text: 'top1=0.640 top2=0.600 margin=0.040 < 0.090',
    }),
  ];

  assert.equal(filterRejectionLogs(logs, { stage: 'MATCHING' }).length, 1);
  assert.equal(filterRejectionLogs(logs, { cameraId: 2 }).length, 1);
  assert.equal(filterRejectionLogs(logs, { reasonCode: 'too_blurry' }).length, 1);
  assert.equal(filterRejectionLogs(logs, { search: 'selatan' }).length, 1);
  assert.equal(filterRejectionLogs(logs, { search: '0.040' }).length, 1);
  assert.equal(filterRejectionLogs(logs, { stage: 'VOTING' }).length, 0);
});

test('formatMeasuredVsThreshold formats numeric comparisons and deltas cleanly', () => {
  const blurFmt = formatMeasuredVsThreshold(
    makeEntry(1, { measured_value: 62.4, threshold_value: 85, operator: '<', unit: 'lap' })
  );
  assert.equal(blurFmt.comparison, '62.4 < 85.0 lap');
  assert.equal(blurFmt.deltaText, '-22.6 lap');

  const simFmt = formatMeasuredVsThreshold(
    makeEntry(2, { measured_value: 0.542, threshold_value: 0.6, operator: '<', unit: 'cos' })
  );
  assert.equal(simFmt.comparison, '0.542 < 0.600 cos');
  assert.equal(simFmt.deltaText, '-0.058 cos');

  const poseFmt = formatMeasuredVsThreshold(
    makeEntry(3, { measured_value: 28.5, threshold_value: 25, operator: '>', unit: '°' })
  );
  assert.equal(poseFmt.comparison, '28.5° > 25.0°');
  assert.equal(poseFmt.deltaText, '+3.5°');
});

test('getThresholdTuningHint and buildRejectionLogsCsv produce valid guidance and RFC-4180 CSV', () => {
  assert.match(getThresholdTuningHint('match_ambiguous_margin'), /match_margin_min/i);
  const csv = buildRejectionLogsCsv([
    makeEntry(10, { detail_text: 'blur, sangat rendah "61.2"' }),
  ]);
  const lines = csv.split('\n');
  assert.equal(lines.length, 2);
  assert.match(lines[0], /Nilai_Terukur,Operator,Ambang_Batas/);
  assert.match(lines[1], /"blur, sangat rendah ""61\.2"""/);
});
