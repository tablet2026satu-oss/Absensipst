import test from 'node:test';
import assert from 'node:assert/strict';
import {
  AUTO_SYNC_INTERVAL_OPTIONS,
  DEFAULT_SAS_SCOPES,
  formatAutoSyncIntervalLabel,
  normalizeSasScopes,
  SAS_PULL_AUTH_OPTIONS,
  validateApiKeyLabel,
  validateSasPullUrlClient,
  validateSasWebhookUrlClient,
  parseSasMatchJsonInput,
  buildSasEndpointCurlSnippet,
} from './sasIntegration';
import { isConfigFormTab } from './uiRefreshGuard';

test('normalizeSasScopes filters invalid entries and deduplicates', () => {
  const result = normalizeSasScopes([
    'ATTENDANCE:READ',
    'students:sync',
    'unknown:admin',
    'attendance:read',
    'face:match',
  ]);
  assert.deepEqual(result, ['attendance:read', 'students:sync', 'face:match']);
  assert.ok(DEFAULT_SAS_SCOPES.includes('attendance:read'));
  assert.ok(DEFAULT_SAS_SCOPES.includes('students:sync'));
});

test('validateApiKeyLabel enforces length bounds', () => {
  assert.equal(validateApiKeyLabel('A').ok, false);
  assert.equal(validateApiKeyLabel('  SAS LMS Produksi  ').ok, true);
  assert.equal(validateApiKeyLabel('X'.repeat(81)).ok, false);
});

test('validateSasWebhookUrlClient blocks loopback, metadata IPs, credentials, and bad schemes', () => {
  assert.deepEqual(validateSasWebhookUrlClient('   '), { ok: true, url: '' });
  assert.equal(validateSasWebhookUrlClient('https://sas-lms.smkn1.sch.id/api/hooks/absen').ok, true);
  assert.equal(validateSasWebhookUrlClient('http://192.168.10.20:8080/webhook').ok, true);

  assert.equal(validateSasWebhookUrlClient('http://localhost:8000/hook').ok, false);
  assert.equal(validateSasWebhookUrlClient('http://127.0.0.1:9000/hook').ok, false);
  assert.equal(validateSasWebhookUrlClient('http://169.254.169.254/latest/meta-data').ok, false);
  assert.equal(validateSasWebhookUrlClient('https://user:pass@sas.sch.id/hook').ok, false);
  assert.equal(validateSasWebhookUrlClient('javascript:alert(1)').ok, false);
});

test('parseSasMatchJsonInput handles array and wrapper object formats', () => {
  const empty = parseSasMatchJsonInput('');
  assert.equal(empty.ok, false);

  const wrapped = parseSasMatchJsonInput(
    JSON.stringify({
      students: [
        { external_id: 'SAS-99', nisn: '0088776655', name: 'Budi Santoso', rombel: 'XI RPL 1' },
      ],
    })
  );
  assert.equal(wrapped.ok, true);
  if (wrapped.ok) {
    assert.equal(wrapped.students[0].externalId, 'SAS-99');
    assert.equal(wrapped.students[0].nama, 'Budi Santoso');
    assert.equal(wrapped.students[0].kelas, 'XI RPL 1');
  }
});

test('buildSasEndpointCurlSnippet formats X-API-Key header and route cleanly', () => {
  const curl = buildSasEndpointCurlSnippet({
    origin: 'https://absen.smkn1.sch.id/',
    endpoint: '/attendance',
    apiKeyPlaceholder: 'sas_live_demo123',
  });
  assert.match(curl, /https:\/\/absen\.smkn1\.sch\.id\/api\/integrations\/sas-lms\/attendance/);
  assert.match(curl, /X-API-Key: sas_live_demo123/);
  assert.equal(isConfigFormTab('sas-lms'), true);
});

test('validateSasPullUrlClient enforces required URL when enabled and blocks unsafe hosts', () => {
  assert.deepEqual(validateSasPullUrlClient('   ', false), { ok: true, url: '' });
  assert.equal(validateSasPullUrlClient('   ', true).ok, false);
  assert.equal(validateSasPullUrlClient('https://sas-lms.sch.id/api/students', true).ok, true);
  assert.equal(validateSasPullUrlClient('http://127.0.0.1:8000/students', true).ok, false);
  assert.equal(AUTO_SYNC_INTERVAL_OPTIONS.length, 5);
  assert.equal(SAS_PULL_AUTH_OPTIONS.length, 3);
  assert.equal(formatAutoSyncIntervalLabel(60), 'Setiap 1 jam');
  assert.equal(formatAutoSyncIntervalLabel(180), 'Setiap 3 jam');
});

