import React, { useState } from 'react';
import { CheckCircle2, Clock, ShieldCheck, User, Volume2 } from 'lucide-react';
import { extractTimeHhMmSs, formatSimilarityPercent } from '../../lib/liveDisplay';
import type { DisplayMatchItem } from '../../types';

interface MatchCardListProps {
  matches: DisplayMatchItem[];
  speakingKey: string | null;
  highlightedKey: string | null;
  cameraName: string;
}

const StudentAvatar: React.FC<{ src: string | null; name: string }> = ({ src, name }) => {
  const [failed, setFailed] = useState(false);
  const initials = name
    .trim()
    .split(/\s+/)
    .slice(0, 2)
    .map((part) => part[0]?.toUpperCase() ?? '')
    .join('') || 'S';

  if (!src || failed) {
    return (
      <div className="w-14 h-14 sm:w-16 sm:h-16 rounded-xl bg-slate-800 border border-slate-700 flex flex-col items-center justify-center text-slate-300 shrink-0 font-bold text-sm">
        <User className="w-5 h-5 text-slate-400 mb-0.5" />
        <span className="text-[10px] font-mono leading-none">{initials}</span>
      </div>
    );
  }

  return (
    <img
      src={src}
      alt={name}
      referrerPolicy="no-referrer"
      onError={() => setFailed(true)}
      className="w-14 h-14 sm:w-16 sm:h-16 rounded-xl object-cover border border-slate-700 bg-slate-800 shrink-0"
    />
  );
};

export const MatchCardList: React.FC<MatchCardListProps> = ({
  matches,
  speakingKey,
  highlightedKey,
  cameraName,
}) => {
  const visibleMatches = matches.slice(0, 10);

  return (
    <section
      aria-label="Match Data Live Terakhir"
      className="bg-slate-900 border border-slate-800 rounded-xl flex flex-col min-h-0 h-full overflow-hidden"
    >
      <div className="px-4 py-3 border-b border-slate-800 flex items-center justify-between gap-3 shrink-0 bg-slate-900/90">
        <div className="flex items-center gap-2 min-w-0">
          <ShieldCheck className="w-4 h-4 text-emerald-400 shrink-0" />
          <h2 className="text-xs sm:text-sm font-bold tracking-wide uppercase text-white truncate">
            MATCH DATA • LIVE MATCH TERAKHIR
          </h2>
        </div>
        <span className="text-[11px] font-mono tabular-nums text-slate-400 shrink-0">
          {visibleMatches.length} / 10
        </span>
      </div>

      <div className="flex-1 overflow-y-auto p-3 space-y-2.5 min-h-[260px] lg:min-h-0">
        {visibleMatches.length === 0 ? (
          <div className="h-full min-h-[220px] flex flex-col items-center justify-center text-center px-4 py-8 text-slate-400">
            <User className="w-8 h-8 text-slate-600 mb-2" />
            <div className="text-sm font-semibold text-slate-300">
              Menunggu kecocokan wajah di {cameraName}
            </div>
            <p className="text-xs text-slate-500 mt-1 max-w-xs">
              Data siswa yang terdeteksi dan terverifikasi oleh kamera ini akan tampil otomatis di panel ini.
            </p>
          </div>
        ) : (
          visibleMatches.map((item) => {
            const isSpeaking = speakingKey === item.key;
            const isActiveHighlight = isSpeaking || highlightedKey === item.key;
            const isLate = item.status === 'TERLAMBAT';
            const matchText = formatSimilarityPercent(item.similarity ?? item.confidence);
            const photoSrc = item.snapshot_path || item.foto_ref;

            return (
              <article
                key={item.key}
                data-testid={`match-card-${item.student_id}`}
                className={`rounded-xl p-3 border transition-colors flex items-center gap-3.5 ${
                  isSpeaking
                    ? 'bg-emerald-950/45 border-2 border-emerald-400 shadow-lg shadow-emerald-950/40'
                    : isActiveHighlight
                      ? 'bg-blue-950/35 border-2 border-blue-400'
                      : 'bg-slate-950/75 border-slate-800 hover:border-slate-700'
                }`}
              >
                <StudentAvatar src={photoSrc} name={item.nama} />

                <div className="min-w-0 flex-1 space-y-1">
                  <div className="flex items-start justify-between gap-2">
                    <div className="min-w-0">
                      <div className="text-sm sm:text-base font-bold text-white truncate">
                        {item.nama}
                      </div>
                      <div className="text-xs text-slate-400 font-mono tabular-nums truncate">
                        NISN {item.nisn || '-'} · {item.kelas || '-'}
                      </div>
                    </div>
                    <div className="text-right shrink-0">
                      <div className="text-sm sm:text-base font-bold font-mono tabular-nums text-emerald-400">
                        {matchText}
                      </div>
                      <div className="text-[10px] font-mono uppercase text-slate-400">MATCH</div>
                    </div>
                  </div>

                  <div className="flex flex-wrap items-center justify-between gap-2 pt-1 border-t border-slate-800/80 text-[11px]">
                    <div className="flex items-center gap-2 min-w-0">
                      <span
                        className={`inline-flex items-center gap-1 font-semibold ${
                          isLate ? 'text-amber-300' : 'text-emerald-300'
                        }`}
                      >
                        <CheckCircle2 className="w-3.5 h-3.5 shrink-0" />
                        {item.status || 'HADIR'}
                      </span>
                      <span className="text-slate-600">·</span>
                      <span className="text-slate-300 font-mono">
                        {item.verified ? 'TERVERIFIKASI' : 'PROSES'} ({item.tipe})
                      </span>
                    </div>

                    <div className="flex items-center gap-2 font-mono tabular-nums shrink-0">
                      {isSpeaking && (
                        <span className="inline-flex items-center gap-1 text-emerald-300 font-semibold animate-pulse">
                          <Volume2 className="w-3.5 h-3.5" />
                          DIPANGGIL
                        </span>
                      )}
                      <span className="inline-flex items-center gap-1 text-slate-400">
                        <Clock className="w-3 h-3" />
                        {extractTimeHhMmSs(item.timestamp)}
                      </span>
                    </div>
                  </div>
                </div>
              </article>
            );
          })
        )}
      </div>
    </section>
  );
};
