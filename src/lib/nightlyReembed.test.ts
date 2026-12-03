import test from 'node:test';
import assert from 'node:assert/strict';
import {
  computeWeightedL2Centroid,
  reconcileSplitClusters,
  shouldRunNightlyReembed,
} from './nightlyReembed';
import { buildHadirRoster } from './hadirRoster';
import type { AnonymousCluster, AppDatabase, Student } from '../types';

function makeUnitVec(seedAngle: number, noise = 0): number[] {
  const v = new Array<number>(512).fill(0);
  v[0] = Math.cos(seedAngle);
  v[1] = Math.sin(seedAngle);
  v[2] = noise;
  let norm = 0;
  for (const x of v) norm += x * x;
  norm = Math.sqrt(norm);
  return v.map((x) => x / norm);
}

test('shouldRunNightlyReembed only runs once per day inside 00:00..00:15 WIB window', () => {
  assert.equal(
    shouldRunNightlyReembed({ hour: 0, minute: 0, dateStr: '2026-11-26', lastRunDate: '2026-11-25', isRunning: false }),
    true
  );
  assert.equal(
    shouldRunNightlyReembed({ hour: 0, minute: 5, dateStr: '2026-11-26', lastRunDate: '2026-11-26', isRunning: false }),
    false
  );
  assert.equal(
    shouldRunNightlyReembed({ hour: 23, minute: 59, dateStr: '2026-11-25', lastRunDate: '2026-11-24', isRunning: false }),
    false
  );
  assert.equal(
    shouldRunNightlyReembed({ hour: 0, minute: 2, dateStr: '2026-11-26', lastRunDate: null, isRunning: true }),
    false
  );
});

test('computeWeightedL2Centroid returns unit 512-D vector weighted toward higher quality', () => {
  const highQ = makeUnitVec(0.0);
  const lowQ = makeUnitVec(1.2);
  const centroid = computeWeightedL2Centroid([
    { embedding: highQ, quality: 0.95 },
    { embedding: lowQ, quality: 0.2 },
  ]);
  assert.equal(centroid.length, 512);
  const norm = Math.sqrt(centroid.reduce((a, x) => a + x * x, 0));
  assert.ok(Math.abs(norm - 1) < 1e-3);
  assert.ok(centroid[0] > centroid[1]);
});

test('reconcileSplitClusters merges two clusters of the same person and keeps distinct person separate', () => {
  const personA1 = makeUnitVec(0.1);
  const personA2 = makeUnitVec(0.16); // cos ~ 0.998
  const personB = makeUnitVec(2.2); // different face

  const c1: AnonymousCluster = {
    id: 1,
    centroid: personA1,
    hit_count: 3,
    distinct_days: 1,
    first_seen: '2026-11-25 06:40:00',
    last_seen: '2026-11-25 06:45:00',
    best_snapshot_path: '/data/snapshots/c1_best.jpg',
    best_quality_score: 0.88,
    best_embedding: personA1,
    hit_snapshots: [
      {
        snapshot_path: '/data/snapshots/c1_best.jpg',
        quality_score: 0.88,
        similarity: 1,
        camera_id: 1,
        detected_at: '2026-11-25 06:45:00',
        embedding: personA1,
      },
    ],
    status: 'PENDING',
    named_student_id: null,
    last_camera_id: 1,
  };

  const c2: AnonymousCluster = {
    id: 2,
    centroid: personA2,
    hit_count: 2,
    distinct_days: 2,
    first_seen: '2026-11-26 06:50:00',
    last_seen: '2026-11-26 06:51:00',
    best_snapshot_path: '/data/snapshots/c2_best.jpg',
    best_quality_score: 0.82,
    best_embedding: personA2,
    hit_snapshots: [
      {
        snapshot_path: '/data/snapshots/c2_best.jpg',
        quality_score: 0.82,
        similarity: 1,
        camera_id: 2,
        detected_at: '2026-11-26 06:51:00',
        embedding: personA2,
      },
    ],
    status: 'PENDING',
    named_student_id: null,
    last_camera_id: 2,
  };

  const c3: AnonymousCluster = {
    id: 3,
    centroid: personB,
    hit_count: 2,
    distinct_days: 1,
    first_seen: '2026-11-26 07:00:00',
    last_seen: '2026-11-26 07:01:00',
    best_snapshot_path: '/data/snapshots/c3_best.jpg',
    best_quality_score: 0.85,
    best_embedding: personB,
    hit_snapshots: [
      {
        snapshot_path: '/data/snapshots/c3_best.jpg',
        quality_score: 0.85,
        similarity: 1,
        camera_id: 1,
        detected_at: '2026-11-26 07:01:00',
        embedding: personB,
      },
    ],
    status: 'PENDING',
    named_student_id: null,
    last_camera_id: 1,
  };

  const res = reconcileSplitClusters({
    clusters: [c1, c2, c3],
    students: [],
    settings: {
      threshold_clustering: 0.7,
      threshold_recognition: 0.7,
      match_margin_min: 0.08,
      cluster_ready_hits: 5,
      cluster_ready_days: 1,
    },
  });

  assert.equal(res.mergedClusterPairs, 1);
  assert.equal(res.clusters.length, 2);
  const mergedA = res.clusters.find((c) => c.id === 1)!;
  assert.equal(mergedA.hit_count, 5);
  assert.equal(mergedA.status, 'READY');
  assert.equal(mergedA.hit_snapshots?.length, 2);
});

