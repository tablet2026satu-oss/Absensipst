import crypto from 'node:crypto';
import fs from 'node:fs';
import http from 'node:http';
import path from 'node:path';
import makeWASocket, {
  Browsers,
  DisconnectReason,
  fetchLatestBaileysVersion,
  useMultiFileAuthState,
} from '@whiskeysockets/baileys';
import pino from 'pino';
import QRCode from 'qrcode';

const HOST = process.env.WA_SIDECAR_HOST || '127.0.0.1';
const PORT = Number(process.env.WA_SIDECAR_PORT || process.env.WA_GATEWAY_PORT || 8003);
const STORAGE_DIR = process.env.WA_STORAGE_DIR || '/app/storage';
const WA_AUTH_DIR = path.join(STORAGE_DIR, 'wa_auth');
const INTERNAL_TOKEN_FILE =
  process.env.INTERNAL_TOKEN_FILE || path.join(STORAGE_DIR, 'secrets', 'internal_token');

fs.mkdirSync(WA_AUTH_DIR, { recursive: true });

function loadInternalToken() {
  const envToken = (process.env.INTERNAL_TOKEN || '').trim();
  if (envToken) return envToken;
  try {
    const fileToken = fs.readFileSync(INTERNAL_TOKEN_FILE, 'utf8').trim();
    if (fileToken) return fileToken;
  } catch {
    // ignore missing file
  }
  return '';
}

function cleanPhoneDigits(raw) {
  let digits = String(raw || '').replace(/[^0-9]/g, '');
  if (digits.startsWith('08')) {
    digits = `62${digits.slice(1)}`;
  } else if (digits.startsWith('8') && digits.length >= 9) {
    digits = `62${digits}`;
  }
  return digits;
}

function extractPhoneFromWaJid(jid) {
  if (!jid || typeof jid !== 'string') return null;
  const userPart = jid.split('@')[0]?.split(':')[0] ?? '';
  const digits = userPart.replace(/[^0-9]/g, '');
  return digits.length >= 8 && digits.length <= 16 ? digits : null;
}

const silentLogger = pino({ level: 'silent' });
const FALLBACK_WA_VERSION = [2, 3000, 1043857760];
let cachedWaVersion = null;

async function getWaProtocolVersion() {
  if (cachedWaVersion && Date.now() - cachedWaVersion.fetchedAt < 3600_000) {
    return cachedWaVersion.version;
  }
  try {
    const res = await Promise.race([
      fetchLatestBaileysVersion(),
      new Promise((_, reject) => setTimeout(() => reject(new Error('version_timeout')), 4000)),
    ]);
    if (Array.isArray(res?.version) && res.version.length === 3) {
      cachedWaVersion = {
        version: [Number(res.version[0]), Number(res.version[1]), Number(res.version[2])],
        fetchedAt: Date.now(),
      };
      return cachedWaVersion.version;
    }
  } catch {
    // Use fallback protocol version if offline
  }
  return cachedWaVersion?.version ?? FALLBACK_WA_VERSION;
}

/** @type {Map<number, {
 *   id: number;
 *   label: string;
 *   sock: any;
 *   status: string;
 *   qrBase64: string | null;
 *   phoneNumber: string | null;
 *   lastError: string | null;
 *   updatedAt: number;
 *   startPromise: Promise<void> | null;
 *   reconnectTimer: NodeJS.Timeout | null;
 *   reconnectAttempts: number;
 *   manualClose: boolean;
 * }>} */
const sessions = new Map();

function getAuthDir(accountId) {
  return path.join(WA_AUTH_DIR, `acc_${accountId}`);
}

