import type { AppDatabase } from '../types';
import { getJakartaNowParts } from './attendanceEngine.ts';

export interface HadirRosterItem {
  nama: string;
  kelas: string;
  jurusan: string;
  jam_masuk: string;
  status: 'HADIR' | 'TERLAMBAT';
}

export interface HadirClassGroup {
  kelas: string;
  jurusan: string;
  total: number;
  tepat_waktu: number;
  terlambat: number;
  items: HadirRosterItem[];
}

export interface HadirRosterPayload {
  tanggal: string;
  school_name: string;
  updated_at: string;
  total_hadir: number;
  tepat_waktu: number;
  terlambat: number;
  kelas_options: string[];
  items: HadirRosterItem[];
  groups: HadirClassGroup[];
}

export function groupHadirByKelas(items: readonly HadirRosterItem[]): HadirClassGroup[] {
  const byKelas = new Map<string, HadirClassGroup>();

  for (const item of items) {
    const kelasKey = item.kelas || '-';
    let group = byKelas.get(kelasKey);
    if (!group) {
      group = {
        kelas: kelasKey,
        jurusan: item.jurusan || '-',
        total: 0,
        tepat_waktu: 0,
        terlambat: 0,
        items: [],
      };
      byKelas.set(kelasKey, group);
    }
    group.items.push(item);
    group.total += 1;
    if (item.status === 'TERLAMBAT') {
      group.terlambat += 1;
    } else {
      group.tepat_waktu += 1;
    }
  }

  const groups = Array.from(byKelas.values());
  groups.sort((a, b) => a.kelas.localeCompare(b.kelas, 'id', { numeric: true, sensitivity: 'base' }));
  for (const g of groups) {
    g.items.sort((a, b) => a.nama.localeCompare(b.nama, 'id', { sensitivity: 'base' }));
  }
  return groups;
}

/**
 * Membangun daftar siswa yang SUDAH hadir hari ini untuk halaman /hadir,
 * dikelompokkan berdasarkan kelas.
 * Kebijakan privasi non-publikasi:
 * - Hanya siswa berstatus HADIR / TERLAMBAT / TIDAK_KELUAR (sudah tap masuk).
 * - Tidak menampilkan siswa ALPA, IZIN, SAKIT, atau yang belum absen.
 * - Tidak mengekspos PII sensitif (NIS, NISN, tanggal lahir, nomor WA ortu, foto, embedding).
 */
export function buildHadirRoster(params: {
  db: AppDatabase;
  dateStr?: string;
  updatedAt?: string;
}): HadirRosterPayload {
  const jkt = getJakartaNowParts();
  const targetDate = params.dateStr || jkt.dateStr;
  const updatedAt = params.updatedAt || jkt.dateTimeStr;

  const studentById = new Map(params.db.students.map((s) => [s.id, s]));
  const kelasById = new Map(params.db.kelas.map((k) => [k.id, k]));
  const jurusanById = new Map(params.db.jurusans.map((j) => [j.id, j]));

  const items: HadirRosterItem[] = [];
  const kelasSet = new Set<string>();
  let tepatWaktu = 0;
  let terlambat = 0;

  for (const d of params.db.daily_attendance) {
    if (d.tanggal !== targetDate) continue;
    if (d.status !== 'HADIR' && d.status !== 'TERLAMBAT' && d.status !== 'TIDAK_KELUAR') {
      continue;
    }
    const st = studentById.get(d.student_id);
    if (!st || st.status === 'LULUS') continue;

    const kObj = kelasById.get(st.kelas_id);
    const jObj = kObj ? jurusanById.get(kObj.jurusan_id) : undefined;
    const kelasName = kObj?.nama ?? '-';
    const jurusanName = jObj?.kode ?? jObj?.nama ?? '-';
    const normalizedStatus: 'HADIR' | 'TERLAMBAT' = d.status === 'TERLAMBAT' ? 'TERLAMBAT' : 'HADIR';

    if (normalizedStatus === 'TERLAMBAT') terlambat += 1;
    else tepatWaktu += 1;

    if (kelasName !== '-') kelasSet.add(kelasName);

    items.push({
      nama: st.nama,
      kelas: kelasName,
      jurusan: jurusanName,
      jam_masuk: d.jam_masuk || '-',
      status: normalizedStatus,
    });
  }

  items.sort((a, b) => b.jam_masuk.localeCompare(a.jam_masuk) || a.nama.localeCompare(b.nama, 'id'));
  const groups = groupHadirByKelas(items);

  return {
    tanggal: targetDate,
    school_name: params.db.settings.school_name || 'SMK Negeri Unggulan',
    updated_at: updatedAt,
    total_hadir: items.length,
    tepat_waktu: tepatWaktu,
    terlambat,
    kelas_options: Array.from(kelasSet).sort((a, b) => a.localeCompare(b, 'id', { numeric: true, sensitivity: 'base' })),
    items,
    groups,
  };
}
