import React, { useEffect, useRef, useState } from 'react';
import { Camera, Clock } from 'lucide-react';
import { extractTimeHhMmSs, formatSimilarityPercent } from '../../lib/liveDisplay';
import type { DisplayCaptureItem } from '../../types';

interface CaptureStripProps {
  captures: DisplayCaptureItem[];
  cameraName: string;
}

const CaptureThumb: React.FC<{ src: string | null; name: string; anonymous: boolean }> = ({
  src,
  name,
  anonymous,
}) => {
  const [failed, setFailed] = useState(false);

  if (!src || failed) {
    return (
      <div
        className={`w-12 h-12 rounded-lg flex items-center justify-center shrink-0 border ${
          anonymous
            ? 'bg-amber-950/50 border-amber-800/70 text-amber-300'
            : 'bg-slate-800 border-slate-700 text-slate-300'
        }`}
      >
        <Camera className="w-5 h-5" />
      </div>
    );
  }

  return (
    <img
      src={src}
      alt={name}
      referrerPolicy="no-referrer"
      onError={() => setFailed(true)}
      className="w-12 h-12 rounded-lg object-cover border border-slate-700 bg-slate-800 shrink-0"
    />
  );
};

export const CaptureStrip: React.FC<CaptureStripProps> = ({ captures, cameraName }) => {
  const scrollerRef = useRef<HTMLDivElement | null>(null);
  const pausedRef = useRef(false);

  useEffect(() => {
    const el = scrollerRef.current;
    if (!el || captures.length <= 3) return;
    if (typeof window !== 'undefined' && window.matchMedia?.('(prefers-reduced-motion: reduce)').matches) {
      return;
    }

    let dir = 1;
    const timer = window.setInterval(() => {
      if (pausedRef.current || !scrollerRef.current || document.visibilityState !== 'visible') return;
      const node = scrollerRef.current;
      const maxScroll = node.scrollWidth - node.clientWidth;
      if (maxScroll <= 8) return;

      if (node.scrollLeft >= maxScroll - 2) dir = -1;
      else if (node.scrollLeft <= 2) dir = 1;

      node.scrollLeft += dir * 1;
    }, 35);

    return () => window.clearInterval(timer);
  }, [captures.length]);

  useEffect(() => {
    if (scrollerRef.current) {
      scrollerRef.current.scrollLeft = 0;
    }
  }, [captures[0]?.id]);

  return (
    <section
      aria-label="Realtime Face Capture"
      className="bg-slate-900 border border-slate-800 rounded-xl overflow-hidden shrink-0"
    >
      <div className="px-4 py-2 border-b border-slate-800 flex items-center justify-between gap-3">
        <div className="flex items-center gap-2 min-w-0">
          <Camera className="w-4 h-4 text-sky-400 shrink-0" />
          <h2 className="text-xs font-bold uppercase tracking-wide text-white truncate">
            REALTIME FACE CAPTURE
          </h2>
        </div>
        <span className="text-[11px] font-mono tabular-nums text-slate-400 truncate">
          {cameraName} · {captures.length} tangkapan
        </span>
      </div>

      <div
        ref={scrollerRef}
        onMouseEnter={() => {
          pausedRef.current = true;
        }}
        onMouseLeave={() => {
          pausedRef.current = false;
        }}
        onTouchStart={() => {
          pausedRef.current = true;
        }}
        onTouchEnd={() => {
          pausedRef.current = false;
        }}
        className="flex items-stretch gap-3 px-3 py-2.5 overflow-x-auto"
      >
        {captures.length === 0 ? (
          <div className="py-2 px-3 text-xs text-slate-500">
            Belum ada tangkapan wajah realtime pada {cameraName}.
          </div>
        ) : (
          captures.map((cap) => {
            const isAnon = cap.anonymous || cap.status === 'ANONIM';
            const isLate = cap.status === 'TERLAMBAT';
            return (
              <div
                key={cap.id}
                data-testid={`capture-item-${cap.id}`}
                className="flex items-center gap-2.5 bg-slate-950/80 border border-slate-800 rounded-lg px-2.5 py-2 min-w-[225px] max-w-[260px] shrink-0"
              >
                <CaptureThumb src={cap.snapshot_path} name={cap.nama} anonymous={isAnon} />
                <div className="min-w-0 flex-1">
                  <div className="text-xs font-semibold text-white truncate">{cap.nama}</div>
                  <div className="text-[11px] text-slate-400 truncate">
                    {cap.kelas || (isAnon ? 'Belum Terdaftar' : '-')}
                  </div>
                  <div className="flex items-center justify-between gap-2 mt-1 text-[10px] font-mono tabular-nums">
                    <span
                      className={`font-semibold ${
                        isAnon ? 'text-amber-300' : isLate ? 'text-amber-300' : 'text-emerald-400'
                      }`}
                    >
                      {cap.status}
                      {!isAnon && cap.similarity ? ` · ${formatSimilarityPercent(cap.similarity)}` : ''}
                    </span>
                    <span className="inline-flex items-center gap-0.5 text-slate-400">
                      <Clock className="w-2.5 h-2.5" />
                      {extractTimeHhMmSs(cap.timestamp)}
                    </span>
                  </div>
                </div>
              </div>
            );
          })
        )}
      </div>
    </section>
  );
};
