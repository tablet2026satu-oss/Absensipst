import React, { useEffect, useId, useRef, useState } from 'react';
import { ChevronLeft, ChevronRight, Columns2, X, ZoomIn, ZoomOut } from 'lucide-react';

export interface FaceGalleryItem {
  src: string;
  label: string;
  meta?: string | null;
  timestamp?: string | null;
  cameraName?: string | null;
  similarity?: number | null;
  qualityScore?: number | null;
  isReference?: boolean;
  hasEmbedding?: boolean;
}

interface FaceLightboxModalProps {
  isOpen: boolean;
  onClose: () => void;
  title: string;
  subtitle?: string;
  referenceItem?: FaceGalleryItem | null;
  items: FaceGalleryItem[];
  initialIndex?: number;
  renderItemActions?: (item: FaceGalleryItem, index: number) => React.ReactNode;
}

export const FaceLightboxModal: React.FC<FaceLightboxModalProps> = ({
  isOpen,
  onClose,
  title,
  subtitle,
  referenceItem,
  items,
  initialIndex = 0,
  renderItemActions,
}) => {
  const titleId = useId();
  const dialogRef = useRef<HTMLDialogElement>(null);
  const pointerDownTargetRef = useRef<EventTarget | null>(null);
  const [activeIndex, setActiveIndex] = useState(initialIndex);
  const [zoomLevel, setZoomLevel] = useState<1 | 2 | 3>(1);
  const [compareSideBySide, setCompareSideBySide] = useState(Boolean(referenceItem));

  const shouldShow = isOpen && items.length > 0;

  useEffect(() => {
    if (shouldShow) {
      setActiveIndex(Math.max(0, Math.min(initialIndex, Math.max(0, items.length - 1))));
      setZoomLevel(1);
      setCompareSideBySide(Boolean(referenceItem));
    }
  }, [shouldShow, initialIndex, items.length, referenceItem]);

  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;

    if (shouldShow) {
      if (!dialog.open) {
        try {
          dialog.showModal();
        } catch {
          // ignore if already open
        }
      }
    } else if (dialog.open) {
      dialog.close();
    }
  }, [shouldShow]);

  // Fallback light-dismiss hanya pada browser yang belum mendukung atribut HTML closedby="any"
  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog || !shouldShow) return;
    if ('closedBy' in HTMLDialogElement.prototype) return;

    const isOutsideDialogBox = (clientX: number, clientY: number) => {
      const rect = dialog.getBoundingClientRect();
      return (
        clientX < rect.left ||
        clientX > rect.right ||
        clientY < rect.top ||
        clientY > rect.bottom
      );
    };

    const onPointerDown = (e: PointerEvent) => {
      pointerDownTargetRef.current = e.target === dialog && isOutsideDialogBox(e.clientX, e.clientY) ? dialog : null;
    };
    const onPointerUp = (e: PointerEvent) => {
      if (pointerDownTargetRef.current === dialog && isOutsideDialogBox(e.clientX, e.clientY)) {
        onClose();
      }
      pointerDownTargetRef.current = null;
    };

    dialog.addEventListener('pointerdown', onPointerDown);
    dialog.addEventListener('pointerup', onPointerUp);
    return () => {
      dialog.removeEventListener('pointerdown', onPointerDown);
      dialog.removeEventListener('pointerup', onPointerUp);
    };
  }, [shouldShow, onClose]);

  useEffect(() => {
    if (!shouldShow || items.length <= 1) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'ArrowLeft') {
        setActiveIndex((prev) => (prev - 1 + items.length) % items.length);
      } else if (e.key === 'ArrowRight') {
        setActiveIndex((prev) => (prev + 1) % items.length);
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [shouldShow, items.length]);

  const current = items.length > 0 ? items[Math.min(activeIndex, items.length - 1)] : null;
  const showCompare = Boolean(compareSideBySide && referenceItem && referenceItem.src);

  return (
    <dialog
      ref={dialogRef}
      {...({ closedby: 'any' } as Record<string, string>)}
      aria-labelledby={titleId}
      onCancel={(e) => {
        e.preventDefault();
        onClose();
      }}
      onClose={onClose}
      className="face-dialog"
    >
      {shouldShow && current && (
        <div className="bg-white rounded-xl border border-slate-200 shadow-2xl w-full max-h-[94dvh] flex flex-col overflow-hidden">
          {/* Header */}
          <header className="px-4 sm:px-6 py-3.5 border-b border-slate-200 flex flex-wrap items-center justify-between gap-3 bg-slate-50">
            <div className="min-w-0">
              <h2 id={titleId} className="text-sm sm:text-base font-bold text-slate-900 truncate">
                {title}
              </h2>
              {subtitle && <p className="text-xs text-slate-500 mt-0.5 truncate">{subtitle}</p>}
            </div>
            <div className="flex items-center gap-2">
              {referenceItem && referenceItem.src && (
                <button
                  type="button"
                  onClick={() => setCompareSideBySide((v) => !v)}
                  aria-label="Bandingkan berdampingan"
                  aria-pressed={showCompare}
                  className={`inline-flex items-center gap-1.5 px-3 py-1.5 text-xs font-semibold rounded-md border transition-colors ${
                    showCompare
                      ? 'bg-blue-700 text-white border-blue-700'
                      : 'bg-white text-slate-700 border-slate-300 hover:bg-slate-100'
                  }`}
                >
                  <Columns2 className="w-3.5 h-3.5" />
                  Dobel Crosscheck
                </button>
              )}
              <div className="inline-flex items-center rounded-md border border-slate-300 bg-white overflow-hidden">
                <button
                  type="button"
                  disabled={zoomLevel === 1}
                  onClick={() => setZoomLevel((z) => (z === 3 ? 2 : 1))}
                  aria-label="Perkecil zoom"
                  className="px-2 py-1.5 text-slate-700 hover:bg-slate-100 disabled:opacity-40 border-r border-slate-200"
                >
                  <ZoomOut className="w-3.5 h-3.5" />
                </button>
                {([1, 2, 3] as const).map((lvl) => (
                  <button
                    key={lvl}
                    type="button"
                    onClick={() => setZoomLevel(lvl)}
                    aria-pressed={zoomLevel === lvl}
                    className={`px-2.5 py-1.5 text-xs font-mono font-semibold transition-colors ${
                      zoomLevel === lvl ? 'bg-slate-900 text-white' : 'text-slate-700 hover:bg-slate-100'
                    }`}
                  >
                    {lvl}x
                  </button>
                ))}
                <button
                  type="button"
                  disabled={zoomLevel === 3}
                  onClick={() => setZoomLevel((z) => (z === 1 ? 2 : 3))}
                  aria-label="Perbesar zoom"
                  className="px-2 py-1.5 text-slate-700 hover:bg-slate-100 disabled:opacity-40 border-l border-slate-200"
                >
                  <ZoomIn className="w-3.5 h-3.5" />
                </button>
              </div>
              <button
                type="button"
                onClick={onClose}
                aria-label="Tutup pratinjau"
                className="p-1.5 rounded-md border border-slate-300 bg-white text-slate-600 hover:text-slate-900 hover:bg-slate-100"
              >
                <X className="w-4 h-4" />
              </button>
            </div>
          </header>

          {/* Main Viewer */}
          <div className="flex-1 overflow-y-auto p-4 sm:p-5 bg-slate-900/95">
            <div className={`grid gap-4 items-stretch ${showCompare ? 'grid-cols-1 md:grid-cols-2' : 'grid-cols-1'}`}>
              {showCompare && referenceItem && (
                <div className="bg-slate-950 border border-slate-800 rounded-lg p-3 flex flex-col">
                  <div className="flex items-center justify-between text-xs text-slate-300 pb-2 mb-2 border-b border-slate-800">
                    <span className="font-semibold text-emerald-400">{referenceItem.label}</span>
                    {referenceItem.meta && <span className="font-mono text-[11px] text-slate-400">{referenceItem.meta}</span>}
                  </div>
                  <div className="flex-1 min-h-[280px] sm:min-h-[340px] max-h-[62dvh] overflow-auto bg-black/40 rounded grid place-items-center p-2">
                    <img
                      src={referenceItem.src}
                      alt={referenceItem.label}
                      referrerPolicy="no-referrer"
                      style={
                        zoomLevel > 1
                          ? { width: `${zoomLevel * 100}%`, maxWidth: 'none' }
                          : undefined
                      }
                      className={`rounded object-contain transition-all duration-150 ${
                        zoomLevel === 1
                          ? 'max-h-[58dvh] max-w-full cursor-zoom-in'
                          : 'h-auto cursor-zoom-out'
                      }`}
                      onClick={() => setZoomLevel((z) => (z === 1 ? 2 : z === 2 ? 3 : 1))}
                    />
                  </div>
                </div>
              )}

              <div className="bg-slate-950 border border-slate-800 rounded-lg p-3 flex flex-col relative">
                <div className="flex flex-wrap items-center justify-between gap-2 text-xs text-slate-200 pb-2 mb-2 border-b border-slate-800">
                  <div className="flex items-center gap-2 min-w-0">
                    <span className="font-semibold text-amber-300 truncate">{current.label}</span>
                    <span className="font-mono text-[11px] text-slate-400 tabular-nums">
                      ({activeIndex + 1}/{items.length})
                    </span>
                  </div>
                  <div className="flex flex-wrap items-center gap-2 font-mono text-[11px] text-slate-300 tabular-nums">
                    {typeof current.similarity === 'number' && (
                      <span className="px-2 py-0.5 rounded bg-blue-900/70 text-blue-200">
                        Kecocokan {(current.similarity * 100).toFixed(1)}%
                      </span>
                    )}
                    {typeof current.qualityScore === 'number' && (
                      <span className="px-2 py-0.5 rounded bg-emerald-900/70 text-emerald-200">
                        Kualitas {(current.qualityScore * 100).toFixed(1)}%
                      </span>
                    )}
                    {current.timestamp && <span>{current.timestamp}</span>}
                    {current.cameraName && <span>· {current.cameraName}</span>}
                  </div>
                </div>

                <div className="relative flex-1 min-h-[280px] sm:min-h-[340px] max-h-[62dvh] bg-black/40 rounded overflow-hidden">
                  {items.length > 1 && (
                    <button
                      type="button"
                      aria-label="Foto sebelumnya"
                      onClick={() => setActiveIndex((prev) => (prev - 1 + items.length) % items.length)}
                      className="absolute left-2 top-1/2 -translate-y-1/2 z-10 p-2 rounded-full bg-slate-900/80 text-white hover:bg-slate-800 border border-slate-700"
                    >
                      <ChevronLeft className="w-5 h-5" />
                    </button>
                  )}

                  <div className="w-full h-full overflow-auto grid place-items-center p-2">
                    <img
                      src={current.src}
                      alt={current.label}
                      referrerPolicy="no-referrer"
                      style={
                        zoomLevel > 1
                          ? { width: `${zoomLevel * 100}%`, maxWidth: 'none' }
                          : undefined
                      }
                      className={`rounded object-contain transition-all duration-150 ${
                        zoomLevel === 1
                          ? 'max-h-[58dvh] max-w-full cursor-zoom-in'
                          : 'h-auto cursor-zoom-out'
                      }`}
                      onClick={() => setZoomLevel((z) => (z === 1 ? 2 : z === 2 ? 3 : 1))}
                    />
                  </div>

                  {items.length > 1 && (
                    <button
                      type="button"
                      aria-label="Foto berikutnya"
                      onClick={() => setActiveIndex((prev) => (prev + 1) % items.length)}
                      className="absolute right-2 top-1/2 -translate-y-1/2 z-10 p-2 rounded-full bg-slate-900/80 text-white hover:bg-slate-800 border border-slate-700"
                    >
                      <ChevronRight className="w-5 h-5" />
                    </button>
                  )}
                </div>

                {renderItemActions && (
                  <div className="mt-2.5 pt-2.5 border-t border-slate-800 flex flex-wrap items-center justify-between gap-2">
                    {renderItemActions(current, Math.min(activeIndex, items.length - 1))}
                  </div>
                )}
              </div>
            </div>
          </div>

          {/* Thumbnail Strip of ALL images */}
          {items.length > 1 && (
            <div className="px-4 py-2.5 border-t border-slate-200 bg-slate-50 shrink-0">
              <div className="text-[11px] font-semibold text-slate-600 mb-1.5">
                Semua Foto / Gambar Hit ({items.length}) — klik untuk crosscheck
              </div>
              <div className="flex items-center gap-2 overflow-x-auto pb-0.5">
                {items.map((item, idx) => {
                  const selected = idx === activeIndex;
                  return (
                    <button
                      key={`${item.src}-${idx}`}
                      type="button"
                      onClick={() => setActiveIndex(idx)}
                      className={`shrink-0 rounded-md p-1 border transition-all text-left bg-white ${
                        selected
                          ? 'border-blue-600 ring-2 ring-blue-500/40'
                          : 'border-slate-200 hover:border-slate-400'
                      }`}
                    >
                      <img
                        src={item.src}
                        alt={item.label}
                        referrerPolicy="no-referrer"
                        className="w-20 h-20 rounded object-cover bg-slate-100"
                      />
                      <div className="mt-1 text-[10px] font-mono text-slate-700 truncate max-w-[68px]">
                        {typeof item.similarity === 'number'
                          ? `${Math.round(item.similarity * 100)}%`
                          : item.label}
                      </div>
                      {item.timestamp && (
                        <div className="text-[9px] font-mono text-slate-400 truncate max-w-[68px]">
                          {item.timestamp.slice(11, 19) || item.timestamp}
                        </div>
                      )}
                    </button>
                  );
                })}
              </div>
            </div>
          )}
        </div>
      )}
    </dialog>
  );
};
