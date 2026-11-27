import type { DailyAttendance } from '../types';

export interface DailyAttendanceTrendPoint {
  dateStr: string;
  shortDate: string;
  weekdayShort: string;
  hadir: number;
  terlambat: number;
  tidakKeluar: number;
  izinSakit: number;
  alpa: number;
  totalHadir: number;
  totalRecords: number;
}

export interface DailyAttendanceTrendSummary {
  days: DailyAttendanceTrendPoint[];
  maxTotalHadir: number;
  maxAnyBar: number;
  totalHadir7d: number;
  avgHadirPerActiveDay: number;
  activeDaysCount: number;
}

const WEEKDAYS_ID_SHORT = ['Min', 'Sen', 'Sel', 'Rab', 'Kam', 'Jum', 'Sab'];

function shiftIsoDate(dateStr: string, deltaDays: number): string {
  const m = dateStr.match(/^(\d{4})-(\d{2})-(\d{2})$/);
  if (!m) {
    return dateStr;
  }
  const utc = Date.UTC(Number(m[1]), Number(m[2]) - 1, Number(m[3]) + deltaDays);
  const d = new Date(utc);
  const y = d.getUTCFullYear();
  const mo = String(d.getUTCMonth() + 1).padStart(2, '0');
  const day = String(d.getUTCDate()).padStart(2, '0');
  return `${y}-${mo}-${day}`;
}

function getWeekdayShortId(dateStr: string): string {
  const m = dateStr.match(/^(\d{4})-(\d{2})-(\d{2})$/);
  if (!m) return '';
  const d = new Date(Date.UTC(Number(m[1]), Number(m[2]) - 1, Number(m[3])));
  return WEEKDAYS_ID_SHORT[d.getUTCDay()] ?? '';
}

function formatShortDate(dateStr: string): string {
  const m = dateStr.match(/^(\d{4})-(\d{2})-(\d{2})$/);
  if (!m) return dateStr;
  return `${m[3]}/${m[2]}`;
}

export function buildDailyAttendanceTrend(
  dailyAttendance: Pick<DailyAttendance, 'tanggal' | 'status'>[],
  referenceDateStr: string,
  numDays = 7
): DailyAttendanceTrendSummary {
  const safeDays = Math.max(1, Math.min(31, Math.floor(numDays)));
  const buckets = new Map<string, DailyAttendanceTrendPoint>();
  const orderedDates: string[] = [];

  for (let offset = -(safeDays - 1); offset <= 0; offset += 1) {
    const dateStr = shiftIsoDate(referenceDateStr, offset);
    orderedDates.push(dateStr);
    buckets.set(dateStr, {
      dateStr,
      shortDate: formatShortDate(dateStr),
      weekdayShort: getWeekdayShortId(dateStr),
      hadir: 0,
      terlambat: 0,
      tidakKeluar: 0,
      izinSakit: 0,
      alpa: 0,
      totalHadir: 0,
      totalRecords: 0,
    });
  }

  for (const row of dailyAttendance) {
    const bucket = buckets.get(row.tanggal);
    if (!bucket) continue;
    bucket.totalRecords += 1;
    switch (row.status) {
      case 'HADIR':
        bucket.hadir += 1;
        bucket.totalHadir += 1;
        break;
      case 'TERLAMBAT':
        bucket.terlambat += 1;
        bucket.totalHadir += 1;
        break;
      case 'TIDAK_KELUAR':
        bucket.tidakKeluar += 1;
        bucket.totalHadir += 1;
        break;
      case 'IZIN':
      case 'SAKIT':
        bucket.izinSakit += 1;
        break;
      case 'ALPA':
        bucket.alpa += 1;
        break;
    }
  }

  const days = orderedDates.map((d) => buckets.get(d)!);
  const maxTotalHadir = days.reduce((m, p) => Math.max(m, p.totalHadir), 0);
  const maxAnyBar = days.reduce((m, p) => Math.max(m, p.totalHadir + p.izinSakit + p.alpa), 0);
  const totalHadir7d = days.reduce((s, p) => s + p.totalHadir, 0);
  const activeDaysCount = days.filter((p) => p.totalRecords > 0).length;
  const avgHadirPerActiveDay = activeDaysCount > 0 ? Math.round((totalHadir7d / activeDaysCount) * 10) / 10 : 0;

  return {
    days,
    maxTotalHadir,
    maxAnyBar,
    totalHadir7d,
    avgHadirPerActiveDay,
    activeDaysCount,
  };
}
