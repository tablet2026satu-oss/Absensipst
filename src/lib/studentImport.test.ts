import test from 'node:test';
import assert from 'node:assert/strict';
import {
  formatImportSummaryMessage,
  MAX_IMPORT_FILE_BYTES,
  parseApiResponseBody,
  validateImportFile,
} from './studentImport';

test('validateImportFile checks extension, empty file, and 11MB limit', () => {
  assert.equal(validateImportFile({ name: 'siswa.xlsx', size: 1024 }), null);
  assert.equal(validateImportFile({ name: 'DATA.CSV', size: 512 }), null);
  assert.equal(validateImportFile({ name: 'dapodik.xls', size: 2048 }), null);
  assert.match(
    validateImportFile({ name: 'foto.pdf', size: 100 }) ?? '',
    /Format file tidak didukung/
  );
  assert.match(
    validateImportFile({ name: 'kosong.xlsx', size: 0 }) ?? '',
    /kosong/
  );
  assert.match(
    validateImportFile({ name: 'raksasa.xlsx', size: MAX_IMPORT_FILE_BYTES + 1 }) ?? '',
    /terlalu besar/
  );
});

test('parseApiResponseBody handles valid JSON, 413 plain text, and HTML gateway errors safely', () => {
  const okRes = parseApiResponseBody('{"ok":true,"imported":5}', 200);
  assert.equal(okRes.errorMessage, null);
  assert.equal(okRes.data.imported, 5);

  const jsonErr = parseApiResponseBody('{"error":"Format tanggal tidak valid"}', 400);
  assert.equal(jsonErr.errorMessage, 'Format tanggal tidak valid');

  const tooLarge = parseApiResponseBody('Payload Too Large', 413);
  assert.equal(tooLarge.errorMessage, 'Payload Too Large');

  const html413 = parseApiResponseBody('<html><body>413 Request Entity Too Large</body></html>', 413);
  assert.match(html413.errorMessage ?? '', /Ukuran file\/permintaan terlalu besar/);

  const html502 = parseApiResponseBody('<!DOCTYPE html><html>502 Bad Gateway</html>', 502);
  assert.equal(html502.errorMessage, 'Permintaan gagal (HTTP 502).');
});

test('formatImportSummaryMessage distinguishes all-skipped failures from successful imports', () => {
  const failed = formatImportSummaryMessage({
    total: 3,
    imported: 0,
    updated: 0,
    skipped: 3,
  });
  assert.equal(failed.type, 'err');
  assert.match(failed.text, /3 baris bermasalah/);

  const ok = formatImportSummaryMessage({
    total: 5,
    imported: 2,
    updated: 3,
    skipped: 0,
    promoted: 2,
    retained: 1,
    graduated: 0,
  });
  assert.equal(ok.type, 'ok');
  assert.match(ok.text, /2 baru, 3 diperbarui, 2 naik kelas, 1 tinggal kelas/);
});
