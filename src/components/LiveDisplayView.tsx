import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  Activity,
  AlertTriangle,
  ArrowLeft,
  Camera,
  CheckCircle2,
  LogOut,
  Maximize2,
  Minimize2,
  Play,
  RefreshCw,
  SlidersHorizontal,
  Sparkles,
  UserCheck,
  Volume2,
  VolumeX,
  Wifi,
  WifiOff,
} from 'lucide-react';
import { useDisplayTts } from '../hooks/useDisplayTts';
import { useMjpegStream } from '../hooks/useMjpegStream';
import { resolveCameraCaptureWidth, parseResolutionDimensions } from '../lib/attendanceEngine';
import {
  computeBoundingBoxPercent,
  DISPLAY_CAMERA_STORAGE_KEY,
  formatSimilarityPercent,
  getJakartaDateKey,
  mergeDisplayCaptures,
  mergeDisplayMatches,
  parseDisplayCameraId,
  prependDisplayCapture,
  prependDisplayMatch,
  shouldAcceptCameraEvent,
} from '../lib/liveDisplay';
import type {
  DisplayCameraOption,
  DisplayCaptureItem,
  DisplayFaceBox,
  DisplayMatchItem,
  DisplayStateResponse,
  UserRole,
} from '../types';
import { CameraSelectorModal } from './display/CameraSelectorModal';
import { CaptureStrip } from './display/CaptureStrip';
import { MatchCardList } from './display/MatchCardList';

interface LiveDisplayViewProps {
  schoolName: string;
  userRole: UserRole;
  userName: string;
  initialCameraId?: number | null;
  onBackToDashboard?: () => void;
  onLogout: () => void;
}

interface DetectionPopupState {
  detectionId: string;
  studentName: string;
  kelas: string;
  matchPct: string;
  cameraName: string;
  gateName: string;
  status: string;
  snapshotPath: string | null;
  anonymous: boolean;
  expiresAtMs: number;
}

const LiveClock: React.FC<{ onDateRollover: (dateKey: string) => void }> = React.memo(
  ({ onDateRollover }) => {
    const [clockNow, setClockNow] = useState(() => new Date());
    const dateKeyRef = useRef<string>(getJakartaDateKey(clockNow));

    useEffect(() => {
      const id = window.setInterval(() => {
        const next = new Date();
        setClockNow(next);
        const nextKey = getJakartaDateKey(next);
        if (nextKey !== dateKeyRef.current) {
          dateKeyRef.current = nextKey;
          onDateRollover(nextKey);
        }
      }, 1000);
      return () => window.clearInterval(id);
    }, [onDateRollover]);

    const formattedClock = useMemo(() => {
      try {
        return new Intl.DateTimeFormat('id-ID', {
          timeZone: 'Asia/Jakarta',
          hour: '2-digit',
          minute: '2-digit',
          second: '2-digit',
          hour12: false,
        }).format(clockNow);
      } catch {
        return clockNow.toTimeString().slice(0, 8);
      }
    }, [clockNow]);

    const formattedDate = useMemo(() => {
      try {
        return new Intl.DateTimeFormat('id-ID', {
          timeZone: 'Asia/Jakarta',
          weekday: 'long',
          day: '2-digit',
          month: 'short',
          year: 'numeric',
        }).format(clockNow);
      } catch {
        return clockNow.toISOString().slice(0, 10);
      }
    }, [clockNow]);

    return (
      <div className="text-right font-mono tabular-nums px-2 border-r border-slate-800 pr-3">
        <div className="text-sm sm:text-base font-bold text-white leading-tight">
          {formattedClock} <span className="text-[10px] text-slate-400 font-normal">WIB</span>
        </div>
        <div className="text-[10px] text-slate-400 leading-tight">{formattedDate}</div>
      </div>
    );
  }
);

LiveClock.displayName = 'LiveClock';

