import type {
  FaceRejectionLogEntry,
  FaceRejectionReasonSummary,
  FaceRejectionStage,
  FaceRejectionStageSummary,
} from '../types';

export const FACE_REJECTION_LOG_CAP = 1000;

export interface FaceRejectionFilterOptions {
  stage?: 'ALL' | FaceRejectionStage;
  cameraId?: 'ALL' | number;
  reasonCode?: 'ALL' | string;
  search?: string;
}

export interface RejectionCauseBreakdown {
  total: number;
  byStage: FaceRejectionStageSummary[];
  byReason: FaceRejectionReasonSummary[];
  dominantReason: FaceRejectionReasonSummary | null;
  detectionAndGateCount: number;
  detectionAndGateRatio: number;
  matchingAndVotingCount: number;
  matchingAndVotingRatio: number;
}

export const STAGE_LABELS: Record<FaceRejectionStage, string> = {
  DETECTION: 'Deteksi Wajah',
  SNAPSHOT_GATE: 'Snapshot Gate',
  MATCHING: 'Pencocokan 1:N',
  VOTING: 'Multi-Frame Voting',
};

export const PASS_MODE_LABELS: Record<string, string> = {
  FULL_FRAME_640: 'Full-Frame 640',
  ROI_320: 'ROI 320px',
  STATIC_IMAGE: 'Foto Statis',
  BACKEND: 'Backend Gate',
};

export const REASON_TUNING_HINTS: Record<string, string> = {
  low_confidence: 'Deteksi di bawah threshold_confidence. Cek pencahayaan gerbang atau turunkan threshold_confidence.',
  face_size_too_small: 'Wajah terlalu jauh/kecil (< min_face_size). Dekatkan kamera atau turunkan min_face_size_tracking_px.',
  face_size_too_large: 'Wajah terlalu dekat (> max_face_size). Naikkan max_face_size_px jika siswa lewat sangat dekat lensa.',
  face_aspect_invalid: 'Rasio lebar/tinggi bbox tidak proporsional (wajah terpotong tepi frame/ROI).',
  dark_face: 'Area wajah terlalu gelap/kontras rata. Tambah lampu gerbang atau aktifkan WDR kamera.',
  landmark_failed: '5 landmark (mata/hidung/mulut) tidak lengkap atau tidak anatomis. Biasanya wajah tertutup masker/tangan/blur berat.',
  pose_exceeded: 'Sudut yaw/pitch melebihi batas tracking. Arahkan posisi kamera lebih frontal ke jalur siswa.',
  too_blurry: 'Ketajaman Laplacian di bawah batas minimum. Cek shutter speed DVR atau turunkan blur_threshold.',
  bbox_implausible: 'Posisi/proporsi bbox di luar area wajar frame (tepi ekstrem atau bukan wajah penuh).',
  full_frame_not_allowed_for_snapshot: 'Hasil full-frame 640 hanya untuk discovery tracklet, bukan untuk snapshot.',
  snapshot_face_h_too_small: 'Tinggi wajah dari ROI pass < min_face_size_snapshot_px (110 px). Siswa masih terlalu jauh untuk snapshot.',
  snapshot_ioi_too_small: 'Jarak antar-mata (IOI) < ioi_min_px (30 px). Resolusi detail mata belum cukup untuk enrollment.',
  snapshot_quality_too_low: 'Skor kualitas gabungan < min_snapshot_quality (0.75). Cek blur, pose, atau bobot kualitas.',
  snapshot_blur_below_min: 'Laplacian variance belum lolos batas snapshot gate (blur_threshold). Tunggu frame lebih tajam di Best-of-N.',
  snapshot_pose_exceeded: 'Sudut yaw/pitch/roll melewati batas Snapshot Gate (25°/20°/15°).',
  adaptive_quality_too_low: 'Skor kualitas kandidat terlalu rendah (< 0.50) untuk pencocokan ArcFace 1:N yang aman.',
  match_below_threshold: 'Skor cosine tertinggi masih di bawah threshold pengenalan efektif. Perbarui foto profil siswa atau tinjau threshold_recognition.',
  match_ambiguous_margin: 'Selisih skor Top-1 dan Top-2 terlalu rapat (< match_margin_min). Berisiko tertukar dengan siswa lain.',
  vote_similarity_too_low: 'Skor kecocokan lolos threshold pengenalan tetapi di bawah vote_threshold untuk konfirmasi suara.',
  vote_insufficient_on_exit: 'Tracklet keluar frame sebelum mengumpulkan 2 suara dari frame berbeda dalam vote_window_sec.',
  compare_below_threshold: 'Perbandingan dua foto menghasilkan cosine similarity di bawah threshold_recognition.',
  backend_snapshot_quality_too_low: 'Snapshot ditolak oleh gate kualitas backend sebelum pembentukan/update klaster anonim.',
};

