export type UserRole = 'ADMIN' | 'BK' | 'GURU' | 'DISPLAY';
export type StudentStatus = 'AKTIF' | 'PKL' | 'LULUS' | 'CUTI' | 'IZIN_PANJANG';
export type GateType = 'MASUK' | 'KELUAR' | 'BOTH';
export type AttendanceStatus = 'HADIR' | 'TERLAMBAT' | 'ALPA' | 'TIDAK_KELUAR' | 'IZIN' | 'SAKIT';
export type LogType = 'MASUK' | 'KELUAR' | 'OBSERVASI';
export type ExceptionScope = 'GLOBAL' | 'JURUSAN';
export type ExceptionType = 'LIBUR' | 'PULANG_CEPAT' | 'EKSUKUL' | 'SHIFT_SWAP';
export type ClusterStatus = 'PENDING' | 'READY' | 'NAMED' | 'ARCHIVED';
export type ReviewStatus = 'PENDING' | 'APPROVED' | 'ROLLED_BACK';
export type WaQueueStatus = 'PENDING' | 'SENT' | 'FAILED' | 'PAUSED';
export type WaAccountStatus = 'ACTIVE' | 'WARMUP' | 'PAUSED' | 'BANNED';
export type WaProvider = 'WA_WEB' | 'META_CLOUD' | 'FONNTE' | 'WABLAS';
export type TTSMode = 'AUTO_ADAPTIVE' | 'CHIME_ONLY' | 'FULL_NAME';
export type AcademicTransitionType =
  | 'BARU'
  | 'NAIK_KELAS'
  | 'TINGGAL_KELAS'
  | 'PINDAH_KELAS'
  | 'LULUS'
  | 'TETAP';

export interface User {
  id: number;
  name: string;
  email: string;
  role: UserRole;
  is_active: boolean;
  password_hash?: string;
}

export interface Jurusan {
  id: number;
  kode: string;
  nama: string;
}

export interface Kelas {
  id: number;
  jurusan_id: number;
  tingkat: string;
  nama: string;
  shift: 'PAGI' | 'SIANG' | 'NONE';
}

export interface Student {
  id: number;
  nis: string;
  nisn: string;
  nama: string;
  nickname: string;
  kelas_id: number;
  tanggal_lahir: string;
  status: StudentStatus;
  embedding: number[] | null;
  embedding_quality_score: number;
  embedding_updated_at: string | null;
  foto_ref: string | null;
  wa_ortu: string;
  created_at: string;
}

export interface Gate {
  id: number;
  nama_gerbang: string;
  lokasi: string;
  tipe: GateType;
}

export interface Camera {
  id: number;
  nama_kamera: string;
  gate_id: number;
  rtsp_url: string;
  resolusi: string;
  fps: number;
  aktif: boolean;
  status: 'ONLINE' | 'OFFLINE' | 'ERROR';
  last_error: string | null;
  last_online_at: string | null;
  min_face_size?: number | null;
  max_face_size?: number | null;
  capture_max_width?: number | null;
}

export interface Schedule {
  id: number;
  jurusan_id: number | null;
  hari: number; // 1=Senin .. 7=Minggu
  jam_masuk_mulai: string;
  jam_masuk_selesai: string;
  jam_keluar_mulai: string;
  jam_keluar_selesai: string;
  toleransi_terlambat_menit: number;
}

export interface KelasScheduleOverride {
  id: number;
  kelas_id: number;
  hari: number;
  jam_masuk_mulai: string;
  jam_masuk_selesai: string;
  jam_keluar_mulai: string;
  jam_keluar_selesai: string;
  alasan: string;
}

export interface ScheduleException {
  id: number;
  tanggal: string;
  scope: ExceptionScope;
  ref_id: number | null;
  tipe: ExceptionType;
  catatan: string;
  jam_masuk_override: string | null;
  jam_keluar_override: string | null;
}

export interface AttendanceLog {
  id: number;
  student_id: number;
  gate_id: number;
  camera_id: number;
  timestamp: string;
  tipe: LogType;
  status: 'HADIR' | 'TERLAMBAT';
  is_manual_override: boolean;
  similarity_score?: number;
  snapshot_path?: string | null;
}