function getOrCreateSession(accountId, meta = {}) {
  let s = sessions.get(accountId);
  if (!s) {
    s = {
      id: accountId,
      label: String(meta.label || meta.phone_number || `WA #${accountId}`),
      sock: null,
      status: 'NEW',
      qrBase64: null,
      phoneNumber: meta.phone_number ? String(meta.phone_number) : null,
      lastError: null,
      updatedAt: Date.now(),
      startPromise: null,
      reconnectTimer: null,
      reconnectAttempts: 0,
      manualClose: false,
    };
    sessions.set(accountId, s);
  } else {
    if (meta.label) s.label = String(meta.label);
    if (meta.phone_number && !s.phoneNumber) s.phoneNumber = String(meta.phone_number);
  }
  return s;
}

function closeSessionSocket(s, manual = true) {
  s.manualClose = manual;
  if (s.reconnectTimer) {
    clearTimeout(s.reconnectTimer);
    s.reconnectTimer = null;
  }
  if (s.sock) {
    try {
      s.sock.ev.removeAllListeners('connection.update');
      s.sock.ev.removeAllListeners('creds.update');
      s.sock.end(undefined);
    } catch {
      // ignore socket cleanup errors
    }
    s.sock = null;
  }
}

async function startSocket(accountId) {
  const s = getOrCreateSession(accountId);
  if (s.status === 'CONNECTED' && s.sock) {
    return s;
  }
  if (s.startPromise) {
    await s.startPromise;
    return s;
  }

  s.startPromise = (async () => {
    closeSessionSocket(s, false);
    s.manualClose = false;
    s.status = 'NEW';
    s.lastError = null;
    s.updatedAt = Date.now();

    const authDir = getAuthDir(accountId);
    fs.mkdirSync(authDir, { recursive: true });

    const { state, saveCreds } = await useMultiFileAuthState(authDir);
    const version = await getWaProtocolVersion();

    const sock = makeWASocket({
      version,
      auth: state,
      logger: silentLogger,
      browser: Browsers.ubuntu('Chrome'),
      printQRInTerminal: false,
      markOnlineOnConnect: false,
      syncFullHistory: false,
      connectTimeoutMs: 25_000,
    });

    s.sock = sock;
    sock.ev.on('creds.update', () => {
      saveCreds().catch(() => {});
    });

    sock.ev.on('connection.update', async (update) => {
      if (s.sock !== sock) return;

      if (update.qr) {
        try {
          const dataUrl = await QRCode.toDataURL(update.qr, {
            width: 320,
            margin: 2,
            color: { dark: '#0f172a', light: '#ffffff' },
          });
          s.qrBase64 = dataUrl;
          s.status = 'QR_READY';
          s.lastError = null;
          s.updatedAt = Date.now();
        } catch (err) {
          s.status = 'ERROR';
          s.lastError = err instanceof Error ? err.message : 'Gagal membuat gambar QR.';
          s.updatedAt = Date.now();
        }
      }

      if (update.connection === 'open') {
        const linkedPhone = extractPhoneFromWaJid(sock.user?.id);
        s.status = 'CONNECTED';
        s.qrBase64 = null;
        if (linkedPhone) s.phoneNumber = linkedPhone;
        s.lastError = null;
        s.reconnectAttempts = 0;
        s.updatedAt = Date.now();
        console.log(`[WA-Sidecar] Akun #${accountId} CONNECTED (${linkedPhone ?? '-'})`);
      }

      if (update.connection === 'close') {
        const rawErr = update.lastDisconnect?.error;
        const statusCode = rawErr?.output?.statusCode;
        s.sock = null;

        if (s.manualClose) return;

        if (statusCode === DisconnectReason.loggedOut || statusCode === DisconnectReason.badSession) {
          s.status = 'DISCONNECTED';
          s.qrBase64 = null;
          s.lastError =
            statusCode === DisconnectReason.loggedOut
              ? 'Sesi WhatsApp logout. Silakan scan ulang QR.'
              : 'Sesi WhatsApp kedaluwarsa. Silakan scan ulang QR.';
          s.updatedAt = Date.now();
          try {
            fs.rmSync(authDir, { recursive: true, force: true });
          } catch {
            // ignore
          }
          return;
        }

        const shouldAutoRestart =
          statusCode === DisconnectReason.restartRequired ||
          statusCode === DisconnectReason.connectionLost ||
          statusCode === DisconnectReason.connectionClosed ||
          statusCode === DisconnectReason.timedOut ||
          s.reconnectAttempts < 4;

        if (shouldAutoRestart && s.reconnectAttempts < 6) {
          s.reconnectAttempts += 1;
          const delayMs = statusCode === DisconnectReason.restartRequired ? 400 : 2000;
          s.status = statusCode === DisconnectReason.restartRequired ? 'NEW' : s.status;
          s.lastError = null;
          s.updatedAt = Date.now();
          if (s.reconnectTimer) clearTimeout(s.reconnectTimer);
          s.reconnectTimer = setTimeout(() => {
            s.reconnectTimer = null;
            void startSocket(accountId).catch(() => {});
          }, delayMs);
          return;
        }

        s.status = 'ERROR';
        s.lastError = rawErr?.message || `Koneksi WhatsApp Web terputus (kode ${statusCode ?? '-'}).`;
        s.updatedAt = Date.now();
      }
    });
  })().finally(() => {
    s.startPromise = null;
  });

  await s.startPromise;
  return s;
}

