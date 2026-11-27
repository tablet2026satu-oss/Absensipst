import React, { useCallback, useEffect, useMemo, useState } from 'react';
import { ArrowLeft, CheckCircle2, Clock3, RefreshCw, Search, ShieldCheck } from 'lucide-react';
import { groupHadirByKelas, type HadirRosterItem, type HadirRosterPayload } from '../lib/hadirRoster';

interface HadirViewProps {
  schoolName?: string;
  isAuthenticated?: boolean;
  onBack?: () => void;
  onOpenOrtu?: () => void;
}

export const HadirView: React.FC<HadirViewProps> = ({
  schoolName = 'SMK Negeri Unggulan',
  isAuthenticated = false,
  onBack,
  onOpenOrtu,
}) => {
  const [data, setData] = useState<HadirRosterPayload | null>(null);
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [error, setError] = useState('');
  const [query, setQuery] = useState('');
  const [kelasFilter, setKelasFilter] = useState('ALL');

  const fetchRoster = useCallback(async (isManual = false) => {
    if (isManual) setRefreshing(true);
    try {
      const res = await fetch('/api/hadir', { cache: 'no-store' });
      if (!res.ok) {
        throw new Error('Gagal memuat daftar kehadiran hari ini.');
      }
      const json = (await res.json()) as HadirRosterPayload;
      setData(json);
      setError('');
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Gagal terhubung ke server.');
    } finally {
      setLoading(false);
      if (isManual) setRefreshing(false);
    }
  }, []);

  useEffect(() => {
    const prevTitle = document.title;
    document.title = `Daftar Hadir Hari Ini — ${schoolName}`;

    const meta = document.createElement('meta');
    meta.name = 'robots';
    meta.content = 'noindex, nofollow';
    document.head.appendChild(meta);

    void fetchRoster(false);
    const timer = window.setInterval(() => {
      if (document.visibilityState === 'visible') {
        void fetchRoster(false);
      }
    }, 15_000);

    return () => {
      document.title = prevTitle;
      window.clearInterval(timer);
      if (meta.parentNode === document.head) {
        document.head.removeChild(meta);
      }
    };
  }, [fetchRoster, schoolName]);

  const items: HadirRosterItem[] = data?.items ?? [];
  const kelasOptions = data?.kelas_options ?? [];

  const grouped = useMemo(() => {
    const q = query.trim().toLowerCase();
    const filtered = items.filter((row) => {
      if (kelasFilter !== 'ALL' && row.kelas !== kelasFilter) return false;
      if (q && !row.nama.toLowerCase().includes(q) && !row.kelas.toLowerCase().includes(q)) {
        return false;
      }
      return true;
    });
    return groupHadirByKelas(filtered);
  }, [items, query, kelasFilter]);

  return (
    <div className="min-h-screen bg-slate-50 text-slate-900 flex flex-col">
      <header className="bg-white border-b border-slate-200 px-6 py-3.5">
        <div className="max-w-5xl mx-auto flex flex-wrap items-center justify-between gap-4">
          <div className="flex items-center gap-3">
            <div className="w-8 h-8 rounded-md bg-slate-900 text-white flex items-center justify-center shrink-0">
              <ShieldCheck className="w-4 h-4" />
            </div>
            <div>
              <h1 className="text-sm font-bold text-slate-900 leading-tight">
                {data?.school_name || schoolName}
              </h1>
              <div className="text-xs text-slate-500 flex flex-wrap items-center gap-1.5 mt-0.5">
                <span>Daftar Siswa Sudah Absen Hari Ini</span>
                <span aria-hidden="true">·</span>
                <span className="font-mono tabular-nums">{data?.tanggal || '-'}</span>
                <span aria-hidden="true">·</span>
                <span>Internal Sekolah (Non-Publikasi)</span>
              </div>
            </div>
          </div>

          <div className="flex items-center gap-3 shrink-0">
            <button
              type="button"
              onClick={() => void fetchRoster(true)}
              disabled={refreshing}
              className="inline-flex items-center gap-1.5 px-3 py-1.5 text-xs font-medium text-slate-700 bg-white border border-slate-300 hover:bg-slate-50 rounded-md disabled:opacity-60 whitespace-nowrap"
            >
              <RefreshCw className={`w-3.5 h-3.5 ${refreshing ? 'animate-spin' : ''}`} />
              <span>Perbarui</span>
            </button>
            {onOpenOrtu && (
              <button
                type="button"
                onClick={onOpenOrtu}
                className="text-xs font-medium text-slate-600 hover:text-slate-900 hover:underline whitespace-nowrap"
              >
                Portal Orang Tua
              </button>
            )}
            {isAuthenticated && onBack && (
              <button
                type="button"
                onClick={onBack}
                className="inline-flex items-center gap-1.5 px-3 py-1.5 text-xs font-semibold text-white bg-slate-900 hover:bg-slate-800 rounded-md whitespace-nowrap"
              >
                <ArrowLeft className="w-3.5 h-3.5" />
                <span>Dashboard</span>
              </button>
            )}
          </div>
        </div>
      </header>

      <main className="flex-1 max-w-5xl w-full mx-auto px-4 sm:px-6 py-6 space-y-5">
        <section aria-label="Ringkasan Kehadiran" className="grid grid-cols-1 sm:grid-cols-3 gap-4">
          <div className="bg-white border border-slate-200 rounded-lg px-4 py-3.5">
            <div className="text-xs text-slate-500">Total Tercatat Hadir</div>
            <div className="text-2xl font-bold font-mono tabular-nums text-slate-900 mt-1">
              {data?.total_hadir ?? 0}
            </div>
          </div>
          <div className="bg-white border border-slate-200 rounded-lg px-4 py-3.5">
            <div className="text-xs text-slate-500">Tepat Waktu</div>
            <div className="text-2xl font-bold font-mono tabular-nums text-emerald-700 mt-1">
              {data?.tepat_waktu ?? 0}
            </div>
          </div>
          <div className="bg-white border border-slate-200 rounded-lg px-4 py-3.5">
            <div className="text-xs text-slate-500">Terlambat</div>
            <div className="text-2xl font-bold font-mono tabular-nums text-amber-700 mt-1">
              {data?.terlambat ?? 0}
            </div>
          </div>
        </section>

        <section className="bg-white border border-slate-200 rounded-lg p-4 flex flex-col sm:flex-row gap-3">
          <div className="relative flex-1">
            <label htmlFor="hadir-search" className="sr-only">
              Cari nama siswa atau kelas
            </label>
            <Search className="w-4 h-4 text-slate-400 absolute left-3 top-1/2 -translate-y-1/2 pointer-events-none" />
            <input
              id="hadir-search"
              type="search"
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              placeholder="Cari nama siswa atau kelas..."
              className="w-full pl-9 pr-3 py-2 text-sm border border-slate-300 rounded-md bg-white focus:border-blue-700 focus:outline-2 focus:outline-blue-600/20"
            />
          </div>
          <div className="sm:w-56">
            <label htmlFor="hadir-kelas-filter" className="sr-only">
              Filter kelas
            </label>
            <select
              id="hadir-kelas-filter"
              value={kelasFilter}
              onChange={(e) => setKelasFilter(e.target.value)}
              className="w-full px-3 py-2 text-sm border border-slate-300 rounded-md bg-white focus:border-blue-700 focus:outline-2 focus:outline-blue-600/20"
            >
              <option value="ALL">Semua Kelas ({items.length})</option>
              {kelasOptions.map((k) => (
                <option key={k} value={k}>
                  {k}
                </option>
              ))}
            </select>
          </div>
        </section>

        {error ? (
          <section className="bg-white border border-slate-200 rounded-lg p-6 text-center text-sm text-red-700" role="alert">
            {error}
          </section>
        ) : loading ? (
          <section className="bg-white border border-slate-200 rounded-lg p-8 text-center text-sm text-slate-500">
            Memuat daftar siswa yang sudah absen...
          </section>
        ) : grouped.length === 0 ? (
          <section className="bg-white border border-slate-200 rounded-lg p-10 text-center space-y-1.5">
            <p className="text-sm font-medium text-slate-700">
              {items.length === 0
                ? 'Belum ada siswa yang tercatat hadir hari ini.'
                : 'Tidak ada siswa hadir yang cocok dengan pencarian.'}
            </p>
            <p className="text-xs text-slate-500">
              Halaman ini hanya menampilkan siswa yang sudah melakukan absen masuk hari ini, dikelompokkan per kelas.
            </p>
          </section>
        ) : (
          <div className="space-y-4">
            {grouped.map((group) => (
              <section
                key={group.kelas}
                aria-label={`Kelas ${group.kelas}`}
                className="bg-white border border-slate-200 rounded-lg overflow-hidden"
              >
                <div className="bg-slate-50 border-b border-slate-200 px-4 py-3 flex flex-wrap items-center justify-between gap-2">
                  <div className="flex items-baseline gap-2">
                    <h2 className="text-sm font-bold text-slate-900">{group.kelas}</h2>
                    {group.jurusan !== '-' && (
                      <span className="text-xs font-mono text-slate-500">{group.jurusan}</span>
                    )}
                  </div>
                  <div className="text-xs font-mono tabular-nums text-slate-600 flex flex-wrap items-center gap-2">
                    <span className="font-semibold text-slate-900">{group.total} hadir</span>
                    <span aria-hidden="true">·</span>
                    <span className="text-emerald-700">{group.tepat_waktu} tepat waktu</span>
                    {group.terlambat > 0 && (
                      <>
                        <span aria-hidden="true">·</span>
                        <span className="text-amber-700">{group.terlambat} terlambat</span>
                      </>
                    )}
                  </div>
                </div>
                <div className="overflow-x-auto">
                  <table className="w-full text-sm text-left border-collapse">
                    <thead className="border-b border-slate-100 text-xs font-semibold text-slate-500">
                      <tr>
                        <th className="px-4 py-2.5 w-14">No</th>
                        <th className="px-4 py-2.5">Nama Siswa</th>
                        <th className="px-4 py-2.5 w-32">Jam Masuk</th>
                        <th className="px-4 py-2.5 w-32">Status</th>
                      </tr>
                    </thead>
                    <tbody className="divide-y divide-slate-100">
                      {group.items.map((row, idx) => (
                        <tr key={`${group.kelas}-${row.nama}-${row.jam_masuk}-${idx}`} className="hover:bg-slate-50/80">
                          <td className="px-4 py-2.5 text-slate-500 font-mono tabular-nums text-xs">
                            {idx + 1}
                          </td>
                          <td className="px-4 py-2.5 font-medium text-slate-900">{row.nama}</td>
                          <td className="px-4 py-2.5 font-mono tabular-nums text-xs text-slate-700 whitespace-nowrap">
                            {row.jam_masuk}
                          </td>
                          <td className="px-4 py-2.5 whitespace-nowrap">
                            {row.status === 'TERLAMBAT' ? (
                              <span className="inline-flex items-center gap-1 text-xs font-semibold text-amber-700">
                                <Clock3 className="w-3.5 h-3.5" aria-hidden="true" />
                                <span>Terlambat</span>
                              </span>
                            ) : (
                              <span className="inline-flex items-center gap-1 text-xs font-semibold text-emerald-700">
                                <CheckCircle2 className="w-3.5 h-3.5" aria-hidden="true" />
                                <span>Hadir</span>
                              </span>
                            )}
                          </td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
              </section>
            ))}
          </div>
        )}

        <footer className="text-xs text-slate-500 flex flex-wrap items-center justify-between gap-2 pb-4">
          <span>
            Pembaruan terakhir:{' '}
            <span className="font-mono tabular-nums">{data?.updated_at || '-'}</span> WIB
          </span>
          <span>Data pribadi sensitif (NISN, foto, kontak orang tua) disembunyikan.</span>
        </footer>
      </main>
    </div>
  );
};
