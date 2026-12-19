import React, { useState } from 'react';
import { Activity, AlertTriangle, BarChart3, CheckCheck, ExternalLink, HardDrive, RefreshCw, ShieldCheck, Trash2 } from 'lucide-react';
import {
  describeCaptureResolutionMode,
  formatDetectorRuntimeLabel,
  formatEffectiveFpsLabel,
  getJakartaNowParts,
  summarizeEmbeddingDimensions,
} from '../lib/attendanceEngine';
import { buildDailyAttendanceTrend } from '../lib/attendanceTrend';
import { TOTAL_STORAGE_LIMIT_BYTES, computeLogBudgetStatus, computeStorageBudgetStatus } from '../lib/storageBudget';
import type { AppDatabase, StorageBreakdown, WorkerStatusResponse } from '../types';

interface DashboardViewProps {
  db: AppDatabase;
  workerStatus?: WorkerStatusResponse | null;
  onCleanupStorage: () => Promise<void>;
  onPruneLogs?: () => Promise<void>;
  onMarkAllRead: () => Promise<void>;
  onActivateProduction?: () => Promise<void>;
  onMigrateEmbeddings?: () => Promise<void>;
  onOpenLiveDisplay: (cameraId: number) => void;
  onNavigateTab: (tab: 'clusters' | 'reviews' | 'cameras' | 'rejection-logs' | 'whatsapp' | 'settings') => void;
}