export interface DailyAttendance {
  id: number;
  student_id: number;
  tanggal: string;
  jam_masuk: string | null;
  jam_keluar: string | null;
  status: AttendanceStatus;
  manual_override_by: number | null;
  manual_override_at: string | null;
  catatan?: string | null;
}

export interface ClusterHitSnapshot {
  snapshot_path: string;
  quality_score: number;
  similarity: number;
  camera_id: number | null;
  detected_at: string;
  embedding?: number[];
  has_embedding?: boolean;
}

export interface AnonymousCluster {
  id: number;
  centroid: number[];
  hit_count: number;
  distinct_days: number;
  first_seen: string;
  last_seen: string;
  best_snapshot_path: string;
  best_quality_score: number;
  best_embedding: number[];
  hit_snapshots?: ClusterHitSnapshot[];
  status: ClusterStatus;
  named_student_id: number | null;
  last_camera_id: number | null;
}

export interface Visitor {
  id: number;
  nama: string;
  kategori: 'TAMU' | 'STAF';
  snapshot_path: string;
  catatan: string;
  created_at: string;
}

export interface FaceUpdateHistory {
  id: number;
  student_id: number;
  version: number;
  embedding: number[];
  quality_score: number;
  snapshot_path: string;
  created_at: string;
  approved_by: number | null;
  approved_at: string | null;
  is_canonical: boolean;
}

export interface FaceUpdateReview {
  id: number;
  student_id: number;
  month: number;
  year: number;
  candidate_snapshots: Array<{
    history_id: number;
    snapshot_path: string;
    quality_score: number;
    created_at: string;
  }>;
  current_quality: number;
  best_new_quality: number;
  status: ReviewStatus;
  reviewed_by: number | null;
  reviewed_at: string | null;
}

export interface WaQueue {
  id: number;
  student_id: number | null;
  phone: string;
  payload: {
    nama: string;
    kelas: string;
    tanggal: string;
    jam_masuk: string;
    jam_keluar: string;
    status: string;
  };
  status: WaQueueStatus;
  retry_count: number;
  scheduled_at: string;
  sent_at: string | null;
  error_msg: string | null;
}

export interface WaAccount {
  id: number;
  provider: WaProvider;
  label?: string;
  phone_number: string;
  api_key: string;
  status: WaAccountStatus;
  daily_count: number;
  hourly_count: number;
  last_reset_at: string;
  created_at: string;
  qr_connected?: boolean;
  gateway_account_id?: number | null;
  last_error?: string | null;
}

export interface WaTemplate {
  id: number;
  code: string;
  name: string;
  template_text: string;
  is_active: boolean;
}

export interface NotificationItem {
  id: number;
  user_id: number | null;
  role_target: UserRole;
  type: string;
  title: string;
  message: string;
  is_read: boolean;
  created_at: string;
}

export interface GuestAccessLog {
  id: number;
  ip: string;
  timestamp: string;
  success: boolean;
  nisn_attempted: string;
}

