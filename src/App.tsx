import React, { useCallback, useEffect, useRef, useState } from 'react';
import { Menu } from 'lucide-react';
import { Sidebar, type NavTab } from './components/Sidebar';
import { DashboardView } from './components/DashboardView';
import { AttendanceView } from './components/AttendanceView';
import { ReportsView } from './components/ReportsView';
import { StudentsView } from './components/StudentsView';
import { ClustersView } from './components/ClustersView';
import { FaceReviewView } from './components/FaceReviewView';
import { CamerasGatesView } from './components/CamerasGatesView';
import {
  SchedulesView,
  type ExceptionPayload,
  type OverridePayload,
  type SchedulePayload,
} from './components/SchedulesView';
import { WhatsAppView } from './components/WhatsAppView';
import { SettingsUsersView } from './components/SettingsUsersView';
import { LiveDisplayView } from './components/LiveDisplayView';
import { GuestPortalView } from './components/GuestPortalView';
import { HadirView } from './components/HadirView';
import { LoginView } from './components/LoginView';
import { SetupWizardView } from './components/SetupWizardView';
import { ProductionSetupView } from './components/ProductionSetupView';
import { FaceRejectionLogsView } from './components/FaceRejectionLogsView';
import { SasLmsIntegrationView } from './components/SasLmsIntegrationView';
import { shouldPauseBackgroundBootstrap } from './lib/uiRefreshGuard';
import { formatImportSummaryMessage, parseApiResponseBody } from './lib/studentImport';
import type {
  AppDatabase,
  AttendanceStatus,
  GateType,
  SettingsMap,
  StudentStatus,
  User,
  WorkerStatusResponse,
} from './types';

const TAB_TITLES: Record<NavTab, string> = {
  dashboard: 'Dashboard Utama',
  'production-setup': 'Setup Produksi Sekolah (0% → 100%)',
  attendance: 'Absensi Harian & Koreksi BK',
  reports: 'Laporan & Export CSV / PDF',
  students: 'Manajemen Siswa, Jurusan & Excel',
  clusters: 'Penamaan Wajah Anonim (Guru BK)',
  reviews: 'Face Update Review Bulanan (Guru BK)',
  cameras: 'Gerbang & Kamera RTSP',
  'rejection-logs': 'Log Penolakan Deteksi & Pencocokan Wajah',
  schedules: 'Jadwal, Override Kelas & Exception',
  whatsapp: 'WhatsApp Gateway & Antrean',
  'sas-lms': 'API Key & Integrasi SAS LMS',
  settings: 'Pengaturan Sistem, User & Notifikasi',
};

const ROLE_ALLOWED_TABS: Record<User['role'], NavTab[]> = {
  ADMIN: ['dashboard', 'production-setup', 'attendance', 'reports', 'students', 'clusters', 'reviews', 'cameras', 'rejection-logs', 'schedules', 'whatsapp', 'sas-lms', 'settings'],
  BK: ['dashboard', 'attendance', 'reports', 'students', 'clusters', 'reviews', 'rejection-logs', 'schedules', 'whatsapp'],
  GURU: ['dashboard', 'attendance', 'reports'],
  DISPLAY: [],
};

type RouteMode = 'home' | 'ortu' | 'hadir' | 'login' | 'setup' | 'production-setup' | 'display';

function parseRoute(pathname: string, search = ''): { mode: RouteMode; cameraId: number } {
  if (pathname === '/display' || pathname.startsWith('/display/')) {
    const params = new URLSearchParams(search);
    const queryCam = Number(params.get('camera_id'));
    const pathCam = Number(pathname.split('/')[2]);
    const cameraId =
      Number.isFinite(queryCam) && queryCam > 0
        ? Math.trunc(queryCam)
        : Number.isFinite(pathCam) && pathCam > 0
          ? Math.trunc(pathCam)
          : 0;
    return { mode: 'display', cameraId };
  }
  if (pathname === '/hadir') {
    return { mode: 'hadir', cameraId: 1 };
  }
  if (pathname === '/ortu' || pathname === '/guest') {
    return { mode: 'ortu', cameraId: 1 };
  }
  if (pathname === '/login') {
    return { mode: 'login', cameraId: 1 };
  }
  if (pathname === '/setup') {
    return { mode: 'setup', cameraId: 1 };
  }
  if (pathname === '/production-setup') {
    return { mode: 'production-setup', cameraId: 1 };
  }
  return { mode: 'home', cameraId: 1 };
}