async function waitForQrOrConnected(s, maxWaitMs = 6000) {
  const deadline = Date.now() + maxWaitMs;
  while (Date.now() < deadline) {
    if (
      s.status === 'QR_READY' ||
      s.status === 'CONNECTED' ||
      s.status === 'ERROR' ||
      s.status === 'DISCONNECTED'
    ) {
      return;
    }
    await new Promise((r) => setTimeout(r, 200));
  }
}

function serializeAccount(s) {
  return {
    id: s.id,
    label: s.label,
    status: s.status,
    qr_base64: s.qrBase64,
    phone_number: s.phoneNumber,
    last_error: s.lastError,
    updated_at: new Date(s.updatedAt).toISOString(),
  };
}

function readJsonBody(req) {
  return new Promise((resolve, reject) => {
    let total = 0;
    const chunks = [];
    req.on('data', (chunk) => {
      total += chunk.length;
      if (total > 2 * 1024 * 1024) {
        reject(new Error('Body terlalu besar'));
        req.destroy();
        return;
      }
      chunks.push(chunk);
    });
    req.on('end', () => {
      const raw = Buffer.concat(chunks).toString('utf8').trim();
      if (!raw) {
        resolve({});
        return;
      }
      try {
        resolve(JSON.parse(raw));
      } catch {
        reject(new Error('JSON tidak valid'));
      }
    });
    req.on('error', reject);
  });
}

function sendJson(res, status, payload) {
  const body = JSON.stringify(payload);
  res.writeHead(status, {
    'Content-Type': 'application/json; charset=utf-8',
    'Content-Length': Buffer.byteLength(body),
  });
  res.end(body);
}

function verifyInternalToken(req) {
  const expected = loadInternalToken();
  if (!expected) return true;
  const provided = String(req.headers['x-internal-token'] || '').trim();
  if (!provided || provided.length !== expected.length) return false;
  return crypto.timingSafeEqual(Buffer.from(provided), Buffer.from(expected));
}

function allocateNextId() {
  let maxId = 0;
  for (const id of sessions.keys()) {
    if (id > maxId) maxId = id;
  }
  try {
    for (const entry of fs.readdirSync(WA_AUTH_DIR)) {
      const m = /^acc_(\d+)$/.exec(entry);
      if (m) {
        const id = Number(m[1]);
        if (id > maxId) maxId = id;
      }
    }
  } catch {
    // ignore
  }
  return maxId + 1;
}

