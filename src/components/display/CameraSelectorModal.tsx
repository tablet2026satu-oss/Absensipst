import React from 'react';
import { ArrowLeft, Camera, LogOut, MapPin, MonitorPlay, RefreshCw } from 'lucide-react';
import type { DisplayCameraOption, UserRole } from '../../types';

interface CameraSelectorModalProps {
  schoolName: string;
  userRole: UserRole;
  cameras: DisplayCameraOption[];
  selectedCameraId: number | null;
  loading: boolean;
  error?: string;
  canClose: boolean;
  onSelectCamera: (cameraId: number) => void;
  onClose?: () => void;
  onRefresh: () => void;
  onBackToDashboard?: () => void;
  onLogout: () => void;
}

export const CameraSelectorModal: React.FC<CameraSelectorModalProps> = ({
  schoolName,
  userRole,
  cameras,
  selectedCameraId,
  loading,
  error,
  canClose,
  onSelectCamera,
  onClose,
  onRefresh,
  onBackToDashboard,
  onLogout,
}) => {
  return (
    <div
      role="dialog"
      aria-modal="true"
      aria-labelledby="display-camera-selector-title"
      className="fixed inset-0 z-50 bg-slate-950/95 backdrop-blur-xs flex items-center justify-center p-4 sm:p-6 overflow-y-auto"
    >
      <div className="w-full max-w-4xl bg-slate-900 border border-slate-800 rounded-2xl p-5 sm:p-8 space-y-6 text-slate-100 my-auto">
        <div className="flex flex-wrap items-start justify-between gap-4 border-b border-slate-800 pb-5">
          <div className="flex items-start gap-3.5 min-w-0">
            <div className="w-11 h-11 rounded-xl bg-blue-600/20 border border-blue-500/40 text-blue-400 flex items-center justify-center shrink-0">
              <MonitorPlay className="w-6 h-6" />
            </div>
            <div className="min-w-0">
              <div className="text-xs font-mono uppercase tracking-wider text-blue-400">
                {schoolName} · Live Display TV
              </div>
              <h1 id="display-camera-selector-title" className="text-xl sm:text-2xl font-bold text-white mt-0.5">
                Pilih Kamera &amp; Gerbang Aktif
              </h1>
              <p className="text-xs sm:text-sm text-slate-400 mt-1">
                Monitor ini hanya akan menampilkan stream video, deteksi wajah, dan panggilan suara dari satu kamera yang Anda pilih.
              </p>
            </div>
          </div>

          <div className="flex flex-wrap items-center gap-2 shrink-0">
            <button
              type="button"
              onClick={onRefresh}
              disabled={loading}
              className="inline-flex items-center gap-1.5 px-3 py-2 text-xs font-medium text-slate-200 bg-slate-800 hover:bg-slate-700 border border-slate-700 rounded-lg disabled:opacity-50 whitespace-nowrap"
            >
              <RefreshCw className={`w-3.5 h-3.5 ${loading ? 'animate-spin' : ''}`} />
              Muat Ulang
            </button>
            {canClose && onClose && (
              <button
                type="button"
                onClick={onClose}
                className="px-3 py-2 text-xs font-medium text-slate-300 hover:text-white bg-slate-800 hover:bg-slate-700 border border-slate-700 rounded-lg whitespace-nowrap"
              >
                Batal
              </button>
            )}
          </div>
        </div>

        {error && (
          <div role="alert" className="p-3.5 rounded-lg bg-red-950/60 border border-red-700/60 text-xs text-red-200">
            {error}
          </div>
        )}

        {loading && cameras.length === 0 ? (
          <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
            {[1, 2].map((i) => (
              <div key={i} className="h-32 rounded-xl bg-slate-800/60 border border-slate-800 animate-pulse" />
            ))}
          </div>
        ) : cameras.length === 0 ? (
          <div className="rounded-xl bg-slate-950/70 border border-slate-800 p-8 text-center space-y-2">
            <Camera className="w-8 h-8 text-slate-500 mx-auto" />
            <div className="text-sm font-semibold text-slate-200">Belum ada kamera terdaftar</div>
            <p className="text-xs text-slate-400">
              Hubungi Administrator sekolah untuk menambahkan kamera RTSP dan gerbang pada menu Gerbang &amp; Kamera.
            </p>
          </div>
        ) : (
          <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
            {cameras.map((cam) => {
              const isSelected = selectedCameraId === cam.id;
              const isOnline = cam.status === 'ONLINE';
              return (
                <button
                  key={cam.id}
                  type="button"
                  data-testid={`select-camera-${cam.id}`}
                  onClick={() => onSelectCamera(cam.id)}
                  className={`text-left rounded-xl p-4 sm:p-5 border transition-colors flex flex-col justify-between gap-4 ${
                    isSelected
                      ? 'bg-blue-950/50 border-blue-500 ring-1 ring-blue-500/40'
                      : 'bg-slate-950/70 border-slate-800 hover:border-blue-500/60 hover:bg-slate-800/70'
                  }`}
                >
                  <div className="flex items-start justify-between gap-3">
                    <div className="min-w-0">
                      <div className="text-xs font-mono text-slate-400 tabular-nums">
                        KAMERA #{cam.id} · {cam.resolusi} · {cam.fps} FPS
                      </div>
                      <div className="text-base sm:text-lg font-bold text-white mt-0.5 truncate">
                        {cam.nama_kamera}
                      </div>
                    </div>
                    <span
                      className={`text-[11px] font-mono font-semibold px-2 py-0.5 rounded border shrink-0 ${
                        isOnline
                          ? 'bg-emerald-950/80 border-emerald-700/70 text-emerald-300'
                          : 'bg-amber-950/70 border-amber-700/70 text-amber-300'
                      }`}
                    >
                      {cam.status}
                    </span>
                  </div>

                  <div className="flex items-center justify-between gap-3 pt-3 border-t border-slate-800/80 text-xs">
                    <div className="flex items-center gap-1.5 text-slate-300 min-w-0">
                      <MapPin className="w-3.5 h-3.5 text-blue-400 shrink-0" />
                      <span className="truncate">
                        {cam.gate_nama} ({cam.gate_tipe})
                      </span>
                    </div>
                    <span className="text-blue-400 font-semibold whitespace-nowrap shrink-0">
                      Pilih Kamera →
                    </span>
                  </div>
                </button>
              );
            })}
          </div>
        )}

        <div className="flex flex-wrap items-center justify-between gap-3 pt-4 border-t border-slate-800 text-xs text-slate-400">
          <div>
            Role aktif: <span className="font-mono text-slate-200">{userRole}</span>
          </div>
          <div className="flex items-center gap-2">
            {userRole !== 'DISPLAY' && onBackToDashboard && (
              <button
                type="button"
                onClick={onBackToDashboard}
                className="inline-flex items-center gap-1.5 px-3 py-2 text-xs font-medium text-slate-200 bg-slate-800 hover:bg-slate-700 rounded-lg whitespace-nowrap"
              >
                <ArrowLeft className="w-3.5 h-3.5" /> Kembali ke Dashboard
              </button>
            )}
            <button
              type="button"
              onClick={onLogout}
              className="inline-flex items-center gap-1.5 px-3 py-2 text-xs font-medium text-red-300 bg-red-950/40 hover:bg-red-950/70 border border-red-900/60 rounded-lg whitespace-nowrap"
            >
              <LogOut className="w-3.5 h-3.5" /> Keluar
            </button>
          </div>
        </div>
      </div>
    </div>
  );
};