test('reconcileSplitClusters auto-links strong cluster match to enrolled student without stealing other student', () => {
  const stuVec = makeUnitVec(0.5);
  const otherStuVec = makeUnitVec(2.1);

  const students: Student[] = [
    {
      id: 10,
      nis: '101',
      nisn: '001',
      nama: 'Budi',
      nickname: 'Budi',
      kelas_id: 1,
      tanggal_lahir: '2008-01-01',
      status: 'AKTIF',
      embedding: stuVec,
      embedding_quality_score: 0.9,
      embedding_updated_at: '2026-11-25 07:00:00',
      foto_ref: '/data/snapshots/stu_10.jpg',
      wa_ortu: '628111',
      created_at: '2026-11-01',
    },
    {
      id: 11,
      nis: '102',
      nisn: '002',
      nama: 'Siti',
      nickname: 'Siti',
      kelas_id: 1,
      tanggal_lahir: '2008-02-02',
      status: 'AKTIF',
      embedding: otherStuVec,
      embedding_quality_score: 0.9,
      embedding_updated_at: '2026-11-25 07:00:00',
      foto_ref: '/data/snapshots/stu_11.jpg',
      wa_ortu: '628222',
      created_at: '2026-11-01',
    },
  ];

  const clusterForBudi: AnonymousCluster = {
    id: 99,
    centroid: makeUnitVec(0.53),
    hit_count: 3,
    distinct_days: 1,
    first_seen: '2026-11-26 06:40:00',
    last_seen: '2026-11-26 06:45:00',
    best_snapshot_path: '/data/snapshots/c99.jpg',
    best_quality_score: 0.86,
    best_embedding: makeUnitVec(0.53),
    status: 'PENDING',
    named_student_id: null,
    last_camera_id: 1,
  };

  const res = reconcileSplitClusters({
    clusters: [clusterForBudi],
    students,
    settings: {
      threshold_clustering: 0.7,
      threshold_recognition: 0.7,
      match_margin_min: 0.08,
      cluster_ready_hits: 5,
      cluster_ready_days: 1,
    },
  });

  assert.equal(res.autoAssignedToStudents, 1);
  assert.equal(res.clusters.length, 0);
  assert.ok(res.removedSnapshotPaths.includes('/data/snapshots/c99.jpg'));
});

test('reconcileSplitClusters honors v4 0.60 clustering & recognition thresholds without legacy 0.72 floor', () => {
  // Angle ~0.88 rad -> cos(0.88) ~= 0.637 (above 0.60+0.04? cos(0.85) ~= 0.660)
  const stuVec = makeUnitVec(0.0);
  const otherStuVec = makeUnitVec(2.1);
  const candidateStuCluster = makeUnitVec(0.85); // cos(0.85) = 0.660 (>= 0.64, < 0.72)

  const students: Student[] = [
    {
      id: 21,
      nis: '201',
      nisn: '2001',
      nama: 'Andi',
      nickname: 'Andi',
      kelas_id: 1,
      tanggal_lahir: '2008-03-03',
      status: 'AKTIF',
      embedding: stuVec,
      embedding_quality_score: 0.9,
      embedding_updated_at: '2026-11-25 07:00:00',
      foto_ref: '/data/snapshots/stu_21.jpg',
      wa_ortu: '628333',
      created_at: '2026-11-01',
    },
    {
      id: 22,
      nis: '202',
      nisn: '2002',
      nama: 'Dina',
      nickname: 'Dina',
      kelas_id: 1,
      tanggal_lahir: '2008-04-04',
      status: 'AKTIF',
      embedding: otherStuVec,
      embedding_quality_score: 0.9,
      embedding_updated_at: '2026-11-25 07:00:00',
      foto_ref: '/data/snapshots/stu_22.jpg',
      wa_ortu: '628444',
      created_at: '2026-11-01',
    },
  ];

  const clusterV4: AnonymousCluster = {
    id: 105,
    centroid: candidateStuCluster,
    hit_count: 5,
    distinct_days: 1,
    first_seen: '2026-11-26 06:40:00',
    last_seen: '2026-11-26 06:45:00',
    best_snapshot_path: '/data/snapshots/c105.jpg',
    best_quality_score: 0.85,
    best_embedding: candidateStuCluster,
    status: 'PENDING',
    named_student_id: null,
    last_camera_id: 1,
  };

  const res = reconcileSplitClusters({
    clusters: [clusterV4],
    students,
    settings: {
      threshold_clustering: 0.6,
      threshold_recognition: 0.6,
      match_margin_min: 0.09,
      cluster_ready_hits: 5,
      cluster_ready_days: 2,
    },
  });

  assert.equal(res.autoAssignedToStudents, 1);
  assert.equal(res.clusters.length, 0);
});

