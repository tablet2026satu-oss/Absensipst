import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  AlertOctagon,
  Download,
  RefreshCw,
  Search,
  SlidersHorizontal,
  Trash2,
  X,
} from 'lucide-react';
import {
  FACE_REJECTION_LOG_CAP,
  PASS_MODE_LABELS,
  STAGE_LABELS,
  buildRejectionLogsCsv,
  clampRejectionLogs,
  filterRejectionLogs,
  formatMeasuredVsThreshold,
  formatNumericValue,
  getThresholdTuningHint,
  summarizeRejectionCauses,
} from '../lib/faceRejectionLog';
import type {
  Camera,
  FaceRejectionLogEntry,
  FaceRejectionLogsResponse,
  FaceRejectionStage,
  UserRole,
} from '../types';

interface FaceRejectionLogsViewProps {
  currentUserRole: UserRole;
  cameras: Camera[];
  onNavigateToSettings?: () => void;
  onNotify?: (text: string, type?: 'ok' | 'err') => void;
}

const STAGE_TABS: Array<{ id: 'ALL' | FaceRejectionStage; label: string }> = [
  { id: 'ALL', label: 'Semua Tahap' },
  { id: 'DETECTION', label: 'Deteksi Wajah' },
  { id: 'SNAPSHOT_GATE', label: 'Snapshot Gate' },
  { id: 'MATCHING', label: 'Pencocokan 1:N' },
  { id: 'VOTING', label: 'Multi-Frame Voting' },
];

function stageTextTone(stage: FaceRejectionStage): string {
  switch (stage) {
    case 'DETECTION':
      return 'text-amber-700';
    case 'SNAPSHOT_GATE':
      return 'text-orange-700';
    case 'MATCHING':
      return 'text-red-700';
    case 'VOTING':
      return 'text-blue-700';
  }
}

function stageBarColor(stage: FaceRejectionStage): string {
  switch (stage) {
    case 'DETECTION':
      return 'bg-amber-500';
    case 'SNAPSHOT_GATE':
      return 'bg-orange-500';
    case 'MATCHING':
      return 'bg-red-600';
    case 'VOTING':
      return 'bg-blue-600';
  }
}

function formatWibDateTime(iso: string): { date: string; time: string } {
  if (!iso) return { date: '-', time: '-' };
  const normalized = iso.replace('T', ' ');
  return {
    date: normalized.slice(0, 10),
    time: normalized.slice(11, 19) || '-',
  };
}

function formatMetricSummary(metrics: FaceRejectionLogEntry['metrics']): string {
  if (!metrics || typeof metrics !== 'object') return '';
  const orderedKeys = [
    'track_id',
    'confidence',
    'face_h_px',
    'face_w_px',
    'ioi_px',
    'blur',
    'quality',
    'yaw_deg',
    'pitch_deg',
    'roll_deg',
    'top1_sim',
    'top2_sim',
    'margin',
    'rec_thresh',
    'band',
    'votes',
    'min_votes',
    'student_id',
    'student_name',
  ];
  const entries: string[] = [];
  const seen = new Set<string>();
  for (const key of orderedKeys) {
    if (key in metrics && metrics[key] !== null && metrics[key] !== undefined && metrics[key] !== '') {
      seen.add(key);
      const val = metrics[key];
      const formatted = typeof val === 'number' ? (Number.isInteger(val) ? String(val) : val.toFixed(3).replace(/\.?0+$/, '')) : String(val);
      entries.push(`${key}=${formatted}`);
    }
  }
  for (const [key, val] of Object.entries(metrics)) {
    if (seen.has(key) || val === null || val === undefined || val === '') continue;
    const formatted = typeof val === 'number' ? (Number.isInteger(val) ? String(val) : val.toFixed(3).replace(/\.?0+$/, '')) : String(val);
    entries.push(`${key}=${formatted}`);
    if (entries.length >= 6) break;
  }
  return entries.slice(0, 6).join(' · ');
}

