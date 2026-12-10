import React, { useCallback, useEffect, useMemo, useState } from 'react';
import {
  Check,
  Clock,
  Copy,
  KeyRound,
  Link2,
  Pause,
  Play,
  RefreshCw,
  RotateCw,
  Send,
  ShieldCheck,
  Trash2,
  Unlink,
} from 'lucide-react';
import type {
  SasApiKey,
  SasApiScope,
  SasIntegrationLog,
  SasLmsConfig,
  SasLmsOverviewResponse,
  SasMatchPreviewResponse,
  SasPullAuthType,
  SasStudentMapping,
} from '../types';
import {
  AUTO_SYNC_INTERVAL_OPTIONS,
  buildSasEndpointCurlSnippet,
  DEFAULT_SAS_SCOPES,
  formatAutoSyncIntervalLabel,
  normalizeSasScopes,
  parseSasMatchJsonInput,
  SAS_PULL_AUTH_OPTIONS,
  SAS_SCOPE_OPTIONS,
  validateApiKeyLabel,
  validateSasPullUrlClient,
  validateSasWebhookUrlClient,
} from '../lib/sasIntegration';

interface SasLmsIntegrationViewProps {
  onNotify: (text: string, type?: 'ok' | 'err') => void;
}

type SubTab = 'mappings' | 'logs' | 'docs';

const SAMPLE_SAS_MATCH_JSON = JSON.stringify(
  [
    {
      externalId: 'SAS-1001',
      nis: '24001',
      nisn: '0088112201',
      nama: 'Alya Putri',
      kelas: 'X TKJ 1',
      tanggalLahir: '2009-04-12',
    },
    {
      externalId: 'SAS-1002',
      nis: '24002',
      nisn: '0088112202',
      nama: 'Bima Pratama',
      kelas: 'XI RPL 1',
      tanggalLahir: '2008-08-21',
    },
  ],
  null,
  2
);