export function clampRejectionLogs(
  logs: readonly FaceRejectionLogEntry[],
  cap = FACE_REJECTION_LOG_CAP
): FaceRejectionLogEntry[] {
  const safeCap = Math.max(1, Math.min(FACE_REJECTION_LOG_CAP, Math.floor(cap)));
  const sorted = [...logs].sort((a, b) => {
    if (b.id !== a.id) return b.id - a.id;
    return b.created_at.localeCompare(a.created_at);
  });
  return sorted.slice(0, safeCap);
}

export function formatNumericValue(value: number, unit: string): string {
  if (!Number.isFinite(value)) return '-';
  if (unit === 'score' || unit === 'cos' || unit === 'ratio') {
    return value.toFixed(3);
  }
  if (unit === 'px' || unit === 'votes' || unit === 'pts') {
    return Number.isInteger(value) ? String(value) : value.toFixed(1);
  }
  if (unit === '°' || unit === 'deg') {
    return `${value.toFixed(1)}°`;
  }
  return value.toFixed(1);
}

export function formatMeasuredVsThreshold(entry: Pick<
  FaceRejectionLogEntry,
  'measured_value' | 'threshold_value' | 'operator' | 'unit'
>): {
  comparison: string;
  deltaText: string;
} {
  const m = formatNumericValue(entry.measured_value, entry.unit);
  const t = formatNumericValue(entry.threshold_value, entry.unit);
  const unitSuffix = entry.unit && entry.unit !== '°' ? ` ${entry.unit}` : '';
  const opLabel = entry.operator === '<' ? '<' : entry.operator === '>' ? '>' : '≠';
  const diff = entry.measured_value - entry.threshold_value;
  const absFormatted = formatNumericValue(Math.abs(diff), entry.unit);
  const sign = diff >= 0 ? '+' : '-';
  const deltaText =
    entry.operator === '!='
      ? `nilai ${m}${unitSuffix}`
      : `${sign}${absFormatted}${unitSuffix}`;

  return {
    comparison: `${m} ${opLabel} ${t}${unitSuffix}`,
    deltaText,
  };
}

export function filterRejectionLogs(
  logs: readonly FaceRejectionLogEntry[],
  filters: FaceRejectionFilterOptions
): FaceRejectionLogEntry[] {
  const stage = filters.stage ?? 'ALL';
  const cameraId = filters.cameraId ?? 'ALL';
  const reasonCode = filters.reasonCode ?? 'ALL';
  const query = (filters.search ?? '').trim().toLowerCase();

  return logs.filter((item) => {
    if (stage !== 'ALL' && item.stage !== stage) return false;
    if (cameraId !== 'ALL' && item.camera_id !== cameraId) return false;
    if (reasonCode !== 'ALL' && item.reason_code !== reasonCode) return false;
    if (query.length > 0) {
      const hay = [
        item.created_at,
        item.camera_name,
        item.stage,
        item.pass_mode,
        item.reason_code,
        item.reason_label,
        item.detail_text,
        JSON.stringify(item.metrics ?? {}),
      ]
        .join(' ')
        .toLowerCase();
      if (!hay.includes(query)) return false;
    }
    return true;
  });
}