export const LiveDisplayView: React.FC<LiveDisplayViewProps> = ({
  schoolName,
  userRole,
  userName,
  initialCameraId,
  onBackToDashboard,
  onLogout,
}) => {
  const containerRef = useRef<HTMLDivElement | null>(null);
  const stateAbortRef = useRef<AbortController | null>(null);
  const stateInFlightRef = useRef<boolean>(false);

  const [cameras, setCameras] = useState<DisplayCameraOption[]>([]);
  const [camerasLoading, setCamerasLoading] = useState(true);
  const [camerasError, setCamerasError] = useState('');
  const [effectiveSchoolName, setEffectiveSchoolName] = useState(schoolName);

  const [selectedCameraId, setSelectedCameraId] = useState<number | null>(null);
  const [selectorOpen, setSelectorOpen] = useState(false);

  const [displayState, setDisplayState] = useState<DisplayStateResponse | null>(null);
  const [matches, setMatches] = useState<DisplayMatchItem[]>([]);
  const [captures, setCaptures] = useState<DisplayCaptureItem[]>([]);
  const [highlightedKey, setHighlightedKey] = useState<string | null>(null);
  const [popupDetection, setPopupDetection] = useState<DetectionPopupState | null>(null);
  const [popupImgFailed, setPopupImgFailed] = useState(false);
  const [activeFaceBox, setActiveFaceBox] = useState<DisplayFaceBox | null>(null);

  const [wsStatus, setWsStatus] = useState<'connected' | 'reconnecting' | 'offline'>('offline');
  const [isFullscreen, setIsFullscreen] = useState(false);
  const [mobilePanel, setMobilePanel] = useState<'all' | 'stream' | 'matches'>('all');
  const [simBusy, setSimBusy] = useState(false);

  const tts = useDisplayTts();
  const { resetQueueAndCooldowns, enqueueStudentCall, unlocked, muted, toggleMute, speakingKey, lastSpokenText, unlockDisplay } = tts;

  // Pantau status fullscreen browser
  useEffect(() => {
    const onFsChange = () => {
      setIsFullscreen(Boolean(document.fullscreenElement));
    };
    document.addEventListener('fullscreenchange', onFsChange);
    return () => document.removeEventListener('fullscreenchange', onFsChange);
  }, []);

  const loadCameras = useCallback(async () => {
    setCamerasLoading(true);
    setCamerasError('');
    try {
      const res = await fetch('/api/display/cameras');
      if (res.status === 401) {
        onLogout();
        return;
      }
      if (!res.ok) {
        throw new Error(`Gagal memuat daftar kamera (HTTP ${res.status})`);
      }
      const data = await res.json();
      const list: DisplayCameraOption[] = Array.isArray(data.cameras) ? data.cameras : [];
      setCameras(list);
      if (data.school_name) setEffectiveSchoolName(String(data.school_name));

      const availableIds = list.map((c) => c.id);
      let stored: string | null = null;
      try {
        stored = window.localStorage.getItem(DISPLAY_CAMERA_STORAGE_KEY);
      } catch {
        stored = null;
      }
      const initialSearch =
        initialCameraId && initialCameraId > 0
          ? `?camera_id=${initialCameraId}`
          : window.location.search;
      const resolvedId = parseDisplayCameraId({
        search: initialSearch,
        storedValue: stored,
        availableCameraIds: availableIds,
      });

      setSelectedCameraId((prev) => {
        if (prev && availableIds.includes(prev)) return prev;
        return resolvedId;
      });
      if (!resolvedId) {
        setSelectorOpen(true);
      }
    } catch (err) {
      setCamerasError(err instanceof Error ? err.message : 'Gagal memuat daftar kamera.');
      setSelectorOpen(true);
    } finally {
      setCamerasLoading(false);
    }
  }, [initialCameraId, onLogout]);

  useEffect(() => {
    void loadCameras();
  }, [loadCameras]);

  const selectCamera = useCallback(
    (camId: number) => {
      resetQueueAndCooldowns();
      stateAbortRef.current?.abort();
      setMatches([]);
      setCaptures([]);
      setPopupDetection(null);
      setActiveFaceBox(null);
      setHighlightedKey(null);
      setSelectedCameraId(camId);
      setSelectorOpen(false);
      try {
        window.localStorage.setItem(DISPLAY_CAMERA_STORAGE_KEY, String(camId));
        const url = new URL(window.location.href);
        url.pathname = '/display';
        url.searchParams.set('camera_id', String(camId));
        window.history.replaceState({}, '', `${url.pathname}${url.search}`);
      } catch {
        // ignore URL/storage errors
      }
    },
    [resetQueueAndCooldowns]
  );

  const loadDisplayState = useCallback(
    async (camId: number, force = false) => {
      if (stateInFlightRef.current && !force) return;
      if (force) {
        stateAbortRef.current?.abort();
      }
      const controller = new AbortController();
      stateAbortRef.current = controller;
      stateInFlightRef.current = true;
      try {
        const res = await fetch(`/api/display/state?camera_id=${encodeURIComponent(String(camId))}`, {
          signal: controller.signal,
          cache: 'no-store',
        });
        if (res.status === 401) {
          onLogout();
          return;
        }
        if (!res.ok) return;
        const data: DisplayStateResponse = await res.json();
        if (Number(data.camera?.id) !== camId) return;

        setDisplayState(data);
        if (data.school_name) setEffectiveSchoolName(data.school_name);

        const mappedMatches: DisplayMatchItem[] = (data.recent_matches ?? [])
          .filter((m) => shouldAcceptCameraEvent(camId, m.camera_id))
          .map((m) => ({
            key: `log-${m.id}`,
            id: m.id,
            detection_id: `DET-${m.id}`,
            camera_id: m.camera_id,
            gate_id: m.gate_id,
            student_id: m.student_id,
            nama: m.nama,
            nickname: m.nickname || m.nama,
            nisn: m.nisn,
            kelas: m.kelas,
            tipe: m.tipe,
            status: m.status,
            similarity: m.similarity,
            confidence: m.confidence,
            snapshot_path: m.snapshot_path,
            foto_ref: m.foto_ref,
            timestamp: m.timestamp,
            verified: true,
          }));
        setMatches((prev) => mergeDisplayMatches(prev, mappedMatches, 10));

        const scopedCaptures = (data.recent_captures ?? []).filter((c) =>
          shouldAcceptCameraEvent(camId, c.camera_id)
        );
        setCaptures((prev) => mergeDisplayCaptures(prev, scopedCaptures, 20));
      } catch {
        // ignore transient polling/abort failure
      } finally {
        if (stateAbortRef.current === controller) {
          stateAbortRef.current = null;
          stateInFlightRef.current = false;
        }
      }
    },
    [onLogout]
  );

  // Muat state kamera terpilih setiap kali selectedCameraId berubah
  useEffect(() => {
    if (!selectedCameraId) return;
    void loadDisplayState(selectedCameraId, true);
    return () => {
      stateAbortRef.current?.abort();
    };
  }, [selectedCameraId, loadDisplayState]);

  const handleDateRollover = useCallback(() => {
    resetQueueAndCooldowns();
    setMatches([]);
    setCaptures([]);
    setPopupDetection(null);
    setActiveFaceBox(null);
    setHighlightedKey(null);
    if (selectedCameraId) {
      void loadDisplayState(selectedCameraId, true);
    }
  }, [selectedCameraId, loadDisplayState, resetQueueAndCooldowns]);

  useEffect(() => {
    setPopupImgFailed(false);
  }, [popupDetection?.detectionId, popupDetection?.snapshotPath]);

  // Auto-clear popup & bounding box hanya saat salah satu aktif (0 idle render!)
  useEffect(() => {
    if (!popupDetection && !activeFaceBox) return;
    const timer = window.setInterval(() => {
      const now = Date.now();
      setPopupDetection((prev) => (prev && now >= prev.expiresAtMs ? null : prev));
      setActiveFaceBox((prev) => (prev && now - prev.detectedAtMs > 4500 ? null : prev));
    }, 1000);
    return () => window.clearInterval(timer);
  }, [popupDetection !== null, activeFaceBox !== null]);

  const activeCameraOption = useMemo(
    () => cameras.find((c) => c.id === selectedCameraId) ?? null,
    [cameras, selectedCameraId]
  );

  const gateName = displayState?.gate?.nama_gerbang ?? activeCameraOption?.gate_nama ?? 'Gerbang Sekolah';
  const cameraName = displayState?.camera?.nama_kamera ?? activeCameraOption?.nama_kamera ?? (selectedCameraId ? `Kamera #${selectedCameraId}` : '-');
  const camResolution = displayState?.camera?.resolusi ?? activeCameraOption?.resolusi ?? '1920x1080';
  const camFrameDims = useMemo(() => {
    const rawDims = parseResolutionDimensions(camResolution);
    const capW = resolveCameraCaptureWidth(
      camResolution,
      0,
      displayState?.camera?.capture_max_width ?? activeCameraOption?.capture_max_width
    );
    const scale = rawDims.width > 0 ? Math.min(1, capW / rawDims.width) : 1;
    return {
      width: capW,
      height: Math.max(2, Math.round(rawDims.height * scale)),
    };
  }, [camResolution, displayState?.camera?.capture_max_width, activeCameraOption?.capture_max_width]);

  const displayMetaRef = useRef({
    cameraName,
    gateName,
    gateId: activeCameraOption?.gate_id ?? 1,
    frameWidth: camFrameDims.width,
    frameHeight: camFrameDims.height,
  });
  displayMetaRef.current = {
    cameraName,
    gateName,
    gateId: activeCameraOption?.gate_id ?? 1,
    frameWidth: camFrameDims.width,
    frameHeight: camFrameDims.height,
  };

  // WebSocket realtime aktif selama halaman terbuka & kamera dipilih (ditutup bersih saat tab ditutup)
  useEffect(() => {
    if (!selectedCameraId || !unlocked) {
      setWsStatus('offline');
      return;
    }

    let disposed = false;
    let ws: WebSocket | null = null;
    let reconnectTimer: number | null = null;
    let refreshTimer: number | null = null;
    let attempt = 0;

    const scheduleStateRefresh = () => {
      if (refreshTimer || disposed) return;
      refreshTimer = window.setTimeout(() => {
        refreshTimer = null;
        if (!disposed) void loadDisplayState(selectedCameraId);
      }, 600);
    };

    const connect = () => {
      if (disposed) return;
      const protocol = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
      try {
        ws = new WebSocket(`${protocol}//${window.location.host}/ws?camera_id=${selectedCameraId}`);
        ws.onopen = () => {
          if (disposed) return;
          attempt = 0;
          setWsStatus('connected');
          // Sinkronkan ulang statistik bila sempat terputus
          scheduleStateRefresh();
        };
        ws.onmessage = (ev) => {
          if (disposed) return;
          try {
            const msg = JSON.parse(String(ev.data));
            const evName = msg.event ?? msg.type;
            if (evName === 'connected') {
              setWsStatus('connected');
              return;
            }
            // Isolasi ketat per camera_id: abaikan event dari kamera lain atau event tanpa camera_id
            if (!shouldAcceptCameraEvent(selectedCameraId, msg.camera_id)) {
              return;
            }

            const meta = displayMetaRef.current;

            if (evName === 'attendance_updated') {
              scheduleStateRefresh();
              return;
            }

            if (evName === 'face_detected') {
              const ts = String(msg.timestamp || new Date().toTimeString().slice(0, 8));
              const capId = `anon-live-${selectedCameraId}-${msg.cluster_id ?? 'x'}-${ts}-${Date.now()}`;
              const matchPct = formatSimilarityPercent(msg.confidence ?? 0);
              const snapPath = typeof msg.snapshot_path === 'string' && msg.snapshot_path ? msg.snapshot_path : null;

              setCaptures((prev) =>
                prependDisplayCapture(prev, {
                  id: capId,
                  camera_id: selectedCameraId,
                  student_id: null,
                  nama: msg.cluster_id ? `Wajah Anonim #${msg.cluster_id}` : 'Wajah Terdeteksi',
                  kelas: 'Menunggu Verifikasi',
                  status: 'ANONIM',
                  similarity: typeof msg.confidence === 'number' ? msg.confidence : null,
                  snapshot_path: snapPath,
                  timestamp: ts,
                  anonymous: true,
                })
              );

              if (Array.isArray(msg.bbox) && msg.bbox.length === 4) {
                setActiveFaceBox({
                  bbox: [Number(msg.bbox[0]), Number(msg.bbox[1]), Number(msg.bbox[2]), Number(msg.bbox[3])],
                  frameWidth: Number(msg.frame_width) || meta.frameWidth,
                  frameHeight: Number(msg.frame_height) || meta.frameHeight,
                  label: 'Wajah Terdeteksi',
                  matchPct,
                  anonymous: true,
                  detectedAtMs: Date.now(),
                });
              }

              setPopupDetection({
                detectionId: msg.track_id ? `TRK-${msg.track_id}` : `DET-${ts.replace(/:/g, '')}`,
                studentName: msg.cluster_id ? `Wajah Anonim #${msg.cluster_id}` : 'Wajah Baru Terdeteksi',
                kelas: 'Belum Terdaftar',
                matchPct,
                cameraName: meta.cameraName,
                gateName: meta.gateName,
                status: 'TERDETEKSI',
                snapshotPath: snapPath,
                anonymous: true,
                expiresAtMs: Date.now() + 6500,
              });
              return;
            }

            if (evName === 'student_recognized') {
              const studentId = Number(msg.student_id) || 0;
              const nama = String(msg.nama || msg.studentName || 'Siswa');
              const nickname = String(msg.nickname || nama);
              const nisn = String(msg.nisn || '-');
              const kelas = String(msg.kelas || '-');
              const status = String(msg.status || 'HADIR');
              const tipe = String(msg.tipe || 'MASUK');
              const sim = typeof msg.similarity === 'number' ? msg.similarity : typeof msg.confidence === 'number' ? msg.confidence : null;
              const conf = typeof msg.confidence === 'number' ? msg.confidence : sim;
              const ts = String(msg.timestamp || new Date().toTimeString().slice(0, 8));
              const snapshotPath =
                typeof msg.snapshot_path === 'string' && msg.snapshot_path ? msg.snapshot_path : null;
              const fotoRef = typeof msg.foto_ref === 'string' && msg.foto_ref ? msg.foto_ref : null;
              const key = `live-${selectedCameraId}-${studentId}-${ts}`;
              const detectionId = msg.track_id
                ? `DET-${msg.track_id}`
                : `DET-${studentId}-${ts.replace(/:/g, '')}`;

              const matchItem: DisplayMatchItem = {
                key,
                detection_id: detectionId,
                camera_id: selectedCameraId,
                gate_id: Number(msg.gate_id) || meta.gateId,
                student_id: studentId,
                nama,
                nickname,
                nisn,
                kelas,
                tipe,
                status,
                similarity: sim,
                confidence: conf,
                snapshot_path: snapshotPath,
                foto_ref: fotoRef,
                timestamp: ts,
                verified: true,
              };

              setMatches((prev) => prependDisplayMatch(prev, matchItem, 10));
              setHighlightedKey(key);

              const captureImg = snapshotPath || fotoRef;
              setCaptures((prev) =>
                prependDisplayCapture(prev, {
                  id: `cap-${key}`,
                  camera_id: selectedCameraId,
                  student_id: studentId,
                  nama,
                  kelas,
                  status,
                  similarity: sim,
                  snapshot_path: captureImg,
                  timestamp: ts,
                  anonymous: false,
                })
              );

              const matchPct = formatSimilarityPercent(sim ?? conf);
              if (Array.isArray(msg.bbox) && msg.bbox.length === 4) {
                setActiveFaceBox({
                  bbox: [Number(msg.bbox[0]), Number(msg.bbox[1]), Number(msg.bbox[2]), Number(msg.bbox[3])],
                  frameWidth: Number(msg.frame_width) || meta.frameWidth,
                  frameHeight: Number(msg.frame_height) || meta.frameHeight,
                  label: nama,
                  matchPct,
                  anonymous: false,
                  detectedAtMs: Date.now(),
                });
              }

              setPopupDetection({
                detectionId,
                studentName: nama,
                kelas,
                matchPct,
                cameraName: meta.cameraName,
                gateName: meta.gateName,
                status,
                snapshotPath: captureImg,
                anonymous: false,
                expiresAtMs: Date.now() + 8000,
              });

              enqueueStudentCall({
                key,
                studentKey: `stu-${studentId || nama}`,
                nama,
                kelas,
                gateName: meta.gateName,
              });

              scheduleStateRefresh();
            }
          } catch {
            // ignore malformed JSON
          }
        };
        ws.onclose = () => {
          if (disposed) return;
          setWsStatus('reconnecting');
          attempt += 1;
          const delay = Math.min(8000, 1000 + attempt * 1200);
          reconnectTimer = window.setTimeout(connect, delay);
        };
        ws.onerror = () => {
          if (!disposed) {
            setWsStatus('reconnecting');
          }
        };
      } catch {
        setWsStatus('reconnecting');
      }
    };

    const closeAll = () => {
      disposed = true;
      if (refreshTimer) {
        window.clearTimeout(refreshTimer);
        refreshTimer = null;
      }
      if (reconnectTimer) {
        window.clearTimeout(reconnectTimer);
        reconnectTimer = null;
      }
      if (ws) {
        try {
          ws.close();
        } catch {
          // ignore
        }
        ws = null;
      }
    };

    window.addEventListener('pagehide', closeAll);
    window.addEventListener('beforeunload', closeAll);
    connect();
    // Polling ringan hanya sebagai pengaman statistik bila ada perubahan di luar event kamera ini
    const poll = window.setInterval(() => {
      if (document.visibilityState === 'visible') {
        void loadDisplayState(selectedCameraId);
      }
    }, 30000);

    return () => {
      window.removeEventListener('pagehide', closeAll);
      window.removeEventListener('beforeunload', closeAll);
      window.clearInterval(poll);
      closeAll();
    };
  }, [selectedCameraId, unlocked, loadDisplayState, enqueueStudentCall]);

  const handleToggleFullscreen = async () => {
    try {
      if (document.fullscreenElement) {
        await document.exitFullscreen();
      } else if (containerRef.current?.requestFullscreen) {
        await containerRef.current.requestFullscreen();
      }
    } catch {
      // ignore browser fullscreen denial
    }
  };

  const handleSimulateDemo = async () => {
    if (!selectedCameraId || simBusy) return;
    setSimBusy(true);
    try {
      const stuId = displayState?.demo_student_id ?? 1;
      await fetch('/api/simulate-recognition', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          camera_id: selectedCameraId,
          student_id: stuId,
          confidence: 0.94,
          forceCall: true,
        }),
      });
    } finally {
      setSimBusy(false);
    }
  };

  const bboxPct = useMemo(() => {
    if (!activeFaceBox) return null;
    return computeBoundingBoxPercent(
      activeFaceBox.bbox,
      activeFaceBox.frameWidth,
      activeFaceBox.frameHeight
    );
  }, [activeFaceBox]);

  const liveStreamUrl =
    unlocked && selectedCameraId && activeCameraOption?.aktif !== false
      ? `/api/cameras/preview-stream?camera_id=${selectedCameraId}&fps_mode=5&max_width=1280`
      : null;

  const stream = useMjpegStream({
    url: liveStreamUrl,
    enabled: Boolean(liveStreamUrl),
    staleTimeoutMs: 9500,
    onUnauthorized: onLogout,
  });

  const isStreamConnected = stream.status === 'active' || wsStatus === 'connected';
  const isReconnecting = wsStatus === 'reconnecting' || stream.status === 'reconnecting';
  const stats = displayState?.stats;
  const accuracyText = formatSimilarityPercent(stats?.avg_similarity ?? null);

  return (
    <div
      ref={containerRef}
      className="min-h-screen bg-slate-950 text-slate-100 flex flex-col overflow-x-hidden select-none"
    >
      {/* Modal Pemilihan Kamera Wajib Sebelum Stream Dimulai */}
      {(selectorOpen || (!camerasLoading && !selectedCameraId)) && (
        <CameraSelectorModal
          schoolName={effectiveSchoolName}
          userRole={userRole}
          cameras={cameras}
          selectedCameraId={selectedCameraId}
          loading={camerasLoading}
          error={camerasError}
          canClose={Boolean(selectedCameraId)}
          onSelectCamera={selectCamera}
          onClose={() => setSelectorOpen(false)}
          onRefresh={() => void loadCameras()}
          onBackToDashboard={onBackToDashboard}
          onLogout={onLogout}
        />
      )}

      {/* A. HEADER PENUH ATAS */}
      <header className="bg-slate-900 border-b border-slate-800 px-3 sm:px-5 py-2.5 shrink-0">
        <div className="flex flex-wrap items-center justify-between gap-3">
          {/* Branding Sekolah + Status + Info Kamera Terpilih */}
          <div className="flex items-center gap-3 min-w-0">
            <div className="w-9 h-9 rounded-lg bg-blue-600/20 border border-blue-500/40 text-blue-400 flex items-center justify-center shrink-0">
              <Camera className="w-5 h-5" />
            </div>
            <div className="min-w-0">
              <div className="flex flex-wrap items-center gap-2">
                <h1 className="text-sm sm:text-base font-bold text-white truncate">
                  {effectiveSchoolName}
                </h1>
                <span className="text-[11px] font-mono text-blue-300 uppercase">
                  Live Display TV
                </span>
                {selectedCameraId && (
                  <span
                    data-testid="display-connection-status"
                    className={`inline-flex items-center gap-1 text-[11px] font-mono font-semibold px-2 py-0.5 rounded border ${
                      isReconnecting
                        ? 'bg-amber-950/70 border-amber-700/70 text-amber-300'
                        : isStreamConnected
                          ? 'bg-emerald-950/70 border-emerald-700/70 text-emerald-300'
                          : 'bg-slate-800 border-slate-700 text-slate-400'
                    }`}
                  >
                    {isReconnecting ? (
                      <>
                        <RefreshCw className="w-3 h-3 animate-spin" /> Menyambung Ulang...
                      </>
                    ) : isStreamConnected ? (
                      <>
                        <Wifi className="w-3 h-3" /> AKTIF
                      </>
                    ) : (
                      <>
                        <WifiOff className="w-3 h-3" /> OFFLINE
                      </>
                    )}
                  </span>
                )}
              </div>
              <div className="text-xs text-slate-400 font-mono truncate mt-0.5">
                {selectedCameraId
                  ? `${gateName} · ${cameraName} (ID #${selectedCameraId})`
                  : 'Menunggu pemilihan kamera gerbang...'}
              </div>
            </div>
          </div>

          {/* Jam Realtime + Statistik Ringkas + Kontrol Header */}
          <div className="flex flex-wrap items-center gap-2.5 sm:gap-3 ml-auto">
            <div className="hidden md:flex items-center gap-3 bg-slate-950/80 border border-slate-800 rounded-lg px-3 py-1.5 text-xs font-mono tabular-nums">
              <div>
                <span className="text-slate-400 mr-1.5">Hadir:</span>
                <strong className="text-emerald-400" data-testid="stat-hadir">
                  {stats?.hadir_total ?? 0}
                </strong>
              </div>
              <span className="text-slate-700">|</span>
              <div>
                <span className="text-slate-400 mr-1.5">Terlambat:</span>
                <strong className="text-amber-300" data-testid="stat-terlambat">
                  {stats?.terlambat_total ?? 0}
                </strong>
              </div>
              <span className="text-slate-700">|</span>
              <div>
                <span className="text-slate-400 mr-1.5">Akurasi AI:</span>
                <strong className="text-sky-300" data-testid="stat-akurasi">
                  {accuracyText}
                </strong>
              </div>
            </div>

            <LiveClock onDateRollover={handleDateRollover} />

            <div className="flex items-center gap-1.5 shrink-0">
              <button
                type="button"
                onClick={toggleMute}
                aria-label={muted ? 'Aktifkan Suara TTS' : 'Bisukan Suara TTS'}
                data-testid="toggle-mute-btn"
                className={`inline-flex items-center gap-1.5 px-2.5 py-1.5 text-xs font-medium rounded-lg border whitespace-nowrap ${
                  muted
                    ? 'bg-red-950/60 border-red-800 text-red-200 hover:bg-red-900/60'
                    : 'bg-emerald-950/60 border-emerald-800 text-emerald-200 hover:bg-emerald-900/60'
                }`}
              >
                {muted ? <VolumeX className="w-3.5 h-3.5" /> : <Volume2 className="w-3.5 h-3.5" />}
                <span className="hidden sm:inline">{muted ? 'Suara Mati' : 'Suara Aktif'}</span>
              </button>

              <button
                type="button"
                onClick={() => setSelectorOpen(true)}
                data-testid="change-camera-btn"
                className="inline-flex items-center gap-1.5 px-2.5 py-1.5 text-xs font-medium text-slate-200 bg-slate-800 hover:bg-slate-700 border border-slate-700 rounded-lg whitespace-nowrap"
              >
                <SlidersHorizontal className="w-3.5 h-3.5" />
                <span className="hidden sm:inline">Ganti Kamera</span>
              </button>

              <button
                type="button"
                onClick={() => void handleToggleFullscreen()}
                aria-label={isFullscreen ? 'Keluar Layar Penuh' : 'Layar Penuh'}
                className="p-1.5 text-slate-200 bg-slate-800 hover:bg-slate-700 border border-slate-700 rounded-lg"
              >
                {isFullscreen ? <Minimize2 className="w-4 h-4" /> : <Maximize2 className="w-4 h-4" />}
              </button>

              {userRole !== 'DISPLAY' && onBackToDashboard && (
                <button
                  type="button"
                  onClick={onBackToDashboard}
                  className="inline-flex items-center gap-1 px-2.5 py-1.5 text-xs font-medium text-slate-200 bg-slate-800 hover:bg-slate-700 border border-slate-700 rounded-lg whitespace-nowrap"
                >
                  <ArrowLeft className="w-3.5 h-3.5" />
                  <span className="hidden xl:inline">Dashboard</span>
                </button>
              )}

              <button
                type="button"
                onClick={onLogout}
                title={`Keluar (${userName})`}
                aria-label="Keluar dari akun"
                className="inline-flex items-center gap-1 px-2.5 py-1.5 text-xs font-medium text-red-300 bg-red-950/40 hover:bg-red-950/70 border border-red-900/60 rounded-lg whitespace-nowrap"
              >
                <LogOut className="w-3.5 h-3.5" />
                <span className="hidden xl:inline">Keluar</span>
              </button>
            </div>
          </div>
        </div>

        {/* Statistik Ringkas Mobile/Tablet + Segment Switcher */}
        <div className="mt-2 pt-2 border-t border-slate-800/80 flex flex-wrap items-center justify-between gap-2 md:hidden text-xs font-mono tabular-nums">
          <div className="flex items-center gap-3">
            <span>
              Hadir: <strong className="text-emerald-400">{stats?.hadir_total ?? 0}</strong>
            </span>
            <span>
              Telat: <strong className="text-amber-300">{stats?.terlambat_total ?? 0}</strong>
            </span>
            <span>
              Akurasi: <strong className="text-sky-300">{accuracyText}</strong>
            </span>
          </div>
          <div className="inline-flex rounded-lg border border-slate-800 bg-slate-950 p-0.5 text-[11px] font-sans">
            {(['all', 'stream', 'matches'] as const).map((mode) => (
              <button
                key={mode}
                type="button"
                onClick={() => setMobilePanel(mode)}
                className={`px-2 py-0.5 rounded font-medium ${
                  mobilePanel === mode ? 'bg-blue-600 text-white' : 'text-slate-400'
                }`}
              >
                {mode === 'all' ? 'Semua' : mode === 'stream' ? 'CCTV' : 'Match'}
              </button>
            ))}
          </div>
        </div>
      </header>

      {/* Banner Reconnecting jika WS terputus */}
      {unlocked && selectedCameraId && wsStatus === 'reconnecting' && (
        <div
          role="status"
          data-testid="ws-reconnecting-banner"
          className="bg-amber-950/80 border-b border-amber-700/70 px-4 py-1.5 text-xs text-amber-200 flex items-center justify-center gap-2 shrink-0"
        >
          <AlertTriangle className="w-3.5 h-3.5 text-amber-400 shrink-0" />
          <span>Mencoba menyambung ulang ke saluran realtime {cameraName}...</span>
        </div>
      )}

      {/* KONTEN UTAMA: Area B (Kiri ~60%) + Area C (Kanan ~40%) */}
      <main className="flex-1 flex flex-col gap-3 p-3 sm:p-4 min-h-0 relative">
        {/* Overlay Unlock Autoplay Wajib Sebelum Video & Suara Berjalan */}
        {selectedCameraId && !unlocked && (
          <div
            data-testid="autoplay-unlock-overlay"
            className="fixed inset-0 z-40 bg-slate-950/88 backdrop-blur-xs flex items-center justify-center p-4"
          >
            <div className="max-w-lg w-full bg-slate-900 border border-slate-700 rounded-2xl p-6 sm:p-8 text-center space-y-5 shadow-2xl">
              <div className="w-14 h-14 rounded-2xl bg-blue-600/20 border border-blue-500/40 text-blue-400 flex items-center justify-center mx-auto">
                <Volume2 className="w-7 h-7" />
              </div>
              <div className="space-y-1.5">
                <div className="text-xs font-mono text-blue-400 uppercase tracking-wider">
                  {gateName} · {cameraName} (#{selectedCameraId})
                </div>
                <h2 className="text-xl sm:text-2xl font-bold text-white">
                  Klik untuk Memulai Display &amp; Mengaktifkan Suara
                </h2>
                <p className="text-xs sm:text-sm text-slate-400">
                  Browser membutuhkan interaksi pertama untuk memutar panggilan suara siswa otomatis dan memulai stream CCTV gerbang.
                </p>
              </div>
              <div className="flex flex-col sm:flex-row items-center justify-center gap-3 pt-1">
                <button
                  type="button"
                  data-testid="start-display-btn"
                  onClick={unlockDisplay}
                  className="w-full sm:w-auto inline-flex items-center justify-center gap-2 px-6 py-3 text-sm font-bold text-white bg-blue-600 hover:bg-blue-500 rounded-xl transition-colors"
                >
                  <Play className="w-4 h-4 fill-current" />
                  Mulai Display &amp; Aktifkan Suara
                </button>
                <button
                  type="button"
                  onClick={() => setSelectorOpen(true)}
                  className="w-full sm:w-auto px-4 py-3 text-xs font-semibold text-slate-300 bg-slate-800 hover:bg-slate-700 border border-slate-700 rounded-xl"
                >
                  Ganti Kamera
                </button>
              </div>
            </div>
          </div>
        )}

        <div className="flex-1 grid grid-cols-1 lg:grid-cols-12 gap-3 min-h-0">
          {/* B. AREA TENGAH / KIRI (~60% -> 7 dari 12 kolom pada desktop/TV) */}
          <section
            aria-label="Live CCTV Stream"
            className={`lg:col-span-7 flex flex-col bg-slate-900 border border-slate-800 rounded-xl overflow-hidden min-h-[280px] lg:min-h-0 ${
              mobilePanel === 'matches' ? 'hidden md:flex' : 'flex'
            }`}
          >
            {/* Frame Video CCTV + Overlay Bounding Box + Popup Deteksi */}
            <div className="relative flex-1 bg-slate-950 flex items-center justify-center overflow-hidden min-h-[220px] sm:min-h-[340px]">
              {liveStreamUrl && stream.frameSrc ? (
                <div
                  className="relative w-full max-w-full"
                  style={{ aspectRatio: `${camFrameDims.width} / ${camFrameDims.height}` }}
                >
                  <img
                    data-testid="live-stream-img"
                    data-stream-status={stream.status}
                    data-frame-count={stream.frameCount}
                    data-stream-attempts={stream.attempts}
                    src={stream.frameSrc}
                    alt={`Live CCTV ${cameraName}`}
                    onLoad={stream.notifyFrameRendered}
                    onError={stream.notifyFrameRendered}
                    className="w-full h-full object-fill block"
                  />

                  {/* Bounding Box Wajah Jika Backend Mengirim Koordinat */}
                  {bboxPct && activeFaceBox && (
                    <div
                      data-testid="face-bbox-overlay"
                      style={{
                        left: `${bboxPct.leftPct}%`,
                        top: `${bboxPct.topPct}%`,
                        width: `${bboxPct.widthPct}%`,
                        height: `${bboxPct.heightPct}%`,
                      }}
                      className={`absolute pointer-events-none border-2 rounded-md ${
                        activeFaceBox.anonymous
                          ? 'border-amber-400 bg-amber-400/10'
                          : 'border-emerald-400 bg-emerald-400/10'
                      }`}
                    >
                      <div
                        className={`absolute -top-6 left-0 px-2 py-0.5 rounded text-[11px] font-mono font-bold whitespace-nowrap ${
                          activeFaceBox.anonymous
                            ? 'bg-amber-500 text-slate-950'
                            : 'bg-emerald-500 text-slate-950'
                        }`}
                      >
                        {activeFaceBox.label} ({activeFaceBox.matchPct})
                      </div>
                    </div>
                  )}
                </div>
              ) : (
                <div
                  className="p-6 text-center space-y-2.5 max-w-md"
                  data-stream-status={stream.status}
                  data-stream-attempts={stream.attempts}
                >
                  <Camera className="w-10 h-10 text-slate-600 mx-auto" />
                  <div className="text-sm font-semibold text-slate-300">
                    {!unlocked
                      ? 'Stream CCTV siap dimulai'
                      : activeCameraOption?.aktif === false
                        ? `${cameraName} sedang dinonaktifkan`
                        : stream.status === 'reconnecting'
                          ? `Menyambung ulang ke stream ${cameraName}...`
                          : `Menunggu frame video dari ${cameraName}`}
                  </div>
                  <p className="text-xs text-slate-500">
                    {unlocked
                      ? 'Deteksi wajah realtime tetap berjalan otomatis melalui WebSocket. Stream video akan terhubung dan tersambung ulang otomatis selama halaman terbuka.'
                      : 'Tekan tombol Mulai Display di layar untuk membuka aliran video dan suara panggilan.'}
                  </p>
                  {unlocked && activeCameraOption?.aktif !== false && (
                    <button
                      type="button"
                      onClick={stream.retryNow}
                      className="inline-flex items-center gap-1.5 px-3 py-1.5 text-xs font-medium text-slate-200 bg-slate-800 hover:bg-slate-700 border border-slate-700 rounded-lg"
                    >
                      <RefreshCw className={`w-3.5 h-3.5 ${stream.status === 'reconnecting' ? 'animate-spin' : ''}`} />
                      Muat Ulang Stream
                    </button>
                  )}
                </div>
              )}

              {/* Badge Overlay Info Kamera Sudut Kanan Atas */}
              {selectedCameraId && (
                <div className="absolute top-2.5 right-2.5 px-2 py-0.5 rounded-md bg-slate-950/85 border border-slate-700/80 text-[10px] sm:text-[11px] font-mono text-slate-200 flex items-center gap-1.5 max-w-[68%] truncate">
                  <Activity className="w-3 h-3 text-emerald-400 shrink-0" />
                  <span className="truncate">{cameraName}</span>
                  <span className="text-slate-500 hidden sm:inline">·</span>
                  <span className="hidden sm:inline shrink-0">{camResolution}</span>
                </div>
              )}

              {/* Popup Card Deteksi Di Atas Stream */}
              {popupDetection && (
                <div
                  data-testid="stream-detection-popup"
                  className={`absolute left-2.5 bottom-2.5 right-2.5 sm:left-3 sm:bottom-3 sm:right-auto sm:max-w-md rounded-xl p-2.5 sm:p-3.5 border backdrop-blur-md shadow-xl flex items-center gap-2.5 sm:gap-3 ${
                    popupDetection.anonymous
                      ? 'bg-slate-900/90 border-amber-500/70'
                      : 'bg-slate-900/92 border-emerald-500/70'
                  }`}
                >
                  {popupDetection.snapshotPath && !popupImgFailed ? (
                    <img
                      src={popupDetection.snapshotPath}
                      alt={popupDetection.studentName}
                      referrerPolicy="no-referrer"
                      onError={() => setPopupImgFailed(true)}
                      className="w-10 h-10 sm:w-12 sm:h-12 rounded-lg object-cover border border-slate-700 shrink-0"
                    />
                  ) : (
                    <div className="w-10 h-10 sm:w-12 sm:h-12 rounded-lg bg-slate-800 border border-slate-700 flex items-center justify-center shrink-0">
                      <UserCheck className="w-5 h-5 text-emerald-400" />
                    </div>
                  )}
                  <div className="min-w-0 flex-1">
                    <div className="flex items-center justify-between gap-2 text-[10px] sm:text-[11px] font-mono">
                      <span className="text-sky-300 font-semibold truncate">{popupDetection.detectionId}</span>
                      <span
                        className={`font-bold shrink-0 ${
                          popupDetection.anonymous ? 'text-amber-300' : 'text-emerald-400'
                        }`}
                      >
                        {popupDetection.matchPct !== '-' ? `Match ${popupDetection.matchPct}` : popupDetection.status}
                      </span>
                    </div>
                    <div className="text-sm sm:text-base font-bold text-white truncate">
                      {popupDetection.studentName}
                    </div>
                    <div className="text-[11px] sm:text-xs text-slate-300 truncate">
                      {popupDetection.kelas} · {popupDetection.gateName}
                    </div>
                  </div>
                </div>
              )}

              {/* Toast kalimat TTS yang sedang diucapkan di bagian atas frame */}
              {lastSpokenText && speakingKey && (
                <div className="absolute top-3 left-3 max-w-md px-3 py-1.5 rounded-lg bg-blue-950/90 border border-blue-500/60 text-xs text-blue-100 flex items-center gap-2 shadow-lg">
                  <Volume2 className="w-3.5 h-3.5 text-blue-300 shrink-0" />
                  <span className="truncate">{lastSpokenText}</span>
                </div>
              )}
            </div>

            {/* Footer Bar Di Bawah Stream CCTV */}
            <div className="px-4 py-2.5 bg-slate-900 border-t border-slate-800 flex flex-wrap items-center justify-between gap-3 text-xs shrink-0">
              <div className="flex flex-wrap items-center gap-4 font-mono tabular-nums">
                <div className="flex items-center gap-1.5">
                  <CheckCircle2 className="w-3.5 h-3.5 text-emerald-400" />
                  <span className="text-slate-400">Masuk Kamera Ini:</span>
                  <strong className="text-white text-sm" data-testid="camera-entered-count">
                    {stats?.camera_entered_count ?? 0} siswa
                  </strong>
                </div>
                <div className="hidden sm:flex items-center gap-2 text-slate-400">
                  <span>
                    Tepat Waktu: <strong className="text-emerald-400">{stats?.camera_hadir_count ?? 0}</strong>
                  </span>
                  <span>·</span>
                  <span>
                    Terlambat: <strong className="text-amber-300">{stats?.camera_terlambat_count ?? 0}</strong>
                  </span>
                </div>
              </div>

              <div className="flex items-center gap-2">
                {!displayState?.production_mode && userRole !== 'DISPLAY' && selectedCameraId && (
                  <button
                    type="button"
                    disabled={simBusy}
                    onClick={() => void handleSimulateDemo()}
                    data-testid="simulate-display-btn"
                    className="inline-flex items-center gap-1.5 px-2.5 py-1 text-[11px] font-semibold text-white bg-blue-600 hover:bg-blue-500 disabled:opacity-50 rounded-md"
                  >
                    <Sparkles className="w-3 h-3" />
                    {simBusy ? 'Mengirim...' : 'Uji Panggil Siswa'}
                  </button>
                )}
                <span className="text-[11px] font-mono text-slate-400">
                  {displayState?.gate?.tipe ?? activeCameraOption?.gate_tipe ?? 'BOTH'} · {gateName}
                </span>
              </div>
            </div>
          </section>

          {/* C. PANEL KANAN (~40% -> 5 dari 12 kolom pada desktop/TV) */}
          <div
            className={`lg:col-span-5 min-h-0 flex flex-col ${
              mobilePanel === 'stream' ? 'hidden md:flex' : 'flex'
            }`}
          >
            <MatchCardList
              matches={matches}
              speakingKey={speakingKey}
              highlightedKey={highlightedKey}
              cameraName={cameraName}
            />
          </div>
        </div>

        {/* D. STRIP BAWAH PENUH: REALTIME FACE CAPTURE */}
        <CaptureStrip captures={captures} cameraName={cameraName} />
      </main>
    </div>
  );
};