export default function App() {
  const [authLoading, setAuthLoading] = useState(true);
  const [authUser, setAuthUser] = useState<User | null>(null);
  const [needsSetup, setNeedsSetup] = useState(false);
  const [schoolName, setSchoolName] = useState('SMK Negeri Unggulan');
  const [productionMode, setProductionMode] = useState(true);
  const [db, setDb] = useState<AppDatabase | null>(null);
  const [workerStatus, setWorkerStatus] = useState<WorkerStatusResponse | null>(null);
  const [activeTab, setActiveTab] = useState<NavTab>('dashboard');
  const [mobileOpen, setMobileOpen] = useState(false);
  const [toast, setToast] = useState<{ type: 'ok' | 'err'; text: string } | null>(null);
  const toastTimerRef = useRef<number | null>(null);

  const [routeView, setRouteView] = useState<{ mode: RouteMode; cameraId: number }>(() =>
    parseRoute(window.location.pathname, window.location.search)
  );

  const notify = useCallback((text: string, type: 'ok' | 'err' = 'ok') => {
    setToast({ text, type });
    if (toastTimerRef.current) window.clearTimeout(toastTimerRef.current);
    toastTimerRef.current = window.setTimeout(() => setToast(null), 4500);
  }, []);

  const navigateRoute = (mode: RouteMode, cameraId = 0) => {
    const target =
      mode === 'display'
        ? cameraId > 0
          ? `/display?camera_id=${cameraId}`
          : '/display'
        : mode === 'hadir'
          ? '/hadir'
          : mode === 'ortu'
            ? '/ortu'
            : mode === 'login'
              ? '/login'
              : mode === 'setup'
                ? '/setup'
                : '/';
    const currentFull = `${window.location.pathname}${window.location.search}`;
    if (currentFull !== target) {
      window.history.pushState({}, '', target);
    }
    setRouteView({ mode, cameraId });
  };

  const fetchBootstrap = useCallback(async () => {
    const res = await fetch('/api/bootstrap');
    if (res.status === 304) return;
    if (res.status === 401) {
      setAuthUser(null);
      setDb(null);
      return;
    }
    if (!res.ok) return;
    const data: AppDatabase = await res.json();
    setDb(data);
    if (data.settings?.school_name) setSchoolName(data.settings.school_name);
    setProductionMode(Boolean(data.settings?.production_mode));
  }, []);

  const fetchWorkerStatus = useCallback(async () => {
    try {
      const res = await fetch('/api/worker/status');
      if (!res.ok) return;
      const data: WorkerStatusResponse = await res.json();
      setWorkerStatus(data);
    } catch {
      // ignore transient poll error
    }
  }, []);

  useEffect(() => {
    let active = true;
    fetch('/api/auth/me')
      .then((r) => r.json())
      .then(async (data) => {
        if (!active) return;
        if (data.school_name) setSchoolName(data.school_name);
        setProductionMode(Boolean(data.production_mode));
        setNeedsSetup(Boolean(data.needs_setup));
        if (data.authenticated && data.user) {
          setAuthUser(data.user);
          if (data.user.role === 'DISPLAY') {
            const current = parseRoute(window.location.pathname, window.location.search);
            if (current.mode !== 'display') {
              window.history.replaceState({}, '', '/display');
              setRouteView({ mode: 'display', cameraId: 0 });
            }
          } else if (parseRoute(window.location.pathname, window.location.search).mode !== 'display') {
            await Promise.all([fetchBootstrap(), fetchWorkerStatus()]);
          }
        } else {
          setAuthUser(null);
          setDb(null);
        }
      })
      .catch(() => {
        if (active) setAuthUser(null);
      })
      .finally(() => {
        if (active) setAuthLoading(false);
      });

    const onPop = () => {
      setRouteView(parseRoute(window.location.pathname, window.location.search));
    };
    window.addEventListener('popstate', onPop);
    return () => {
      active = false;
      window.removeEventListener('popstate', onPop);
    };
  }, [fetchBootstrap, fetchWorkerStatus]);

  useEffect(() => {
    if (authUser && !ROLE_ALLOWED_TABS[authUser.role].includes(activeTab)) {
      setActiveTab('dashboard');
    }
  }, [authUser, activeTab]);

  useEffect(() => {
    if (!authUser) return;
    if (authUser.role === 'DISPLAY') {
      if (routeView.mode !== 'display') {
        window.history.replaceState({}, '', '/display');
        setRouteView({ mode: 'display', cameraId: 0 });
      }
      return;
    }
    if (routeView.mode === 'login' || routeView.mode === 'production-setup') {
      if (routeView.mode === 'production-setup' && authUser.role === 'ADMIN') {
        setActiveTab('production-setup');
      }
      window.history.replaceState({}, '', '/');
      setRouteView({ mode: 'home', cameraId: 1 });
    }
  }, [authUser, routeView.mode]);

  const activeTabRef = useRef<NavTab>(activeTab);
  useEffect(() => {
    activeTabRef.current = activeTab;
    if (authUser && authUser.role !== 'DISPLAY' && activeTab === 'clusters') {
      void fetchBootstrap();
    }
  }, [activeTab, authUser, fetchBootstrap]);

  // Poll worker status every 10s + bootstrap every 15s (ONLY when not on config/form tabs and not typing) + WebSocket
  useEffect(() => {
    if (!authUser || authUser.role === 'DISPLAY' || routeView.mode !== 'home') return;

    let disposed = false;
    let ws: WebSocket | null = null;
    let reconnectTimer: number | null = null;
    let reconnectAttempt = 0;
    let refreshInFlight = false;
    let pendingRefreshIncludeBootstrap: boolean | null = null;

    const canRefreshBootstrapNow = () => {
      const el = document.activeElement as HTMLElement | null;
      return !shouldPauseBackgroundBootstrap({
        activeTab: activeTabRef.current,
        activeElementTag: el?.tagName ?? null,
        isContentEditable: Boolean(el?.isContentEditable),
      });
    };

    const refreshAll = async (includeBootstrap: boolean) => {
      if (disposed) return;
      if (refreshInFlight) {
        pendingRefreshIncludeBootstrap = Boolean(pendingRefreshIncludeBootstrap || includeBootstrap);
        return;
      }
      const shouldFetchBoot = includeBootstrap && canRefreshBootstrapNow();
      refreshInFlight = true;
      try {
        if (shouldFetchBoot) {
          await Promise.all([fetchBootstrap(), fetchWorkerStatus()]);
        } else {
          await fetchWorkerStatus();
        }
      } finally {
        refreshInFlight = false;
        if (!disposed && pendingRefreshIncludeBootstrap !== null) {
          const nextInclude = pendingRefreshIncludeBootstrap;
          pendingRefreshIncludeBootstrap = null;
          void refreshAll(nextInclude);
        }
      }
    };

    refreshAll(false);
    const poll = window.setInterval(() => {
      if (document.visibilityState === 'visible') {
        refreshAll(true);
      }
    }, 15000);

    const onVisibility = () => {
      if (document.visibilityState === 'visible') {
        refreshAll(true);
      }
    };
    document.addEventListener('visibilitychange', onVisibility);

    const protocol = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
    const connectWs = () => {
      if (disposed) return;
      try {
        ws = new WebSocket(`${protocol}//${window.location.host}/ws`);
        ws.onopen = () => {
          reconnectAttempt = 0;
        };
        ws.onmessage = (ev) => {
          try {
            const msg = JSON.parse(String(ev.data));
            const evName = msg.event ?? msg.type;
            if (evName === 'face_detected' || evName === 'student_recognized') {
              refreshAll(true);
              if (msg.nama || msg.studentName) {
                notify(`Terdeteksi: ${msg.nama ?? msg.studentName} (${msg.kelas ?? 'CCTV'})`);
              } else if (msg.message) {
                notify(String(msg.message));
              } else if (msg.cluster_id ?? msg.clusterId) {
                notify(`Wajah anonim terdeteksi — Cluster #${msg.cluster_id ?? msg.clusterId}`);
              }
            } else if (evName === 'attendance_updated' || evName === 'face_update_approved') {
              refreshAll(true);
            } else if (evName === 'camera_heartbeat') {
              refreshAll(false);
            } else if (evName === 'cluster_ready' || evName === 'anonymous_cluster_ready') {
              refreshAll(true);
              notify(`Cluster Anonim #${msg.cluster_id ?? msg.clusterId ?? ''} siap dinamai oleh Guru BK!`);
            }
          } catch {
            // ignore non-json message
          }
        };
        ws.onclose = () => {
          if (disposed) return;
          reconnectAttempt += 1;
          const delay = Math.min(10000, 3000 + reconnectAttempt * 1500);
          reconnectTimer = window.setTimeout(connectWs, delay);
        };
      } catch {
        // ignore ws init failure
      }
    };
    connectWs();

    return () => {
      disposed = true;
      window.clearInterval(poll);
      document.removeEventListener('visibilitychange', onVisibility);
      if (reconnectTimer) window.clearTimeout(reconnectTimer);
      if (ws) {
        try {
          ws.close();
        } catch {
          // ignore
        }
      }
    };
  }, [authUser, routeView.mode, fetchBootstrap, fetchWorkerStatus, notify]);

  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  const apiPost = async (url: string, body: unknown = {}, method: 'POST' | 'PUT' | 'DELETE' = 'POST'): Promise<any> => {
    const res = await fetch(url, {
      method,
      headers: { 'Content-Type': 'application/json' },
      body: method === 'DELETE' ? undefined : JSON.stringify(body),
    });
    if (res.status === 401) {
      setAuthUser(null);
      setDb(null);
      navigateRoute('login');
      throw new Error('Sesi berakhir, silakan login ulang.');
    }
    const rawText = await res.text();
    const { data, errorMessage } = parseApiResponseBody(rawText, res.status);
    if (!res.ok || errorMessage) {
      const msg = errorMessage || 'Terjadi kesalahan permintaan.';
      notify(msg, 'err');
      throw new Error(msg);
    }
    await Promise.all([fetchBootstrap(), fetchWorkerStatus()]);
    return data;
  };

  const handleActivateProduction = async (
    opts: { cleanDemoData: boolean; production_mode: boolean } = { cleanDemoData: true, production_mode: true }
  ) => {
    const res = await apiPost('/api/system/activate-production', opts);
    if (opts.production_mode) {
      notify(
        `Mode Produksi aktif (${res.remaining_cameras} kamera RTSP dipertahankan, ${res.remaining_students} siswa tersisa).`
      );
    } else {
      notify('Tombol simulasi uji diaktifkan kembali.');
    }
  };

  const handleLogout = async () => {
    const wasDisplay = authUser?.role === 'DISPLAY' || routeView.mode === 'display';
    await fetch('/api/auth/logout', { method: 'POST' }).catch(() => {});
    setAuthUser(null);
    setDb(null);
    setWorkerStatus(null);
    setActiveTab('dashboard');
    navigateRoute(wasDisplay ? 'login' : 'ortu');
  };

  // Halaman /hadir (lihat siswa yang sudah absen hari ini, non-publikasi noindex)
  if (routeView.mode === 'hadir' && authUser?.role !== 'DISPLAY') {
    return (
      <HadirView
        schoolName={schoolName}
        isAuthenticated={Boolean(authUser)}
        onBack={() => navigateRoute('home')}
        onOpenOrtu={() => navigateRoute('ortu')}
      />
    );
  }

  if (authLoading) {
    return (
      <div className="min-h-screen flex items-center justify-center bg-slate-50 text-sm text-slate-500">
        Memeriksa sesi sistem Absensi SMK Face AI...
      </div>
    );
  }

  if (needsSetup) {
    return (
      <SetupWizardView
        initialSchoolName={schoolName}
        onSuccess={async ({ user, school_name }) => {
          setNeedsSetup(false);
          setSchoolName(school_name);
          setProductionMode(true);
          setAuthUser(user);
          setActiveTab('production-setup');
          window.history.replaceState({}, '', '/');
          setRouteView({ mode: 'home', cameraId: 1 });
          await Promise.all([fetchBootstrap(), fetchWorkerStatus()]);
          notify('Setup awal selesai! Lanjutkan checklist Setup Produksi hingga 100% siap.');
        }}
      />
    );
  }

  if (
    routeView.mode === 'login' ||
    routeView.mode === 'setup' ||
    (routeView.mode === 'production-setup' && !authUser) ||
    (routeView.mode === 'display' && !authUser)
  ) {
    const targetProduction = routeView.mode === 'production-setup';
    const targetDisplay = routeView.mode === 'display';
    const infoBanner =
      routeView.mode === 'setup'
        ? 'Setup awal akun Administrator sudah selesai dan terkunci permanen. Masuk sebagai Admin untuk membuka halaman Setup Produksi.'
        : targetProduction
          ? 'Masuk sebagai Administrator untuk mengakses halaman Setup Produksi Sekolah.'
          : targetDisplay
            ? 'Masuk menggunakan akun Live Display TV, Admin, Guru BK, atau Wali Kelas untuk memantau gerbang.'
            : undefined;
    return (
      <LoginView
        schoolName={schoolName}
        infoBanner={infoBanner}
        onSuccess={async (user) => {
          setAuthUser(user);
          if (user.role === 'DISPLAY') {
            navigateRoute('display', targetDisplay ? routeView.cameraId : 0);
            return;
          }
          if (targetDisplay) {
            navigateRoute('display', routeView.cameraId);
            return;
          }
          setActiveTab(targetProduction && user.role === 'ADMIN' ? 'production-setup' : 'dashboard');
          navigateRoute('home');
          await Promise.all([fetchBootstrap(), fetchWorkerStatus()]);
        }}
        onBackToPortal={() => navigateRoute('ortu')}
      />
    );
  }

  // Live Display TV (/display) — role DISPLAY langsung diarahkan ke sini tanpa dashboard admin
  if (authUser && (authUser.role === 'DISPLAY' || routeView.mode === 'display')) {
    return (
      <LiveDisplayView
        schoolName={schoolName}
        userRole={authUser.role}
        userName={authUser.name}
        initialCameraId={routeView.cameraId > 0 ? routeView.cameraId : null}
        onBackToDashboard={
          authUser.role !== 'DISPLAY'
            ? () => {
                navigateRoute('home');
                void Promise.all([fetchBootstrap(), fetchWorkerStatus()]);
              }
            : undefined
        }
        onLogout={handleLogout}
      />
    );
  }

  // Halaman depan publik (/) saat belum login dan route /ortu langsung membuka Portal Orang Tua
  if (routeView.mode === 'ortu' || !authUser) {
    return (
      <GuestPortalView
        schoolName={schoolName}
        isAuthenticated={Boolean(authUser)}
        productionMode={productionMode}
        onBack={() => navigateRoute('home')}
        onLoginClick={() => navigateRoute('login')}
        onOpenHadir={() => navigateRoute('hadir')}
      />
    );
  }

  if (!db) {
    return (
      <div className="min-h-screen flex items-center justify-center bg-slate-50 text-sm text-slate-500">
        Memuat data dashboard Absensi SMK Face AI...
      </div>
    );
  }

  const readyClustersCount = db.anonymous_clusters.filter((c) => c.status === 'READY').length;
  const pendingReviewsCount = db.face_update_reviews.filter((r) => r.status === 'PENDING').length;
  const unreadNotifsCount = db.notifications.filter((n) => !n.is_read).length;
  const isProduction = Boolean(db.settings.production_mode);
  const defaultCameraId = db.cameras.find((c) => c.aktif)?.id ?? db.cameras[0]?.id ?? 1;

  return (
    <div className="min-h-screen flex bg-slate-50 text-slate-900">
      <Sidebar
        activeTab={activeTab}
        onSelectTab={setActiveTab}
        currentUser={authUser}
        onLogout={handleLogout}
        readyClustersCount={readyClustersCount}
        pendingReviewsCount={pendingReviewsCount}
        unreadNotificationsCount={unreadNotifsCount}
        onOpenLiveDisplay={(camId) => navigateRoute('display', camId ?? 0)}
        onOpenGuest={() => navigateRoute('ortu')}
        onOpenHadir={() => navigateRoute('hadir')}
        mobileOpen={mobileOpen}
        onCloseMobile={() => setMobileOpen(false)}
      />

      <div className="flex-1 flex flex-col min-w-0">
        <header className="bg-white border-b border-slate-200 px-6 py-3.5 flex items-center justify-between gap-8">
          <div className="flex items-center gap-3 min-w-0">
            <button
              type="button"
              onClick={() => setMobileOpen(true)}
              aria-label="Buka menu navigasi"
              className="lg:hidden p-1.5 rounded-md border border-slate-200 text-slate-700"
            >
              <Menu className="w-4 h-4" />
            </button>
            <h1 className="text-base font-bold text-slate-900 truncate">
              {activeTab === 'attendance' && !isProduction
                ? 'Absensi Harian & Simulasi Kamera'
                : TAB_TITLES[activeTab]}
            </h1>
          </div>

          <div className="flex items-center gap-4 shrink-0">
            <span className="hidden sm:inline text-xs text-slate-500 whitespace-nowrap">
              {db.settings.school_name} · <span className="font-mono">{authUser.role}</span>
            </span>
            {isProduction ? (
              <span className="text-xs font-mono font-semibold text-emerald-700 whitespace-nowrap shrink-0">
                PRODUKSI LIVE
              </span>
            ) : (
              <button
                type="button"
                onClick={() => setActiveTab('attendance')}
                className="px-3.5 py-1.5 text-xs font-semibold text-white bg-blue-700 hover:bg-blue-800 rounded-md whitespace-nowrap shrink-0"
              >
                Simulasi Kamera
              </button>
            )}
          </div>
        </header>

        <main className="flex-1 p-6 max-w-7xl w-full mx-auto">
          {toast && (
            <div
              role="status"
              className={`mb-5 px-4 py-2.5 rounded-md border text-xs font-medium ${
                toast.type === 'ok'
                  ? 'bg-emerald-50 border-emerald-200 text-emerald-800'
                  : 'bg-red-50 border-red-200 text-red-800'
              }`}
            >
              {toast.text}
            </div>
          )}

          {activeTab === 'dashboard' && (
            <DashboardView
              db={db}
              workerStatus={workerStatus}
              onCleanupStorage={async () => {
                const res = await apiPost('/api/storage/cleanup');
                const freedText =
                  Number(res.freed_bytes || 0) >= 1024 * 1024
                    ? `${res.freed_mb} MB`
                    : `${Math.round(Number(res.freed_bytes || 0) / 1024)} KB`;
                const rl = res.removed_logs ?? {};
                const prunedTotal =
                  Number(rl.attendance_logs || 0) +
                  Number(rl.wa_queue || 0) +
                  Number(rl.notifications || 0) +
                  Number(rl.guest_access_logs || 0) +
                  Number(rl.auth_sessions || 0);
                notify(
                  `Pembersihan storage selesai (${freedText} dibebaskan, ${prunedTotal} log lama & ${Number(rl.snapshots || 0)} snapshot yatim dihapus).`
                );
              }}
              onPruneLogs={
                authUser.role === 'ADMIN'
                  ? async () => {
                      const res = await apiPost('/api/logs/prune');
                      const freedText =
                        Number(res.freed_bytes || 0) >= 1024 * 1024
                          ? `${res.freed_mb} MB`
                          : `${Math.round(Number(res.freed_bytes || 0) / 1024)} KB`;
                      const rl = res.removed_logs ?? {};
                      notify(
                        `Timpah log baru selesai (${freedText} dibebaskan, ${Number(rl.log_files_overwritten || 0)} file & ${Number(rl.db_log_rows_overwritten || 0)} baris log dipangkas).`
                      );
                    }
                  : undefined
              }
              onMarkAllRead={async () => {
                await apiPost('/api/notifications/read-all');
                notify('Semua notifikasi ditandai sudah dibaca.');
              }}
              onActivateProduction={
                authUser.role === 'ADMIN'
                  ? async () => {
                      await handleActivateProduction({ cleanDemoData: true, production_mode: true });
                    }
                  : undefined
              }
              onMigrateEmbeddings={
                authUser.role === 'ADMIN'
                  ? async () => {
                      const res = await apiPost('/api/system/migrate-embeddings', {});
                      notify(
                        `Migrasi non-destruktif selesai: ${res.migrated_students} siswa & ${res.migrated_clusters} cluster disinkronkan ke ${res.expected_dims}-D (${res.skipped_no_local_photo} tanpa foto lokal).`
                      );
                    }
                  : undefined
              }
              onOpenLiveDisplay={(camId) => navigateRoute('display', camId)}
              onNavigateTab={(tab) => setActiveTab(tab)}
            />
          )}

          {activeTab === 'production-setup' && (
            <ProductionSetupView
              db={db}
              workerStatus={workerStatus}
              onSaveSettings={async (patch) => {
                await apiPost('/api/settings', patch);
                notify('Pengaturan produksi disimpan.');
              }}
              onActivateProduction={handleActivateProduction}
              onMigrateEmbeddings={async () => {
                const res = await apiPost('/api/system/migrate-embeddings', {});
                notify(
                  `Migrasi non-destruktif selesai: ${res.migrated_students} siswa & ${res.migrated_clusters} cluster disinkronkan ke ${res.expected_dims}-D (${res.skipped_no_local_photo} tanpa foto lokal).`
                );
              }}
              onCleanupStorage={async () => {
                const res = await apiPost('/api/storage/cleanup');
                const freedText =
                  Number(res.freed_bytes || 0) >= 1024 * 1024
                    ? `${res.freed_mb} MB`
                    : `${Math.round(Number(res.freed_bytes || 0) / 1024)} KB`;
                notify(`Pembersihan storage selesai (${freedText} dibebaskan).`);
              }}
              onNavigateTab={(tab) => setActiveTab(tab)}
              onOpenLiveDisplay={(camId) => navigateRoute('display', camId)}
              onOpenGuest={() => navigateRoute('ortu')}
            />
          )}

          {activeTab === 'attendance' && (
            <AttendanceView
              db={db}
              currentUserRole={authUser.role}
              onOverrideStatus={async (studentId, tanggal, status: AttendanceStatus, catatan?: string) => {
                await apiPost('/api/attendance/override', { student_id: studentId, tanggal, status, catatan });
                notify(`Status absensi diperbarui menjadi ${status}.`);
              }}
              onSimulateRecognition={async (payload) => {
                const res = await apiPost('/api/simulate-recognition', payload);
                if (res.ignored) return res.reason;
                if (res.anonymous) return `Wajah anonim dicatat (Quality ${res.quality_score}) & dikirim ke Live Display TV.`;
                return `Event ${res.logType} (${res.logStatus}) dicatat · Quality ${res.quality_score}${res.embeddingUpdated ? ' · Embedding Real-Time Diperbarui' : ''}`;
              }}
            />
          )}

          {activeTab === 'reports' && <ReportsView db={db} />}

          {activeTab === 'students' && (
            <StudentsView
              db={db}
              onAddStudent={async (payload: {
                nis: string;
                nisn: string;
                nama: string;
                nickname: string;
                kelas_id: number;
                tanggal_lahir: string;
                status: StudentStatus;
                wa_ortu: string;
              }) => {
                await apiPost('/api/students', payload);
                notify('Siswa baru berhasil ditambahkan.');
              }}
              onDeleteStudent={async (id) => {
                await apiPost(`/api/students/${id}`, {}, 'DELETE');
                notify('Data siswa dihapus.');
              }}
              onEnrollSingle={async (id, photoDataUrl) => {
                const res = await apiPost(`/api/students/${id}/enroll`, { photoDataUrl });
                notify(`Enrollment wajah berhasil (Skor ${res.quality_score}).`);
              }}
              onEnrollBatch={async (entries) => {
                const res = await apiPost('/api/students/enroll-batch', { entries });
                const msg = `Batch enrollment selesai: ${res.success}/${res.processed} siswa berhasil.`;
                notify(msg);
                return msg;
              }}
              onImportExcel={async (payload) => {
                const res = await apiPost('/api/students/import-excel', payload);
                const summaryToast = formatImportSummaryMessage(res);
                notify(summaryToast.text, summaryToast.type);
                return res;
              }}
              onAddJurusan={async (payload) => {
                await apiPost('/api/jurusans', payload);
                notify(`Jurusan ${payload.kode} ditambahkan.`);
              }}
              onDeleteJurusan={async (id) => {
                await apiPost(`/api/jurusans/${id}`, {}, 'DELETE');
                notify('Jurusan dihapus.');
              }}
              onAddKelas={async (payload) => {
                await apiPost('/api/kelas', payload);
                notify(`Kelas ${payload.nama} ditambahkan.`);
              }}
              onDeleteKelas={async (id) => {
                await apiPost(`/api/kelas/${id}`, {}, 'DELETE');
                notify('Kelas dihapus.');
              }}
              onCompareFace={async (p1, p2) => {
                const res = await fetch('/api/compare-face', {
                  method: 'POST',
                  headers: { 'Content-Type': 'application/json' },
                  body: JSON.stringify({
                    name1: p1.name,
                    size1: p1.size,
                    photo1DataUrl: p1.photoDataUrl,
                    name2: p2.name,
                    size2: p2.size,
                    photo2DataUrl: p2.photoDataUrl,
                  }),
                });
                return res.json();
              }}
            />
          )}

          {activeTab === 'clusters' && (
            <ClustersView
              db={db}
              workerStatus={workerStatus}
              onAssignCluster={async (cid, sid) => {
                await apiPost(`/api/clusters/${cid}/assign`, { student_id: sid });
                notify('Cluster anonim berhasil ditautkan ke siswa.');
              }}
              onCreateStudentFromCluster={async (cid, payload) => {
                await apiPost(`/api/clusters/${cid}/new-student`, payload);
                notify('Siswa baru dibuat dan embedding dipindahkan.');
              }}
              onMarkVisitor={async (cid, payload) => {
                await apiPost(`/api/clusters/${cid}/visitor`, payload);
                notify('Wajah ditandai sebagai Tamu/Staf.');
              }}
              onDeleteCluster={async (cid) => {
                await apiPost(`/api/clusters/${cid}`, {}, 'DELETE');
                notify(`Cluster anonim #${cid} dihapus.`);
              }}
              onRemoveClusterHit={async (cid, payload) => {
                const res = await apiPost(`/api/clusters/${cid}/hits/remove`, payload);
                notify(
                  res.deleted_cluster
                    ? `Foto terakhir dihapus dan Cluster #${cid} dibersihkan.`
                    : `Foto dihapus dari Cluster #${cid} — status kembali PENDING untuk melanjutkan training.`
                );
              }}
              onSetPrimaryClusterHit={async (cid, payload) => {
                await apiPost(`/api/clusters/${cid}/hits/set-primary`, payload);
                notify(`Foto acuan utama Cluster #${cid} diperbarui.`);
              }}
            />
          )}

          {activeTab === 'reviews' && (
            <FaceReviewView
              db={db}
              onApprove={async (revId, histId) => {
                await apiPost(`/api/face-reviews/${revId}/approve`, { history_id: histId });
                notify('Kandidat wajah disetujui sebagai versi kanonik.');
              }}
              onRollback={async (revId) => {
                await apiPost(`/api/face-reviews/${revId}/rollback`);
                notify('Embedding dikembalikan ke versi kanonik sebelumnya.');
              }}
              onApproveAll={async () => {
                await apiPost('/api/face-reviews/approve-all');
                notify('Semua kandidat PENDING berhasil disetujui.');
              }}
            />
          )}

          {activeTab === 'cameras' && (
            <CamerasGatesView
              db={db}
              workerStatus={workerStatus}
              onAddGate={async (payload: { nama_gerbang: string; lokasi: string; tipe: GateType }) => {
                await apiPost('/api/gates', payload);
                notify('Gerbang ditambahkan.');
              }}
              onDeleteGate={async (id) => {
                await apiPost(`/api/gates/${id}`, {}, 'DELETE');
                notify('Gerbang dihapus.');
              }}
              onAddCamera={async (payload) => {
                await apiPost('/api/cameras', payload);
                notify('Kamera ditambahkan.');
              }}
              onUpdateCamera={async (id, payload) => {
                await apiPost(`/api/cameras/${id}`, payload, 'PUT');
                notify(`Kalibrasi kamera #${id} disimpan.`);
              }}
              onToggleCamera={async (id, aktif) => {
                await apiPost(`/api/cameras/${id}`, { aktif }, 'PUT');
                notify('Status kamera diperbarui.');
              }}
              onDeleteCamera={async (id) => {
                await apiPost(`/api/cameras/${id}`, {}, 'DELETE');
                notify('Kamera dihapus.');
              }}
              onProbeCamera={async (payload) => {
                const res = await apiPost('/api/cameras/probe', payload);
                notify(`Kamera RTSP ONLINE (${res.codec} ${res.resolusi} @ ${res.fps} FPS, ${res.latency_ms} ms).`);
                return res;
              }}
              onStopPreview={async () => {
                await apiPost('/api/cameras/preview-stop', { scope: 'calibration' });
              }}
              onOpenLiveDisplay={(camId) => navigateRoute('display', camId)}
            />
          )}

          {activeTab === 'rejection-logs' && (
            <FaceRejectionLogsView
              currentUserRole={authUser.role}
              cameras={db.cameras}
              onNavigateToSettings={authUser.role === 'ADMIN' ? () => setActiveTab('settings') : undefined}
              onNotify={notify}
            />
          )}

          {activeTab === 'schedules' && (
            <SchedulesView
              db={db}
              onAddSchedule={async (payload: SchedulePayload) => {
                await apiPost('/api/schedules', payload);
                notify('Jadwal berhasil ditambahkan.');
              }}
              onUpdateSchedule={async (id: number, payload: SchedulePayload) => {
                await apiPost(`/api/schedules/${id}`, payload, 'PUT');
                notify(`Jadwal #${id} berhasil diperbarui.`);
              }}
              onDeleteSchedule={async (id: number) => {
                await apiPost(`/api/schedules/${id}`, {}, 'DELETE');
                notify('Jadwal berhasil dihapus.');
              }}
              onAddOverride={async (payload: OverridePayload) => {
                await apiPost('/api/schedules/override', payload);
                notify('Override jadwal kelas disimpan.');
              }}
              onUpdateOverride={async (id: number, payload: OverridePayload) => {
                await apiPost(`/api/schedules/override/${id}`, payload, 'PUT');
                notify(`Override kelas #${id} diperbarui.`);
              }}
              onDeleteOverride={async (id: number) => {
                await apiPost(`/api/schedules/override/${id}`, {}, 'DELETE');
                notify('Override jadwal kelas dihapus.');
              }}
              onAddException={async (payload: ExceptionPayload) => {
                await apiPost('/api/schedules/exception', payload);
                notify('Exception tanggal disimpan.');
              }}
              onUpdateException={async (id: number, payload: ExceptionPayload) => {
                await apiPost(`/api/schedules/exception/${id}`, payload, 'PUT');
                notify(`Exception tanggal #${id} diperbarui.`);
              }}
              onDeleteException={async (id: number) => {
                await apiPost(`/api/schedules/exception/${id}`, {}, 'DELETE');
                notify('Exception tanggal dihapus.');
              }}
            />
          )}

          {activeTab === 'whatsapp' && (
            <WhatsAppView
              db={db}
              onSaveSettings={async (patch: Partial<SettingsMap>) => {
                await apiPost('/api/settings', patch);
                notify('Konfigurasi WhatsApp disimpan.');
              }}
              onAddAccount={async (phoneOrLabel) => {
                await apiPost('/api/wa/accounts', { phone_number: phoneOrLabel, label: phoneOrLabel });
                notify('Akun WhatsApp ditambahkan dalam mode WARMUP. Silakan scan QR.');
              }}
              onConnectAccount={async (id) => {
                await apiPost(`/api/wa/accounts/${id}/connect`);
                notify('Akun WhatsApp Web berhasil terhubung via QR.');
              }}
              onReconnectAccount={async (id) => {
                await apiPost(`/api/wa/accounts/${id}/reconnect`);
                notify('Memulai reconnect sesi WhatsApp Web tersimpan...');
              }}
              onUpdateAccountStatus={async (id, status) => {
                await apiPost(`/api/wa/accounts/${id}/status`, { status });
                notify(`Status akun WA diperbarui ke ${status}.`);
              }}
              onDeleteAccount={async (id) => {
                await apiPost(`/api/wa/accounts/${id}`, {}, 'DELETE');
                notify('Akun WhatsApp dan profil sesinya dihapus.');
              }}
              onTestSend={async (phone, message) => {
                const res = await apiPost('/api/wa/test', { phone, message });
                notify('Pesan tes WhatsApp diproses.');
                return res.preview;
              }}
              onUpdateTemplate={async (id, text) => {
                await apiPost(`/api/wa/templates/${id}`, { template_text: text }, 'PUT');
                notify('Template WhatsApp diperbarui.');
              }}
              onRetryQueue={async (id) => {
                await apiPost(`/api/wa/queue/${id}/retry`);
                notify('Pesan dijadwalkan ulang.');
              }}
              onDispatchDailyNow={async () => {
                const res = await apiPost('/api/wa/dispatch-daily-now');
                notify(`Rekap WA dijadwalkan: ${res.queued} pesan baru.`);
                return res;
              }}
            />
          )}

          {activeTab === 'sas-lms' && <SasLmsIntegrationView onNotify={notify} />}

          {activeTab === 'settings' && (
            <SettingsUsersView
              db={db}
              workerStatus={workerStatus}
              onSaveSettings={async (patch) => {
                await apiPost('/api/settings', patch);
                notify('Pengaturan sistem disimpan.');
              }}
              onActivateProduction={handleActivateProduction}
              onAddUser={async (payload) => {
                await apiPost('/api/users', payload);
                notify('User baru ditambahkan.');
              }}
              onToggleUser={async (id) => {
                await apiPost(`/api/users/${id}/toggle`);
                notify('Status user diperbarui.');
              }}
              onMarkRead={async (id) => {
                await apiPost(`/api/notifications/${id}/read`);
              }}
              onChangePassword={async (payload) => {
                await apiPost('/api/auth/change-password', payload);
                notify('Password berhasil diperbarui.');
              }}
              onBackupFinished={async () => {
                await fetchBootstrap();
                notify('Database berhasil di-restore dan dimuat ulang.');
              }}
              onTriggerReembedNow={async () => {
                const res = await apiPost('/api/system/reembed-now', {});
                const s = res.summary;
                notify(
                  s
                    ? `Re-embedding selesai: ${s.merged_cluster_pairs} klaster wajah sama digabung, ${s.auto_assigned_students} klaster ditautkan ke siswa (${s.reembedded_students} siswa & ${s.reembedded_cluster_photos} foto hit).`
                    : 'Re-embedding & rekonsiliasi wajah selesai.'
                );
              }}
            />
          )}
        </main>
      </div>
    </div>
  );
}