export interface SettingsMap {
  school_name: string;
  threshold_confidence: number;
  threshold_recognition: number;
  threshold_clustering: number;
  match_margin_min?: number;
  vote_threshold?: number;
  vote_window_sec?: number;
  adaptive_threshold_enabled?: boolean;
  threshold_high_quality?: number;
  threshold_mid_quality?: number;
  min_face_size: number;
  min_face_size_tracking_px?: number;
  min_face_size_snapshot_px?: number;
  max_face_size?: number;
  blur_threshold?: number;
  max_yaw_deg?: number;
  max_pitch_deg?: number;
  max_roll_deg?: number;
  ioi_min_px?: number;
  debug_detection?: boolean;
  min_snapshot_quality: number;
  capture_max_width: number;
  capture_jpeg_quality: number;
  cluster_ready_hits: number;
  cluster_ready_days: number;
  cluster_sighting_interval_min: number;
  cluster_archive_days: number;
  cluster_delete_days: number;
  weight_confidence: number;
  weight_size: number;
  weight_sharpness: number;
  weight_frontal: number;
  cutoff_keluar: string;
  wa_provider: WaProvider;
  wa_api_key: string;
  wa_phone_number_id: string;
  wa_delay_after_pulang_menit: number;
  wa_auto_dispatch_enabled: boolean;
  tts_mode: TTSMode;
  tts_max_age_sec: number;
  tts_burst_threshold: number;
  face_maintenance_target: number;
  auto_backup_enabled: boolean;
  backup_retention_count: number;
  log_max_mb?: number;
  log_overwrite_on_full?: boolean;
  auto_reembed_enabled?: boolean;
  last_nightly_reembed_date?: string | null;
  last_nightly_reembed_summary?: {
    date: string;
    ran_at: string;
    face_service_online: boolean;
    reembedded_students: number;
    reembedded_cluster_photos: number;
    merged_cluster_pairs: number;
    auto_assigned_students: number;
    duration_ms: number;
  } | null;
  production_mode?: boolean;
}

export interface BackupEntry {
  filename: string;
  bytes: number;
  created_at: string;
}

export interface WorkerCameraStat {
  camera_id: number;
  nama_kamera: string;
  aktif: boolean;
  connected: boolean;
  fps: number;
  target_fps?: number;
  frames_decoded: number;
  raw_faces_seen: number;
  dropped_filter: number;
  faces_detected_total: number;
  matched_dispatched: number;
  anonymous_dispatched: number;
  watchdog_restarts: number;
  last_frame_at: string | null;
  last_face_at: string | null;
  last_detect_at: string | null;
  last_error: string | null;
}

export interface StorageBreakdown {
  sqlite_bytes: number;
  wal_bytes: number;
  snapshots_bytes: number;
  backups_bytes: number;
  tts_cache_bytes: number;
  logs_bytes: number;
  db_logs_bytes?: number;
  log_total_bytes?: number;
  log_limit_bytes?: number;
  log_usage_pct?: number;
  log_overwrite_on_full?: boolean;
  log_paused_full?: boolean;
  trash_bytes?: number;
  other_bytes: number;
  total_bytes: number;
  limit_bytes?: number;
  usage_pct?: number;
  disk_alert_80?: boolean;
  snapshots_paused_90?: boolean;
  rows: {
    attendance_logs: number;
    wa_queue: number;
    notifications: number;
    guest_access_logs: number;
    auth_sessions: number;
    face_rejection_logs?: number;
    detection_stats?: number;
  };
}

export interface DetectionStatsWindow {
  id?: number;
  camera_id: number;
  camera_name?: string;
  window_start: string;
  window_end: string;
  total_raw: number;
  dropped_confidence: number;
  dropped_landmark: number;
  dropped_size: number;
  dropped_blur: number;
  dropped_pose: number;
  passed_embedding: number;
  drop_ratio: number;
  bad_quality_alert: boolean;
}

export interface DebugDetectionFileEntry {
  filename: string;
  camera_id: number | null;
  url: string;
  bytes: number;
  created_at: string;
}

export interface WorkerStatusResponse {
  app_version?: string;
  engine: 'MEDIAPIPE_ARCFACE_RUST' | 'INSIGHTFACE_PYTHON' | 'IDLE';
  detector_name?: string | null;
  detector_runtime?: string | null;
  node_env: string;
  timezone: string;
  server_time_wib: string;
  production_mode: boolean;
  model_loaded: boolean;
  expected_embedding_dims: number;
  capture_max_width?: number;
  capture_jpeg_quality?: number;
  active_workers: number;
  indexed_students?: number;
  face_backend_url?: string | null;
  face_backend_error?: string | null;
  storage_breakdown?: StorageBreakdown;
  detection_stats?: DetectionStatsWindow[];
  automation?: {
    daily_scheduler_active: boolean;
    wa_worker_active: boolean;
    auto_backup_enabled: boolean;
    auto_update_enabled: boolean;
    python_gallery_synced?: boolean;
  };
  cameras: WorkerCameraStat[];
}