export const SasLmsIntegrationView: React.FC<SasLmsIntegrationViewProps> = ({ onNotify }) => {
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState('');
  const [overview, setOverview] = useState<SasLmsOverviewResponse | null>(null);
  const [subTab, setSubTab] = useState<SubTab>('mappings');

  // Create key form state
  const [newLabel, setNewLabel] = useState('');
  const [selectedScopes, setSelectedScopes] = useState<SasApiScope[]>(DEFAULT_SAS_SCOPES);
  const [expiresDays, setExpiresDays] = useState<string>('');
  const [creatingKey, setCreatingKey] = useState(false);

  // One-time reveal plaintext API Key state
  const [revealedKey, setRevealedKey] = useState<{ label: string; rawKey: string; prefix: string } | null>(null);
  const [copiedId, setCopiedId] = useState<string | null>(null);

  // Webhook & config state
  const [cfgEnabled, setCfgEnabled] = useState(false);
  const [cfgWebhookUrl, setCfgWebhookUrl] = useState('');
  const [cfgWebhookSecret, setCfgWebhookSecret] = useState('');
  const [cfgClearSecret, setCfgClearSecret] = useState(false);
  const [cfgAutoPushAtt, setCfgAutoPushAtt] = useState(true);
  const [savingConfig, setSavingConfig] = useState(false);
  const [testingWebhook, setTestingWebhook] = useState(false);
  const [busyKeyId, setBusyKeyId] = useState<number | null>(null);

  // Automatic Student Pull & Match state (SAS LMS -> Absensi)
  const [autoSyncEnabled, setAutoSyncEnabled] = useState(false);
  const [autoSyncPullUrl, setAutoSyncPullUrl] = useState('');
  const [autoSyncAuthType, setAutoSyncAuthType] = useState<SasPullAuthType>('NONE');
  const [autoSyncToken, setAutoSyncToken] = useState('');
  const [autoSyncClearToken, setAutoSyncClearToken] = useState(false);
  const [autoSyncIntervalMin, setAutoSyncIntervalMin] = useState(60);
  const [autoSyncUpdateExisting, setAutoSyncUpdateExisting] = useState(true);
  const [autoSyncCreateClasses, setAutoSyncCreateClasses] = useState(true);
  const [savingAutoSync, setSavingAutoSync] = useState(false);
  const [runningSyncNow, setRunningSyncNow] = useState(false);

  // Mapping search & preview matcher state
  const [mappingFilter, setMappingFilter] = useState('');
  const [matchJsonText, setMatchJsonText] = useState(SAMPLE_SAS_MATCH_JSON);
  const [persistPreviewMapping, setPersistPreviewMapping] = useState(false);
  const [runningMatchPreview, setRunningMatchPreview] = useState(false);
  const [matchPreviewResult, setMatchPreviewResult] = useState<SasMatchPreviewResponse | null>(null);

  const syncConfigDraft = useCallback((cfg: SasLmsConfig) => {
    setCfgEnabled(Boolean(cfg.enabled));
    setCfgWebhookUrl(cfg.webhook_url || '');
    setCfgAutoPushAtt(Boolean(cfg.auto_push_attendance));
    setCfgWebhookSecret('');
    setCfgClearSecret(false);

    setAutoSyncEnabled(Boolean(cfg.auto_sync_students_enabled));
    setAutoSyncPullUrl(cfg.lms_students_pull_url || '');
    setAutoSyncAuthType(cfg.lms_pull_auth_type || 'NONE');
    setAutoSyncToken('');
    setAutoSyncClearToken(false);
    setAutoSyncIntervalMin(cfg.auto_sync_interval_minutes || 60);
    setAutoSyncUpdateExisting(cfg.auto_sync_update_existing ?? true);
    setAutoSyncCreateClasses(cfg.auto_sync_create_missing_classes ?? true);
  }, []);

  const fetchOverview = useCallback(
    async (syncDraft = false) => {
      try {
        setLoadError('');
        const res = await fetch('/api/integrations/sas-lms/overview');
        const data = await res.json();
        if (!res.ok) {
          throw new Error(data.error || 'Gagal memuat data integrasi SAS LMS.');
        }
        setOverview(data);
        if (syncDraft && data.config) {
          syncConfigDraft(data.config);
        }
      } catch (err) {
        setLoadError(err instanceof Error ? err.message : 'Gagal menghubungi server.');
      } finally {
        setLoading(false);
      }
    },
    [syncConfigDraft]
  );

  useEffect(() => {
    void fetchOverview(true);
  }, [fetchOverview]);

  const copyText = async (key: string, text: string) => {
    try {
      await navigator.clipboard.writeText(text);
      setCopiedId(key);
      onNotify('Disalin ke clipboard.');
      window.setTimeout(() => setCopiedId((prev) => (prev === key ? null : prev)), 2500);
    } catch {
      onNotify('Gagal menyalin otomatis. Silakan salin manual dari kotak teks.', 'err');
    }
  };

  const toggleScope = (scopeId: SasApiScope) => {
    setSelectedScopes((prev) =>
      prev.includes(scopeId) ? prev.filter((s) => s !== scopeId) : normalizeSasScopes([...prev, scopeId])
    );
  };

  const handleCreateKey = async (e: React.FormEvent) => {
    e.preventDefault();
    const labelCheck = validateApiKeyLabel(newLabel);
    if (!labelCheck.ok) {
      onNotify(labelCheck.error, 'err');
      return;
    }
    const cleanScopes = normalizeSasScopes(selectedScopes);
    if (cleanScopes.length === 0) {
      onNotify('Pilih minimal 1 izin akses (scope) untuk API Key.', 'err');
      return;
    }
    const parsedExp = expiresDays.trim() ? Number(expiresDays.trim()) : null;
    if (parsedExp !== null && (!Number.isFinite(parsedExp) || parsedExp < 1 || parsedExp > 3650)) {
      onNotify('Masa berlaku harus antara 1 sampai 3650 hari, atau kosongkan untuk tanpa batas.', 'err');
      return;
    }

    setCreatingKey(true);
    try {
      const res = await fetch('/api/integrations/sas-lms/keys', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          label: labelCheck.label,
          scopes: cleanScopes,
          expiresDays: parsedExp ? Math.floor(parsedExp) : null,
        }),
      });
      const data = await res.json();
      if (!res.ok) {
        onNotify(data.error || 'Gagal membuat API Key.', 'err');
        return;
      }
      setRevealedKey({
        label: data.api_key?.label || labelCheck.label,
        rawKey: String(data.raw_key || ''),
        prefix: String(data.api_key?.key_prefix || ''),
      });
      setNewLabel('');
      setExpiresDays('');
      onNotify(`API Key "${labelCheck.label}" berhasil dibuat. Segera salin sekarang.`);
      await fetchOverview(false);
    } catch {
      onNotify('Gagal menghubungi server saat membuat API Key.', 'err');
    } finally {
      setCreatingKey(false);
    }
  };

  const handleToggleKey = async (keyItem: SasApiKey) => {
    setBusyKeyId(keyItem.id);
    try {
      const res = await fetch(`/api/integrations/sas-lms/keys/${keyItem.id}/toggle`, { method: 'POST' });
      const data = await res.json();
      if (!res.ok) {
        onNotify(data.error || 'Gagal mengubah status API Key.', 'err');
        return;
      }
      onNotify(
        data.api_key?.is_active
          ? `API Key "${keyItem.label}" diaktifkan kembali.`
          : `API Key "${keyItem.label}" dinonaktifkan.`
      );
      await fetchOverview(false);
    } catch {
      onNotify('Gagal menghubungi server.', 'err');
    } finally {
      setBusyKeyId(null);
    }
  };

  const handleRotateKey = async (keyItem: SasApiKey) => {
    setBusyKeyId(keyItem.id);
    try {
      const res = await fetch(`/api/integrations/sas-lms/keys/${keyItem.id}/rotate`, { method: 'POST' });
      const data = await res.json();
      if (!res.ok) {
        onNotify(data.error || 'Gagal merotasi API Key.', 'err');
        return;
      }
      setRevealedKey({
        label: data.api_key?.label || keyItem.label,
        rawKey: String(data.raw_key || ''),
        prefix: String(data.api_key?.key_prefix || ''),
      });
      onNotify(`API Key "${keyItem.label}" dirotasi. Kunci lama langsung tidak berlaku.`);
      await fetchOverview(false);
    } catch {
      onNotify('Gagal merotasi API Key.', 'err');
    } finally {
      setBusyKeyId(null);
    }
  };

  const handleDeleteKey = async (keyItem: SasApiKey) => {
    setBusyKeyId(keyItem.id);
    try {
      const res = await fetch(`/api/integrations/sas-lms/keys/${keyItem.id}`, { method: 'DELETE' });
      const data = await res.json();
      if (!res.ok) {
        onNotify(data.error || 'Gagal menghapus API Key.', 'err');
        return;
      }
      onNotify(`API Key "${keyItem.label}" dihapus permanen.`);
      await fetchOverview(false);
    } catch {
      onNotify('Gagal menghubungi server.', 'err');
    } finally {
      setBusyKeyId(null);
    }
  };

  const handleSaveWebhookConfig = async (e: React.FormEvent) => {
    e.preventDefault();
    const urlCheck = validateSasWebhookUrlClient(cfgWebhookUrl);
    if (!urlCheck.ok) {
      onNotify(urlCheck.error, 'err');
      return;
    }

    setSavingConfig(true);
    try {
      const res = await fetch('/api/integrations/sas-lms/config', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          enabled: cfgEnabled,
          webhookUrl: urlCheck.url,
          webhookSecret: cfgWebhookSecret.trim() ? cfgWebhookSecret.trim() : undefined,
          clearWebhookSecret: cfgClearSecret,
          autoPushAttendance: cfgAutoPushAtt,
        }),
      });
      const data = await res.json();
      if (!res.ok) {
        onNotify(data.error || 'Gagal menyimpan konfigurasi webhook.', 'err');
        return;
      }
      if (data.config) {
        syncConfigDraft(data.config);
      }
      onNotify('Konfigurasi Webhook & Auto-Push SAS LMS disimpan.');
      await fetchOverview(false);
    } catch {
      onNotify('Gagal menyimpan konfigurasi webhook.', 'err');
    } finally {
      setSavingConfig(false);
    }
  };

  const handleTestWebhook = async () => {
    setTestingWebhook(true);
    try {
      const res = await fetch('/api/integrations/sas-lms/test-webhook', { method: 'POST' });
      const data = await res.json();
      if (!res.ok) {
        onNotify(data.error || 'Uji kirim webhook gagal.', 'err');
      } else {
        onNotify(data.message || 'Webhook uji berhasil diterima SAS LMS.');
      }
      await fetchOverview(false);
    } catch {
      onNotify('Gagal menguji koneksi webhook.', 'err');
    } finally {
      setTestingWebhook(false);
    }
  };

  const buildAutoSyncPayload = (cleanUrl: string) => ({
    autoSyncStudentsEnabled: autoSyncEnabled,
    lmsStudentsPullUrl: cleanUrl,
    lmsPullAuthType: autoSyncAuthType,
    lmsPullToken: autoSyncToken.trim() ? autoSyncToken.trim() : undefined,
    clearLmsPullToken: autoSyncClearToken,
    autoSyncIntervalMinutes: autoSyncIntervalMin,
    autoSyncUpdateExisting: autoSyncUpdateExisting,
    autoSyncCreateMissingClasses: autoSyncCreateClasses,
  });

  const handleSaveAutoSyncConfig = async (e: React.FormEvent) => {
    e.preventDefault();
    const urlCheck = validateSasPullUrlClient(autoSyncPullUrl, autoSyncEnabled);
    if (!urlCheck.ok) {
      onNotify(urlCheck.error, 'err');
      return;
    }

    setSavingAutoSync(true);
    try {
      const res = await fetch('/api/integrations/sas-lms/config', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(buildAutoSyncPayload(urlCheck.url)),
      });
      const data = await res.json();
      if (!res.ok) {
        onNotify(data.error || 'Gagal menyimpan pengaturan Auto-Sync siswa.', 'err');
        return;
      }
      if (data.config) {
        syncConfigDraft(data.config);
      }
      onNotify(
        autoSyncEnabled
          ? `Auto-Sync siswa SAS LMS aktif (${formatAutoSyncIntervalLabel(autoSyncIntervalMin)}).`
          : 'Pengaturan Auto-Sync siswa SAS LMS disimpan.'
      );
      await fetchOverview(false);
    } catch {
      onNotify('Gagal menghubungi server saat menyimpan Auto-Sync.', 'err');
    } finally {
      setSavingAutoSync(false);
    }
  };

  const handleSyncStudentsNow = async () => {
    const urlCheck = validateSasPullUrlClient(autoSyncPullUrl, true);
    if (!urlCheck.ok) {
      onNotify(urlCheck.error, 'err');
      return;
    }

    setRunningSyncNow(true);
    try {
      const savedCfg = overview?.config;
      const needsConfigSync =
        !savedCfg ||
        savedCfg.lms_students_pull_url !== urlCheck.url ||
        savedCfg.auto_sync_students_enabled !== autoSyncEnabled ||
        savedCfg.lms_pull_auth_type !== autoSyncAuthType ||
        savedCfg.auto_sync_interval_minutes !== autoSyncIntervalMin ||
        savedCfg.auto_sync_update_existing !== autoSyncUpdateExisting ||
        savedCfg.auto_sync_create_missing_classes !== autoSyncCreateClasses ||
        Boolean(autoSyncToken.trim()) ||
        autoSyncClearToken;

      if (needsConfigSync) {
        const saveRes = await fetch('/api/integrations/sas-lms/config', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify(buildAutoSyncPayload(urlCheck.url)),
        });
        const saveData = await saveRes.json();
        if (!saveRes.ok) {
          onNotify(saveData.error || 'Gagal menyimpan URL SAS LMS sebelum menarik data.', 'err');
          return;
        }
        if (saveData.config) {
          syncConfigDraft(saveData.config);
        }
      }

      const res = await fetch('/api/integrations/sas-lms/sync-now', { method: 'POST' });
      const data = await res.json();
      if (!res.ok) {
        onNotify(data.error || 'Gagal menarik & mencocokkan data siswa dari SAS LMS.', 'err');
        await fetchOverview(true);
        return;
      }
      onNotify(
        data.summary ||
          `Sinkronisasi selesai: ${data.matched ?? 0} cocok, ${data.created ?? 0} baru.`
      );
      await fetchOverview(true);
    } catch {
      onNotify('Gagal menghubungi server saat menjalankan sinkronisasi siswa.', 'err');
    } finally {
      setRunningSyncNow(false);
    }
  };

  const handleRunMatchPreview = async () => {
    const parsed = parseSasMatchJsonInput(matchJsonText);
    if (!parsed.ok) {
      onNotify(parsed.error, 'err');
      return;
    }
    setRunningMatchPreview(true);
    try {
      const res = await fetch('/api/integrations/sas-lms/match-preview', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          students: parsed.students,
          persistMapping: persistPreviewMapping,
        }),
      });
      const data = await res.json();
      if (!res.ok) {
        onNotify(data.error || 'Gagal menjalankan pencocokan siswa.', 'err');
        return;
      }
      setMatchPreviewResult(data);
      onNotify(
        `Pencocokan selesai: ${data.matched}/${data.total} siswa cocok (${data.saved_mappings} mapping disimpan).`
      );
      if (persistPreviewMapping) {
        await fetchOverview(false);
      }
    } catch {
      onNotify('Gagal menjalankan pencocokan siswa.', 'err');
    } finally {
      setRunningMatchPreview(false);
    }
  };

  const handleDeleteMapping = async (mapping: SasStudentMapping) => {
    try {
      const res = await fetch(`/api/integrations/sas-lms/mappings/${mapping.id}`, {
        method: 'DELETE',
      });
      const data = await res.json();
      if (!res.ok) {
        onNotify(data.error || 'Gagal memutuskan tautan mapping.', 'err');
        return;
      }
      onNotify(`Mapping "${mapping.external_id}" ↔ "${mapping.nama}" dihapus.`);
      await fetchOverview(false);
    } catch {
      onNotify('Gagal menghapus mapping siswa.', 'err');
    }
  };

  const filteredMappings = useMemo(() => {
    const list = overview?.mappings ?? [];
    const q = mappingFilter.trim().toLowerCase();
    if (!q) return list;
    return list.filter(
      (m) =>
        m.nama.toLowerCase().includes(q) ||
        m.nisn.toLowerCase().includes(q) ||
        m.nis.toLowerCase().includes(q) ||
        m.external_id.toLowerCase().includes(q) ||
        m.kelas.toLowerCase().includes(q)
    );
  }, [overview?.mappings, mappingFilter]);

  const origin = typeof window !== 'undefined' ? window.location.origin : 'http://192.168.1.10:3080';

  if (loading && !overview) {
    return (
      <div className="bg-white border border-slate-200 rounded-lg p-6 text-sm text-slate-600">
        Memuat konfigurasi API Key &amp; integrasi SAS LMS...
      </div>
    );
  }

  const stats = overview?.stats ?? {
    total_students: 0,
    embedded_students: 0,
    mapped_students: 0,
    active_keys: 0,
  };
  const apiKeys = overview?.api_keys ?? [];
  const logs: SasIntegrationLog[] = overview?.logs ?? [];

  return (
    <div className="space-y-6">
      {loadError && (
        <div className="bg-red-50 border border-red-200 rounded-lg p-4 flex items-center justify-between gap-4 text-xs text-red-800">
          <span>{loadError}</span>
          <button
            type="button"
            onClick={() => fetchOverview(true)}
            className="px-3 py-1.5 bg-white border border-red-300 rounded font-medium text-red-700 hover:bg-red-100 shrink-0"
          >
            Muat Ulang
          </button>
        </div>
      )}

      {/* KPI Ringkas Integrasi SAS LMS */}
      <div className="grid grid-cols-2 lg:grid-cols-4 gap-4">
        <div className="bg-white border border-slate-200 rounded-lg p-4">
          <div className="text-xs text-slate-500">API Key SAS LMS Aktif</div>
          <div className="text-2xl font-bold font-mono tabular-nums text-slate-900 mt-1">
            {stats.active_keys}
          </div>
          <div className="text-[11px] text-slate-500 mt-0.5">Total tersimpan: {apiKeys.length} kunci</div>
        </div>
        <div className="bg-white border border-slate-200 rounded-lg p-4">
          <div className="text-xs text-slate-500">Siswa Terpetakan (SAS ID)</div>
          <div className="text-2xl font-bold font-mono tabular-nums text-blue-700 mt-1">
            {stats.mapped_students}
          </div>
          <div className="text-[11px] text-slate-500 mt-0.5">
            Dari {stats.total_students} siswa aktif sekolah
          </div>
        </div>
        <div className="bg-white border border-slate-200 rounded-lg p-4">
          <div className="text-xs text-slate-500">Siap Pencocokan Wajah (512-D)</div>
          <div className="text-2xl font-bold font-mono tabular-nums text-emerald-700 mt-1">
            {stats.embedded_students}
          </div>
          <div className="text-[11px] text-slate-500 mt-0.5">Via endpoint POST /face-match</div>
        </div>
        <div className="bg-white border border-slate-200 rounded-lg p-4">
          <div className="text-xs text-slate-500">Otomatisasi SAS LMS</div>
          <div className="text-sm font-bold text-slate-900 mt-1.5 leading-snug">
            {overview?.config.auto_sync_students_enabled
              ? `Auto-Sync Siswa: ${formatAutoSyncIntervalLabel(overview.config.auto_sync_interval_minutes)}`
              : overview?.config.enabled && overview?.config.auto_push_attendance
                ? 'Webhook Kehadiran AKTIF'
                : 'Mode Manual'}
          </div>
          <div className="text-[11px] text-slate-500 mt-0.5 truncate">
            {overview?.config.enabled && overview?.config.auto_push_attendance
              ? `Webhook aktif · ${overview.config.webhook_url || 'URL diset'}`
              : overview?.config.lms_students_pull_url || 'Belum ada URL sinkronisasi'}
          </div>
        </div>
      </div>

      {/* Kotak One-Time Reveal API Key Baru / Dirotasi */}
      {revealedKey && (
        <section
          aria-label="API Key Baru"
          className="bg-emerald-50 border-2 border-emerald-300 rounded-lg p-5 space-y-3"
        >
          <div className="flex flex-wrap items-start justify-between gap-3">
            <div className="flex items-center gap-2.5">
              <ShieldCheck className="w-5 h-5 text-emerald-700 shrink-0" />
              <div>
                <h2 className="text-sm font-bold text-emerald-950">
                  API Key SAS LMS Siap Digunakan ({revealedKey.label})
                </h2>
                <p className="text-xs text-emerald-800">
                  Simpan kunci ini di konfigurasi SAS LMS sekarang. Demi keamanan, sistem hanya menyimpan hash SHA-256 dan tidak dapat menampilkan kunci lengkap ini lagi.
                </p>
              </div>
            </div>
            <button
              type="button"
              onClick={() => setRevealedKey(null)}
              className="text-xs text-emerald-800 hover:text-emerald-950 underline"
            >
              Saya Sudah Menyimpan
            </button>
          </div>
          <div className="flex flex-col sm:flex-row gap-2">
            <input
              type="text"
              readOnly
              value={revealedKey.rawKey}
              aria-label="Token API Key Lengkap"
              className="flex-1 font-mono text-xs bg-white border border-emerald-300 rounded px-3 py-2 text-slate-900 select-all"
            />
            <button
              type="button"
              onClick={() => copyText('raw-key', revealedKey.rawKey)}
              className="px-4 py-2 bg-emerald-700 hover:bg-emerald-800 text-white text-xs font-semibold rounded flex items-center justify-center gap-1.5 shrink-0"
            >
              {copiedId === 'raw-key' ? <Check className="w-3.5 h-3.5" /> : <Copy className="w-3.5 h-3.5" />}
              <span>{copiedId === 'raw-key' ? 'Tersalin' : 'Salin API Key'}</span>
            </button>
          </div>
        </section>
      )}

      {/* Bagian Utama: Pembuatan API Key + Konfigurasi Webhook */}
      <div className="grid grid-cols-1 lg:grid-cols-2 gap-6">
        {/* Form Buat API Key Baru */}
        <section className="bg-white border border-slate-200 rounded-lg p-5 space-y-4">
          <div className="flex items-center justify-between gap-2">
            <div className="flex items-center gap-2">
              <KeyRound className="w-4 h-4 text-blue-700" />
              <h2 className="text-sm font-semibold text-slate-900">Buat API Key Baru untuk SAS LMS</h2>
            </div>
          </div>

          <form onSubmit={handleCreateKey} className="space-y-4">
            <div className="grid grid-cols-1 sm:grid-cols-3 gap-3">
              <div className="sm:col-span-2">
                <label className="block text-xs font-medium text-slate-700 mb-1" htmlFor="sas-key-label">
                  Label / Nama Integrasi
                </label>
                <input
                  id="sas-key-label"
                  type="text"
                  value={newLabel}
                  onChange={(e) => setNewLabel(e.target.value)}
                  placeholder="cth: SAS LMS Produksi Server Utama"
                  className="w-full px-3 py-2 text-xs border border-slate-300 rounded-md focus:outline-none focus:ring-2 focus:ring-blue-600"
                />
              </div>
              <div>
                <label className="block text-xs font-medium text-slate-700 mb-1" htmlFor="sas-key-expiry">
                  Masa Berlaku (Hari)
                </label>
                <input
                  id="sas-key-expiry"
                  type="number"
                  min={1}
                  max={3650}
                  value={expiresDays}
                  onChange={(e) => setExpiresDays(e.target.value)}
                  placeholder="Tanpa batas"
                  className="w-full px-3 py-2 text-xs border border-slate-300 rounded-md font-mono focus:outline-none focus:ring-2 focus:ring-blue-600"
                />
              </div>
            </div>

            <div>
              <div className="text-xs font-medium text-slate-700 mb-2">Izin Akses (Scopes)</div>
              <div className="space-y-2 border border-slate-200 rounded-md p-3 bg-slate-50/70">
                {SAS_SCOPE_OPTIONS.map((opt) => {
                  const checked = selectedScopes.includes(opt.id);
                  return (
                    <label
                      key={opt.id}
                      className="flex items-start gap-2.5 cursor-pointer text-xs text-slate-800"
                    >
                      <input
                        type="checkbox"
                        checked={checked}
                        onChange={() => toggleScope(opt.id)}
                        className="mt-0.5 rounded border-slate-300 text-blue-700 focus:ring-blue-600"
                      />
                      <div>
                        <span className="font-semibold text-slate-900">{opt.label}</span>{' '}
                        <span className="font-mono text-[11px] text-slate-500">({opt.id})</span>
                        <div className="text-[11px] text-slate-500">{opt.description}</div>
                      </div>
                    </label>
                  );
                })}
              </div>
            </div>

            <div className="flex justify-end">
              <button
                type="submit"
                disabled={creatingKey}
                className="px-4 py-2 bg-blue-700 hover:bg-blue-800 disabled:opacity-50 text-white text-xs font-semibold rounded-md flex items-center gap-1.5"
              >
                <KeyRound className="w-3.5 h-3.5" />
                <span>{creatingKey ? 'Membuat API Key...' : 'Generate API Key SAS LMS'}</span>
              </button>
            </div>
          </form>
        </section>

        {/* Form Konfigurasi Webhook Auto-Push */}
        <section className="bg-white border border-slate-200 rounded-lg p-5 space-y-4">
          <div className="flex items-center justify-between gap-2">
            <div className="flex items-center gap-2">
              <Send className="w-4 h-4 text-emerald-700" />
              <h2 className="text-sm font-semibold text-slate-900">Webhook Real-Time Kehadiran ke SAS LMS</h2>
            </div>
            {overview?.config.updated_at && (
              <span className="text-[11px] font-mono text-slate-500">
                Update: {overview.config.updated_at}
              </span>
            )}
          </div>

          <form onSubmit={handleSaveWebhookConfig} className="space-y-4">
            <label className="flex items-center justify-between gap-3 p-3 rounded-md border border-slate-200 bg-slate-50 cursor-pointer">
              <div>
                <div className="text-xs font-semibold text-slate-900">Aktifkan Integrasi Outbound Webhook</div>
                <div className="text-[11px] text-slate-500">
                  Kirim push event ke server SAS LMS setiap kali gerbang/manual mencatat kehadiran.
                </div>
              </div>
              <input
                type="checkbox"
                checked={cfgEnabled}
                onChange={(e) => setCfgEnabled(e.target.checked)}
                className="w-4 h-4 rounded border-slate-300 text-blue-700 focus:ring-blue-600"
              />
            </label>

            <div>
              <label className="block text-xs font-medium text-slate-700 mb-1" htmlFor="sas-webhook-url">
                URL Penerima Webhook di SAS LMS
              </label>
              <input
                id="sas-webhook-url"
                type="url"
                value={cfgWebhookUrl}
                onChange={(e) => setCfgWebhookUrl(e.target.value)}
                placeholder="https://sas-lms.sekolah.sch.id/api/webhooks/absensi"
                className="w-full px-3 py-2 text-xs font-mono border border-slate-300 rounded-md focus:outline-none focus:ring-2 focus:ring-blue-600"
              />
            </div>

            <div>
              <label className="block text-xs font-medium text-slate-700 mb-1" htmlFor="sas-webhook-secret">
                Webhook Signing Secret (Opsional — Header <code className="font-mono">X-SAS-Signature</code>)
              </label>
              <input
                id="sas-webhook-secret"
                type="password"
                value={cfgWebhookSecret}
                onChange={(e) => {
                  setCfgWebhookSecret(e.target.value);
                  if (e.target.value) setCfgClearSecret(false);
                }}
                placeholder={
                  overview?.config.has_webhook_secret
                    ? `Tersimpan (${overview.config.webhook_secret_masked}) — isi untuk ganti`
                    : 'Masukkan secret HMAC-SHA256...'
                }
                className="w-full px-3 py-2 text-xs font-mono border border-slate-300 rounded-md focus:outline-none focus:ring-2 focus:ring-blue-600"
              />
              {overview?.config.has_webhook_secret && (
                <label className="mt-1.5 inline-flex items-center gap-1.5 text-[11px] text-slate-600 cursor-pointer">
                  <input
                    type="checkbox"
                    checked={cfgClearSecret}
                    onChange={(e) => setCfgClearSecret(e.target.checked)}
                    className="rounded border-slate-300 text-red-600"
                  />
                  <span>Hapus secret HMAC tersimpan</span>
                </label>
              )}
            </div>

            <label className="flex items-center gap-2 text-xs text-slate-800 cursor-pointer">
              <input
                type="checkbox"
                checked={cfgAutoPushAtt}
                onChange={(e) => setCfgAutoPushAtt(e.target.checked)}
                className="rounded border-slate-300 text-blue-700 focus:ring-blue-600"
              />
              <span>Auto-push real-time event <code className="font-mono text-[11px]">attendance.recorded</code> saat siswa tap wajah</span>
            </label>

            <div className="flex flex-wrap items-center justify-between gap-2 pt-1">
              <button
                type="button"
                disabled={testingWebhook || !overview?.config.webhook_url}
                onClick={handleTestWebhook}
                className="px-3.5 py-2 border border-slate-300 bg-white hover:bg-slate-50 disabled:opacity-50 text-slate-700 text-xs font-semibold rounded-md flex items-center gap-1.5"
              >
                <Send className="w-3.5 h-3.5" />
                <span>{testingWebhook ? 'Mengirim Ping...' : 'Uji Kirim Webhook'}</span>
              </button>
              <button
                type="submit"
                disabled={savingConfig}
                className="px-4 py-2 bg-slate-900 hover:bg-slate-800 disabled:opacity-50 text-white text-xs font-semibold rounded-md"
              >
                {savingConfig ? 'Menyimpan...' : 'Simpan Konfigurasi Webhook'}
              </button>
            </div>
          </form>
        </section>
      </div>

      {/* Sinkronisasi Otomatis Data Siswa (SAS LMS -> Absensi) */}
      <section className="bg-white border border-slate-200 rounded-lg p-5 space-y-4">
        <div className="flex flex-wrap items-start justify-between gap-3">
          <div className="flex items-start gap-2.5">
            <Clock className="w-4 h-4 text-blue-700 mt-0.5 shrink-0" />
            <div>
              <h2 className="text-sm font-semibold text-slate-900">
                Sinkronisasi Otomatis Data Siswa (SAS LMS → Absensi)
              </h2>
              <p className="text-xs text-slate-500 mt-0.5">
                Tarik daftar siswa langsung dari API SAS LMS secara berkala, cocokkan tanpa duplikat (
                <span className="font-mono">external_id → NISN → NIS → Nama+Kelas</span>), perbarui mutasi kelas, dan tetap menjaga{' '}
                <strong>embedding wajah 512-D</strong> tetap utuh.
              </p>
            </div>
          </div>
          {overview?.config.last_auto_sync_at && (
            <div className="text-right">
              <span
                className={`inline-block px-2 py-0.5 rounded font-mono text-[11px] font-semibold ${
                  overview.config.last_auto_sync_status === 'SUCCESS'
                    ? 'bg-emerald-50 text-emerald-700 border border-emerald-200'
                    : overview.config.last_auto_sync_status === 'FAILED'
                      ? 'bg-red-50 text-red-700 border border-red-200'
                      : 'bg-amber-50 text-amber-800 border border-amber-200'
                }`}
              >
                {overview.config.last_auto_sync_status || 'INFO'} · {overview.config.last_auto_sync_at}
              </span>
            </div>
          )}
        </div>

        {overview?.config.last_auto_sync_summary && (
          <div
            className={`rounded-md border px-3.5 py-2.5 text-xs ${
              overview.config.last_auto_sync_status === 'FAILED'
                ? 'bg-red-50 border-red-200 text-red-800'
                : 'bg-slate-50 border-slate-200 text-slate-700'
            }`}
          >
            <span className="font-semibold">Hasil Terakhir:</span> {overview.config.last_auto_sync_summary}
          </div>
        )}

        <form onSubmit={handleSaveAutoSyncConfig} className="space-y-4">
          <label className="flex items-center justify-between gap-3 p-3 rounded-md border border-slate-200 bg-slate-50 cursor-pointer">
            <div>
              <div className="text-xs font-semibold text-slate-900">
                Aktifkan Penarikan &amp; Pencocokan Siswa Otomatis Berkala
              </div>
              <div className="text-[11px] text-slate-500">
                Server akan menarik JSON siswa dari endpoint SAS LMS sesuai jadwal tanpa perlu klik manual.
              </div>
            </div>
            <input
              type="checkbox"
              checked={autoSyncEnabled}
              onChange={(e) => setAutoSyncEnabled(e.target.checked)}
              className="w-4 h-4 rounded border-slate-300 text-blue-700 focus:ring-blue-600"
            />
          </label>

          <div className="grid grid-cols-1 lg:grid-cols-3 gap-4">
            <div className="lg:col-span-2">
              <label className="block text-xs font-medium text-slate-700 mb-1" htmlFor="sas-pull-url">
                URL Endpoint Daftar Siswa di SAS LMS (JSON GET)
              </label>
              <input
                id="sas-pull-url"
                type="url"
                value={autoSyncPullUrl}
                onChange={(e) => setAutoSyncPullUrl(e.target.value)}
                placeholder="https://sas-lms.sekolah.sch.id/api/v1/students"
                className="w-full px-3 py-2 text-xs font-mono border border-slate-300 rounded-md focus:outline-none focus:ring-2 focus:ring-blue-600"
              />
            </div>

            <div>
              <label className="block text-xs font-medium text-slate-700 mb-1" htmlFor="sas-pull-interval">
                Interval Jadwal Otomatis
              </label>
              <select
                id="sas-pull-interval"
                value={autoSyncIntervalMin}
                onChange={(e) => setAutoSyncIntervalMin(Number(e.target.value))}
                className="w-full px-3 py-2 text-xs border border-slate-300 rounded-md bg-white focus:outline-none focus:ring-2 focus:ring-blue-600"
              >
                {AUTO_SYNC_INTERVAL_OPTIONS.map((opt) => (
                  <option key={opt.minutes} value={opt.minutes}>
                    {opt.label}
                  </option>
                ))}
              </select>
            </div>
          </div>

          <div className="grid grid-cols-1 lg:grid-cols-2 gap-4">
            <div>
              <label className="block text-xs font-medium text-slate-700 mb-1" htmlFor="sas-pull-auth-type">
                Metode Autentikasi ke Server SAS LMS
              </label>
              <select
                id="sas-pull-auth-type"
                value={autoSyncAuthType}
                onChange={(e) => setAutoSyncAuthType(e.target.value as SasPullAuthType)}
                className="w-full px-3 py-2 text-xs border border-slate-300 rounded-md bg-white focus:outline-none focus:ring-2 focus:ring-blue-600"
              >
                {SAS_PULL_AUTH_OPTIONS.map((opt) => (
                  <option key={opt.value} value={opt.value}>
                    {opt.label}
                  </option>
                ))}
              </select>
            </div>

            <div>
              <label className="block text-xs font-medium text-slate-700 mb-1" htmlFor="sas-pull-token">
                Token / API Key Milik SAS LMS (Opsional)
              </label>
              <input
                id="sas-pull-token"
                type="password"
                value={autoSyncToken}
                onChange={(e) => {
                  const val = e.target.value;
                  setAutoSyncToken(val);
                  if (val) {
                    setAutoSyncClearToken(false);
                    if (autoSyncAuthType === 'NONE') {
                      setAutoSyncAuthType('BEARER');
                    }
                  }
                }}
                placeholder={
                  overview?.config.has_lms_pull_token
                    ? `Tersimpan (${overview.config.lms_pull_token_masked}) — isi untuk ganti`
                    : 'Masukkan Bearer token atau X-API-Key dari SAS LMS...'
                }
                className="w-full px-3 py-2 text-xs font-mono border border-slate-300 rounded-md focus:outline-none focus:ring-2 focus:ring-blue-600"
              />
              {overview?.config.has_lms_pull_token && (
                <label className="mt-1.5 inline-flex items-center gap-1.5 text-[11px] text-slate-600 cursor-pointer">
                  <input
                    type="checkbox"
                    checked={autoSyncClearToken}
                    onChange={(e) => setAutoSyncClearToken(e.target.checked)}
                    className="rounded border-slate-300 text-red-600"
                  />
                  <span>Hapus token pull SAS LMS tersimpan</span>
                </label>
              )}
            </div>
          </div>

          <div className="grid grid-cols-1 sm:grid-cols-2 gap-3 pt-1">
            <label className="flex items-start gap-2 text-xs text-slate-800 cursor-pointer">
              <input
                type="checkbox"
                checked={autoSyncUpdateExisting}
                onChange={(e) => setAutoSyncUpdateExisting(e.target.checked)}
                className="mt-0.5 rounded border-slate-300 text-blue-700 focus:ring-blue-600"
              />
              <span>
                Perbarui nama, kelas, status, dan WA ortu jika siswa cocok (<strong>wajah 512-D tetap aman</strong>)
              </span>
            </label>
            <label className="flex items-start gap-2 text-xs text-slate-800 cursor-pointer">
              <input
                type="checkbox"
                checked={autoSyncCreateClasses}
                onChange={(e) => setAutoSyncCreateClasses(e.target.checked)}
                className="mt-0.5 rounded border-slate-300 text-blue-700 focus:ring-blue-600"
              />
              <span>Buat jurusan &amp; kelas baru otomatis jika belum ada di sistem absensi</span>
            </label>
          </div>

          <div className="flex flex-wrap items-center justify-between gap-2 pt-2 border-t border-slate-100">
            <button
              type="button"
              disabled={runningSyncNow || !autoSyncPullUrl.trim()}
              onClick={handleSyncStudentsNow}
              className="px-3.5 py-2 border border-blue-200 bg-blue-50 hover:bg-blue-100 disabled:opacity-50 text-blue-800 text-xs font-semibold rounded-md flex items-center gap-1.5"
            >
              <RefreshCw className={`w-3.5 h-3.5 ${runningSyncNow ? 'animate-spin' : ''}`} />
              <span>{runningSyncNow ? 'Menarik & Mencocokkan...' : 'Sync Sekarang dari SAS LMS'}</span>
            </button>
            <button
              type="submit"
              disabled={savingAutoSync}
              className="px-4 py-2 bg-blue-700 hover:bg-blue-800 disabled:opacity-50 text-white text-xs font-semibold rounded-md"
            >
              {savingAutoSync ? 'Menyimpan...' : 'Simpan Pengaturan Auto-Sync'}
            </button>
          </div>
        </form>
      </section>

      {/* Tabel Daftar API Key */}
      <section className="bg-white border border-slate-200 rounded-lg overflow-hidden">
        <div className="px-5 py-3.5 border-b border-slate-200 flex items-center justify-between gap-4">
          <div>
            <h2 className="text-sm font-semibold text-slate-900">Daftar API Key SAS LMS</h2>
            <p className="text-xs text-slate-500">
              Kelola status aktif, rotasi kunci berkala, atau pencabutan akses per server klien.
            </p>
          </div>
          <button
            type="button"
            onClick={() => fetchOverview(false)}
            className="px-3 py-1.5 border border-slate-300 rounded-md text-xs font-medium text-slate-700 hover:bg-slate-50 flex items-center gap-1.5"
          >
            <RefreshCw className="w-3.5 h-3.5" />
            <span>Refresh</span>
          </button>
        </div>

        <div className="overflow-x-auto">
          <table className="w-full text-left text-xs">
            <thead className="bg-slate-50 border-b border-slate-200 text-slate-600 uppercase text-[11px]">
              <tr>
                <th className="px-4 py-2.5 font-semibold">Label &amp; Prefix</th>
                <th className="px-4 py-2.5 font-semibold">Izin Scope</th>
                <th className="px-4 py-2.5 font-semibold">Statistik Akses</th>
                <th className="px-4 py-2.5 font-semibold">Status</th>
                <th className="px-4 py-2.5 font-semibold text-right">Aksi</th>
              </tr>
            </thead>
            <tbody className="divide-y divide-slate-200">
              {apiKeys.length === 0 ? (
                <tr>
                  <td colSpan={5} className="px-4 py-8 text-center text-slate-500">
                    Belum ada API Key SAS LMS. Buat API Key baru pada formulir di atas.
                  </td>
                </tr>
              ) : (
                apiKeys.map((k) => {
                  const busy = busyKeyId === k.id;
                  return (
                    <tr key={k.id} className="hover:bg-slate-50/70">
                      <td className="px-4 py-3 align-top">
                        <div className="font-semibold text-slate-900">{k.label}</div>
                        <div className="font-mono text-[11px] text-slate-600 mt-0.5">{k.key_prefix}••••••••</div>
                        <div className="text-[11px] text-slate-400 mt-0.5">
                          Dibuat: {k.created_at}
                          {k.expires_at ? ` · Exp: ${k.expires_at}` : ' · Tanpa batas waktu'}
                        </div>
                      </td>
                      <td className="px-4 py-3 align-top">
                        <div className="flex flex-wrap gap-1">
                          {k.scopes.map((sc) => (
                            <span
                              key={sc}
                              className="px-1.5 py-0.5 bg-slate-100 border border-slate-200 text-slate-700 font-mono text-[11px] rounded"
                            >
                              {sc}
                            </span>
                          ))}
                        </div>
                      </td>
                      <td className="px-4 py-3 align-top font-mono text-[11px] text-slate-600">
                        <div className="font-semibold text-slate-900 tabular-nums">
                          {k.request_count.toLocaleString('id-ID')} request
                        </div>
                        <div>Terakhir: {k.last_used_at || 'Belum dipakai'}</div>
                        {k.last_used_ip && <div>IP: {k.last_used_ip}</div>}
                      </td>
                      <td className="px-4 py-3 align-top">
                        <span
                          className={`inline-block px-2 py-0.5 rounded text-[11px] font-mono font-semibold ${
                            k.is_active
                              ? 'bg-emerald-50 text-emerald-700 border border-emerald-200'
                              : 'bg-slate-100 text-slate-600 border border-slate-300'
                          }`}
                        >
                          {k.is_active ? 'AKTIF' : 'NONAKTIF'}
                        </span>
                      </td>
                      <td className="px-4 py-3 align-top text-right">
                        <div className="inline-flex items-center gap-1.5">
                          <button
                            type="button"
                            disabled={busy}
                            onClick={() => handleToggleKey(k)}
                            title={k.is_active ? 'Nonaktifkan sementara' : 'Aktifkan kembali'}
                            className="px-2.5 py-1 border border-slate-300 rounded hover:bg-slate-100 text-slate-700 inline-flex items-center gap-1"
                          >
                            {k.is_active ? <Pause className="w-3 h-3" /> : <Play className="w-3 h-3" />}
                            <span>{k.is_active ? 'Revoke' : 'Aktifkan'}</span>
                          </button>
                          <button
                            type="button"
                            disabled={busy}
                            onClick={() => handleRotateKey(k)}
                            title="Buat token baru & hanguskan token lama"
                            className="px-2.5 py-1 border border-blue-200 bg-blue-50 hover:bg-blue-100 text-blue-700 rounded inline-flex items-center gap-1"
                          >
                            <RotateCw className="w-3 h-3" />
                            <span>Rotasi</span>
                          </button>
                          <button
                            type="button"
                            disabled={busy}
                            onClick={() => handleDeleteKey(k)}
                            title="Hapus permanen"
                            className="p-1.5 border border-red-200 text-red-600 hover:bg-red-50 rounded"
                          >
                            <Trash2 className="w-3.5 h-3.5" />
                          </button>
                        </div>
                      </td>
                    </tr>
                  );
                })
              )}
            </tbody>
          </table>
        </div>
      </section>

      {/* Sub-Navigasi: Pencocokan & Mapping / Log Sinkronisasi / Panduan Endpoint */}
      <section className="bg-white border border-slate-200 rounded-lg overflow-hidden">
        <div className="border-b border-slate-200 px-5 flex flex-wrap gap-6 bg-slate-50/60">
          <button
            type="button"
            onClick={() => setSubTab('mappings')}
            className={`py-3 text-xs font-semibold border-b-2 transition-colors ${
              subTab === 'mappings'
                ? 'border-blue-700 text-blue-700'
                : 'border-transparent text-slate-600 hover:text-slate-900'
            }`}
          >
            Pencocokan &amp; Mapping Siswa ({overview?.mappings.length ?? 0})
          </button>
          <button
            type="button"
            onClick={() => setSubTab('logs')}
            className={`py-3 text-xs font-semibold border-b-2 transition-colors ${
              subTab === 'logs'
                ? 'border-blue-700 text-blue-700'
                : 'border-transparent text-slate-600 hover:text-slate-900'
            }`}
          >
            Log Sinkronisasi ({logs.length})
          </button>
          <button
            type="button"
            onClick={() => setSubTab('docs')}
            className={`py-3 text-xs font-semibold border-b-2 transition-colors ${
              subTab === 'docs'
                ? 'border-blue-700 text-blue-700'
                : 'border-transparent text-slate-600 hover:text-slate-900'
            }`}
          >
            Panduan Endpoint &amp; Contoh SAS LMS
          </button>
        </div>

        {subTab === 'mappings' && (
          <div className="p-5 space-y-6">
            {/* Alat Uji Pencocokan Data Siswa */}
            <div className="border border-slate-200 rounded-lg p-4 bg-slate-50/70 space-y-3">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div className="flex items-center gap-2">
                  <Link2 className="w-4 h-4 text-blue-700" />
                  <h3 className="text-xs font-semibold text-slate-900">
                    Uji Pencocokan Data Siswa SAS LMS ↔ Absensi Lokal
                  </h3>
                </div>
                <button
                  type="button"
                  onClick={() => setMatchJsonText(SAMPLE_SAS_MATCH_JSON)}
                  className="text-xs text-blue-700 hover:underline font-medium"
                >
                  Muat Contoh JSON SAS LMS
                </button>
              </div>
              <p className="text-[11px] text-slate-600">
                Pencocokan berurutan memakai: <span className="font-mono">external_id</span> (100%) →{' '}
                <span className="font-mono">NISN</span> (99%) → <span className="font-mono">NIS</span> (96%) →{' '}
                <span className="font-mono">Nama + Kelas + Tgl Lahir</span> (88–95%).
              </p>
              <textarea
                rows={5}
                value={matchJsonText}
                onChange={(e) => setMatchJsonText(e.target.value)}
                aria-label="JSON Kandidat Siswa SAS LMS"
                className="w-full font-mono text-xs bg-white border border-slate-300 rounded-md p-3 focus:outline-none focus:ring-2 focus:ring-blue-600"
              />
              <div className="flex flex-wrap items-center justify-between gap-3">
                <label className="inline-flex items-center gap-2 text-xs text-slate-700 cursor-pointer">
                  <input
                    type="checkbox"
                    checked={persistPreviewMapping}
                    onChange={(e) => setPersistPreviewMapping(e.target.checked)}
                    className="rounded border-slate-300 text-blue-700"
                  />
                  <span>Simpan mapping <code className="font-mono text-[11px]">externalId</code> ke database bila cocok</span>
                </label>
                <button
                  type="button"
                  disabled={runningMatchPreview}
                  onClick={handleRunMatchPreview}
                  className="px-4 py-2 bg-blue-700 hover:bg-blue-800 disabled:opacity-50 text-white text-xs font-semibold rounded-md"
                >
                  {runningMatchPreview ? 'Mencocokkan...' : 'Jalankan Pencocokan Siswa'}
                </button>
              </div>

              {matchPreviewResult && (
                <div className="mt-3 border border-slate-200 rounded-md bg-white overflow-x-auto">
                  <div className="px-3 py-2 bg-slate-100 border-b border-slate-200 text-xs font-medium text-slate-800">
                    Hasil: <span className="text-emerald-700 font-semibold">{matchPreviewResult.matched} Cocok</span> ·{' '}
                    <span className="text-red-700 font-semibold">{matchPreviewResult.unmatched} Tidak Cocok</span> ·{' '}
                    {matchPreviewResult.saved_mappings} Mapping Disimpan
                  </div>
                  <table className="w-full text-left text-xs">
                    <thead className="bg-slate-50 text-[11px] text-slate-500 uppercase border-b border-slate-200">
                      <tr>
                        <th className="px-3 py-2">External ID SAS</th>
                        <th className="px-3 py-2">Status &amp; Metode</th>
                        <th className="px-3 py-2">Siswa Lokal Terhubung</th>
                        <th className="px-3 py-2">Wajah 512-D</th>
                      </tr>
                    </thead>
                    <tbody className="divide-y divide-slate-200">
                      {matchPreviewResult.matches.map((m, i) => (
                        <tr key={`${m.external_id ?? 'row'}-${i}`}>
                          <td className="px-3 py-2 font-mono text-slate-800">{m.external_id || '-'}</td>
                          <td className="px-3 py-2">
                            <span
                              className={`inline-block px-1.5 py-0.5 rounded font-mono text-[11px] font-semibold ${
                                m.matched
                                  ? 'bg-emerald-50 text-emerald-700 border border-emerald-200'
                                  : 'bg-red-50 text-red-700 border border-red-200'
                              }`}
                            >
                              {m.matched ? `${m.match_method} (${Math.round(m.confidence * 100)}%)` : 'UNMATCHED'}
                            </span>
                          </td>
                          <td className="px-3 py-2">
                            {m.student ? (
                              <div>
                                <span className="font-semibold text-slate-900">{m.student.nama}</span>{' '}
                                <span className="text-slate-500">({m.student.kelas})</span>
                                <div className="font-mono text-[11px] text-slate-500">
                                  ID #{m.student.student_id} · NISN {m.student.nisn}
                                </div>
                              </div>
                            ) : (
                              <span className="text-slate-500">
                                {m.input?.nama || '-'} ({m.input?.nisn || m.input?.nis || 'tanpa NISN/NIS'})
                              </span>
                            )}
                          </td>
                          <td className="px-3 py-2 font-mono text-[11px]">
                            {m.student ? (
                              m.student.has_face_embedding ? (
                                <span className="text-emerald-700 font-semibold">TERDAFTAR</span>
                              ) : (
                                <span className="text-amber-700">BELUM ADA</span>
                              )
                            ) : (
                              '-'
                            )}
                          </td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
              )}
            </div>

            {/* Tabel Mapping Tersimpan */}
            <div className="space-y-3">
              <div className="flex flex-wrap items-center justify-between gap-3">
                <h3 className="text-xs font-semibold text-slate-900">
                  Daftar Tautan Siswa Terpetakan (<span className="font-mono">{filteredMappings.length}</span>)
                </h3>
                <input
                  type="search"
                  value={mappingFilter}
                  onChange={(e) => setMappingFilter(e.target.value)}
                  placeholder="Cari nama, NISN, atau SAS external_id..."
                  className="w-full sm:w-72 px-3 py-1.5 text-xs border border-slate-300 rounded-md focus:outline-none focus:ring-2 focus:ring-blue-600"
                />
              </div>

              <div className="overflow-x-auto border border-slate-200 rounded-lg">
                <table className="w-full text-left text-xs">
                  <thead className="bg-slate-50 border-b border-slate-200 text-slate-600 uppercase text-[11px]">
                    <tr>
                      <th className="px-3 py-2">External ID SAS LMS</th>
                      <th className="px-3 py-2">Siswa Absensi Lokal</th>
                      <th className="px-3 py-2">Metode Cocok</th>
                      <th className="px-3 py-2">Terakhir Sync</th>
                      <th className="px-3 py-2 text-right">Aksi</th>
                    </tr>
                  </thead>
                  <tbody className="divide-y divide-slate-200">
                    {filteredMappings.length === 0 ? (
                      <tr>
                        <td colSpan={5} className="px-4 py-8 text-center text-slate-500">
                          Belum ada siswa yang dipetakan ke SAS LMS. Jalankan sync dari SAS LMS atau gunakan alat uji pencocokan di atas.
                        </td>
                      </tr>
                    ) : (
                      filteredMappings.map((m) => (
                        <tr key={m.id} className="hover:bg-slate-50/70">
                          <td className="px-3 py-2.5 font-mono font-semibold text-blue-800">{m.external_id}</td>
                          <td className="px-3 py-2.5">
                            <div className="font-semibold text-slate-900">
                              {m.nama} <span className="font-normal text-slate-500">({m.kelas})</span>
                            </div>
                            <div className="font-mono text-[11px] text-slate-500">
                              ID #{m.student_id} · NIS {m.nis} · NISN {m.nisn}
                            </div>
                          </td>
                          <td className="px-3 py-2.5 font-mono text-[11px] text-slate-700">
                            {m.match_method} ({Math.round(m.match_confidence * 100)}%)
                          </td>
                          <td className="px-3 py-2.5 font-mono text-[11px] text-slate-500">{m.synced_at}</td>
                          <td className="px-3 py-2.5 text-right">
                            <button
                              type="button"
                              onClick={() => handleDeleteMapping(m)}
                              className="px-2.5 py-1 border border-red-200 text-red-600 hover:bg-red-50 rounded inline-flex items-center gap-1"
                            >
                              <Unlink className="w-3 h-3" />
                              <span>Putus</span>
                            </button>
                          </td>
                        </tr>
                      ))
                    )}
                  </tbody>
                </table>
              </div>
            </div>
          </div>
        )}

        {subTab === 'logs' && (
          <div className="overflow-x-auto">
            <table className="w-full text-left text-xs">
              <thead className="bg-slate-50 border-b border-slate-200 text-slate-600 uppercase text-[11px]">
                <tr>
                  <th className="px-4 py-2.5">Waktu WIB</th>
                  <th className="px-4 py-2.5">Arah</th>
                  <th className="px-4 py-2.5">Aksi</th>
                  <th className="px-4 py-2.5">Status</th>
                  <th className="px-4 py-2.5">Detail Ringkasan</th>
                </tr>
              </thead>
              <tbody className="divide-y divide-slate-200">
                {logs.length === 0 ? (
                  <tr>
                    <td colSpan={5} className="px-4 py-8 text-center text-slate-500">
                      Belum ada aktivitas API Key, sinkronisasi siswa, atau webhook ke SAS LMS.
                    </td>
                  </tr>
                ) : (
                  logs.map((log) => (
                    <tr key={log.id} className="hover:bg-slate-50/70">
                      <td className="px-4 py-2.5 font-mono text-[11px] text-slate-600 whitespace-nowrap">
                        {log.created_at}
                      </td>
                      <td className="px-4 py-2.5 font-mono text-[11px] text-slate-700">{log.direction}</td>
                      <td className="px-4 py-2.5 font-mono font-semibold text-slate-900">{log.action}</td>
                      <td className="px-4 py-2.5">
                        <span
                          className={`inline-block px-1.5 py-0.5 rounded font-mono text-[11px] font-semibold ${
                            log.status === 'SUCCESS'
                              ? 'bg-emerald-50 text-emerald-700 border border-emerald-200'
                              : log.status === 'FAILED'
                                ? 'bg-red-50 text-red-700 border border-red-200'
                                : 'bg-amber-50 text-amber-800 border border-amber-200'
                          }`}
                        >
                          {log.status}
                          {log.http_status ? ` · HTTP ${log.http_status}` : ''}
                        </span>
                      </td>
                      <td className="px-4 py-2.5 font-mono text-[11px] text-slate-600 max-w-md truncate">
                        {log.error_msg ? log.error_msg : JSON.stringify(log.summary)}
                      </td>
                    </tr>
                  ))
                )}
              </tbody>
            </table>
          </div>
        )}

        {subTab === 'docs' && (
          <div className="p-5 space-y-5">
            <div className="bg-slate-50 border border-slate-200 rounded-lg p-4 text-xs text-slate-700 space-y-1.5">
              <div className="font-semibold text-slate-900">Header Autentikasi Wajib untuk Aplikasi SAS LMS</div>
              <p>
                Setiap request dari SAS LMS wajib menyertakan salah satu header berikut:{' '}
                <code className="font-mono bg-white px-1.5 py-0.5 border border-slate-200 rounded">
                  X-API-Key: sas_live_...
                </code>{' '}
                atau{' '}
                <code className="font-mono bg-white px-1.5 py-0.5 border border-slate-200 rounded">
                  Authorization: Bearer sas_live_...
                </code>
                .
              </p>
              <p>
                Untuk Webhook keluar yang dikirim ke SAS LMS, bila <strong>Webhook Secret</strong> diisi, request memuat header{' '}
                <code className="font-mono bg-white px-1.5 py-0.5 border border-slate-200 rounded">
                  X-SAS-Signature: sha256=&lt;HMAC_HEX&gt;
                </code>{' '}
                dari raw body JSON agar SAS LMS dapat memverifikasi keaslian pengirim.
              </p>
            </div>

            <div className="grid grid-cols-1 lg:grid-cols-2 gap-4">
              {(
                [
                  { ep: '/status', title: '1. Cek Status & Koneksi API Key', scope: 'Tanpa scope khusus' },
                  { ep: '/attendance', title: '2. Tarik Kehadiran Siswa (GET & POST)', scope: 'attendance:read / write' },
                  { ep: '/students', title: '3. Ekspor Data Siswa & Mapping ID', scope: 'students:read' },
                  { ep: '/students/sync', title: '4. Sync Master Siswa dari SAS LMS', scope: 'students:sync' },
                  { ep: '/students/match', title: '5. Pencocokan Data Siswa Batch', scope: 'students:read / sync' },
                  { ep: '/face-match', title: '6. Pencocokan Wajah 1:N / Identitas', scope: 'face:match' },
                ] as const
              ).map((docItem) => {
                const snippet = buildSasEndpointCurlSnippet({
                  origin,
                  endpoint: docItem.ep,
                  apiKeyPlaceholder: revealedKey?.rawKey,
                });
                return (
                  <div key={docItem.ep} className="border border-slate-200 rounded-lg p-3.5 space-y-2">
                    <div className="flex items-center justify-between gap-2">
                      <div>
                        <div className="text-xs font-semibold text-slate-900">{docItem.title}</div>
                        <div className="text-[11px] font-mono text-slate-500">Scope: {docItem.scope}</div>
                      </div>
                      <button
                        type="button"
                        onClick={() => copyText(docItem.ep, snippet)}
                        className="px-2.5 py-1 border border-slate-300 rounded text-[11px] font-medium text-slate-700 hover:bg-slate-50 inline-flex items-center gap-1 shrink-0"
                      >
                        {copiedId === docItem.ep ? <Check className="w-3 h-3" /> : <Copy className="w-3 h-3" />}
                        <span>Salin cURL</span>
                      </button>
                    </div>
                    <pre className="bg-slate-900 text-slate-100 text-[11px] font-mono p-3 rounded overflow-x-auto whitespace-pre">
                      {snippet}
                    </pre>
                  </div>
                );
              })}
            </div>
          </div>
        )}
      </section>
    </div>
  );
};