test('buildHadirRoster returns only attended students for that day grouped by class and strips sensitive PII', () => {
  const mockDb = {
    jurusans: [
      { id: 1, kode: 'RPL', nama: 'Rekayasa Perangkat Lunak' },
      { id: 2, kode: 'TKJ', nama: 'Teknik Komputer dan Jaringan' },
    ],
    kelas: [
      { id: 1, jurusan_id: 1, tingkat: 'XI', nama: 'XI RPL 1', shift: 'PAGI' },
      { id: 2, jurusan_id: 2, tingkat: 'X', nama: 'X TKJ 1', shift: 'PAGI' },
    ],
    students: [
      {
        id: 1,
        nis: '24001',
        nisn: '0099991111',
        nama: 'Zaki Pratama',
        nickname: 'Zaki',
        kelas_id: 2,
        tanggal_lahir: '2008-05-10',
        status: 'AKTIF',
        embedding: null,
        embedding_quality_score: 0,
        embedding_updated_at: null,
        foto_ref: '/data/snapshots/1.jpg',
        wa_ortu: '6281234567890',
        created_at: '2026-01-01',
      },
      {
        id: 2,
        nis: '24002',
        nisn: '0099992222',
        nama: 'Siswa Alpa',
        nickname: 'Alpa',
        kelas_id: 1,
        tanggal_lahir: '2008-06-10',
        status: 'AKTIF',
        embedding: null,
        embedding_quality_score: 0,
        embedding_updated_at: null,
        foto_ref: null,
        wa_ortu: '6281234567899',
        created_at: '2026-01-01',
      },
      {
        id: 3,
        nis: '24003',
        nisn: '0099993333',
        nama: 'Ahmad Fauzi',
        nickname: 'Ahmad',
        kelas_id: 2,
        tanggal_lahir: '2008-07-10',
        status: 'AKTIF',
        embedding: null,
        embedding_quality_score: 0,
        embedding_updated_at: null,
        foto_ref: null,
        wa_ortu: '6281234567801',
        created_at: '2026-01-01',
      },
      {
        id: 4,
        nis: '24004',
        nisn: '0099994444',
        nama: 'Siti Rahma',
        nickname: 'Siti',
        kelas_id: 1,
        tanggal_lahir: '2008-08-10',
        status: 'AKTIF',
        embedding: null,
        embedding_quality_score: 0,
        embedding_updated_at: null,
        foto_ref: null,
        wa_ortu: '6281234567802',
        created_at: '2026-01-01',
      },
    ],
    daily_attendance: [
      {
        id: 10,
        student_id: 1,
        tanggal: '2026-11-26',
        jam_masuk: '06:48:12',
        jam_keluar: null,
        status: 'HADIR',
        manual_override_by: null,
        manual_override_at: null,
      },
      {
        id: 11,
        student_id: 2,
        tanggal: '2026-11-26',
        jam_masuk: null,
        jam_keluar: null,
        status: 'ALPA',
        manual_override_by: null,
        manual_override_at: null,
      },
      {
        id: 12,
        student_id: 3,
        tanggal: '2026-11-26',
        jam_masuk: '07:12:00',
        jam_keluar: null,
        status: 'TERLAMBAT',
        manual_override_by: null,
        manual_override_at: null,
      },
      {
        id: 13,
        student_id: 4,
        tanggal: '2026-11-26',
        jam_masuk: '06:44:00',
        jam_keluar: null,
        status: 'HADIR',
        manual_override_by: null,
        manual_override_at: null,
      },
      {
        id: 14,
        student_id: 2,
        tanggal: '2026-11-25',
        jam_masuk: '06:40:00',
        jam_keluar: null,
        status: 'HADIR',
        manual_override_by: null,
        manual_override_at: null,
      },
    ],
    settings: { school_name: 'SMKN 1 Contoh' },
  } as unknown as AppDatabase;

  const roster = buildHadirRoster({ db: mockDb, dateStr: '2026-11-26', updatedAt: '2026-11-26 07:00:00' });
  assert.equal(roster.total_hadir, 3);
  assert.equal(roster.tepat_waktu, 2);
  assert.equal(roster.terlambat, 1);
  assert.equal(roster.items.length, 3);
  assert.equal(roster.groups.length, 2);
  assert.equal(roster.groups[0].kelas, 'X TKJ 1');
  assert.equal(roster.groups[0].total, 2);
  assert.equal(roster.groups[0].tepat_waktu, 1);
  assert.equal(roster.groups[0].terlambat, 1);
  assert.deepEqual(
    roster.groups[0].items.map((i) => i.nama),
    ['Ahmad Fauzi', 'Zaki Pratama']
  );
  assert.equal(roster.groups[1].kelas, 'XI RPL 1');
  assert.equal(roster.groups[1].total, 1);
  assert.deepEqual(Object.keys(roster.items[0]).sort(), ['jam_masuk', 'jurusan', 'kelas', 'nama', 'status']);
  assert.equal((roster.items[0] as unknown as Record<string, unknown>).nisn, undefined);
  assert.equal((roster.items[0] as unknown as Record<string, unknown>).wa_ortu, undefined);
});
