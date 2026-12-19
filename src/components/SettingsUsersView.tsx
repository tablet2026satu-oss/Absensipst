import React, { useEffect, useRef, useState } from 'react';
import { Download, Eye, HardDriveUpload, RefreshCw, ShieldCheck } from 'lucide-react';
import type {
  AppDatabase,
  BackupEntry,
  DebugDetectionFileEntry,
  SettingsMap,
  TTSMode,
  UserRole,
  WorkerStatusResponse,
} from '../types';
import {
  computeCalibratedMinFacePx,
  describeCaptureResolutionMode,
  normalizeCaptureMaxWidth,
  normalizeMaxFaceSize,
  normalizeMinFaceSize,
} from '../lib/attendanceEngine';
import { normalizeLogMaxMb } from '../lib/storageBudget';
import { shouldSyncFormFromServer } from '../lib/uiRefreshGuard';

interface SettingsUsersViewProps {
  db: AppDatabase;
  workerStatus?: WorkerStatusResponse | null;
  onSaveSettings: (patch: Partial<SettingsMap>) => Promise<void>;
  onActivateProduction: (opts: { cleanDemoData: boolean; production_mode: boolean }) => Promise<void>;
  onAddUser: (payload: { name: string; email: string; role: UserRole; password: string }) => Promise<void>;
  onToggleUser: (id: number) => Promise<void>;
  onMarkRead: (id: number) => Promise<void>;
  onChangePassword: (payload: { oldPassword: string; newPassword: string }) => Promise<void>;
  onBackupFinished?: () => Promise<void>;
  onTriggerReembedNow?: () => Promise<void>;
}

