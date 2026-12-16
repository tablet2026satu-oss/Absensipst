export interface ImportSummaryLike {
  total: number;
  imported: number;
  updated: number;
  skipped: number;
  promoted?: number;
  retained?: number;
  transferred?: number;
  graduated?: number;
}

const ALLOWED_EXTENSIONS = ['.xlsx', '.xls', '.xlsb', '.ods', '.csv', '.tsv'];
export const MAX_IMPORT_FILE_BYTES = 11 * 1024 * 1024;

export function validateImportFile(file: { name: string; size: number }): string | null {
  const lower = file.name.trim().toLowerCase();
  const hasAllowedExt = ALLOWED_EXTENSIONS.some((ext) => lower.endsWith(ext));
  if (!hasAllowedExt) {
    return 'Format file tidak didukung. Gunakan file .xlsx, .xls, atau .csv.';
  }
  if (file.size <= 0) {
    return 'File yang dipilih kosong (0 byte).';
  }
  if (file.size > MAX_IMPORT_FILE_BYTES) {
    return 'Ukuran file terlalu besar (maksimal 11 MB per upload).';
  }
  return null;
}

export function parseApiResponseBody(
  rawText: string,
  status: number
): { data: Record<string, unknown>; errorMessage: string | null } {
  const trimmed = rawText.trim();
  let data: Record<string, unknown> = {};

  if (trimmed) {
    try {
      const parsed: unknown = JSON.parse(trimmed);
      if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) {
        data = parsed as Record<string, unknown>;
      } else {
        data = { error: String(parsed) };
      }
    } catch {
      const looksHtml = trimmed.startsWith('<');
      data = {
        error: looksHtml ? '' : trimmed,
      };
    }
  }

  if (status >= 200 && status < 300) {
    return { data, errorMessage: null };
  }

  const fromJson = typeof data.error === 'string' ? data.error.trim() : '';
  if (fromJson) {
    return { data, errorMessage: fromJson };
  }
  if (status === 413) {
    return { data, errorMessage: 'Ukuran file/permintaan terlalu besar (maksimal 11 MB).' };
  }
  return { data, errorMessage: `Permintaan gagal (HTTP ${status}).` };
}

export function formatImportSummaryMessage(res: ImportSummaryLike): {
  type: 'ok' | 'err';
  text: string;
} {
  const imported = res.imported ?? 0;
  const updated = res.updated ?? 0;
  const skipped = res.skipped ?? 0;
  const promoted = res.promoted ?? 0;
  const retained = res.retained ?? 0;
  const graduated = res.graduated ?? 0;

  if (imported === 0 && updated === 0 && skipped > 0) {
    return {
      type: 'err',
      text: `Import dilewati (${skipped} baris bermasalah). Periksa detail kesalahan di kartu Import.`,
    };
  }

  const parts = [`${imported} baru`, `${updated} diperbarui`];
  if (promoted > 0) parts.push(`${promoted} naik kelas`);
  if (retained > 0) parts.push(`${retained} tinggal kelas`);
  if (graduated > 0) parts.push(`${graduated} lulus`);
  if (skipped > 0) parts.push(`${skipped} dilewati`);

  return {
    type: 'ok',
    text: `Import Excel selesai: ${parts.join(', ')}.`,
  };
}