const server = http.createServer(async (req, res) => {
  const url = new URL(req.url || '/', `http://127.0.0.1:${PORT}`);
  const pathname = url.pathname;
  const method = (req.method || 'GET').toUpperCase();

  if (method === 'GET' && pathname === '/health') {
    let activeBrowsers = 0;
    let connected = 0;
    for (const s of sessions.values()) {
      if (s.sock && (s.status === 'CONNECTED' || s.status === 'QR_READY' || s.status === 'NEW')) {
        activeBrowsers += 1;
      }
      if (s.status === 'CONNECTED') {
        connected += 1;
      }
    }
    sendJson(res, 200, {
      ok: true,
      online: true,
      active_browsers: activeBrowsers,
      max_chrome: 3,
      accounts_total: sessions.size,
      accounts_connected: connected,
      chromium_bin: 'node-baileys-sidecar',
      xvfb_available: false,
    });
    return;
  }

  if (!verifyInternalToken(req)) {
    sendJson(res, 401, { ok: false, error: 'Token internal tidak valid.' });
    return;
  }

  try {
    if (method === 'POST' && pathname === '/accounts') {
      const body = await readJsonBody(req);
      const requestedId = Number(body.id);
      const id = Number.isInteger(requestedId) && requestedId > 0 ? requestedId : allocateNextId();
      const s = getOrCreateSession(id, body);
      sendJson(res, 200, { ok: true, ...serializeAccount(s) });
      return;
    }

    const accountMatch = /^\/accounts\/(\d+)(?:\/(pair|qr|reconnect|pause|resume))?$/.exec(pathname);
    if (accountMatch) {
      const id = Number(accountMatch[1]);
      const action = accountMatch[2] || '';

      if (method === 'GET' && action === '') {
        let s = sessions.get(id);
        if (!s && fs.existsSync(getAuthDir(id))) {
          s = getOrCreateSession(id);
        }
        if (!s) {
          sendJson(res, 404, { ok: false, error: 'Akun gateway tidak ditemukan.' });
          return;
        }
        sendJson(res, 200, { ok: true, account: serializeAccount(s) });
        return;
      }

      if (method === 'DELETE' && action === '') {
        const s = sessions.get(id);
        if (s) {
          closeSessionSocket(s, true);
          sessions.delete(id);
        }
        try {
          fs.rmSync(getAuthDir(id), { recursive: true, force: true });
        } catch {
          // ignore
        }
        sendJson(res, 200, { ok: true, deleted_id: id });
        return;
      }

      if (method === 'POST' && action === 'pair') {
        const s = getOrCreateSession(id);
        if (s.status !== 'CONNECTED' || !s.sock) {
          if (!(s.status === 'QR_READY' && s.qrBase64 && s.sock)) {
            try {
              await startSocket(id);
              await waitForQrOrConnected(s, 6500);
            } catch (err) {
              s.status = 'ERROR';
              s.lastError = err instanceof Error ? err.message : 'Gagal memulai sesi WhatsApp Web.';
            }
          }
        }
        sendJson(res, 200, { ok: s.status !== 'ERROR', ...serializeAccount(s) });
        return;
      }

      if (method === 'GET' && action === 'qr') {
        const s = getOrCreateSession(id);
        if (!s.sock && !s.startPromise && !s.reconnectTimer && s.status !== 'PAUSED') {
          if (s.status === 'NEW' || s.status === 'DISCONNECTED' || s.status === 'ERROR') {
            try {
              await startSocket(id);
              await waitForQrOrConnected(s, 4500);
            } catch (err) {
              s.status = 'ERROR';
              s.lastError = err instanceof Error ? err.message : 'Gagal menyiapkan QR WhatsApp Web.';
            }
          }
        }
        sendJson(res, 200, { ok: s.status !== 'ERROR', ...serializeAccount(s) });
        return;
      }

      if (method === 'POST' && action === 'reconnect') {
        const s = getOrCreateSession(id);
        closeSessionSocket(s, true);
        s.reconnectAttempts = 0;
        s.qrBase64 = null;
        s.lastError = null;
        s.status = 'NEW';
        try {
          await startSocket(id);
          await waitForQrOrConnected(s, 6500);
        } catch (err) {
          s.status = 'ERROR';
          s.lastError = err instanceof Error ? err.message : 'Gagal reconnect WhatsApp Web.';
        }
        sendJson(res, 200, { ok: s.status !== 'ERROR', ...serializeAccount(s) });
        return;
      }

      if (method === 'POST' && action === 'pause') {
        const s = getOrCreateSession(id);
        closeSessionSocket(s, true);
        s.status = 'PAUSED';
        s.qrBase64 = null;
        sendJson(res, 200, { ok: true, ...serializeAccount(s) });
        return;
      }

      if (method === 'POST' && action === 'resume') {
        const s = getOrCreateSession(id);
        s.lastError = null;
        if (s.status === 'PAUSED') {
          s.status = 'NEW';
        }
        if (fs.existsSync(path.join(getAuthDir(id), 'creds.json'))) {
          void startSocket(id).catch(() => {});
        }
        sendJson(res, 200, { ok: true, ...serializeAccount(s) });
        return;
      }
    }

    if (method === 'POST' && pathname === '/send') {
      const body = await readJsonBody(req);
      const accountId = Number(body.account_id);
      const cleanTo = cleanPhoneDigits(body.to);
      const message = String(body.message || '').trim();

      if (!Number.isInteger(accountId) || accountId <= 0 || cleanTo.length < 9 || !message) {
        sendJson(res, 422, { ok: false, error: 'Parameter pengiriman WA tidak valid.' });
        return;
      }

      const s = getOrCreateSession(accountId);
      const credsPath = path.join(getAuthDir(accountId), 'creds.json');
      if ((!s.sock || s.status !== 'CONNECTED') && fs.existsSync(credsPath)) {
        try {
          await startSocket(accountId);
          const deadline = Date.now() + 15_000;
          while (
            Date.now() < deadline &&
            s.status !== 'CONNECTED' &&
            s.status !== 'ERROR' &&
            s.status !== 'DISCONNECTED'
          ) {
            await new Promise((r) => setTimeout(r, 250));
          }
        } catch {
          // handled below
        }
      }

      if (!s.sock || s.status !== 'CONNECTED') {
        sendJson(res, 503, {
          ok: false,
          error: s.lastError || 'Sesi WhatsApp Web belum terhubung (silakan scan QR).',
        });
        return;
      }

      const jid = `${cleanTo}@s.whatsapp.net`;
      if (typeof s.sock.onWhatsApp === 'function') {
        const checks = await s.sock.onWhatsApp(jid).catch(() => null);
        if (Array.isArray(checks) && checks.length > 0 && checks[0] && checks[0].exists === false) {
          sendJson(res, 422, {
            ok: false,
            error: `Nomor tujuan ${cleanTo} tidak terdaftar di WhatsApp.`,
          });
          return;
        }
      }

      await s.sock.sendMessage(jid, { text: message });
      sendJson(res, 200, { ok: true });
      return;
    }

    sendJson(res, 404, { ok: false, error: 'Endpoint WA Sidecar tidak ditemukan.' });
  } catch (err) {
    sendJson(res, 500, {
      ok: false,
      error: err instanceof Error ? err.message : 'Internal error pada WA Sidecar.',
    });
  }
});

function bootstrapSavedSessions() {
  try {
    for (const entry of fs.readdirSync(WA_AUTH_DIR)) {
      const m = /^acc_(\d+)$/.exec(entry);
      if (!m) continue;
      const id = Number(m[1]);
      const credsPath = path.join(getAuthDir(id), 'creds.json');
      if (fs.existsSync(credsPath)) {
        getOrCreateSession(id);
        void startSocket(id).catch(() => {});
      }
    }
  } catch {
    // ignore bootstrap error
  }
}

server.listen(PORT, HOST, () => {
  console.log(`[WA-Sidecar] Baileys HTTP sidecar aktif di http://${HOST}:${PORT} (auth=${WA_AUTH_DIR})`);
  bootstrapSavedSessions();
});

for (const sig of ['SIGINT', 'SIGTERM']) {
  process.on(sig, () => {
    for (const s of sessions.values()) {
      closeSessionSocket(s, true);
    }
    server.close(() => process.exit(0));
  });
}