export const SettingsUsersView: React.FC<SettingsUsersViewProps> = ({
  db,
  workerStatus,
  onSaveSettings,
  onActivateProduction,
  onAddUser,
  onToggleUser,
  onMarkRead,
  onChangePassword,
  onBackupFinished,
  onTriggerReembedNow,
}) => {
  const [form, setForm] = useState<SettingsMap>(db.settings);
  const [dirtySettings, setDirtySettings] = useState(false);
  const [savingSettings, setSavingSettings] = useState(false);
  const lastSyncedRef = useRef<string>(JSON.stringify(db.settings));
  const [confirmProd, setConfirmProd] = useState(false);
  const [prodBusy, setProdBusy] = useState(false);

  const [uName, setUName] = useState('');
  const [uEmail, setUEmail] = useState('');
  const [uRole, setURole] = useState<UserRole>('BK');
  const [uPassword, setUPassword] = useState('');
  const [oldPwd, setOldPwd] = useState('');
  const [newPwd, setNewPwd] = useState('');

  const [backups, setBackups] = useState<BackupEntry[]>([]);
  const [backupTotalBytes, setBackupTotalBytes] = useState(0);
  const [backupBusy, setBackupBusy] = useState(false);
  const [backupMsg, setBackupMsg] = useState('');
  const [debugFiles, setDebugFiles] = useState<DebugDetectionFileEntry[]>([]);
  const [debugBusy, setDebugBusy] = useState(false);
  const [reembedBusy, setReembedBusy] = useState(false);

  useEffect(() => {
    const nextSerialized = JSON.stringify(db.settings);
    if (
      shouldSyncFormFromServer({
        isDirty: dirtySettings,
        nextSerialized,
        lastSyncedSerialized: lastSyncedRef.current,
      })
    ) {
      lastSyncedRef.current = nextSerialized;
      setForm(db.settings);
    }
  }, [db.settings, dirtySettings]);

  const updateForm = <K extends keyof SettingsMap>(key: K, value: SettingsMap[K]) => {
    setDirtySettings(true);
    setForm((prev) => ({ ...prev, [key]: value }));
  };

  const loadBackups = async () => {
    try {
      const res = await fetch('/api/backups');
      if (!res.ok) return;
      const data = await res.json();
      setBackups(data.backups ?? []);
      setBackupTotalBytes(Number(data.total_bytes ?? 0));
    } catch {
      // ignore network fetch issue
    }
  };

  const loadDebugFiles = async () => {
    setDebugBusy(true);
    try {
      const res = await fetch('/api/debug/detection');
      if (!res.ok) return;
      const data = await res.json();
      setDebugFiles(data.files ?? []);
    } catch {
      // ignore network fetch issue
    } finally {
      setDebugBusy(false);
    }
  };

  useEffect(() => {
    loadBackups();
    loadDebugFiles();
  }, []);

  const handleRunBackup = async () => {
    setBackupBusy(true);
    setBackupMsg('');
    try {
      const res = await fetch('/api/backups/run', { method: 'POST' });
      const data = await res.json();
      if (!res.ok) {
        setBackupMsg(data.error || 'Gagal membuat backup.');
      } else {
        setBackups(data.backups ?? []);
        await loadBackups();
        setBackupMsg(`Backup terkompresi ${data.backup.filename} (${Math.max(1, Math.round(data.backup.bytes / 1024))} KB) berhasil dibuat.`);
      }
    } finally {
      setBackupBusy(false);
    }
  };

  const handleRestoreFile = async (e: React.ChangeEvent<HTMLInputElement>) => {
    const file = e.target.files?.[0];
    if (!file) return;
    setBackupBusy(true);
    setBackupMsg('');
    try {
      const base64 = await new Promise<string>((resolve, reject) => {
        const reader = new FileReader();
        reader.onload = () => resolve(String(reader.result || ''));
        reader.onerror = reject;
        reader.readAsDataURL(file);
      });
      const res = await fetch('/api/backups/restore', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ fileBase64: base64 }),
      });
      const data = await res.json();
      if (!res.ok) {
        setBackupMsg(data.error || 'Gagal restore database.');
      } else {
        setBackupMsg(`Database berhasil di-restore (${data.students} siswa, ${data.users} user).`);
        if (onBackupFinished) await onBackupFinished();
      }
    } finally {
      setBackupBusy(false);
      e.target.value = '';
    }
  };

  const formatBytes = (b: number) => {
    if (b < 1024) return `${b} B`;
    if (b < 1024 * 1024) return `${(b / 1024).toFixed(1)} KB`;
    return `${(b / (1024 * 1024)).toFixed(2)} MB`;
  };

  const isProd = Boolean(db.settings.production_mode);

  return (
    <div className="space-y-6">
      {/* Mode Produksi Sekolah */}
      <section className="bg-white border border-slate-200 rounded-lg p-5 space-y-3">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div>
            <h2 className="text-sm font-semibold text-slate-900 flex items-center gap-2">
              <ShieldCheck className="w-4 h-4 text-emerald-700" />
              Mode Produksi Sekolah
            </h2>
            <p className="text-xs text-slate-500 mt-0.5">
              Mengaktifkan mode produksi akan membersihkan data siswa contoh, log simulasi, dan kamera dummy sambil tetap menyimpan kamera RTSP nyata (<span className="font-mono">rtsp://</span>), gerbang, jurusan, kelas, jadwal, template WhatsApp, serta akun user.
            </p>
          </div>
          <span className={`text-xs font-mono font-semibold px-2.5 py-1 rounded border ${isProd ? 'bg-emerald-50 border-emerald-200 text-emerald-800' : 'bg-amber-50 border-amber-200 text-amber-800'}`}>
            {isProd ? 'PRODUKSI AKTIF' : 'MODE UJI / DEMO'}
          </span>
        </div>

        <div className="flex flex-wrap items-center justify-between gap-3 pt-2 border-t border-slate-100 text-xs">
          <div className="font-mono text-slate-600">
            Engine AI Live: <strong className="text-slate-900">{workerStatus?.engine ?? 'MEMUAT...'}</strong> · Kamera Aktif:{' '}
            <strong className="text-slate-900">{db.cameras.filter((c) => c.aktif).length}</strong> · Siswa Terdaftar:{' '}
            <strong className="text-slate-900">{db.students.length}</strong>
          </div>

          <div className="flex flex-wrap items-center gap-2">
            {!confirmProd ? (
              <button
                type="button"
                disabled={prodBusy}
                onClick={() => setConfirmProd(true)}
                className="px-3.5 py-2 text-xs font-semibold text-white bg-emerald-700 hover:bg-emerald-800 disabled:opacity-50 rounded-md"
              >
                {isProd ? 'Bersihkan Ulang Data Contoh' : 'Aktifkan Mode Produksi & Bersihkan Data Contoh'}
              </button>
            ) : (
              <div className="flex items-center gap-2 bg-amber-50 border border-amber-200 px-3 py-1.5 rounded-md">
                <span className="text-amber-900 font-medium">Yakin hapus data contoh &amp; aktifkan produksi?</span>
                <button
                  type="button"
                  disabled={prodBusy}
                  onClick={async () => {
                    setProdBusy(true);
                    try {
                      await onActivateProduction({ cleanDemoData: true, production_mode: true });
                      setConfirmProd(false);
                    } finally {
                      setProdBusy(false);
                    }
                  }}
                  className="px-2.5 py-1 text-xs font-semibold text-white bg-emerald-700 hover:bg-emerald-800 rounded"
                >
                  {prodBusy ? 'Memproses...' : 'Ya, Aktifkan'}
                </button>
                <button
                  type="button"
                  onClick={() => setConfirmProd(false)}
                  className="px-2 py-1 text-xs text-slate-700 bg-white border border-slate-300 rounded"
                >
                  Batal
                </button>
              </div>
            )}

            {isProd && (
              <button
                type="button"
                disabled={prodBusy}
                onClick={async () => {
                  setProdBusy(true);
                  try {
                    await onActivateProduction({ cleanDemoData: false, production_mode: false });
                  } finally {
                    setProdBusy(false);
                  }
                }}
                className="px-3 py-2 text-xs font-medium text-slate-700 bg-slate-100 hover:bg-slate-200 rounded-md"
              >
                Tampilkan Tombol Simulasi
              </button>
            )}
          </div>
        </div>
      </section>

      <section className="bg-white border border-slate-200 rounded-lg p-5">
        <div className="flex flex-wrap items-center justify-between gap-2 mb-4">
          <h2 className="text-sm font-semibold text-slate-900">Pengaturan Threshold AI, Snapshot Gate, Cluster &amp; Audio Gerbang</h2>
          {dirtySettings && (
            <span className="text-[11px] font-medium text-amber-800 bg-amber-50 border border-amber-200 px-2.5 py-0.5 rounded">
              Ada perubahan belum disimpan
            </span>
          )}
        </div>
        <form
          onSubmit={async (e) => {
            e.preventDefault();
            setSavingSettings(true);
            try {
              const normalizedTrackMin = normalizeMinFaceSize(form.min_face_size_tracking_px ?? form.min_face_size ?? 95);
              const rawMaxFace = form.max_face_size === undefined || form.max_face_size === null ? 320 : Number(form.max_face_size);
              const normalizedMaxFace = normalizeMaxFaceSize(rawMaxFace, normalizedTrackMin);
              const rawSnapMin = Number(form.min_face_size_snapshot_px ?? 110) || 110;
              const normalizedSnapMin = Math.max(normalizedTrackMin, Math.min(1024, Math.round(rawSnapMin)));
              const rawVoteWin = Number(form.vote_window_sec ?? 2.5);
              const normalizedVoteWin = Math.max(
                1,
                Math.min(60, Math.round((Number.isFinite(rawVoteWin) && rawVoteWin > 0 ? rawVoteWin : 2.5) * 10) / 10)
              );
              const normalizedForm: SettingsMap = {
                ...form,
                threshold_confidence: Math.max(0.35, Math.min(0.99, Number(form.threshold_confidence) || 0.58)),
                threshold_recognition: Math.max(0.2, Math.min(0.99, Number(form.threshold_recognition) || 0.60)),
                threshold_clustering: Math.max(0.2, Math.min(0.99, Number(form.threshold_clustering) || 0.60)),
                match_margin_min: Math.max(0.0, Math.min(0.5, Number(form.match_margin_min ?? 0.09))),
                vote_threshold: Math.max(0.3, Math.min(0.95, Number(form.vote_threshold ?? 0.55) || 0.55)),
                vote_window_sec: normalizedVoteWin,
                adaptive_threshold_enabled: form.adaptive_threshold_enabled !== false,
                auto_reembed_enabled: form.auto_reembed_enabled !== false,
                threshold_high_quality: Math.max(0.4, Math.min(0.95, Number(form.threshold_high_quality ?? 0.55) || 0.55)),
                threshold_mid_quality: Math.max(0.4, Math.min(0.99, Number(form.threshold_mid_quality ?? 0.62) || 0.62)),
                face_maintenance_target: Math.max(0.5, Math.min(0.99, Number(form.face_maintenance_target ?? 0.70) || 0.70)),
                blur_threshold: Math.max(10, Math.min(2000, Math.round(Number(form.blur_threshold) || 85))),
                max_yaw_deg: Math.max(5, Math.min(65, Math.round(Number(form.max_yaw_deg) || 25))),
                max_pitch_deg: Math.max(5, Math.min(65, Math.round(Number(form.max_pitch_deg) || 20))),
                max_roll_deg: Math.max(5, Math.min(45, Math.round(Number(form.max_roll_deg ?? 15) || 15))),
                ioi_min_px: Math.max(12, Math.min(200, Math.round(Number(form.ioi_min_px ?? 30) || 30))),
                debug_detection: Boolean(form.debug_detection),
                min_snapshot_quality: Math.max(0.7, Math.min(0.99, Number(form.min_snapshot_quality) || 0.75)),
                min_face_size: normalizedTrackMin,
                min_face_size_tracking_px: normalizedTrackMin,
                min_face_size_snapshot_px: normalizedSnapMin,
                max_face_size: normalizedMaxFace,
                capture_max_width: normalizeCaptureMaxWidth(form.capture_max_width ?? 0),
                capture_jpeg_quality: Math.max(50, Math.min(98, Math.round(Number(form.capture_jpeg_quality) || 92))),
                log_max_mb: normalizeLogMaxMb(form.log_max_mb ?? 1024),
                log_overwrite_on_full: form.log_overwrite_on_full !== false,
              };
              await onSaveSettings(normalizedForm);
              lastSyncedRef.current = JSON.stringify(normalizedForm);
              setForm(normalizedForm);
              setDirtySettings(false);
            } finally {
              setSavingSettings(false);
            }
          }}
          className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-4"
        >
          <div>
            <label htmlFor="set-school-name" className="block text-xs text-slate-600 mb-1">Nama Sekolah</label>
            <input id="set-school-name" value={form.school_name} onChange={(e) => updateForm('school_name', e.target.value)} className="w-full border border-slate-300 rounded px-2.5 py-1.5 text-xs" />
          </div>
          <div>
            <label htmlFor="set-cutoff" className="block text-xs text-slate-600 mb-1">Cutoff TIDAK_KELUAR</label>
            <input id="set-cutoff" type="time" step="1" value={form.cutoff_keluar} onChange={(e) => updateForm('cutoff_keluar', e.target.value)} className="w-full border border-slate-300 rounded px-2.5 py-1.5 text-xs font-mono" />
          </div>
          <div>
            <label htmlFor="tts-mode" className="block text-xs text-slate-600 mb-1">Mode Suara Live Display TV</label>
            <select
              id="tts-mode"
              value={form.tts_mode ?? 'AUTO_ADAPTIVE'}
              onChange={(e) => updateForm('tts_mode', e.target.value as TTSMode)}
              className="w-full border border-slate-300 rounded px-2.5 py-1.5 text-xs bg-white"
            >
              <option value="AUTO_ADAPTIVE">AUTO_ADAPTIVE (Sepi=Nama, Sibuk=Chime Kilat)</option>
              <option value="CHIME_ONLY">CHIME_ONLY (Selalu Nada Bip Instan Tanpa Antre)</option>
              <option value="FULL_NAME">FULL_NAME (Selalu Panggil Nama)</option>
            </select>
          </div>

          <div className="field-group">
            <label htmlFor="set-min-face" className="block text-xs text-slate-600 mb-1">
              Ukuran Wajah Tracking Min (px, Default 95)
            </label>
            <input
              id="set-min-face"
              type="number"
              min="16"
              max="4096"
              value={form.min_face_size_tracking_px ?? form.min_face_size ?? 95}
              onChange={(e) => {
                const next = Number(e.target.value);
                setDirtySettings(true);
                setForm((prev) => ({
                  ...prev,
                  min_face_size: next,
                  min_face_size_tracking_px: next,
                }));
              }}
              className="w-full border border-slate-300 rounded px-2.5 py-1.5 text-xs font-mono"
            />
            <div className="flex flex-wrap gap-1 mt-1.5">
              {[95, 110, 140, 180, 240, 320].map((px) => (
                <button
                  key={`global-min-${px}`}
                  type="button"
                  onClick={() => {
                    setDirtySettings(true);
                    setForm((prev) => ({
                      ...prev,
                      min_face_size: px,
                      min_face_size_tracking_px: px,
                    }));
                  }}
                  className={`px-2 py-0.5 text-[11px] font-mono rounded border ${
                    (form.min_face_size_tracking_px ?? form.min_face_size) === px
                      ? 'bg-emerald-700 text-white border-emerald-700'
                      : 'bg-slate-50 text-slate-700 border-slate-300 hover:bg-slate-100'
                  }`}
                >
                  {px} px
                </button>
              ))}
            </div>
            <div className="text-[11px] text-slate-500 mt-1">
              Default gerbang 1080p: tracking mulai 95 px, gate snapshot ROI minimal 110 px.
            </div>
            {(() => {
              const previewCal = computeCalibratedMinFacePx({
                cameraResolution: '1920x1080',
                globalMinFaceSize: form.min_face_size_tracking_px ?? form.min_face_size ?? 95,
                globalMaxFaceSize: form.max_face_size ?? 320,
                globalCaptureMaxWidth: form.capture_max_width ?? 0,
              });
              return (
                <div className="text-[11px] text-slate-500 font-mono mt-1 tabular-nums">
                  Acuan 1080p: {previewCal.targetCameraPx}
                  {previewCal.targetCameraMaxPx > 0 ? `–${previewCal.targetCameraMaxPx}` : '+'} px ({previewCal.widthPercent}% lebar) → AI efektif{' '}
                  {previewCal.effectiveMinFacePx}
                  {previewCal.effectiveMaxFacePx > 0 ? `–${previewCal.effectiveMaxFacePx}` : '+'} px (@{previewCal.effectiveFrameWidth} px)
                </div>
              );
            })()}
          </div>

          <div className="field-group">
            <label htmlFor="set-capture-width" className="block text-xs text-slate-600 mb-1">
              Resolusi Capture RTSP ({describeCaptureResolutionMode(form.capture_max_width ?? 0)})
            </label>
            {(() => {
              const presets = [0, 640, 960, 1280, 1920, 2560, 3840];
              const curCap = Number(form.capture_max_width ?? 0);
              const isCustom = !presets.includes(curCap);
              return (
                <div className="space-y-1.5">
                  <select
                    id="set-capture-width"
                    value={isCustom ? 'CUSTOM' : String(curCap)}
                    onChange={(e) => {
                      if (e.target.value === 'CUSTOM') {
                        updateForm('capture_max_width', isCustom ? curCap : 1280);
                      } else {
                        updateForm('capture_max_width', Number(e.target.value));
                      }
                    }}
                    className="w-full border border-slate-300 rounded px-2.5 py-1.5 text-xs font-mono bg-white"
                  >
                    <option value="0">Asli Kamera / Native — Tanpa Resize (Default)</option>
                    <option value="1920">1920 px (Full HD 1080p)</option>
                    <option value="2560">2560 px (2K QHD — Jarak Jauh / Tajam)</option>
                    <option value="3840">3840 px (4K UHD)</option>
                    <option value="1280">1280 px (HD 720p)</option>
                    <option value="960">960 px (540p — Hemat Bandwidth)</option>
                    <option value="640">640 px (360p — Hemat CPU)</option>
                    <option value="CUSTOM">Custom Manual (Isi Pixel Lebar Bebas)</option>
                  </select>
                  {isCustom && (
                    <input
                      aria-label="Lebar Pixel Capture Custom"
                      type="number"
                      min="320"
                      max="7680"
                      step="2"
                      value={curCap}
                      onChange={(e) => updateForm('capture_max_width', Number(e.target.value))}
                      className="w-full border border-slate-300 rounded px-2.5 py-1.5 text-xs font-mono"
                    />
                  )}
                </div>
              );
            })()}
          </div>

          <div className="field-group">
            <label htmlFor="set-capture-jpeg" className="block text-xs text-slate-600 mb-1">Kualitas Foto Snapshot JPEG (%, Default 92)</label>
            <input
              id="set-capture-jpeg"
              type="number"
              min="50"
              max="98"
              value={form.capture_jpeg_quality ?? 92}
              onChange={(e) => updateForm('capture_jpeg_quality', Number(e.target.value))}
              className="w-full border border-slate-300 rounded px-2.5 py-1.5 text-xs font-mono"
            />
          </div>

          <div>
            <label htmlFor="set-thresh-rec" className="block text-xs text-slate-600 mb-1">Kesamaan Wajah 1:N (Default 0.60)</label>
            <input id="set-thresh-rec" type="number" step="0.01" min="0.2" max="0.99" value={form.threshold_recognition ?? 0.60} onChange={(e) => updateForm('threshold_recognition', Number(e.target.value))} className="w-full border border-slate-300 rounded px-2.5 py-1.5 text-xs font-mono" />
          </div>

          <div>
            <label htmlFor="min-snapshot-quality" className="block text-xs text-slate-600 mb-1">Kualitas Snapshot Minimal (Default 0.75)</label>
            <input
              id="min-snapshot-quality"
              type="number"
              step="0.01"
              min="0.70"
              max="0.99"
              value={form.min_snapshot_quality ?? 0.75}
              onChange={(e) => updateForm('min_snapshot_quality', Number(e.target.value))}
              onBlur={() =>
                updateForm('min_snapshot_quality', Math.max(0.7, Math.min(0.99, Number(form.min_snapshot_quality) || 0.75)))
              }
              className="w-full border border-slate-300 rounded px-2.5 py-1.5 text-xs font-mono"
            />
          </div>

          <div className="flex flex-col gap-2 justify-end pb-1">
            <label className="inline-flex items-center gap-2 text-xs text-slate-700 cursor-pointer">
              <input
                type="checkbox"
                checked={form.auto_backup_enabled ?? true}
                onChange={(e) => updateForm('auto_backup_enabled', e.target.checked)}
              />
              Aktifkan Auto-Backup Harian (.sqlite.gz)
            </label>
            <label htmlFor="set-auto-reembed" className="inline-flex items-center gap-2 text-xs text-slate-700 cursor-pointer">
              <input
                id="set-auto-reembed"
                type="checkbox"
                checked={form.auto_reembed_enabled !== false}
                onChange={(e) => updateForm('auto_reembed_enabled', e.target.checked)}
              />
              Auto Re-Embedding &amp; Gabung Wajah Terpisah (00:00 WIB)
            </label>
          </div>

          <div className="field-group">
            <label htmlFor="set-log-max-mb" className="block text-xs text-slate-600 mb-1">
              Kuota Maks Data Log (MB, Default 1024 = 1 GB)
            </label>
            <input
              id="set-log-max-mb"
              type="number"
              min="128"
              max="10240"
              step="64"
              value={form.log_max_mb ?? 1024}
              onChange={(e) => updateForm('log_max_mb', Number(e.target.value))}
              className="w-full border border-slate-300 rounded px-2.5 py-1.5 text-xs font-mono"
            />
            <div className="text-[11px] text-slate-500 mt-1">
              Mencakup file log layanan (<span className="font-mono">DATA_DIR/logs/</span>) + tabel log SQLite (default 1024 MB / 1 GB).
            </div>
          </div>

          <div className="sm:col-span-2 flex flex-col justify-end pb-1">
            <label htmlFor="set-log-overwrite" className="inline-flex items-center gap-2 text-xs text-slate-700 cursor-pointer font-medium">
              <input
                id="set-log-overwrite"
                type="checkbox"
                checked={form.log_overwrite_on_full !== false}
                onChange={(e) => updateForm('log_overwrite_on_full', e.target.checked)}
              />
              Timpah Log Lama dengan Log Baru saat penuh ≥ {normalizeLogMaxMb(form.log_max_mb)} MB (Auto-Overwrite FIFO)
            </label>
            <div className="text-[11px] text-slate-500 mt-1 ml-5">
              Bila dicentang, saat total log mencapai batas (1 GB) sistem otomatis menimpah/menghapus segmen log &amp; log diagnostik terlama menuju 85%.
            </div>
          </div>

          <details className="sm:col-span-2 lg:col-span-3 border border-slate-200 rounded-md bg-slate-50/70 px-4 py-3">
            <summary className="text-xs font-semibold text-slate-800 cursor-pointer select-none">
              Pengaturan Lanjutan AI, Cluster &amp; Audio (Opsional — Default Sudah Dioptimalkan)
            </summary>
            <div className="mt-4 grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-4">
              <div className="field-group">
                <label htmlFor="set-min-face-snapshot" className="block text-xs text-slate-600 mb-1">
                  Tinggi Wajah Snapshot ROI Min (px, Default 110)
                </label>
                <input
                  id="set-min-face-snapshot"
                  type="number"
                  min="40"
                  max="1024"
                  value={form.min_face_size_snapshot_px ?? 110}
                  onChange={(e) => updateForm('min_face_size_snapshot_px', Number(e.target.value))}
                  className="w-full border border-slate-300 rounded px-2.5 py-1.5 text-xs font-mono bg-white"
                />
                <div className="text-[11px] text-slate-500 mt-1">
                  Diukur khusus dari ROI pass SCRFD 320, bukan full-frame pass.
                </div>
              </div>
              <div className="field-group">
                <label htmlFor="set-max-face" className="block text-xs text-slate-600 mb-1">
                  Bounding Wajah Maksimal Global (px, Default 320)
                </label>
                <input
                  id="set-max-face"
                  type="number"
                  min="0"
                  max="4096"
                  value={form.max_face_size ?? 320}
                  onChange={(e) => updateForm('max_face_size', Number(e.target.value))}
                  className="w-full border border-slate-300 rounded px-2.5 py-1.5 text-xs font-mono bg-white"
                />
                <div className="text-[11px] text-slate-500 mt-1">
                  {(form.max_face_size ?? 320) > 0
                    ? `Hanya proses wajah ${normalizeMinFaceSize(form.min_face_size_tracking_px ?? form.min_face_size)}–${normalizeMaxFaceSize(form.max_face_size ?? 320, form.min_face_size)} px.`
                    : '0 = Bebas (ambil wajah terbesar & terbaik tanpa batas atas).'}
                </div>
              </div>
              <div>
                <label htmlFor="set-ioi-min" className="block text-xs text-slate-600 mb-1">Jarak Antarmata / IOI Snapshot Min (px, Default 30)</label>
                <input
                  id="set-ioi-min"
                  type="number"
                  min="12"
                  max="200"
                  value={form.ioi_min_px ?? 30}
                  onChange={(e) => updateForm('ioi_min_px', Number(e.target.value))}
                  className="w-full border border-slate-300 rounded px-2.5 py-1.5 text-xs font-mono bg-white"
                />
              </div>
              <div>
                <label htmlFor="set-thresh-conf" className="block text-xs text-slate-600 mb-1">Confidence Deteksi Min (Default 0.58)</label>
                <input id="set-thresh-conf" type="number" step="0.01" min="0.35" max="0.99" value={form.threshold_confidence ?? 0.58} onChange={(e) => updateForm('threshold_confidence', Number(e.target.value))} className="w-full border border-slate-300 rounded px-2.5 py-1.5 text-xs font-mono bg-white" />
              </div>
              <div>
                <label htmlFor="set-match-margin" className="block text-xs text-slate-600 mb-1">Margin Top-1 vs Top-2 Min (Default 0.09)</label>
                <input id="set-match-margin" type="number" step="0.01" min="0" max="0.5" value={form.match_margin_min ?? 0.09} onChange={(e) => updateForm('match_margin_min', Number(e.target.value))} className="w-full border border-slate-300 rounded px-2.5 py-1.5 text-xs font-mono bg-white" />
              </div>
              <div>
                <label htmlFor="set-vote-threshold" className="block text-xs text-slate-600 mb-1">Vote Similarity Min Multi-Frame (Default 0.55)</label>
                <input id="set-vote-threshold" type="number" step="0.01" min="0.3" max="0.95" value={form.vote_threshold ?? 0.55} onChange={(e) => updateForm('vote_threshold', Number(e.target.value))} className="w-full border border-slate-300 rounded px-2.5 py-1.5 text-xs font-mono bg-white" />
              </div>
              <div>
                <label htmlFor="set-vote-window" className="block text-xs text-slate-600 mb-1">Jendela Multi-Frame Voting (Detik, Default 2.5)</label>
                <input id="set-vote-window" type="number" step="0.1" min="1" max="60" value={form.vote_window_sec ?? 2.5} onChange={(e) => updateForm('vote_window_sec', Number(e.target.value))} className="w-full border border-slate-300 rounded px-2.5 py-1.5 text-xs font-mono bg-white" />
              </div>
              <div>
                <label htmlFor="set-thresh-high-q" className="block text-xs text-slate-600 mb-1">Threshold Adaptif Tinggi q &ge; 0.85 (Default 0.55)</label>
                <input id="set-thresh-high-q" type="number" step="0.01" min="0.4" max="0.95" value={form.threshold_high_quality ?? 0.55} onChange={(e) => updateForm('threshold_high_quality', Number(e.target.value))} className="w-full border border-slate-300 rounded px-2.5 py-1.5 text-xs font-mono bg-white" />
              </div>
              <div>
                <label htmlFor="set-thresh-mid-q" className="block text-xs text-slate-600 mb-1">Threshold Adaptif Sedang 0.70–0.85 (Default 0.62)</label>
                <input id="set-thresh-mid-q" type="number" step="0.01" min="0.4" max="0.99" value={form.threshold_mid_quality ?? 0.62} onChange={(e) => updateForm('threshold_mid_quality', Number(e.target.value))} className="w-full border border-slate-300 rounded px-2.5 py-1.5 text-xs font-mono bg-white" />
              </div>
              <div>
                <label htmlFor="set-thresh-clust" className="block text-xs text-slate-600 mb-1">Threshold Clustering Anonim (Default 0.60)</label>
                <input id="set-thresh-clust" type="number" step="0.01" min="0.2" max="0.99" value={form.threshold_clustering ?? 0.60} onChange={(e) => updateForm('threshold_clustering', Number(e.target.value))} className="w-full border border-slate-300 rounded px-2.5 py-1.5 text-xs font-mono bg-white" />
              </div>
              <div>
                <label htmlFor="face-maint-target" className="block text-xs text-slate-600 mb-1">Target Maintenance Wajah (Default 0.70)</label>
                <input
                  id="face-maint-target"
                  type="number"
                  step="0.01"
                  min="0.5"
                  max="0.99"
                  value={form.face_maintenance_target ?? 0.70}
                  onChange={(e) => updateForm('face_maintenance_target', Number(e.target.value))}
                  className="w-full border border-slate-300 rounded px-2.5 py-1.5 text-xs font-mono bg-white"
                />
              </div>
              <div>
                <label htmlFor="set-blur-threshold" className="block text-xs text-slate-600 mb-1">Blur Threshold Laplacian Min (Default 85)</label>
                <input
                  id="set-blur-threshold"
                  type="number"
                  min="10"
                  max="2000"
                  value={form.blur_threshold ?? 85}
                  onChange={(e) => updateForm('blur_threshold', Number(e.target.value))}
                  className="w-full border border-slate-300 rounded px-2.5 py-1.5 text-xs font-mono bg-white"
                />
              </div>
              <div>
                <label htmlFor="set-max-yaw" className="block text-xs text-slate-600 mb-1">Batas Pose Yaw Maksimal (°) (Default 25)</label>
                <input
                  id="set-max-yaw"
                  type="number"
                  min="5"
                  max="65"
                  value={form.max_yaw_deg ?? 25}
                  onChange={(e) => updateForm('max_yaw_deg', Number(e.target.value))}
                  className="w-full border border-slate-300 rounded px-2.5 py-1.5 text-xs font-mono bg-white"
                />
              </div>
              <div>
                <label htmlFor="set-max-pitch" className="block text-xs text-slate-600 mb-1">Batas Pose Pitch Maksimal (°) (Default 20)</label>
                <input
                  id="set-max-pitch"
                  type="number"
                  min="5"
                  max="65"
                  value={form.max_pitch_deg ?? 20}
                  onChange={(e) => updateForm('max_pitch_deg', Number(e.target.value))}
                  className="w-full border border-slate-300 rounded px-2.5 py-1.5 text-xs font-mono bg-white"
                />
              </div>
              <div>
                <label htmlFor="set-max-roll" className="block text-xs text-slate-600 mb-1">Batas Pose Roll Maksimal (°) (Default 15)</label>
                <input
                  id="set-max-roll"
                  type="number"
                  min="5"
                  max="45"
                  value={form.max_roll_deg ?? 15}
                  onChange={(e) => updateForm('max_roll_deg', Number(e.target.value))}
                  className="w-full border border-slate-300 rounded px-2.5 py-1.5 text-xs font-mono bg-white"
                />
              </div>
              <div>
                <label htmlFor="set-ready-hits" className="block text-xs text-slate-600 mb-1">Syarat READY: Min Hit Count (Default 5)</label>
                <input id="set-ready-hits" type="number" value={form.cluster_ready_hits} onChange={(e) => updateForm('cluster_ready_hits', Number(e.target.value))} className="w-full border border-slate-300 rounded px-2.5 py-1.5 text-xs font-mono bg-white" />
              </div>
              <div>
                <label htmlFor="set-ready-days" className="block text-xs text-slate-600 mb-1">Syarat READY: Min Hari Berbeda (Default 2)</label>
                <input id="set-ready-days" type="number" value={form.cluster_ready_days} onChange={(e) => updateForm('cluster_ready_days', Number(e.target.value))} className="w-full border border-slate-300 rounded px-2.5 py-1.5 text-xs font-mono bg-white" />
              </div>
              <div>
                <label htmlFor="set-archive-days" className="block text-xs text-slate-600 mb-1">Auto-Arsip / TTL Anonim (Default 14 / 90 Hari)</label>
                <div className="flex gap-2">
                  <input id="set-archive-days" aria-label="Auto-Arsip Cluster (Hari)" type="number" value={form.cluster_archive_days} onChange={(e) => updateForm('cluster_archive_days', Number(e.target.value))} className="w-full border border-slate-300 rounded px-2.5 py-1.5 text-xs font-mono bg-white" />
                  <input aria-label="TTL Auto-Hapus Cluster Anonim (Hari)" type="number" value={form.cluster_delete_days} onChange={(e) => updateForm('cluster_delete_days', Number(e.target.value))} className="w-full border border-slate-300 rounded px-2.5 py-1.5 text-xs font-mono bg-white" />
                </div>
              </div>
              <div>
                <label htmlFor="tts-max-age" className="block text-xs text-slate-600 mb-1">TTL Kadaluarsa Audio TTS (Detik)</label>
                <input
                  id="tts-max-age"
                  type="number"
                  min={1}
                  max={15}
                  value={form.tts_max_age_sec ?? 3}
                  onChange={(e) => updateForm('tts_max_age_sec', Number(e.target.value))}
                  className="w-full border border-slate-300 rounded px-2.5 py-1.5 text-xs font-mono bg-white"
                />
              </div>
              <div>
                <label htmlFor="tts-burst" className="block text-xs text-slate-600 mb-1">Ambang Jam Sibuk (Siswa / 5 Detik)</label>
                <input
                  id="tts-burst"
                  type="number"
                  min={2}
                  max={20}
                  value={form.tts_burst_threshold ?? 3}
                  onChange={(e) => updateForm('tts_burst_threshold', Number(e.target.value))}
                  className="w-full border border-slate-300 rounded px-2.5 py-1.5 text-xs font-mono bg-white"
                />
              </div>
              <div>
                <label htmlFor="backup-ret" className="block text-xs text-slate-600 mb-1">Retensi Backup Terkompresi (Max File)</label>
                <input
                  id="backup-ret"
                  type="number"
                  min={1}
                  max={5}
                  value={form.backup_retention_count ?? 2}
                  onChange={(e) => updateForm('backup_retention_count', Number(e.target.value))}
                  className="w-full border border-slate-300 rounded px-2.5 py-1.5 text-xs font-mono bg-white"
                />
              </div>
              <div className="sm:col-span-2 lg:col-span-3 flex flex-wrap gap-4 pt-1">
                <label htmlFor="set-adaptive-threshold" className="inline-flex items-center gap-2 text-xs text-slate-700 cursor-pointer">
                  <input
                    id="set-adaptive-threshold"
                    type="checkbox"
                    checked={form.adaptive_threshold_enabled !== false}
                    onChange={(e) => updateForm('adaptive_threshold_enabled', e.target.checked)}
                  />
                  Aktifkan Adaptive Threshold berdasar Quality Score
                </label>
                <label htmlFor="set-debug-detection" className="inline-flex items-center gap-2 text-xs text-slate-700 cursor-pointer">
                  <input
                    id="set-debug-detection"
                    type="checkbox"
                    checked={Boolean(form.debug_detection)}
                    onChange={(e) => updateForm('debug_detection', e.target.checked)}
                  />
                  Debug Detection Visual (1 frame / 30 dtk ke storage/debug/)
                </label>
              </div>
            </div>
          </details>

          <div className="sm:col-span-2 lg:col-span-3 flex flex-wrap items-center justify-between gap-2 pt-2 border-t border-slate-100">
            <span className="text-xs text-slate-500">
              Anti-spoofing &amp; liveness dinonaktifkan sesuai kebijakan gerbang. <strong>Kacamata</strong> didukung otomatis (threshold {Number(form.threshold_recognition ?? 0.6).toFixed(2)}); <strong>masker penutup wajah</strong> ditolak otomatis (<span className="font-mono">DROP:landmark</span>).
            </span>
            <div className="flex items-center gap-2">
              {dirtySettings && (
                <button
                  type="button"
                  onClick={() => {
                    setForm(db.settings);
                    lastSyncedRef.current = JSON.stringify(db.settings);
                    setDirtySettings(false);
                  }}
                  className="px-3 py-2 text-xs font-medium text-slate-700 bg-slate-100 hover:bg-slate-200 rounded-md"
                >
                  Reset
                </button>
              )}
              <button
                type="submit"
                disabled={savingSettings}
                className="px-4 py-2 text-xs font-semibold text-white bg-blue-700 hover:bg-blue-800 disabled:opacity-50 rounded-md"
              >
                {savingSettings ? 'Menyimpan...' : 'Simpan Pengaturan'}
              </button>
            </div>
          </div>
        </form>

        <div className="mt-4 pt-4 border-t border-slate-200 flex flex-wrap items-center justify-between gap-3">
          <div className="text-xs text-slate-600 space-y-0.5">
            <div className="font-semibold text-slate-900">
              Re-Embedding &amp; Rekonsiliasi Wajah Otomatis (00:00 WIB)
            </div>
            <div className="font-mono text-[11px] text-slate-500">
              {db.settings.last_nightly_reembed_summary
                ? `Terakhir: ${db.settings.last_nightly_reembed_summary.ran_at} WIB · ${db.settings.last_nightly_reembed_summary.reembedded_students} siswa & ${db.settings.last_nightly_reembed_summary.reembedded_cluster_photos} foto hit · ${db.settings.last_nightly_reembed_summary.merged_cluster_pairs} klaster digabung · ${db.settings.last_nightly_reembed_summary.auto_assigned_students} ditautkan`
                : 'Belum pernah dijalankan. Sistem menjalankan re-embedding dan penggabungan klaster wajah sama setiap pukul 00:00 WIB.'}
            </div>
          </div>
          {onTriggerReembedNow && (
            <button
              type="button"
              disabled={reembedBusy}
              onClick={async () => {
                setReembedBusy(true);
                try {
                  await onTriggerReembedNow();
                } finally {
                  setReembedBusy(false);
                }
              }}
              className="inline-flex items-center gap-1.5 px-3.5 py-2 text-xs font-semibold text-slate-800 bg-slate-100 hover:bg-slate-200 border border-slate-300 disabled:opacity-50 rounded-md"
            >
              <RefreshCw className={`w-3.5 h-3.5 ${reembedBusy ? 'animate-spin' : ''}`} />
              {reembedBusy ? 'Memproses Re-Embed...' : 'Re-Embed & Gabung Sekarang'}
            </button>
          )}
        </div>
      </section>

      {(Boolean(db.settings.debug_detection) || debugFiles.length > 0) && (
        <section className="bg-white border border-slate-200 rounded-lg p-5 space-y-3">
          <div className="flex flex-wrap items-center justify-between gap-3">
            <div>
              <h2 className="text-sm font-semibold text-slate-900 flex items-center gap-2">
                <Eye className="w-4 h-4 text-blue-700" />
                Snapshot Debug Deteksi (5 Landmark &amp; Quality Gate)
              </h2>
              <p className="text-xs text-slate-500 mt-0.5">
                Kotak <span className="text-emerald-700 font-semibold">Hijau</span> = lolos ke embedding, kotak <span className="text-red-700 font-semibold">Merah</span> = ditolak gate sebelum embedding, titik <span className="text-blue-700 font-semibold">Biru</span> = 5 landmark. Maks 50 PNG per kamera.
              </p>
            </div>
            <button
              type="button"
              disabled={debugBusy}
              onClick={loadDebugFiles}
              className="inline-flex items-center gap-1.5 px-3 py-1.5 text-xs font-medium text-slate-700 bg-slate-100 hover:bg-slate-200 rounded-md"
            >
              <RefreshCw className={`w-3.5 h-3.5 ${debugBusy ? 'animate-spin' : ''}`} />
              Muat Ulang ({debugFiles.length})
            </button>
          </div>
          {debugFiles.length === 0 ? (
            <p className="text-xs text-slate-500">
              Mode Debug aktif. Belum ada snapshot debug tersimpan (tersimpan otomatis maks 1 frame / 30 detik per kamera saat wajah terdeteksi).
            </p>
          ) : (
            <div className="grid grid-cols-2 sm:grid-cols-4 gap-3">
              {debugFiles.slice(0, 8).map((df) => (
                <a
                  key={df.filename}
                  href={df.url}
                  target="_blank"
                  rel="noreferrer"
                  className="block border border-slate-200 rounded overflow-hidden hover:border-blue-400 transition-colors"
                >
                  <img src={df.url} alt={df.filename} className="w-full h-28 object-cover bg-slate-900" loading="lazy" />
                  <div className="px-2 py-1 text-[11px] font-mono text-slate-600 truncate bg-slate-50">
                    {df.filename}
                  </div>
                </a>
              ))}
            </div>
          )}
        </section>
      )}

      {/* Compact Rotating Gzip Backup & Restore */}
      <section className="bg-white border border-slate-200 rounded-lg p-5 space-y-4">
        <div className="flex flex-wrap items-center justify-between gap-4">
          <div>
            <h2 className="text-sm font-semibold text-slate-900">Backup &amp; Restore Database Otomatis (Anti-Penuh Storage)</h2>
            <p className="text-xs text-slate-500 mt-0.5">
              Menggunakan SQLite <span className="font-mono">VACUUM INTO</span> + kompresi Gzip level 9. Maksimal {form.backup_retention_count ?? 2} snapshot terbaru disimpan (total terpakai:{' '}
              <strong className="font-mono text-slate-800">{formatBytes(backupTotalBytes)}</strong> / 150 MB batas backup).
            </p>
          </div>
          <div className="flex flex-wrap items-center gap-2">
            <button
              type="button"
              disabled={backupBusy}
              onClick={handleRunBackup}
              className="inline-flex items-center gap-1.5 px-3.5 py-2 text-xs font-semibold text-white bg-emerald-700 hover:bg-emerald-800 disabled:opacity-50 rounded-md"
            >
              <RefreshCw className={`w-3.5 h-3.5 ${backupBusy ? 'animate-spin' : ''}`} />
              Backup Sekarang
            </button>
            <label className="inline-flex items-center gap-1.5 px-3.5 py-2 text-xs font-semibold text-slate-700 bg-slate-100 hover:bg-slate-200 rounded-md cursor-pointer">
              <HardDriveUpload className="w-3.5 h-3.5" />
              Restore (.sqlite.gz / .sqlite)
              <input type="file" accept=".gz,.sqlite" onChange={handleRestoreFile} className="hidden" />
            </label>
          </div>
        </div>

        {backupMsg && (
          <div className="text-xs font-medium text-emerald-800 bg-emerald-50 border border-emerald-200 rounded px-3 py-2">
            {backupMsg}
          </div>
        )}

        <div tabIndex={0} role="region" aria-label="Daftar Snapshot Backup Database" className="table-wrapper">
          <table className="w-full text-left text-xs">
            <thead>
              <tr className="border-b border-slate-200 text-slate-500">
                <th className="py-2 font-medium">Nama File Backup</th>
                <th className="py-2 font-medium">Waktu Dibuat</th>
                <th className="py-2 font-medium text-right">Ukuran</th>
                <th className="py-2 font-medium text-right">Unduh</th>
              </tr>
            </thead>
            <tbody className="divide-y divide-slate-100">
              {backups.map((b) => (
                <tr key={b.filename}>
                  <td className="py-2 font-mono text-slate-900">{b.filename}</td>
                  <td className="py-2 font-mono text-slate-500">{b.created_at.replace('T', ' ').slice(0, 19)}</td>
                  <td className="py-2 text-right font-mono tabular-nums text-slate-700">{formatBytes(b.bytes)}</td>
                  <td className="py-2 text-right">
                    <a
                      href={`/api/backups/${encodeURIComponent(b.filename)}/download`}
                      className="inline-flex items-center gap-1 text-blue-700 hover:underline font-medium"
                    >
                      <Download className="w-3.5 h-3.5" /> Download
                    </a>
                  </td>
                </tr>
              ))}
              {backups.length === 0 && (
                <tr>
                  <td colSpan={4} className="py-4 text-center text-slate-500">
                    Belum ada snapshot backup. Klik &quot;Backup Sekarang&quot; atau tunggu jadwal auto-backup harian.
                  </td>
                </tr>
              )}
            </tbody>
          </table>
        </div>
      </section>

      <div className="grid grid-cols-1 lg:grid-cols-2 gap-6">
        <section className="bg-white border border-slate-200 rounded-lg p-5 space-y-5">
          <div>
            <h2 className="text-sm font-semibold text-slate-900 mb-3">Manajemen User (Admin / BK / Guru)</h2>
            <form
              onSubmit={async (e) => {
                e.preventDefault();
                await onAddUser({ name: uName, email: uEmail, role: uRole, password: uPassword });
                setUName('');
                setUEmail('');
                setUPassword('');
              }}
              className="grid grid-cols-1 sm:grid-cols-2 gap-2 mb-4"
            >
              <input
                name="name"
                autoComplete="name"
                aria-label="Nama Lengkap User"
                placeholder="Nama Lengkap"
                required
                value={uName}
                onChange={(e) => setUName(e.target.value)}
                className="border border-slate-300 rounded px-2.5 py-1.5 text-xs"
              />
              <input
                name="email"
                type="email"
                autoComplete="email"
                spellCheck={false}
                aria-label="Email User"
                placeholder="Email"
                required
                value={uEmail}
                onChange={(e) => setUEmail(e.target.value)}
                className="border border-slate-300 rounded px-2.5 py-1.5 text-xs"
              />
              <input
                name="new-password"
                type="password"
                autoComplete="new-password"
                aria-label="Password awal user"
                minLength={8}
                required
                placeholder="Password awal (min 8)"
                value={uPassword}
                onChange={(e) => setUPassword(e.target.value)}
                className="border border-slate-300 rounded px-2.5 py-1.5 text-xs font-mono"
              />
              <div className="flex gap-2">
                <select aria-label="Role User" value={uRole} onChange={(e) => setURole(e.target.value as UserRole)} className="border border-slate-300 rounded px-2 py-1.5 text-xs bg-white flex-1">
                  <option value="ADMIN">ADMIN</option>
                  <option value="BK">BK</option>
                  <option value="GURU">GURU</option>
                  <option value="DISPLAY">DISPLAY (Live Display TV)</option>
                </select>
                <button type="submit" className="px-3 py-1.5 text-xs font-semibold text-white bg-blue-700 hover:bg-blue-800 rounded">Tambah</button>
              </div>
            </form>

            <div tabIndex={0} role="region" aria-label="Daftar Akun Pengguna" className="table-wrapper">
              <table className="w-full text-left text-xs">
                <thead>
                  <tr className="border-b border-slate-200 text-slate-500">
                    <th className="py-2 font-medium">Nama &amp; Email</th>
                    <th className="py-2 font-medium">Role</th>
                    <th className="py-2 font-medium text-right">Status</th>
                  </tr>
                </thead>
                <tbody className="divide-y divide-slate-100">
                  {db.users.map((u) => (
                    <tr key={u.id}>
                      <td className="py-2">
                        <div className="font-medium text-slate-900">{u.name}</div>
                        <div className="text-[11px] text-slate-400 font-mono">{u.email}</div>
                      </td>
                      <td className="py-2 font-mono text-slate-700">{u.role}</td>
                      <td className="py-2 text-right">
                        <button
                          type="button"
                          onClick={() => onToggleUser(u.id)}
                          className={`text-xs font-medium hover:underline ${u.is_active ? 'text-emerald-700' : 'text-red-700'}`}
                        >
                          {u.is_active ? 'Aktif (Nonaktifkan)' : 'Nonaktif (Aktifkan)'}
                        </button>
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          </div>

          <hr className="border-slate-200" />
          <div>
            <h3 className="text-xs font-semibold text-slate-900 mb-2">Ganti Password Akun Saya</h3>
            <form
              onSubmit={async (e) => {
                e.preventDefault();
                await onChangePassword({ oldPassword: oldPwd, newPassword: newPwd });
                setOldPwd('');
                setNewPwd('');
              }}
              className="flex flex-col sm:flex-row gap-2"
            >
              <input
                name="current-password"
                type="password"
                autoComplete="current-password"
                aria-label="Password lama"
                required
                placeholder="Password lama"
                value={oldPwd}
                onChange={(e) => setOldPwd(e.target.value)}
                className="border border-slate-300 rounded px-2.5 py-1.5 text-xs flex-1"
              />
              <input
                name="new-password"
                type="password"
                autoComplete="new-password"
                aria-label="Password baru"
                required
                minLength={8}
                placeholder="Password baru (min 8)"
                value={newPwd}
                onChange={(e) => setNewPwd(e.target.value)}
                className="border border-slate-300 rounded px-2.5 py-1.5 text-xs flex-1"
              />
              <button type="submit" className="px-3 py-1.5 text-xs font-semibold text-white bg-slate-800 hover:bg-slate-900 rounded">
                Ubah Password
              </button>
            </form>
          </div>
        </section>

        <section className="bg-white border border-slate-200 rounded-lg p-5">
          <h2 className="text-sm font-semibold text-slate-900 mb-3">Pusat Notifikasi</h2>
          <ul className="divide-y divide-slate-100 text-xs">
            {db.notifications.map((n) => (
              <li key={n.id} className={`py-2.5 flex items-start justify-between gap-3 ${n.is_read ? 'opacity-60' : ''}`}>
                <div>
                  <div className="font-semibold text-slate-900">{n.title}</div>
                  <p className="text-slate-600 mt-0.5">{n.message}</p>
                  <span className="font-mono text-[11px] text-slate-400">{n.created_at}</span>
                </div>
                {!n.is_read && (
                  <button type="button" onClick={() => onMarkRead(n.id)} className="text-blue-700 hover:underline shrink-0">
                    Dibaca
                  </button>
                )}
              </li>
            ))}
            {db.notifications.length === 0 && (
              <li className="py-4 text-center text-slate-500">Belum ada notifikasi.</li>
            )}
          </ul>
        </section>
      </div>
    </div>
  );
};
