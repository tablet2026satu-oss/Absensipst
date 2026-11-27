import test from 'node:test';
import assert from 'node:assert/strict';
import { buildDailyAttendanceTrend } from './attendanceTrend';

test('buildDailyAttendanceTrend computes 7-day buckets, tallies hadir/terlambat/izin/alpa, and excludes older dates', () => {
  const records = [
    { tanggal: '2026-11-19', status: 'HADIR' as const }, // 8 days ago -> excluded
    { tanggal: '2026-11-21', status: 'HADIR' as const },
    { tanggal: '2026-11-21', status: 'TERLAMBAT' as const },
    { tanggal: '2026-11-25', status: 'HADIR' as const },
    { tanggal: '2026-11-25', status: 'TIDAK_KELUAR' as const },
    { tanggal: '2026-11-25', status: 'IZIN' as const },
    { tanggal: '2026-11-27', status: 'HADIR' as const },
    { tanggal: '2026-11-27', status: 'SAKIT' as const },
    { tanggal: '2026-11-27', status: 'ALPA' as const },
  ];

  const trend = buildDailyAttendanceTrend(records, '2026-11-27', 7);

  assert.equal(trend.days.length, 7);
  assert.equal(trend.days[0].dateStr, '2026-11-21');
  assert.equal(trend.days[0].shortDate, '21/11');
  assert.equal(trend.days[0].totalHadir, 2);
  assert.equal(trend.days[0].hadir, 1);
  assert.equal(trend.days[0].terlambat, 1);

  assert.equal(trend.days[4].dateStr, '2026-11-25');
  assert.equal(trend.days[4].totalHadir, 2); // HADIR + TIDAK_KELUAR
  assert.equal(trend.days[4].tidakKeluar, 1);
  assert.equal(trend.days[4].izinSakit, 1);

  assert.equal(trend.days[6].dateStr, '2026-11-27');
  assert.equal(trend.days[6].totalHadir, 1);
  assert.equal(trend.days[6].izinSakit, 1);
  assert.equal(trend.days[6].alpa, 1);

  assert.equal(trend.maxTotalHadir, 2);
  assert.equal(trend.maxAnyBar, 3);
  assert.equal(trend.totalHadir7d, 5);
  assert.equal(trend.activeDaysCount, 3);
  assert.equal(trend.avgHadirPerActiveDay, 1.7);
});

test('buildDailyAttendanceTrend handles empty records gracefully across month boundaries', () => {
  const trend = buildDailyAttendanceTrend([], '2026-03-02', 7);
  assert.equal(trend.days.length, 7);
  assert.equal(trend.days[0].dateStr, '2026-02-24');
  assert.equal(trend.days[6].dateStr, '2026-03-02');
  assert.equal(trend.maxTotalHadir, 0);
  assert.equal(trend.totalHadir7d, 0);
  assert.equal(trend.avgHadirPerActiveDay, 0);
});