export interface AppDatabase {
  users: User[];
  jurusans: Jurusan[];
  kelas: Kelas[];
  students: Student[];
  gates: Gate[];
  cameras: Camera[];
  schedules: Schedule[];
  kelas_overrides: KelasScheduleOverride[];
  schedule_exceptions: ScheduleException[];
  attendance_logs: AttendanceLog[];
  daily_attendance: DailyAttendance[];
  anonymous_clusters: AnonymousCluster[];
  visitors: Visitor[];
  face_update_history: FaceUpdateHistory[];
  face_update_reviews: FaceUpdateReview[];
  wa_queue: WaQueue[];
  wa_accounts: WaAccount[];
  wa_templates: WaTemplate[];
  notifications: NotificationItem[];
  guest_access_logs: GuestAccessLog[];
  settings: SettingsMap;
  storage_bytes_simulated: number;
}

export type FaceRejectionStage = 'DETECTION' | 'SNAPSHOT_GATE' | 'MATCHING' | 'VOTING';
export type FaceRejectionPassMode = 'FULL_FRAME_640' | 'ROI_320' | 'STATIC_IMAGE' | 'BACKEND';

export interface FaceRejectionLogEntry {
  id: number;
  created_at: string;
  camera_id: number;
  camera_name: string;
  stage: FaceRejectionStage;
  pass_mode: FaceRejectionPassMode;
  reason_code: string;
  reason_label: string;
  measured_value: number;
  threshold_value: number;
  operator: '<' | '>' | '!=';
  unit: string;
  metrics: Record<string, number | string | boolean | null>;
  detail_text: string;
}

export interface FaceRejectionReasonSummary {
  reason_code: string;
  reason_label: string;
  stage: FaceRejectionStage;
  count: number;
  ratio: number;
  avg_measured: number;
  avg_threshold: number;
  unit: string;
}

export interface FaceRejectionStageSummary {
  stage: FaceRejectionStage;
  count: number;
  ratio: number;
}

export interface FaceRejectionLogsResponse {
  ok: boolean;
  cap: number;
  total_stored: number;
  logs: FaceRejectionLogEntry[];
  summary_by_reason: FaceRejectionReasonSummary[];
  summary_by_stage: FaceRejectionStageSummary[];
  cameras: Array<{ id: number; nama_kamera: string }>;
}

export type SasApiScope =
  | 'attendance:read'
  | 'attendance:write'
  | 'students:read'
  | 'students:sync'
  | 'face:match';

export interface SasApiKey {
  id: number;
  app_name: string;
  label: string;
  key_prefix: string;
  scopes: string[];
  is_active: boolean;
  expires_at: string | null;
  last_used_at: string | null;
  last_used_ip: string | null;
  request_count: number;
  created_by: number | null;
  created_at: string;
}

export type SasPullAuthType = 'NONE' | 'BEARER' | 'X_API_KEY';

export interface SasLmsConfig {
  enabled: boolean;
  webhook_url: string;
  auto_push_attendance: boolean;
  auto_push_students: boolean;
  has_webhook_secret: boolean;
  webhook_secret_masked: string;
  auto_sync_students_enabled: boolean;
  lms_students_pull_url: string;
  lms_pull_auth_type: SasPullAuthType;
  has_lms_pull_token: boolean;
  lms_pull_token_masked: string;
  auto_sync_interval_minutes: number;
  auto_sync_update_existing: boolean;
  auto_sync_create_missing_classes: boolean;
  last_auto_sync_at: string | null;
  last_auto_sync_status: string | null;
  last_auto_sync_summary: string | null;
  updated_at: string | null;
}

export interface SasStudentMapping {
  id: number;
  provider: string;
  student_id: number;
  nis: string;
  nisn: string;
  nama: string;
  kelas: string;
  external_id: string;
  external_nisn: string;
  external_nis: string;
  external_nama: string;
  external_kelas: string;
  match_method: string;
  match_confidence: number;
  synced_at: string;
}