export function summarizeRejectionCauses(
  logs: readonly FaceRejectionLogEntry[]
): RejectionCauseBreakdown {
  const total = logs.length;
  const stageCounts = new Map<FaceRejectionStage, number>([
    ['DETECTION', 0],
    ['SNAPSHOT_GATE', 0],
    ['MATCHING', 0],
    ['VOTING', 0],
  ]);

  const reasonAcc = new Map<
    string,
    {
      reason_code: string;
      reason_label: string;
      stage: FaceRejectionStage;
      count: number;
      sumMeasured: number;
      sumThreshold: number;
      unit: string;
    }
  >();

  for (const item of logs) {
    stageCounts.set(item.stage, (stageCounts.get(item.stage) ?? 0) + 1);
    const prev = reasonAcc.get(item.reason_code);
    if (prev) {
      prev.count += 1;
      prev.sumMeasured += Number.isFinite(item.measured_value) ? item.measured_value : 0;
      prev.sumThreshold += Number.isFinite(item.threshold_value) ? item.threshold_value : 0;
    } else {
      reasonAcc.set(item.reason_code, {
        reason_code: item.reason_code,
        reason_label: item.reason_label,
        stage: item.stage,
        count: 1,
        sumMeasured: Number.isFinite(item.measured_value) ? item.measured_value : 0,
        sumThreshold: Number.isFinite(item.threshold_value) ? item.threshold_value : 0,
        unit: item.unit,
      });
    }
  }

  const byStage: FaceRejectionStageSummary[] = (
    ['DETECTION', 'SNAPSHOT_GATE', 'MATCHING', 'VOTING'] as FaceRejectionStage[]
  ).map((stage) => {
    const count = stageCounts.get(stage) ?? 0;
    return {
      stage,
      count,
      ratio: total > 0 ? count / total : 0,
    };
  });

  const byReason: FaceRejectionReasonSummary[] = Array.from(reasonAcc.values())
    .map((r) => ({
      reason_code: r.reason_code,
      reason_label: r.reason_label,
      stage: r.stage,
      count: r.count,
      ratio: total > 0 ? r.count / total : 0,
      avg_measured: r.count > 0 ? r.sumMeasured / r.count : 0,
      avg_threshold: r.count > 0 ? r.sumThreshold / r.count : 0,
      unit: r.unit,
    }))
    .sort((a, b) => {
      if (b.count !== a.count) return b.count - a.count;
      return a.reason_code.localeCompare(b.reason_code);
    });

  const detectionAndGateCount =
    (stageCounts.get('DETECTION') ?? 0) + (stageCounts.get('SNAPSHOT_GATE') ?? 0);
  const matchingAndVotingCount =
    (stageCounts.get('MATCHING') ?? 0) + (stageCounts.get('VOTING') ?? 0);

  return {
    total,
    byStage,
    byReason,
    dominantReason: byReason[0] ?? null,
    detectionAndGateCount,
    detectionAndGateRatio: total > 0 ? detectionAndGateCount / total : 0,
    matchingAndVotingCount,
    matchingAndVotingRatio: total > 0 ? matchingAndVotingCount / total : 0,
  };
}

export function getThresholdTuningHint(reasonCode: string): string {
  return (
    REASON_TUNING_HINTS[reasonCode] ??
    'Tinjau parameter deteksi/pencocokan terkait di menu Pengaturan & User.'
  );
}

function csvEscape(val: unknown): string {
  const s = String(val ?? '');
  if (s.includes(',') || s.includes('"') || s.includes('\n') || s.includes('\r')) {
    return `"${s.replace(/"/g, '""')}"`;
  }
  return s;
}

export function buildRejectionLogsCsv(logs: readonly FaceRejectionLogEntry[]): string {
  const header = [
    'ID',
    'Waktu_WIB',
    'Camera_ID',
    'Nama_Kamera',
    'Tahap',
    'Mode_Pass',
    'Kode_Alasan',
    'Alasan_Penolakan',
    'Nilai_Terukur',
    'Operator',
    'Ambang_Batas',
    'Satuan',
    'Detail',
    'Metrik_JSON',
  ];
  const rows = logs.map((l) => [
    l.id,
    l.created_at,
    l.camera_id,
    l.camera_name,
    l.stage,
    l.pass_mode,
    l.reason_code,
    l.reason_label,
    l.measured_value,
    l.operator,
    l.threshold_value,
    l.unit,
    l.detail_text,
    JSON.stringify(l.metrics ?? {}),
  ]);
  return [header, ...rows].map((r) => r.map(csvEscape).join(',')).join('\n');
}