export const FaceRejectionLogsView: React.FC<FaceRejectionLogsViewProps> = ({
  currentUserRole,
  cameras,
  onNavigateToSettings,
  onNotify,
}) => {
  const [payload, setPayload] = useState<FaceRejectionLogsResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);

  const [stageFilter, setStageFilter] = useState<'ALL' | FaceRejectionStage>('ALL');
  const [cameraFilter, setCameraFilter] = useState<'ALL' | number>('ALL');
  const [reasonFilter, setReasonFilter] = useState<'ALL' | string>('ALL');
  const [searchQuery, setSearchQuery] = useState('');
  const [autoRefresh, setAutoRefresh] = useState(true);

  const [confirmClear, setConfirmClear] = useState(false);
  const [clearing, setClearing] = useState(false);

  const inFlightRef = useRef(false);

  const fetchLogs = useCallback(async (isInitial = false) => {
    if (inFlightRef.current) return;
    inFlightRef.current = true;
    if (isInitial) {
      setLoading(true);
    } else {
      setRefreshing(true);
    }
    try {
      const res = await fetch(`/api/face-rejection-logs?limit=${FACE_REJECTION_LOG_CAP}`);
      if (!res.ok) {
        let detail = `HTTP ${res.status}`;
        try {
          const errBody = await res.json();
          if (errBody?.error) detail = String(errBody.error);
        } catch {
          // ignore
        }
        throw new Error(detail);
      }
      const data: FaceRejectionLogsResponse = await res.json();
      setPayload(data);
      setErrorMsg(null);
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : 'Gagal memuat log penolakan wajah.');
    } finally {
      inFlightRef.current = false;
      setLoading(false);
      setRefreshing(false);
    }
  }, []);

  useEffect(() => {
    void fetchLogs(true);
  }, [fetchLogs]);

  useEffect(() => {
    if (!autoRefresh) return;
    const timer = window.setInterval(() => {
      if (document.visibilityState === 'visible') {
        void fetchLogs(false);
      }
    }, 5000);
    return () => window.clearInterval(timer);
  }, [autoRefresh, fetchLogs]);

  const allLogs = useMemo(
    () => clampRejectionLogs(payload?.logs ?? [], payload?.cap ?? FACE_REJECTION_LOG_CAP),
    [payload]
  );

  // Hitung ringkasan rasio berdasar seluruh log tersimpan (hingga 1000 entri) atau subset kamera terpilih
  const cameraScopedLogs = useMemo(() => {
    if (cameraFilter === 'ALL') return allLogs;
    return allLogs.filter((l) => l.camera_id === cameraFilter);
  }, [allLogs, cameraFilter]);

  const breakdown = useMemo(() => summarizeRejectionCauses(cameraScopedLogs), [cameraScopedLogs]);

  const filteredLogs = useMemo(
    () =>
      filterRejectionLogs(allLogs, {
        stage: stageFilter,
        cameraId: cameraFilter,
        reasonCode: reasonFilter,
        search: searchQuery,
      }),
    [allLogs, stageFilter, cameraFilter, reasonFilter, searchQuery]
  );

  const cameraOptions = useMemo(() => {
    const map = new Map<number, string>();
    for (const c of cameras) {
      map.set(c.id, c.nama_kamera);
    }
    for (const c of payload?.cameras ?? []) {
      if (!map.has(c.id)) map.set(c.id, c.nama_kamera);
    }
    for (const l of allLogs) {
      if (!map.has(l.camera_id)) map.set(l.camera_id, l.camera_name);
    }
    return Array.from(map.entries())
      .map(([id, nama]) => ({ id, nama }))
      .sort((a, b) => a.id - b.id);
  }, [cameras, payload?.cameras, allLogs]);

  const reasonOptions = useMemo(() => {
    const map = new Map<string, { code: string; label: string; count: number }>();
    for (const r of breakdown.byReason) {
      map.set(r.reason_code, { code: r.reason_code, label: r.reason_label, count: r.count });
    }
    return Array.from(map.values());
  }, [breakdown.byReason]);

  const hasActiveFilter =
    stageFilter !== 'ALL' ||
    cameraFilter !== 'ALL' ||
    reasonFilter !== 'ALL' ||
    searchQuery.trim().length > 0;

  const resetFilters = () => {
    setStageFilter('ALL');
    setCameraFilter('ALL');
    setReasonFilter('ALL');
    setSearchQuery('');
  };

  const handleExportCsv = () => {
    const csv = buildRejectionLogsCsv(filteredLogs);
    const blob = new Blob([csv], { type: 'text/csv;charset=utf-8;' });
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = `log-penolakan-wajah-${new Date().toISOString().slice(0, 10)}.csv`;
    document.body.appendChild(a);
    a.click();
    document.body.removeChild(a);
    URL.revokeObjectURL(url);
    onNotify?.(`Export CSV selesai (${filteredLogs.length} baris).`, 'ok');
  };

  const handleClearLogs = async () => {
    setClearing(true);
    try {
      const res = await fetch('/api/face-rejection-logs', { method: 'DELETE' });
      const data = await res.json().catch(() => ({}));
      if (!res.ok) {
        throw new Error(data?.error || `HTTP ${res.status}`);
      }
      setConfirmClear(false);
      resetFilters();
      onNotify?.(`Berhasil mengosongkan ${Number(data.deleted ?? 0)} log penolakan wajah.`, 'ok');
      await fetchLogs(false);
    } catch (err) {
      onNotify?.(err instanceof Error ? err.message : 'Gagal menghapus log penolakan.', 'err');
    } finally {
      setClearing(false);
    }
  };

  const stageCounts = useMemo(() => {
    const map = new Map<FaceRejectionStage, number>();
    for (const st of breakdown.byStage) {
      map.set(st.stage, st.count);
    }
    return map;
  }, [breakdown.byStage]);

  return (
    <div className="space-y-5">
      {/* Header Context & Actions */}
      <section className="bg-white border border-slate-200 rounded-lg p-5">
        <div className="flex flex-col lg:flex-row lg:items-start lg:justify-between gap-4">
          <div className="min-w-0 flex-1">
            <div className="flex items-center gap-2">
              <AlertOctagon className="w-4 h-4 text-red-700 shrink-0" />
              <h2 className="text-sm font-bold text-slate-900">
                Log Penolakan Deteksi &amp; Pencocokan Wajah (Maks {FACE_REJECTION_LOG_CAP.toLocaleString('id-ID')} Log Terbaru)
              </h2>
            </div>
            <p className="text-xs text-slate-600 mt-1 max-w-3xl">
              Hanya mencatat kejadian ketika gambar/wajah <strong>ditolak</strong> pada tahap Deteksi, Snapshot Gate, Pencocokan 1:N, atau Voting — lengkap dengan perbandingan nilai terukur terhadap ambang batas serta mengikuti kuota total log 1 GB mode <strong>Timpah Log Baru</strong> (otomatis menimpah log terlama saat penuh).
            </p>
          </div>

          <div className="flex flex-wrap items-center gap-2">
            <label className="inline-flex items-center gap-1.5 px-2.5 py-1.5 text-xs text-slate-700 bg-slate-50 border border-slate-200 rounded-md cursor-pointer select-none whitespace-nowrap">
              <input
                type="checkbox"
                checked={autoRefresh}
                onChange={(e) => setAutoRefresh(e.target.checked)}
                className="rounded border-slate-300"
              />
              <span>Auto 5 dtk</span>
            </label>

            <button
              type="button"
              onClick={() => void fetchLogs(false)}
              disabled={refreshing}
              className="inline-flex items-center gap-1.5 px-3 py-1.5 text-xs font-medium text-slate-700 bg-white border border-slate-300 hover:bg-slate-50 disabled:opacity-50 rounded-md whitespace-nowrap shrink-0"
            >
              <RefreshCw className={`w-3.5 h-3.5 ${refreshing ? 'animate-spin' : ''}`} />
              Muat Ulang
            </button>

            <button
              type="button"
              onClick={handleExportCsv}
              disabled={filteredLogs.length === 0}
              className="inline-flex items-center gap-1.5 px-3 py-1.5 text-xs font-medium text-slate-700 bg-white border border-slate-300 hover:bg-slate-50 disabled:opacity-40 rounded-md whitespace-nowrap shrink-0"
            >
              <Download className="w-3.5 h-3.5" />
              Export CSV
            </button>

            {onNavigateToSettings && (
              <button
                type="button"
                onClick={onNavigateToSettings}
                className="inline-flex items-center gap-1.5 px-3 py-1.5 text-xs font-semibold text-blue-700 bg-blue-50 border border-blue-200 hover:bg-blue-100 rounded-md whitespace-nowrap shrink-0"
              >
                <SlidersHorizontal className="w-3.5 h-3.5" />
                Kalibrasi Threshold
              </button>
            )}

            {currentUserRole === 'ADMIN' && (
              !confirmClear ? (
                <button
                  type="button"
                  onClick={() => setConfirmClear(true)}
                  disabled={allLogs.length === 0}
                  className="inline-flex items-center gap-1.5 px-3 py-1.5 text-xs font-medium text-red-700 bg-white border border-red-200 hover:bg-red-50 disabled:opacity-40 rounded-md whitespace-nowrap shrink-0"
                >
                  <Trash2 className="w-3.5 h-3.5" />
                  Kosongkan Log
                </button>
              ) : (
                <div className="inline-flex items-center gap-1.5 bg-red-50 border border-red-200 rounded-md px-2 py-1">
                  <button
                    type="button"
                    disabled={clearing}
                    onClick={() => void handleClearLogs()}
                    className="px-2 py-1 text-xs font-semibold text-white bg-red-700 hover:bg-red-800 disabled:opacity-50 rounded whitespace-nowrap"
                  >
                    {clearing ? 'Menghapus...' : 'Ya, Hapus Semua'}
                  </button>
                  <button
                    type="button"
                    disabled={clearing}
                    onClick={() => setConfirmClear(false)}
                    className="px-2 py-1 text-xs text-slate-700 bg-white border border-slate-300 rounded whitespace-nowrap"
                  >
                    Batal
                  </button>
                </div>
              )
            )}
          </div>
        </div>
      </section>

      {errorMsg && (
        <section
          role="alert"
          className="bg-red-50 border border-red-200 rounded-lg p-4 flex flex-wrap items-center justify-between gap-3"
        >
          <div className="text-xs text-red-900">
            <span className="font-semibold">Gagal memuat log penolakan wajah:</span>{' '}
            <span className="font-mono">{errorMsg}</span>
          </div>
          <button
            type="button"
            onClick={() => void fetchLogs(true)}
            className="px-3 py-1.5 text-xs font-semibold text-red-800 bg-white border border-red-300 hover:bg-red-100 rounded-md whitespace-nowrap"
          >
            Coba Lagi
          </button>
        </section>
      )}

      {/* 4 Summary KPI Cards */}
      <section aria-label="Ringkasan Rasio Penolakan Wajah">
        <div className="grid grid-cols-2 lg:grid-cols-4 gap-3">
          <div className="bg-white border border-slate-200 rounded-lg p-4">
            <div className="text-xs font-medium text-slate-500">Kapasitas Buffer FIFO</div>
            <div className="text-2xl font-bold font-mono tabular-nums text-slate-900 mt-1">
              {allLogs.length.toLocaleString('id-ID')}
              <span className="text-sm font-normal text-slate-400"> / {(payload?.cap ?? FACE_REJECTION_LOG_CAP).toLocaleString('id-ID')}</span>
            </div>
            <div className="text-xs text-slate-500 mt-1">
              {cameraFilter === 'ALL'
                ? 'Otomatis pangkas log terlama > 1.000'
                : `${cameraScopedLogs.length} log pada kamera terpilih`}
            </div>
          </div>

          <div className="bg-white border border-slate-200 rounded-lg p-4">
            <div className="text-xs font-medium text-slate-500">Penyebab Dominan</div>
            {breakdown.dominantReason ? (
              <>
                <div className="text-sm font-bold text-slate-900 mt-1 leading-snug line-clamp-2" title={breakdown.dominantReason.reason_label}>
                  {breakdown.dominantReason.reason_label}
                </div>
                <div className="text-xs font-mono tabular-nums text-red-700 mt-1">
                  {(breakdown.dominantReason.ratio * 100).toFixed(1)}% ({breakdown.dominantReason.count}x · avg{' '}
                  {formatNumericValue(breakdown.dominantReason.avg_measured, breakdown.dominantReason.unit)} vs{' '}
                  {formatNumericValue(breakdown.dominantReason.avg_threshold, breakdown.dominantReason.unit)})
                </div>
              </>
            ) : (
              <>
                <div className="text-2xl font-bold font-mono text-slate-400 mt-1">-</div>
                <div className="text-xs text-slate-400 mt-1">Belum ada penolakan tercatat</div>
              </>
            )}
          </div>

          <div className="bg-white border border-slate-200 rounded-lg p-4">
            <div className="text-xs font-medium text-slate-500">Rasio Deteksi &amp; Snapshot Gate</div>
            <div className="text-2xl font-bold font-mono tabular-nums text-amber-700 mt-1">
              {(breakdown.detectionAndGateRatio * 100).toFixed(1)}%
            </div>
            <div className="text-xs font-mono tabular-nums text-slate-500 mt-1">
              {breakdown.detectionAndGateCount} dari {breakdown.total} penolakan (ukuran, blur, pose, IOI)
            </div>
          </div>

          <div className="bg-white border border-slate-200 rounded-lg p-4">
            <div className="text-xs font-medium text-slate-500">Rasio Pencocokan &amp; Voting</div>
            <div className="text-2xl font-bold font-mono tabular-nums text-red-700 mt-1">
              {(breakdown.matchingAndVotingRatio * 100).toFixed(1)}%
            </div>
            <div className="text-xs font-mono tabular-nums text-slate-500 mt-1">
              {breakdown.matchingAndVotingCount} dari {breakdown.total} penolakan (cosine 1:N, margin, vote)
            </div>
          </div>
        </div>
      </section>

      {/* Ratio Breakdown Card */}
      <section className="bg-white border border-slate-200 rounded-lg p-5 space-y-4">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div>
            <h3 className="text-sm font-semibold text-slate-900">
              Rasio Penyebab Penolakan (Berdasarkan Nilai Terukur)
            </h3>
            <p className="text-xs text-slate-500 mt-0.5">
              Klik salah satu penyebab untuk menyaring daftar log di bawah. Rata-rata nilai terukur dibandingkan langsung dengan ambang batas aktif.
            </p>
          </div>
          {reasonFilter !== 'ALL' && (
            <button
              type="button"
              onClick={() => setReasonFilter('ALL')}
              className="inline-flex items-center gap-1 text-xs font-medium text-blue-700 hover:underline whitespace-nowrap"
            >
              <X className="w-3.5 h-3.5" />
              Hapus Filter Penyebab
            </button>
          )}
        </div>

        {loading && !payload ? (
          <div className="py-6 text-xs text-slate-500">Menghitung rasio penolakan wajah...</div>
        ) : breakdown.byReason.length === 0 ? (
          <div className="py-6 text-xs text-slate-500 border border-dashed border-slate-200 rounded-md px-4">
            Belum ada data penolakan untuk dihitung rasionya. Saat kamera RTSP, upload foto enrollment, atau pencocokan wajah 1:N menolak kandidat, rasio penyebab dan nilai ambang akan muncul otomatis di sini.
          </div>
        ) : (
          <div className="space-y-2.5">
            {breakdown.byReason.map((item) => {
              const pct = (item.ratio * 100).toFixed(1);
              const active = reasonFilter === item.reason_code;
              const unitSuffix = item.unit && item.unit !== '°' ? ` ${item.unit}` : '';
              return (
                <button
                  key={item.reason_code}
                  type="button"
                  onClick={() =>
                    setReasonFilter((prev) => (prev === item.reason_code ? 'ALL' : item.reason_code))
                  }
                  className={`w-full text-left rounded-md border p-3 transition-colors ${
                    active
                      ? 'bg-blue-50/70 border-blue-300'
                      : 'bg-slate-50/50 border-slate-200 hover:bg-slate-50'
                  }`}
                >
                  <div className="flex flex-wrap items-baseline justify-between gap-2 text-xs">
                    <div className="flex flex-wrap items-baseline gap-2 min-w-0">
                      <span className={`font-mono font-semibold ${stageTextTone(item.stage)}`}>
                        {item.stage}
                      </span>
                      <span className="text-slate-300">·</span>
                      <span className="font-semibold text-slate-900">{item.reason_label}</span>
                      <span className="font-mono text-[11px] text-slate-500">({item.reason_code})</span>
                    </div>
                    <div className="flex flex-wrap items-baseline gap-x-3 gap-y-0.5 font-mono tabular-nums">
                      <span className="text-slate-700">
                        Rata-rata:{' '}
                        <strong className="text-slate-900">
                          {formatNumericValue(item.avg_measured, item.unit)}
                        </strong>{' '}
                        <span className="text-slate-400">vs batas</span>{' '}
                        <strong className="text-slate-900">
                          {formatNumericValue(item.avg_threshold, item.unit)}
                          {unitSuffix}
                        </strong>
                      </span>
                      <span className="font-bold text-slate-900">
                        {item.count}x ({pct}%)
                      </span>
                    </div>
                  </div>
                  <div className="mt-2 h-1.5 w-full bg-slate-200/80 rounded-sm overflow-hidden">
                    <div
                      className={`h-full ${stageBarColor(item.stage)}`}
                      style={{ width: `${Math.max(2, Math.min(100, item.ratio * 100))}%` }}
                    />
                  </div>
                  <div className="mt-1.5 text-[11px] text-slate-600">
                    Acuan tuning: {getThresholdTuningHint(item.reason_code)}
                  </div>
                </button>
              );
            })}
          </div>
        )}
      </section>

      {/* Filter Bar + Log Table */}
      <section className="bg-white border border-slate-200 rounded-lg p-5 space-y-4">
        <div className="flex flex-wrap items-center justify-between gap-3 border-b border-slate-200 pb-3">
          <div className="flex flex-wrap items-center gap-1.5" role="tablist" aria-label="Filter tahap penolakan">
            {STAGE_TABS.map((tab) => {
              const active = stageFilter === tab.id;
              const count =
                tab.id === 'ALL'
                  ? cameraScopedLogs.length
                  : (stageCounts.get(tab.id) ?? 0);
              return (
                <button
                  key={tab.id}
                  type="button"
                  role="tab"
                  aria-selected={active}
                  onClick={() => setStageFilter(tab.id)}
                  className={`px-3 py-1.5 text-xs font-medium rounded-md transition-colors whitespace-nowrap shrink-0 ${
                    active
                      ? 'bg-slate-900 text-white'
                      : 'bg-slate-100 text-slate-700 hover:bg-slate-200'
                  }`}
                >
                  {tab.label}{' '}
                  <span className={`ml-1 font-mono tabular-nums ${active ? 'text-slate-300' : 'text-slate-500'}`}>
                    {count}
                  </span>
                </button>
              );
            })}
          </div>

          <div className="text-xs font-mono tabular-nums text-slate-500">
            Menampilkan <strong className="text-slate-900">{filteredLogs.length}</strong> dari{' '}
            <strong className="text-slate-900">{allLogs.length}</strong> log
          </div>
        </div>

        <div className="grid grid-cols-1 md:grid-cols-12 gap-3">
          <div className="md:col-span-3">
            <label htmlFor="rejection-camera-filter" className="block text-[11px] font-medium text-slate-500 mb-1">
              Kamera / Sumber
            </label>
            <select
              id="rejection-camera-filter"
              value={cameraFilter === 'ALL' ? 'ALL' : String(cameraFilter)}
              onChange={(e) => setCameraFilter(e.target.value === 'ALL' ? 'ALL' : Number(e.target.value))}
              className="w-full px-2.5 py-1.5 text-xs border border-slate-300 rounded-md bg-white text-slate-900"
            >
              <option value="ALL">Semua Kamera &amp; Upload</option>
              <option value="0">Upload / Foto Statis (#0)</option>
              {cameraOptions
                .filter((c) => c.id !== 0)
                .map((c) => (
                  <option key={c.id} value={c.id}>
                    #{c.id} — {c.nama}
                  </option>
                ))}
            </select>
          </div>

          <div className="md:col-span-4">
            <label htmlFor="rejection-reason-filter" className="block text-[11px] font-medium text-slate-500 mb-1">
              Penyebab Spesifik
            </label>
            <select
              id="rejection-reason-filter"
              value={reasonFilter}
              onChange={(e) => setReasonFilter(e.target.value)}
              className="w-full px-2.5 py-1.5 text-xs border border-slate-300 rounded-md bg-white text-slate-900"
            >
              <option value="ALL">Semua Penyebab Penolakan</option>
              {reasonOptions.map((r) => (
                <option key={r.code} value={r.code}>
                  {r.label} ({r.count}x)
                </option>
              ))}
            </select>
          </div>

          <div className="md:col-span-5">
            <label htmlFor="rejection-search-input" className="block text-[11px] font-medium text-slate-500 mb-1">
              Cari Detail / Track / Kode / Nama Siswa
            </label>
            <div className="flex items-center gap-2">
              <div className="relative flex-1">
                <Search className="w-3.5 h-3.5 text-slate-400 absolute left-2.5 top-1/2 -translate-y-1/2 pointer-events-none" />
                <input
                  id="rejection-search-input"
                  type="text"
                  value={searchQuery}
                  onChange={(e) => setSearchQuery(e.target.value)}
                  placeholder="Misal: track #4, yaw, cosine, blur, snapshot..."
                  className="w-full pl-8 pr-3 py-1.5 text-xs border border-slate-300 rounded-md bg-white text-slate-900"
                />
              </div>
              {hasActiveFilter && (
                <button
                  type="button"
                  onClick={resetFilters}
                  className="px-2.5 py-1.5 text-xs font-medium text-slate-700 bg-slate-100 hover:bg-slate-200 rounded-md whitespace-nowrap shrink-0"
                >
                  Reset
                </button>
              )}
            </div>
          </div>
        </div>

        {loading && !payload ? (
          <div className="py-12 text-center text-xs text-slate-500">
            Memuat log penolakan deteksi &amp; pencocokan wajah...
          </div>
        ) : allLogs.length === 0 ? (
          <div className="py-12 text-center border border-dashed border-slate-200 rounded-md px-4">
            <div className="text-sm font-semibold text-slate-800">
              Belum ada penolakan deteksi atau pencocokan wajah
            </div>
            <p className="text-xs text-slate-500 mt-1 max-w-lg mx-auto">
              Halaman ini hanya merekam gambar atau wajah yang ditolak beserta angka perbandingannya terhadap ambang batas. Log akan terisi otomatis saat worker kamera atau proses pencocokan menolak kandidat.
            </p>
          </div>
        ) : filteredLogs.length === 0 ? (
          <div className="py-10 text-center border border-dashed border-slate-200 rounded-md px-4 space-y-2">
            <div className="text-sm font-semibold text-slate-800">
              Tidak ada log yang cocok dengan filter aktif
            </div>
            <button
              type="button"
              onClick={resetFilters}
              className="px-3 py-1.5 text-xs font-semibold text-blue-700 bg-blue-50 border border-blue-200 hover:bg-blue-100 rounded-md"
            >
              Reset Semua Filter
            </button>
          </div>
        ) : (
          <>
            <div className="md:hidden divide-y divide-slate-200 border border-slate-200 rounded-md">
              {filteredLogs.map((entry) => {
                const dt = formatWibDateTime(entry.created_at);
                const { comparison, deltaText } = formatMeasuredVsThreshold(entry);
                const metricLine = formatMetricSummary(entry.metrics);
                return (
                  <article key={entry.id} className="p-3 space-y-2 bg-white">
                    <div className="flex items-start justify-between gap-2 text-xs">
                      <div className="min-w-0">
                        <div className="font-medium text-slate-900 truncate">{entry.camera_name}</div>
                        <div className="text-[11px] font-mono text-slate-500">
                          {PASS_MODE_LABELS[entry.pass_mode] ?? entry.pass_mode}
                        </div>
                      </div>
                      <div className="text-right font-mono tabular-nums shrink-0">
                        <div className="font-semibold text-slate-900">{dt.time}</div>
                        <div className="text-[11px] text-slate-400">{dt.date} · #{entry.id}</div>
                      </div>
                    </div>

                    <div className="flex flex-wrap items-baseline justify-between gap-2 text-xs border-t border-slate-100 pt-2">
                      <div className="min-w-0">
                        <div className="flex flex-wrap items-baseline gap-1.5">
                          <span className={`font-mono text-[11px] font-bold ${stageTextTone(entry.stage)}`}>
                            {STAGE_LABELS[entry.stage]}
                          </span>
                          <span className="text-slate-300">·</span>
                          <span className="font-semibold text-slate-900">{entry.reason_label}</span>
                        </div>
                        <div className="text-[11px] font-mono text-slate-400">{entry.reason_code}</div>
                      </div>
                      <div className="font-mono tabular-nums text-right shrink-0">
                        <div className="font-bold text-red-700">{comparison}</div>
                        <div className="text-[11px] text-slate-500">selisih {deltaText}</div>
                      </div>
                    </div>

                    <div className="text-xs text-slate-800">{entry.detail_text}</div>
                    {metricLine && (
                      <div className="text-[11px] font-mono text-slate-500 break-words">
                        {metricLine}
                      </div>
                    )}
                  </article>
                );
              })}
            </div>

            <div className="hidden md:block">
              <div
                tabIndex={0}
                role="region"
                aria-label="Tabel Log Penolakan Deteksi dan Pencocokan Wajah"
                className="table-wrapper border border-slate-200"
              >
                <table className="w-full text-left text-xs">
                  <thead>
                    <tr className="border-b border-slate-200 text-slate-600 bg-slate-50">
                      <th className="py-2.5 px-3 font-semibold whitespace-nowrap">Waktu (WIB)</th>
                      <th className="py-2.5 px-3 font-semibold whitespace-nowrap">Kamera &amp; Pass</th>
                      <th className="py-2.5 px-3 font-semibold whitespace-nowrap">Tahap &amp; Penyebab Penolakan</th>
                      <th className="py-2.5 px-3 font-semibold text-right whitespace-nowrap">Nilai Terukur vs Batas</th>
                      <th className="py-2.5 px-3 font-semibold">Detail Nilai &amp; Metrik</th>
                    </tr>
                  </thead>
                  <tbody className="divide-y divide-slate-100">
                    {filteredLogs.map((entry) => {
                      const dt = formatWibDateTime(entry.created_at);
                      const { comparison, deltaText } = formatMeasuredVsThreshold(entry);
                      const metricLine = formatMetricSummary(entry.metrics);
                      return (
                        <tr key={entry.id} className="hover:bg-slate-50/80 align-top">
                          <td className="py-2.5 px-3 font-mono tabular-nums whitespace-nowrap text-slate-700">
                            <div className="font-semibold text-slate-900">{dt.time}</div>
                            <div className="text-[11px] text-slate-400">{dt.date} · #{entry.id}</div>
                          </td>
                          <td className="py-2.5 px-3 whitespace-nowrap">
                            <div className="font-medium text-slate-900">{entry.camera_name}</div>
                            <div className="text-[11px] font-mono text-slate-500">
                              {PASS_MODE_LABELS[entry.pass_mode] ?? entry.pass_mode}
                            </div>
                          </td>
                          <td className="py-2.5 px-3">
                            <div className="flex flex-wrap items-baseline gap-1.5">
                              <span className={`font-mono text-[11px] font-bold ${stageTextTone(entry.stage)}`}>
                                {STAGE_LABELS[entry.stage]}
                              </span>
                              <span className="text-slate-300">·</span>
                              <span className="font-semibold text-slate-900">{entry.reason_label}</span>
                            </div>
                            <div className="text-[11px] font-mono text-slate-400 mt-0.5">{entry.reason_code}</div>
                          </td>
                          <td className="py-2.5 px-3 text-right font-mono tabular-nums whitespace-nowrap">
                            <div className="font-bold text-red-700">{comparison}</div>
                            <div className="text-[11px] text-slate-500">selisih {deltaText}</div>
                          </td>
                          <td className="py-2.5 px-3 min-w-[260px]">
                            <div className="text-slate-800">{entry.detail_text}</div>
                            {metricLine && (
                              <div className="text-[11px] font-mono text-slate-500 mt-0.5 break-words">
                                {metricLine}
                              </div>
                            )}
                          </td>
                        </tr>
                      );
                    })}
                  </tbody>
                </table>
              </div>
            </div>
          </>
        )}
      </section>
    </div>
  );
};
