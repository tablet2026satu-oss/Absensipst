import type { SasApiScope, SasMatchCandidateInput } from '../types';

export interface SasScopeOption {
  id: SasApiScope;
  label: string;
  description: string;
  defaultEnabled: boolean;
}

export const SAS_SCOPE_OPTIONS: SasScopeOption[] = [
  {
    id: 'attendance:read',
    label: 'Baca Kehadiran',
    description: 'Tarik rekap harian & log tap kehadiran siswa (GET /attendance)',
    defaultEnabled: true,
  },
  {
    id: 'attendance:write',
    label: 'Tulis Kehadiran',
    description: 'Kirim status IZIN/SAKIT/hadir dari SAS LMS (POST /attendance)',
    defaultEnabled: false,
  },
  {
    id: 'students:read',
    label: 'Baca Data Siswa',
    description: 'Ekspor daftar siswa, status mapping ID & kesiapan embedding (GET /students)',
    defaultEnabled: true,
  },
  {
    id: 'students:sync',
    label: 'Sync & Mapping Siswa',
    description: 'Sinkronisasi siswa batch & simpan pencocokan ID SAS LMS (POST /students/sync & /match)',
    defaultEnabled: true,
  },
  {
    id: 'face:match',
    label: 'Pencocokan Wajah 1:N',
    description: 'Cocokkan foto wajah atau identitas siswa terhadap galeri AI (POST /face-match)',
    defaultEnabled: true,
  },
];

export const DEFAULT_SAS_SCOPES: SasApiScope[] = SAS_SCOPE_OPTIONS.filter((o) => o.defaultEnabled).map(
  (o) => o.id
);

const VALID_SCOPE_SET = new Set<string>(SAS_SCOPE_OPTIONS.map((o) => o.id));

export function normalizeSasScopes(scopes: string[]): SasApiScope[] {
  const seen = new Set<SasApiScope>();
  const out: SasApiScope[] = [];
  for (const raw of scopes) {
    const clean = raw.trim().toLowerCase() as SasApiScope;
    if (VALID_SCOPE_SET.has(clean) && !seen.has(clean)) {
      seen.add(clean);
      out.push(clean);
    }
  }
  return out;
}

export function validateApiKeyLabel(rawLabel: string): { ok: true; label: string } | { ok: false; error: string } {
  const clean = rawLabel.trim();
  if (clean.length < 2) {
    return { ok: false, error: 'Label API Key wajib diisi minimal 2 karakter.' };
  }
  if (clean.length > 80) {
    return { ok: false, error: 'Label API Key maksimal 80 karakter.' };
  }
  return { ok: true, label: clean };
}

function isDisallowedWebhookHost(hostname: string): boolean {
  const clean = hostname.replace(/^\[|\]$/g, '').trim().toLowerCase();
  if (!clean) return true;
  if (
    clean === 'localhost' ||
    clean.endsWith('.localhost') ||
    clean === 'metadata' ||
    clean === 'metadata.google.internal' ||
    clean === '127.0.0.1' ||
    clean === '0.0.0.0' ||
    clean === '::1' ||
    clean === '::'
  ) {
    return true;
  }
  if (/^127\./.test(clean) || /^169\.254\./.test(clean) || /^0\./.test(clean)) {
    return true;
  }
  if (/^fe80:/i.test(clean) || /^::ffff:127\./i.test(clean) || /^::ffff:169\.254\./i.test(clean)) {
    return true;
  }
  return false;
}

export function validateSasWebhookUrlClient(
  rawUrl: string
): { ok: true; url: string } | { ok: false; error: string } {
  const trimmed = rawUrl.trim();
  if (!trimmed) {
    return { ok: true, url: '' };
  }
  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    return {
      ok: false,
      error: 'Format URL Webhook SAS LMS tidak valid. Gunakan awalan https:// atau http://.',
    };
  }
  const scheme = parsed.protocol.toLowerCase();
  if (scheme !== 'https:' && scheme !== 'http:') {
    return { ok: false, error: 'URL Webhook wajib memakai skema http:// atau https://.' };
  }
  if (parsed.username || parsed.password) {
    return { ok: false, error: 'URL Webhook tidak boleh mengandung username atau password.' };
  }
  if (isDisallowedWebhookHost(parsed.hostname)) {
    return {
      ok: false,
      error: 'Host localhost, loopback, atau IP metadata internal tidak diizinkan untuk Webhook SAS LMS.',
    };
  }
  return { ok: true, url: parsed.toString() };
}