export const DashboardView: React.FC<DashboardViewProps> = ({
  db,
  workerStatus,
  onCleanupStorage,
  onPruneLogs,
  onMarkAllRead,
  onActivateProduction,
  onMigrateEmbeddings,
  onOpenLiveDisplay,
  onNavigateTab,
}) => {
  const [confirmProd, setConfirmProd] = useState(false);
  const [activatingProd, setActivatingProd] = useState(false);
  const [migratingEmb, setMigratingEmb] = useState(false);
  const [pruningLogs, setPruningLogs] = useState(false);

  const today = getJakartaNowParts().dateStr;
  const todayRecords = db.daily_attendance.filter((d) => d.tanggal === today);
  const trend7d = buildDailyAttendanceTrend(db.daily_attendance, today, 7);
  const [selectedTrendDate, setSelectedTrendDate] = useState<string>(today);
  const activeTrendDay =
    trend7d.days.find((d) => d.dateStr === selectedTrendDate) ?? trend7d.days[trend7d.days.length - 1];

  const countStatus = (st: string) => todayRecords.filter((d) => d.status === st).length;
  const totalAktif = db.students.filter((s) => s.status === 'AKTIF').length;
  const totalPkl = db.students.filter((s) => s.status === 'PKL').length;
  const readyClusters = db.anonymous_clusters.filter((c) => c.status === 'READY').length;
  const pendingClusters = db.anonymous_clusters.filter((c) => c.status === 'PENDING').length;

  const totalUsedBytes = workerStatus?.storage_breakdown?.total_bytes ?? db.storage_bytes_simulated;
  const effectiveBreakdown: StorageBreakdown = workerStatus?.storage_breakdown ?? {
    sqlite_bytes: 0,
    wal_bytes: 0,
    snapshots_bytes: totalUsedBytes,
    backups_bytes: 0,
    tts_cache_bytes: 0,
    logs_bytes: 0,
    other_bytes: 0,
    total_bytes: totalUsedBytes,
    limit_bytes: TOTAL_STORAGE_LIMIT_BYTES,
    rows: { attendance_logs: 0, wa_queue: 0, notifications: 0, guest_access_logs: 0, auth_sessions: 0 },
  };
  const budget = computeStorageBudgetStatus(effectiveBreakdown);
  const logBudget = computeLogBudgetStatus(effectiveBreakdown, db.settings);
  const logLimitMb = Math.round(logBudget.logLimitBytes / (1024 * 1024));
  const logLimitGb = Math.round((logBudget.logLimitBytes / (1024 * 1024 * 1024)) * 100) / 100;
  const logUsedMb = Math.round((logBudget.logTotalBytes / (1024 * 1024)) * 100) / 100;
  const logFileMb = Math.round((logBudget.logFileBytes / (1024 * 1024)) * 100) / 100;
  const logDbMb = Math.round((logBudget.logDbBytes / (1024 * 1024)) * 100) / 100;
  const logTone =
    logBudget.level === 'NORMAL'
      ? { text: 'text-emerald-700', fill: '#059669' }
      : logBudget.level === 'WARNING'
        ? { text: 'text-amber-700', fill: '#d97706' }
        : { text: 'text-red-700', fill: '#dc2626' };
  const limitGb = Math.round((budget.limitBytes / (1024 * 1024 * 1024)) * 100) / 100;
  const storageGb = Math.round((budget.totalBytes / (1024 * 1024 * 1024)) * 100) / 100;
  const storageMb = Math.round((budget.totalBytes / (1024 * 1024)) * 100) / 100;
  const storagePct = budget.usedPct;
  const storageTone =
    budget.level === 'NORMAL'
      ? { bar: 'bg-emerald-600', text: 'text-emerald-700', label: 'Normal (< 80%)', fill: '#059669' }
      : budget.level === 'WARNING'
        ? { bar: 'bg-amber-500', text: 'text-amber-700', label: 'Peringatan (>= 80% / 16 GB)', fill: '#d97706' }
        : { bar: 'bg-red-600', text: 'text-red-700', label: 'Kritis (>= 90% Snapshot Dijeda)', fill: '#dc2626' };

  const unreadNotifs = db.notifications.filter((n) => !n.is_read);
  const waPending = db.wa_queue.filter((q) => q.status === 'PENDING').length;

  const kpis = [
    { label: 'Siswa Aktif', value: totalAktif, note: 'Wajib absen harian' },
    { label: 'Hadir Hari Ini', value: countStatus('HADIR'), note: 'Tepat waktu', tone: 'text-emerald-700' },
    { label: 'Terlambat', value: countStatus('TERLAMBAT'), note: 'Melewati toleransi', tone: 'text-amber-700' },
    { label: 'Alpa', value: countStatus('ALPA'), note: 'Cutoff +1 jam', tone: 'text-red-700' },
    { label: 'Tidak Keluar', value: countStatus('TIDAK_KELUAR'), note: 'Cutoff 18:00', tone: 'text-amber-700' },
    { label: 'Izin / Sakit', value: countStatus('IZIN') + countStatus('SAKIT'), note: 'Dikelola Guru BK' },
    { label: 'Siswa PKL', value: totalPkl, note: 'Bebas hitung Alpa' },
    {
      label: 'Cluster Anonim',
      value: readyClusters,
      note: `Siap dinamai (>=${db.settings.cluster_ready_hits} hit, ${db.settings.cluster_ready_days} hr) · ${pendingClusters} dilatih`,
      tone: readyClusters > 0 ? 'text-blue-700' : undefined,
    },
  ];

  const isProd = Boolean(db.settings.production_mode);
  const totalFacesLive = workerStatus?.cameras.reduce((acc, c) => acc + c.faces_detected_total, 0) ?? 0;
  const expectedDims = workerStatus?.expected_embedding_dims ?? 512;
  const dimSummary = summarizeEmbeddingDimensions(
    db.students.filter((s) => s.status !== 'LULUS'),
    db.anonymous_clusters.filter((c) => c.status === 'PENDING' || c.status === 'READY')
  );
  const mismatchedStudentsCount =
    (expectedDims !== 16 ? dimSummary.students.dim_16_demo : 0) +
    (expectedDims !== 512 ? dimSummary.students.dim_512_insightface : 0) +
    (expectedDims !== 1024 ? dimSummary.students.dim_1024_node_wasm : 0) +
    dimSummary.students.other;
  const mismatchedClustersCount =
    (expectedDims !== 16 ? dimSummary.clusters.dim_16_demo : 0) +
    (expectedDims !== 512 ? dimSummary.clusters.dim_512_insightface : 0) +
    (expectedDims !== 1024 ? dimSummary.clusters.dim_1024_node_wasm : 0) +
    dimSummary.clusters.other;
  const hasDimMismatch = mismatchedStudentsCount > 0 || mismatchedClustersCount > 0;

  return (
    <div className="space-y-6">
      {/* Production mode banner if still in Demo/Test mode */}
      {!isProd && onActivateProduction && (
        <section className="bg-amber-50 border border-amber-200 rounded-lg p-4 flex flex-wrap items-center justify-between gap-3">
          <div className="text-xs text-amber-900">
            <div className="font-semibold flex items-center gap-1.5">
              <ShieldCheck className="w-4 h-4 text-amber-700" />
              Sistem masih dalam Mode Uji / Demo (berisi data contoh)
            </div>
            <p className="text-amber-800 mt-0.5">
              Aktifkan Mode Produksi untuk menghapus data siswa &amp; kamera dummy sambil tetap mempertahankan kamera RTSP asli, gerbang, jurusan, dan jadwal Anda.
            </p>
          </div>
          <div className="flex items-center gap-2">
            {!confirmProd ? (
              <button
                type="button"
                onClick={() => setConfirmProd(true)}
                className="px-3.5 py-2 text-xs font-semibold text-white bg-emerald-700 hover:bg-emerald-800 rounded-md whitespace-nowrap"
              >
                Aktifkan Mode Produksi
              </button>
            ) : (
              <div className="flex items-center gap-2">
                <button
                  type="button"
                  disabled={activatingProd}
                  onClick={async () => {
                    setActivatingProd(true);
                    try {
                      await onActivateProduction();
                      setConfirmProd(false);
                    } finally {
                      setActivatingProd(false);
                    }
                  }}
                  className="px-3 py-1.5 text-xs font-semibold text-white bg-emerald-700 hover:bg-emerald-800 disabled:opacity-50 rounded"
                >
                  {activatingProd ? 'Memproses...' : 'Ya, Bersihkan Data Demo'}
                </button>
                <button
                  type="button"
                  onClick={() => setConfirmProd(false)}
                  className="px-2.5 py-1.5 text-xs text-slate-700 bg-white border border-slate-300 rounded"
                >
                  Batal
                </button>
              </div>
            )}
          </div>
        </section>
      )}

      {/* Embedding dimension mismatch alert + non-destructive sync action */}
      {hasDimMismatch && (
        <section className="bg-blue-50 border border-blue-200 rounded-lg p-4 flex flex-wrap items-center justify-between gap-3">
          <div className="text-xs text-blue-950">
            <div className="font-semibold">
              Terdeteksi Ketidakcocokan Dimensi Embedding (Engine Aktif: {expectedDims}-D)
            </div>
            <p className="text-blue-900 mt-0.5">
              Ada <strong>{mismatchedStudentsCount} siswa</strong> dan <strong>{mismatchedClustersCount} cluster anonim</strong> dengan vektor dimensi berbeda (misal 16-D demo atau antar engine 512/1024-D). Sinkronkan ulang secara non-destruktif agar wajah bisa langsung cocok tanpa menghapus data.
            </p>
          </div>
          {onMigrateEmbeddings && (
            <button
              type="button"
              disabled={migratingEmb}
              onClick={async () => {
                setMigratingEmb(true);
                try {
                  await onMigrateEmbeddings();
                } finally {
                  setMigratingEmb(false);
                }
              }}
              className="inline-flex items-center gap-1.5 px-3.5 py-2 text-xs font-semibold text-white bg-blue-700 hover:bg-blue-800 disabled:opacity-50 rounded-md whitespace-nowrap"
            >
              <RefreshCw className={`w-3.5 h-3.5 ${migratingEmb ? 'animate-spin' : ''}`} />
              {migratingEmb ? 'Menyinkronkan...' : `Sinkronkan ke ${expectedDims}-D`}
            </button>
          )}
        </section>
      )}

      {workerStatus && workerStatus.engine === 'IDLE' && (
        <section
          role="alert"
          className="bg-amber-50 border border-amber-200 rounded-lg p-4 flex flex-wrap items-center justify-between gap-3"
        >
          <div className="flex items-start gap-2.5 text-xs text-amber-950">
            <AlertTriangle className="w-4 h-4 text-amber-600 shrink-0 mt-0.5" />
            <div>
              <div className="font-semibold">
                Engine AI Wajah Rust (MediaPipe + ArcFace 512-D) sedang memuat atau offline
              </div>
              <p className="text-amber-900 mt-0.5">
                Deteksi RTSP, pendaftaran foto, dan pencocokan wajah dijalankan otomatis oleh service{' '}
                <span className="font-mono font-semibold">rust-face-service</span> di dalam container. Jika belum aktif setelah beberapa detik, cek{' '}
                <span className="font-mono font-semibold">docker compose logs -f absensi-smk</span>.
              </p>
            </div>
          </div>
        </section>
      )}

      {workerStatus && workerStatus.engine !== 'IDLE' && workerStatus.face_backend_error && (
        <section
          role="alert"
          className="bg-red-50 border border-red-200 rounded-lg p-4 flex flex-wrap items-center justify-between gap-3"
        >
          <div className="flex items-start gap-2.5 text-xs text-red-950">
            <AlertTriangle className="w-4 h-4 text-red-600 shrink-0 mt-0.5" />
            <div>
              <div className="font-semibold">
                Service Face AI (face-service-rs) belum terhubung ke backend Rust ({workerStatus.face_backend_url ?? 'WEB_BACKEND_URL'})
              </div>
              <p className="text-red-900 mt-0.5 font-mono break-all">
                {workerStatus.face_backend_error}
              </p>
              <p className="text-red-800 mt-1">
                Pastikan <span className="font-mono font-semibold">RUST_BACKEND_PORT</span> dan{' '}
                <span className="font-mono font-semibold">WEB_BACKEND_URL</span> sinkron di{' '}
                <span className="font-mono font-semibold">.env</span> / <span className="font-mono font-semibold">supervisord.conf</span> lalu restart container (<span className="font-mono">docker compose restart</span>).
              </p>
            </div>
          </div>
        </section>
      )}

      {(workerStatus?.detection_stats ?? []).filter((ds) => ds.bad_quality_alert).map((ds) => (
        <section
          key={`alert-${ds.camera_id}`}
          role="alert"
          className="bg-red-50 border border-red-200 rounded-lg p-4 flex flex-wrap items-center justify-between gap-3"
        >
          <div className="flex items-start gap-2.5 text-xs text-red-900">
            <AlertTriangle className="w-4 h-4 text-red-600 shrink-0 mt-0.5" />
            <div>
              <div className="font-semibold">
                Kualitas gambar kamera {ds.camera_name ?? `Kamera #${ds.camera_id}`} buruk — cek fokus/pencahayaan.
              </div>
              <p className="text-red-800 mt-0.5 font-mono tabular-nums">
                Rasio ditolak 5 menit terakhir: {(ds.drop_ratio * 100).toFixed(1)}% ({ds.total_raw - ds.passed_embedding}/{ds.total_raw} deteksi ditolak sebelum embedding).
              </p>
            </div>
          </div>
          <div className="flex items-center gap-2">
            <button
              type="button"
              onClick={() => onNavigateTab('rejection-logs')}
              className="px-3 py-1.5 text-xs font-semibold text-red-900 bg-red-100 border border-red-300 hover:bg-red-200 rounded-md whitespace-nowrap"
            >
              Lihat Log Penolakan
            </button>
            <button
              type="button"
              onClick={() => onNavigateTab('settings')}
              className="px-3 py-1.5 text-xs font-semibold text-red-800 bg-white border border-red-300 hover:bg-red-100 rounded-md whitespace-nowrap"
            >
              Periksa Threshold AI
            </button>
          </div>
        </section>
      ))}

      {/* KPI Summary Grid */}
      <section aria-label="Ringkasan Kehadiran Hari Ini">
        <div className="grid grid-cols-2 sm:grid-cols-4 gap-3">
          {kpis.map((k) => (
            <div key={k.label} className="bg-white border border-slate-200 rounded-lg p-4">
              <div className="text-xs font-medium text-slate-500">{k.label}</div>
              <div className={`text-2xl font-bold font-mono tabular-nums mt-1 ${k.tone ?? 'text-slate-900'}`}>
                {k.value}
              </div>
              <div className="text-xs text-slate-400 mt-1">{k.note}</div>
            </div>
          ))}
        </div>
      </section>

      {/* 7-Day Daily Attendance Trend Bar Chart */}
      <section
        aria-label="Tren Kehadiran Harian 7 Hari Terakhir"
        className="bg-white border border-slate-200 rounded-lg p-5 space-y-4"
      >
        <div className="flex flex-wrap items-start justify-between gap-3">
          <div className="flex items-start gap-2.5">
            <BarChart3 className="w-4 h-4 text-emerald-700 mt-0.5 shrink-0" />
            <div>
              <h2 className="text-sm font-semibold text-slate-900">
                Tren Kehadiran Harian (7 Hari Terakhir)
              </h2>
              <p className="text-xs text-slate-500 mt-0.5">
                Grafik batang jumlah kehadiran siswa per hari untuk pemantauan Admin &amp; Guru BK.
              </p>
            </div>
          </div>
          <div className="flex flex-wrap items-center gap-3 text-xs">
            <div className="rounded-md bg-emerald-50 border border-emerald-200 px-2.5 py-1 font-mono tabular-nums text-emerald-900">
              Total Hadir 7 Hr: <strong>{trend7d.totalHadir7d}</strong>
            </div>
            <div className="rounded-md bg-slate-50 border border-slate-200 px-2.5 py-1 font-mono tabular-nums text-slate-800">
              Rata-rata/Hari Aktif: <strong>{trend7d.avgHadirPerActiveDay}</strong>
            </div>
          </div>
        </div>

        <div className="flex flex-wrap items-center gap-x-4 gap-y-1.5 text-[11px] text-slate-600">
          <span className="inline-flex items-center gap-1.5">
            <span className="w-2.5 h-2.5 rounded-sm bg-emerald-600 inline-block" />
            Tepat Waktu
          </span>
          <span className="inline-flex items-center gap-1.5">
            <span className="w-2.5 h-2.5 rounded-sm bg-amber-500 inline-block" />
            Terlambat
          </span>
          <span className="inline-flex items-center gap-1.5">
            <span className="w-2.5 h-2.5 rounded-sm bg-sky-500 inline-block" />
            Belum Tap Keluar
          </span>
          <span className="inline-flex items-center gap-1.5">
            <span className="w-2.5 h-2.5 rounded-sm bg-slate-400 inline-block" />
            Izin / Sakit
          </span>
          <span className="inline-flex items-center gap-1.5">
            <span className="w-2.5 h-2.5 rounded-sm bg-rose-500 inline-block" />
            Alpa
          </span>
        </div>

        {(() => {
          const chartMax = Math.max(4, trend7d.maxAnyBar);
          const plotLeft = 40;
          const plotTop = 24;
          const plotWidth = 860;
          const plotHeight = 148;
          const colSlot = plotWidth / trend7d.days.length;
          const barWidth = Math.min(54, colSlot * 0.52);
          const yTicks = [0, Math.round(chartMax / 2), chartMax];

          return (
            <div className="space-y-3">
              <div className="w-full overflow-x-auto">
                <svg
                  viewBox="0 0 920 216"
                  className="w-full min-w-[560px] h-52 select-none"
                  role="img"
                  aria-label="Diagram batang tren kehadiran harian 7 hari terakhir"
                >
                  {yTicks.map((tick) => {
                    const yPos = plotTop + plotHeight - (tick / chartMax) * plotHeight;
                    return (
                      <g key={`y-${tick}`}>
                        <line
                          x1={plotLeft}
                          y1={yPos}
                          x2={plotLeft + plotWidth}
                          y2={yPos}
                          stroke={tick === 0 ? '#cbd5e1' : '#e2e8f0'}
                          strokeDasharray={tick === 0 ? undefined : '4 4'}
                          strokeWidth={1}
                        />
                        <text
                          x={plotLeft - 8}
                          y={yPos + 4}
                          textAnchor="end"
                          fill="#64748b"
                          fontSize="11"
                          fontFamily="monospace"
                        >
                          {tick}
                        </text>
                      </g>
                    );
                  })}

                  {trend7d.days.map((day, idx) => {
                    const cx = plotLeft + colSlot * idx + colSlot / 2;
                    const x = cx - barWidth / 2;
                    const baseY = plotTop + plotHeight;

                    const segments = [
                      { key: 'hadir', count: day.hadir, fill: '#059669' },
                      { key: 'terlambat', count: day.terlambat, fill: '#f59e0b' },
                      { key: 'tidakKeluar', count: day.tidakKeluar, fill: '#0ea5e9' },
                      { key: 'izinSakit', count: day.izinSakit, fill: '#94a3b8' },
                      { key: 'alpa', count: day.alpa, fill: '#f43f5e' },
                    ];

                    let currentTop = baseY;
                    const rects = segments
                      .filter((seg) => seg.count > 0)
                      .map((seg) => {
                        const segH = (seg.count / chartMax) * plotHeight;
                        currentTop -= segH;
                        return {
                          key: seg.key,
                          y: currentTop,
                          h: Math.max(2, segH),
                          fill: seg.fill,
                        };
                      });

                    const totalBarValue = day.totalHadir + day.izinSakit + day.alpa;
                    const isSelected = activeTrendDay?.dateStr === day.dateStr;
                    const isToday = day.dateStr === today;

                    return (
                      <g
                        key={day.dateStr}
                        className="cursor-pointer"
                        onClick={() => setSelectedTrendDate(day.dateStr)}
                      >
                        <title>
                          {`${day.weekdayShort} ${day.shortDate}: Hadir ${day.totalHadir} (Tepat ${day.hadir}, Terlambat ${day.terlambat}, Blm Keluar ${day.tidakKeluar}), Izin/Sakit ${day.izinSakit}, Alpa ${day.alpa}`}
                        </title>
                        {isSelected && (
                          <rect
                            x={x - 6}
                            y={plotTop - 4}
                            width={barWidth + 12}
                            height={plotHeight + 8}
                            rx={6}
                            fill="#f1f5f9"
                          />
                        )}
                        {totalBarValue === 0 ? (
                          <rect
                            x={x}
                            y={baseY - 3}
                            width={barWidth}
                            height={3}
                            rx={1.5}
                            fill="#e2e8f0"
                          />
                        ) : (
                          rects.map((r) => (
                            <rect
                              key={r.key}
                              x={x}
                              y={r.y}
                              width={barWidth}
                              height={r.h}
                              rx={2}
                              fill={r.fill}
                            />
                          ))
                        )}
                        <text
                          x={cx}
                          y={Math.max(13, currentTop - 6)}
                          textAnchor="middle"
                          fill={day.totalHadir > 0 ? '#0f172a' : '#94a3b8'}
                          fontSize="11"
                          fontWeight="600"
                          fontFamily="monospace"
                        >
                          {day.totalHadir}
                        </text>
                        <text
                          x={cx}
                          y={baseY + 17}
                          textAnchor="middle"
                          fill={isToday ? '#047857' : '#334155'}
                          fontSize="11"
                          fontWeight={isToday || isSelected ? '700' : '500'}
                        >
                          {isToday ? 'Hari Ini' : day.weekdayShort}
                        </text>
                        <text
                          x={cx}
                          y={baseY + 32}
                          textAnchor="middle"
                          fill="#64748b"
                          fontSize="10"
                          fontFamily="monospace"
                        >
                          {day.shortDate}
                        </text>
                      </g>
                    );
                  })}
                </svg>
              </div>

              <div className="flex flex-wrap items-center justify-between gap-3 pt-2 border-t border-slate-100">
                <div className="flex flex-wrap items-center gap-1.5" role="group" aria-label="Pilih tanggal detail tren">
                  {trend7d.days.map((day) => {
                    const isSelected = activeTrendDay?.dateStr === day.dateStr;
                    return (
                      <button
                        key={`btn-${day.dateStr}`}
                        type="button"
                        onClick={() => setSelectedTrendDate(day.dateStr)}
                        aria-pressed={isSelected}
                        className={`px-2 py-1 rounded text-[11px] font-mono tabular-nums transition-colors ${
                          isSelected
                            ? 'bg-emerald-700 text-white font-semibold'
                            : 'bg-slate-100 text-slate-700 hover:bg-slate-200'
                        }`}
                      >
                        {day.weekdayShort} {day.shortDate}
                      </button>
                    );
                  })}
                </div>
                {activeTrendDay && (
                  <div className="text-xs text-slate-600 font-mono tabular-nums">
                    <span className="font-sans font-semibold text-slate-800 mr-1.5">
                      {activeTrendDay.dateStr === today ? 'Hari Ini' : `${activeTrendDay.weekdayShort}, ${activeTrendDay.shortDate}`}:
                    </span>
                    Hadir <strong className="text-emerald-700">{activeTrendDay.totalHadir}</strong> · Tepat{' '}
                    <strong>{activeTrendDay.hadir}</strong> · Telat{' '}
                    <strong className="text-amber-700">{activeTrendDay.terlambat}</strong> · Izin/Sakit{' '}
                    <strong>{activeTrendDay.izinSakit}</strong> · Alpa{' '}
                    <strong className="text-rose-700">{activeTrendDay.alpa}</strong>
                  </div>
                )}
              </div>
            </div>
          );
        })()}
      </section>

      {/* Live Face AI & RTSP Worker Monitor */}
      <section className="bg-white border border-slate-200 rounded-lg p-5 space-y-4">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div className="flex items-center gap-2.5">
            <Activity className="w-4 h-4 text-emerald-700" />
            <h2 className="text-sm font-semibold text-slate-900">
              Monitor Engine Face AI &amp; Otomasi Sistem
            </h2>
          </div>
          <div className="flex flex-wrap items-center gap-x-4 gap-y-1 text-xs font-mono">
            <span className={isProd ? 'text-emerald-700 font-semibold' : 'text-amber-700 font-semibold'}>
              {isProd ? 'PRODUKSI' : 'MODE UJI'}
            </span>
            <span className="text-slate-600">
              Engine: <strong className="text-slate-900">{workerStatus?.engine ?? 'MEMUAT...'}</strong> ({expectedDims}-D)
            </span>
            <span className="text-slate-600">
              Detektor:{' '}
              <strong className="text-slate-900">
                {formatDetectorRuntimeLabel(workerStatus?.detector_name, workerStatus?.detector_runtime)}
              </strong>
            </span>
            <span className="text-slate-600">
              Capture: <strong className="text-slate-900">{describeCaptureResolutionMode(workerStatus?.capture_max_width ?? db.settings.capture_max_width ?? 0)}</strong> · Min–Max Wajah:{' '}
              <strong className="text-slate-900 tabular-nums">
                {db.settings.min_face_size}
                {(db.settings.max_face_size ?? 0) > 0 ? `–${db.settings.max_face_size}` : '+'} px
              </strong>
            </span>
            <span className="text-slate-600">
              Indeks RAM: <strong className="text-slate-900 tabular-nums">{workerStatus?.indexed_students ?? 0}</strong> vektor
            </span>
            <span className="text-slate-600">
              WIB: <strong className="text-slate-900 tabular-nums">{workerStatus?.server_time_wib?.slice(11, 19) ?? '-'}</strong>
            </span>
            <span className="text-slate-600">
              Model AI:{' '}
              <strong className={workerStatus?.model_loaded ? 'text-emerald-700' : 'text-amber-700'}>
                {workerStatus?.model_loaded ? 'SIAP' : workerStatus?.engine === 'IDLE' ? 'OFFLINE (DOCKER)' : 'INISIALISASI'}
              </strong>
            </span>
            <span className="text-slate-600">
              Wajah Terdeteksi: <strong className="text-slate-900 tabular-nums">{totalFacesLive}</strong>
            </span>
          </div>
        </div>

        <div className="text-[11px] text-slate-500">
          Kebijakan Deteksi: <strong>Kacamata</strong> didukung otomatis (threshold {Number(db.settings.threshold_recognition ?? 0.6).toFixed(2)}); <strong>masker penutup hidung/mulut</strong> ditolak di gerbang (<span className="font-mono">DROP:landmark</span>).
        </div>

        <div className="grid grid-cols-2 sm:grid-cols-4 gap-2.5 pt-2 border-t border-slate-100 text-xs">
          <div className="rounded-md bg-slate-50 border border-slate-200/80 px-3 py-2">
            <div className="text-[11px] text-slate-500">Scheduler Harian WIB</div>
            <div className="font-semibold text-emerald-700 mt-0.5">
              {workerStatus?.automation?.daily_scheduler_active === false ? 'Nonaktif' : 'Otomatis (60 dtk)'}
            </div>
          </div>
          <div className="rounded-md bg-slate-50 border border-slate-200/80 px-3 py-2">
            <div className="text-[11px] text-slate-500">Antrean WhatsApp</div>
            <div className={`font-semibold mt-0.5 ${db.settings.wa_auto_dispatch_enabled ? 'text-emerald-700' : 'text-slate-700'}`}>
              {db.settings.wa_auto_dispatch_enabled ? 'Auto-Kirim Aktif' : 'Manual / Dijeda'}
            </div>
          </div>
          <div className="rounded-md bg-slate-50 border border-slate-200/80 px-3 py-2">
            <div className="text-[11px] text-slate-500">Auto-Backup SQLite</div>
            <div className={`font-semibold mt-0.5 ${db.settings.auto_backup_enabled !== false ? 'text-emerald-700' : 'text-slate-700'}`}>
              {db.settings.auto_backup_enabled !== false ? 'Harian (.sqlite.gz)' : 'Nonaktif'}
            </div>
          </div>
          <div className="rounded-md bg-slate-50 border border-slate-200/80 px-3 py-2">
            <div className="text-[11px] text-slate-500">
              Auto-Update GitHub ({workerStatus?.app_version ? `v${workerStatus.app_version}` : 'v1.0.0'})
            </div>
            <div className={`font-semibold mt-0.5 ${workerStatus?.automation?.auto_update_enabled ? 'text-emerald-700' : 'text-slate-600'}`}>
              {workerStatus?.automation?.auto_update_enabled ? 'Aktif (Cek Versi / 1 Jam)' : 'Manual (Cron / CLI)'}
            </div>
          </div>
        </div>

        {workerStatus && workerStatus.cameras.length > 0 ? (
          <div tabIndex={0} role="region" aria-label="Status Worker Kamera RTSP Live" className="table-wrapper">
            <table className="w-full text-left text-xs">
              <thead>
                <tr className="border-b border-slate-200 text-slate-500">
                  <th className="py-2 pr-3 font-medium">Kamera RTSP</th>
                  <th className="py-2 px-3 font-medium">Stream</th>
                  <th className="py-2 px-3 font-medium text-right">FPS Efektif / Target</th>
                  <th className="py-2 px-3 font-medium text-right">Frame</th>
                  <th className="py-2 px-3 font-medium text-right">Lolos / Ditolak</th>
                  <th className="py-2 px-3 font-medium text-right">Watchdog</th>
                  <th className="py-2 px-3 font-medium">Frame Terakhir</th>
                  <th className="py-2 pl-3 font-medium">Deteksi Terakhir</th>
                </tr>
              </thead>
              <tbody className="divide-y divide-slate-100">
                {workerStatus.cameras.map((wc) => {
                  const lastDetect = wc.last_detect_at ?? wc.last_face_at;
                  return (
                    <tr key={wc.camera_id}>
                      <td className="py-2 pr-3 font-medium text-slate-900">
                        {wc.nama_kamera}
                        {wc.last_error && (
                          <div className="text-[11px] font-normal text-red-600 truncate max-w-xs">{wc.last_error}</div>
                        )}
                      </td>
                      <td className="py-2 px-3">
                        <span className={`font-semibold ${wc.connected ? 'text-emerald-700' : 'text-amber-700'}`}>
                          {wc.connected ? 'LIVE' : wc.aktif ? 'RETRY / OFFLINE' : 'NONAKTIF'}
                        </span>
                      </td>
                      <td className="py-2 px-3 text-right font-mono tabular-nums">
                        {formatEffectiveFpsLabel(wc.fps, wc.target_fps)}
                      </td>
                      <td className="py-2 px-3 text-right font-mono tabular-nums">{wc.frames_decoded}</td>
                      <td className="py-2 px-3 text-right font-mono tabular-nums">
                        <strong className="text-slate-900">{wc.faces_detected_total}</strong>
                        <span className="text-slate-400"> / {wc.dropped_filter}</span>
                      </td>
                      <td className="py-2 px-3 text-right font-mono tabular-nums">{wc.watchdog_restarts}x</td>
                      <td className="py-2 px-3 font-mono text-slate-500">
                        {wc.last_frame_at ? wc.last_frame_at.slice(11, 19) : '-'}
                      </td>
                      <td className="py-2 pl-3 font-mono text-slate-500">
                        {lastDetect ? lastDetect.slice(11, 19) : '-'}
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        ) : (
          <p className="text-xs text-slate-500">
            Belum ada kamera RTSP aktif. Tambahkan URL kamera <span className="font-mono">rtsp://...</span> di menu Gerbang &amp; Kamera agar worker AI memproses video secara real-time.
          </p>
        )}

        {(workerStatus?.detection_stats?.length ?? 0) > 0 && (
          <div className="pt-3 border-t border-slate-100 space-y-2">
            <div className="flex flex-wrap items-center justify-between gap-2 text-xs">
              <h3 className="font-semibold text-slate-800">Statistik Quality Gate Pre-Embedding (Per 5 Menit)</h3>
              <div className="flex items-center gap-3">
                <span className="text-[11px] text-slate-500">
                  Blur Min: <strong className="font-mono">{db.settings.blur_threshold ?? 85}</strong> · Yaw/Pitch:{' '}
                  <strong className="font-mono">{db.settings.max_yaw_deg ?? 25}°/{db.settings.max_pitch_deg ?? 20}°</strong>
                </span>
                <button
                  type="button"
                  onClick={() => onNavigateTab('rejection-logs')}
                  className="text-xs font-medium text-blue-700 hover:underline whitespace-nowrap"
                >
                  Buka Log Penolakan →
                </button>
              </div>
            </div>
            <div tabIndex={0} role="region" aria-label="Statistik Quality Gate per Kamera" className="table-wrapper">
              <table className="w-full text-left text-xs">
                <thead>
                  <tr className="border-b border-slate-200 text-slate-500">
                    <th className="py-1.5 pr-3 font-medium">Kamera</th>
                    <th className="py-1.5 px-2 font-medium text-right">Raw</th>
                    <th className="py-1.5 px-2 font-medium text-right">Lolos Emb</th>
                    <th className="py-1.5 px-2 font-medium text-right">Conf</th>
                    <th className="py-1.5 px-2 font-medium text-right">Landmark</th>
                    <th className="py-1.5 px-2 font-medium text-right">Size</th>
                    <th className="py-1.5 px-2 font-medium text-right">Blur</th>
                    <th className="py-1.5 px-2 font-medium text-right">Pose</th>
                    <th className="py-1.5 pl-2 font-medium text-right">Drop %</th>
                  </tr>
                </thead>
                <tbody className="divide-y divide-slate-100 font-mono tabular-nums">
                  {(workerStatus?.detection_stats ?? []).map((ds) => (
                    <tr key={`ds-${ds.camera_id}`}>
                      <td className="py-1.5 pr-3 font-sans font-medium text-slate-800">
                        {ds.camera_name ?? `Kamera #${ds.camera_id}`}
                      </td>
                      <td className="py-1.5 px-2 text-right">{ds.total_raw}</td>
                      <td className="py-1.5 px-2 text-right text-emerald-700 font-semibold">{ds.passed_embedding}</td>
                      <td className="py-1.5 px-2 text-right text-slate-600">{ds.dropped_confidence}</td>
                      <td className="py-1.5 px-2 text-right text-slate-600">{ds.dropped_landmark}</td>
                      <td className="py-1.5 px-2 text-right text-slate-600">{ds.dropped_size}</td>
                      <td className="py-1.5 px-2 text-right text-slate-600">{ds.dropped_blur}</td>
                      <td className="py-1.5 px-2 text-right text-slate-600">{ds.dropped_pose}</td>
                      <td className={`py-1.5 pl-2 text-right font-semibold ${ds.bad_quality_alert ? 'text-red-700' : 'text-slate-700'}`}>
                        {(ds.drop_ratio * 100).toFixed(1)}%
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          </div>
        )}
      </section>

      {/* Storage + WhatsApp Status */}
      <div className="grid grid-cols-1 lg:grid-cols-2 gap-6">
        <section className="bg-white border border-slate-200 rounded-lg p-5">
          <div className="flex items-center justify-between gap-4 mb-4">
            <div className="flex items-center gap-2.5">
              <HardDrive className="w-4 h-4 text-slate-500" />
              <h2 className="text-sm font-semibold text-slate-900">Manajemen Storage (Batas Maks {limitGb} GB)</h2>
            </div>
            <button
              type="button"
              onClick={onCleanupStorage}
              className="inline-flex items-center gap-1.5 px-3 py-1.5 text-xs font-medium text-slate-700 bg-slate-100 hover:bg-slate-200 rounded-md transition-colors whitespace-nowrap shrink-0"
            >
              <Trash2 className="w-3.5 h-3.5" />
              Bersihkan Sekarang
            </button>
          </div>
          {(budget.snapshotsPaused90 || budget.diskAlert80) && (
            <div
              role="alert"
              className={`mb-3 rounded-md border px-3 py-2 text-xs ${
                budget.snapshotsPaused90
                  ? 'bg-red-50 border-red-200 text-red-900'
                  : 'bg-amber-50 border-amber-200 text-amber-900'
              }`}
            >
              {budget.snapshotsPaused90
                ? 'Disk >= 90% (18 GB): penyimpanan file snapshot baru dijeda sementara, pencatatan absensi siswa tetap berjalan normal. Jalankan pembersihan storage.'
                : 'Peringatan Disk >= 80% (16 GB): kapasitas mendekati batas. Pembersihan harian dan trash 7 hari akan memangkas file lama.'}
            </div>
          )}
          <div className="flex items-baseline justify-between mb-2">
            <span className={`text-xl font-bold font-mono tabular-nums ${storageTone.text}`}>
              {storageGb.toFixed(2)} GB
              {storageGb < 0.1 && (
                <span className="ml-1.5 text-xs font-semibold text-slate-500">({storageMb.toFixed(2)} MB)</span>
              )}{' '}
              / {limitGb.toFixed(2)} GB
            </span>
            <span className={`text-xs font-medium ${storageTone.text}`}>
              {storageTone.label} · {storagePct}%
            </span>
          </div>
          <progress
            max={100}
            value={storagePct}
            aria-label={`Penggunaan storage ${storageGb.toFixed(2)} GB dari ${limitGb} GB`}
            style={{
              ['--progress-fill' as string]: storageTone.fill,
            }}
            className="storage-progress"
          />
          <p className="text-xs text-slate-500 mt-3">
            Batas keras {limitGb} GB: Alert 80% ({(limitGb * 0.8).toFixed(0)} GB), stop snapshot baru di 90% ({(limitGb * 0.9).toFixed(0)} GB), retensi trash 7 hari, serta pembersihan harian orphan &amp; TTL anonim 90 hari.
          </p>
          {workerStatus?.storage_breakdown && (
            <div className="mt-3 pt-3 border-t border-slate-100 grid grid-cols-2 sm:grid-cols-4 gap-2 text-[11px]">
              <div className="rounded bg-slate-50 border border-slate-200/70 px-2.5 py-1.5">
                <div className="text-slate-500">SQLite + WAL</div>
                <div className="font-mono font-semibold text-slate-900 tabular-nums">
                  {((workerStatus.storage_breakdown.sqlite_bytes + workerStatus.storage_breakdown.wal_bytes) / (1024 * 1024)).toFixed(2)} MB
                </div>
              </div>
              <div className="rounded bg-slate-50 border border-slate-200/70 px-2.5 py-1.5">
                <div className="text-slate-500">Snapshots &amp; Backup</div>
                <div className="font-mono font-semibold text-slate-900 tabular-nums">
                  {((workerStatus.storage_breakdown.snapshots_bytes + workerStatus.storage_breakdown.backups_bytes) / (1024 * 1024)).toFixed(2)} MB
                </div>
              </div>
              <div className="rounded bg-slate-50 border border-slate-200/70 px-2.5 py-1.5">
                <div className="text-slate-500">Cache TTS &amp; Log</div>
                <div className="font-mono font-semibold text-slate-900 tabular-nums">
                  {((workerStatus.storage_breakdown.tts_cache_bytes + workerStatus.storage_breakdown.logs_bytes) / (1024 * 1024)).toFixed(2)} MB
                </div>
              </div>
              <div className="rounded bg-slate-50 border border-slate-200/70 px-2.5 py-1.5">
                <div className="text-slate-500">Baris Log Aktif</div>
                <div className="font-mono font-semibold text-slate-900 tabular-nums">
                  {workerStatus.storage_breakdown.rows.attendance_logs +
                    workerStatus.storage_breakdown.rows.wa_queue +
                    workerStatus.storage_breakdown.rows.notifications +
                    workerStatus.storage_breakdown.rows.guest_access_logs} baris
                </div>
              </div>
            </div>
          )}

          {/* 1 GB Rolling Log Quota + Timpah Log Baru Panel */}
          <div className="mt-4 pt-4 border-t border-slate-200 space-y-2.5">
            <div className="flex items-start justify-between gap-3">
              <div className="min-w-0 flex-1">
                <h3 className="text-xs font-semibold text-slate-900">
                  Kuota Data Log (Maks {logLimitGb >= 1 ? `${logLimitGb.toFixed(2)} GB` : `${logLimitMb} MB`})
                </h3>
                <div className="text-[11px] text-slate-500">
                  Timpah Log Baru:{' '}
                  <strong className={logBudget.overwriteEnabled ? 'text-emerald-700' : 'text-amber-700'}>
                    {logBudget.overwriteEnabled ? 'AKTIF (auto-overwrite terlama)' : 'NONAKTIF (tahan & jeda log diagnostik)'}
                  </strong>
                </div>
              </div>
              {onPruneLogs && (
                <button
                  type="button"
                  disabled={pruningLogs}
                  onClick={async () => {
                    setPruningLogs(true);
                    try {
                      await onPruneLogs();
                    } finally {
                      setPruningLogs(false);
                    }
                  }}
                  className="inline-flex items-center gap-1.5 px-2.5 py-1.5 text-[11px] font-medium text-slate-700 bg-slate-100 hover:bg-slate-200 disabled:opacity-50 rounded-md whitespace-nowrap shrink-0"
                >
                  <RefreshCw className={`w-3 h-3 ${pruningLogs ? 'animate-spin' : ''}`} />
                  {pruningLogs ? 'Memangkas...' : 'Timpah / Pangkas Log'}
                </button>
              )}
            </div>

            {logBudget.pausedFull && (
              <div role="alert" className="rounded-md border border-amber-200 bg-amber-50 px-3 py-2 text-[11px] text-amber-900">
                Kuota log penuh dan Mode Timpah Log Baru nonaktif — log diagnostik (penolakan &amp; stats 5 menit) dijeda sementara, absensi siswa tetap berjalan normal.
              </div>
            )}

            <div className="flex items-baseline justify-between text-xs font-mono tabular-nums">
              <span className={`font-semibold ${logTone.text}`}>
                {logUsedMb.toFixed(2)} MB / {logLimitMb} MB
              </span>
              <span className="text-slate-600">
                File: <strong>{logFileMb.toFixed(2)} MB</strong> · DB Log: <strong>{logDbMb.toFixed(2)} MB</strong> ({logBudget.usedPct}%)
              </span>
            </div>

            <progress
              max={100}
              value={logBudget.usedPct}
              aria-label={`Penggunaan kuota data log ${logUsedMb.toFixed(2)} MB dari ${logLimitMb} MB`}
              style={{
                ['--progress-fill' as string]: logTone.fill,
              }}
              className="storage-progress"
            />

            <div className="text-[11px] text-slate-500">
              Menggabungkan file log layanan (<span className="font-mono">DATA_DIR/logs/</span> rotasi per 64 MB) + tabel log SQLite. Saat penuh ≥ 100%, log lama otomatis ditimpah ke target 85% ({Math.round(logLimitMb * 0.85)} MB) tanpa menghapus profil siswa.
            </div>
          </div>
        </section>

        <section className="bg-white border border-slate-200 rounded-lg p-5">
          <div className="flex items-center justify-between gap-4 mb-3">
            <h2 className="text-sm font-semibold text-slate-900">Status WhatsApp Gateway</h2>
            <button
              type="button"
              onClick={() => onNavigateTab('whatsapp')}
              className="text-xs font-medium text-blue-700 hover:underline whitespace-nowrap"
            >
              Kelola WA &amp; Antrean ({waPending} pending)
            </button>
          </div>
          <div tabIndex={0} role="region" aria-label="Status Akun WhatsApp Gateway" className="table-wrapper">
            <table className="w-full text-left text-xs">
              <thead>
                <tr className="border-b border-slate-200 text-slate-500">
                  <th className="py-2 font-medium">Nomor</th>
                  <th className="py-2 font-medium">Provider</th>
                  <th className="py-2 font-medium">Mode</th>
                  <th className="py-2 font-medium text-right">Kuota Hari Ini</th>
                </tr>
              </thead>
              <tbody className="divide-y divide-slate-100">
                {db.wa_accounts.map((acc) => {
                  const limit = acc.status === 'WARMUP' ? 20 : 800;
                  return (
                    <tr key={acc.id}>
                      <td className="py-2.5 font-mono tabular-nums text-slate-900">{acc.phone_number}</td>
                      <td className="py-2.5 text-slate-600">{acc.provider === 'WA_WEB' ? 'WA Web Built-in' : acc.provider}</td>
                      <td className="py-2.5 font-medium">
                        <span className={acc.status === 'ACTIVE' ? 'text-emerald-700' : acc.status === 'WARMUP' ? 'text-amber-700' : 'text-red-700'}>
                          {acc.status}
                        </span>
                      </td>
                      <td className="py-2.5 text-right font-mono tabular-nums text-slate-700">
                        {acc.daily_count} / {limit}
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        </section>
      </div>

      {/* Realtime Cameras + Notifications */}
      <div className="grid grid-cols-1 lg:grid-cols-2 gap-6">
        <section className="bg-white border border-slate-200 rounded-lg p-5">
          <div className="flex items-center justify-between gap-4 mb-3">
            <h2 className="text-sm font-semibold text-slate-900">Status Kamera Gerbang</h2>
            <button
              type="button"
              onClick={() => onNavigateTab('cameras')}
              className="text-xs font-medium text-blue-700 hover:underline"
            >
              Atur Kamera
            </button>
          </div>
          <div tabIndex={0} role="region" aria-label="Status Kamera Gerbang" className="table-wrapper">
            <table className="w-full text-left text-xs">
              <thead>
                <tr className="border-b border-slate-200 text-slate-500">
                  <th className="py-2 font-medium">Kamera</th>
                  <th className="py-2 font-medium">Gerbang</th>
                  <th className="py-2 font-medium">Status</th>
                  <th className="py-2 font-medium text-right">Live Display TV</th>
                </tr>
              </thead>
              <tbody className="divide-y divide-slate-100">
                {db.cameras.map((cam) => {
                  const gate = db.gates.find((g) => g.id === cam.gate_id);
                  return (
                    <tr key={cam.id}>
                      <td className="py-2.5 font-medium text-slate-900">{cam.nama_kamera}</td>
                      <td className="py-2.5 text-slate-600">
                        {gate?.nama_gerbang ?? '-'} · {gate?.tipe ?? '-'}
                      </td>
                      <td className="py-2.5">
                        <span className={`font-medium ${cam.status === 'ONLINE' ? 'text-emerald-700' : 'text-red-700'}`}>
                          {cam.status}
                        </span>
                        {cam.last_error && <div className="text-[11px] text-slate-500">{cam.last_error}</div>}
                      </td>
                      <td className="py-2.5 text-right">
                        <button
                          type="button"
                          onClick={() => onOpenLiveDisplay(cam.id)}
                          className="inline-flex items-center gap-1 text-blue-700 hover:underline font-medium"
                        >
                          Buka Display <ExternalLink className="w-3 h-3" />
                        </button>
                      </td>
                    </tr>
                  );
                })}
                {db.cameras.length === 0 && (
                  <tr>
                    <td colSpan={4} className="py-4 text-center text-slate-500">
                      Belum ada kamera terdaftar.
                    </td>
                  </tr>
                )}
              </tbody>
            </table>
          </div>
        </section>

        <section className="bg-white border border-slate-200 rounded-lg p-5">
          <div className="flex items-center justify-between gap-4 mb-3">
            <h2 className="text-sm font-semibold text-slate-900">
              Notifikasi BK &amp; Sistem ({unreadNotifs.length} belum dibaca)
            </h2>
            {unreadNotifs.length > 0 && (
              <button
                type="button"
                onClick={onMarkAllRead}
                className="inline-flex items-center gap-1 text-xs font-medium text-slate-600 hover:text-slate-900"
              >
                <CheckCheck className="w-3.5 h-3.5" /> Tandai Semua Dibaca
              </button>
            )}
          </div>
          {db.notifications.length === 0 ? (
            <p className="text-xs text-slate-500 py-4">Belum ada notifikasi.</p>
          ) : (
            <ul className="divide-y divide-slate-100">
              {db.notifications.slice(0, 5).map((n) => (
                <li key={n.id} className={`py-2.5 text-xs ${n.is_read ? 'opacity-60' : ''}`}>
                  <div className="flex items-center justify-between gap-2">
                    <span className="font-semibold text-slate-900">{n.title}</span>
                    <span className="font-mono text-slate-400">{n.role_target} · {n.created_at.slice(11, 16)}</span>
                  </div>
                  <p className="text-slate-600 mt-0.5">{n.message}</p>
                </li>
              ))}
            </ul>
          )}
          <div className="mt-3 pt-3 border-t border-slate-100 flex items-center gap-4 text-xs">
            <button type="button" onClick={() => onNavigateTab('clusters')} className="text-blue-700 hover:underline font-medium">
              Tinjau Cluster Anonim ({readyClusters} ready / {pendingClusters} dilatih)
            </button>
            <button type="button" onClick={() => onNavigateTab('reviews')} className="text-blue-700 hover:underline font-medium">
              Review Update Wajah ({db.face_update_reviews.filter((r) => r.status === 'PENDING').length})
            </button>
          </div>
        </section>
      </div>
    </div>
  );
};