export interface SasIntegrationLog {
  id: number;
  provider: string;
  direction: string;
  action: string;
  status: string;
  summary: Record<string, unknown>;
  http_status: number | null;
  error_msg: string | null;
  created_at: string;
}

export interface SasLmsOverviewResponse {
  ok: boolean;
  provider: string;
  config: SasLmsConfig;
  api_keys: SasApiKey[];
  mappings: SasStudentMapping[];
  logs: SasIntegrationLog[];
  stats: {
    total_students: number;
    embedded_students: number;
    mapped_students: number;
    active_keys: number;
  };
}

export interface SasMatchCandidateInput {
  externalId?: string;
  nis?: string;
  nisn?: string;
  nama?: string;
  kelas?: string;
  tanggalLahir?: string;
  waOrtu?: string;
}

export interface SasMatchPreviewResultItem {
  external_id: string | null;
  matched: boolean;
  match_method: string;
  confidence: number;
  mapping_saved: boolean;
  input?: {
    nisn?: string;
    nis?: string;
    nama?: string;
    kelas?: string;
  };
  student: {
    student_id: number;
    nis: string;
    nisn: string;
    nama: string;
    kelas: string;
    status: string;
    has_face_embedding: boolean;
  } | null;
}

export interface SasMatchPreviewResponse {
  ok: boolean;
  provider: string;
  total: number;
  matched: number;
  unmatched: number;
  saved_mappings: number;
  matches: SasMatchPreviewResultItem[];
}

export interface DisplayCameraOption {
  id: number;
  nama_kamera: string;
  gate_id: number;
  gate_nama: string;
  gate_lokasi: string;
  gate_tipe: GateType;
  resolusi: string;
  fps: number;
  aktif: boolean;
  status: 'ONLINE' | 'OFFLINE' | 'ERROR';
  last_online_at: string | null;
  capture_max_width?: number | null;
}

export interface DisplayFaceBox {
  bbox: [number, number, number, number];
  frameWidth: number;
  frameHeight: number;
  label: string;
  matchPct: string;
  anonymous: boolean;
  detectedAtMs: number;
}

export interface DisplayMatchItem {
  key: string;
  id?: number;
  detection_id: string;
  camera_id: number;
  gate_id: number;
  student_id: number;
  nama: string;
  nickname: string;
  nisn: string;
  kelas: string;
  tipe: 'MASUK' | 'KELUAR' | 'OBSERVASI' | string;
  status: 'HADIR' | 'TERLAMBAT' | string;
  similarity: number | null;
  confidence: number | null;
  snapshot_path: string | null;
  foto_ref: string | null;
  timestamp: string;
  verified: boolean;
}

export interface DisplayCaptureItem {
  id: string;
  camera_id: number;
  student_id: number | null;
  nama: string;
  kelas: string;
  status: string;
  similarity: number | null;
  snapshot_path: string | null;
  timestamp: string;
  anonymous: boolean;
}

export interface DisplayStats {
  date: string;
  hadir_total: number;
  terlambat_total: number;
  camera_entered_count: number;
  camera_hadir_count: number;
  camera_terlambat_count: number;
  avg_similarity: number | null;
}

export interface DisplayStateResponse {
  ok: boolean;
  school_name: string;
  production_mode: boolean;
  demo_student_id: number | null;
  tts_mode: TTSMode;
  camera: {
    id: number;
    nama_kamera: string;
    gate_id: number;
    resolusi: string;
    fps: number;
    aktif: boolean;
    status: 'ONLINE' | 'OFFLINE' | 'ERROR';
    last_online_at: string | null;
    capture_max_width?: number | null;
  };
  gate: Gate | null;
  stats: DisplayStats;
  recent_matches: Array<{
    id: number;
    camera_id: number;
    gate_id: number;
    student_id: number;
    nama: string;
    nickname: string;
    nisn: string;
    kelas: string;
    tipe: string;
    status: string;
    similarity: number | null;
    confidence: number | null;
    snapshot_path: string | null;
    foto_ref: string | null;
    timestamp: string;
  }>;
  recent_captures: DisplayCaptureItem[];
}