export function parseSasMatchJsonInput(
  rawJson: string
): { ok: true; students: SasMatchCandidateInput[] } | { ok: false; error: string } {
  const trimmed = rawJson.trim();
  if (!trimmed) {
    return { ok: false, error: 'Tempelkan JSON daftar siswa SAS LMS terlebih dahulu.' };
  }
  let parsed: unknown;
  try {
    parsed = JSON.parse(trimmed);
  } catch {
    return { ok: false, error: 'Format JSON tidak valid. Pastikan memakai array objek siswa JSON.' };
  }
  const arr = Array.isArray(parsed)
    ? parsed
    : typeof parsed === 'object' && parsed !== null && Array.isArray((parsed as { students?: unknown }).students)
      ? (parsed as { students: unknown[] }).students
      : null;
  if (!arr || arr.length === 0) {
    return { ok: false, error: 'Daftar siswa harus berupa array JSON dengan minimal 1 siswa.' };
  }
  if (arr.length > 500) {
    return { ok: false, error: 'Pratinjau di UI maksimal 500 siswa sekaligus.' };
  }
  const normalized: SasMatchCandidateInput[] = arr.map((row) => {
    const obj = (typeof row === 'object' && row !== null ? row : {}) as Record<string, unknown>;
    return {
      externalId: String(obj.externalId ?? obj.external_id ?? obj.sasUserId ?? '').trim() || undefined,
      nis: String(obj.nis ?? '').trim() || undefined,
      nisn: String(obj.nisn ?? '').trim() || undefined,
      nama: String(obj.nama ?? obj.name ?? '').trim() || undefined,
      kelas: String(obj.kelas ?? obj.rombel ?? '').trim() || undefined,
      tanggalLahir: String(obj.tanggalLahir ?? obj.tanggal_lahir ?? obj.dob ?? '').trim() || undefined,
      waOrtu: String(obj.waOrtu ?? obj.wa_ortu ?? '').trim() || undefined,
    };
  });
  return { ok: true, students: normalized };
}

export function buildSasEndpointCurlSnippet(params: {
  origin: string;
  endpoint: '/status' | '/attendance' | '/students' | '/students/sync' | '/students/match' | '/face-match';
  apiKeyPlaceholder?: string;
}): string {
  const base = params.origin.replace(/\/+$/, '');
  const url = `${base}/api/integrations/sas-lms${params.endpoint}`;
  const key = params.apiKeyPlaceholder?.trim() || '<API_KEY_SAS_LMS>';

  switch (params.endpoint) {
    case '/status':
      return `curl -s "${url}" \\\n  -H "X-API-Key: ${key}"`;
    case '/attendance':
      return `curl -s "${url}?tanggal=2026-12-08&include_raw_logs=false" \\\n  -H "X-API-Key: ${key}"`;
    case '/students':
      return `curl -s "${url}?status=AKTIF" \\\n  -H "X-API-Key: ${key}"`;
    case '/students/sync':
      return `curl -s -X POST "${url}" \\\n  -H "Content-Type: application/json" \\\n  -H "X-API-Key: ${key}" \\\n  -d '{"updateExisting":true,"createMissingClasses":true,"students":[{"externalId":"SAS-1001","nis":"24001","nisn":"0088112201","nama":"Alya Putri","kelas":"X TKJ 1","tanggalLahir":"2009-04-12","waOrtu":"081234567890"}]}'`;
    case '/students/match':
      return `curl -s -X POST "${url}" \\\n  -H "Content-Type: application/json" \\\n  -H "X-API-Key: ${key}" \\\n  -d '{"persistMapping":true,"students":[{"externalId":"SAS-1001","nisn":"0088112201","nama":"Alya Putri","kelas":"X TKJ 1"}]}'`;
    case '/face-match':
      return `curl -s -X POST "${url}" \\\n  -H "Content-Type: application/json" \\\n  -H "X-API-Key: ${key}" \\\n  -d '{"photoDataUrl":"data:image/jpeg;base64,<BASE64_FOTO_WAJAH>"}'`;
  }
}

export const AUTO_SYNC_INTERVAL_OPTIONS: Array<{ minutes: number; label: string }> = [
  { minutes: 15, label: 'Setiap 15 menit' },
  { minutes: 60, label: 'Setiap 1 jam' },
  { minutes: 360, label: 'Setiap 6 jam' },
  { minutes: 720, label: 'Setiap 12 jam (Pagi & Sore)' },
  { minutes: 1440, label: 'Setiap 24 jam (1x sehari)' },
];

export const SAS_PULL_AUTH_OPTIONS: Array<{ value: 'NONE' | 'BEARER' | 'X_API_KEY'; label: string }> = [
  { value: 'NONE', label: 'Tanpa Token (Endpoint Internal LAN)' },
  { value: 'BEARER', label: 'Authorization: Bearer <Token>' },
  { value: 'X_API_KEY', label: 'Header X-API-Key: <Token>' },
];

export function formatAutoSyncIntervalLabel(minutes: number): string {
  const safe = Math.max(15, Math.min(1440, Math.round(minutes || 60)));
  const exact = AUTO_SYNC_INTERVAL_OPTIONS.find((opt) => opt.minutes === safe);
  if (exact) return exact.label;
  if (safe < 60) return `Setiap ${safe} menit`;
  const hrs = Math.round((safe / 60) * 10) / 10;
  return `Setiap ${hrs} jam`;
}

export function validateSasPullUrlClient(
  rawUrl: string,
  required = false
): { ok: true; url: string } | { ok: false; error: string } {
  const trimmed = rawUrl.trim();
  if (!trimmed) {
    if (required) {
      return {
        ok: false,
        error: 'URL Endpoint Data Siswa SAS LMS wajib diisi saat sinkronisasi otomatis aktif.',
      };
    }
    return { ok: true, url: '' };
  }
  const check = validateSasWebhookUrlClient(trimmed);
  if (!check.ok) {
    return {
      ok: false,
      error: check.error.replace(/Webhook SAS LMS/g, 'Endpoint Data Siswa SAS LMS'),
    };
  }
  return check;
}

