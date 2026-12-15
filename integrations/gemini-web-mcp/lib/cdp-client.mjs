import { execSync } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { existsSync, mkdirSync, readFileSync, renameSync, unlinkSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const PACKAGE_ROOT = join(__dirname, '..');
const DEFAULT_TIMEOUT_MS = 15_000;

function candidateIpcDirs() {
  const dirs = [];
  const add = p => { if (p && !dirs.includes(p)) dirs.push(p); };
  add(join(PACKAGE_ROOT, 'ipc'));
  if (process.env.GEMINI_CDP_IPC_DIR?.trim()) add(process.env.GEMINI_CDP_IPC_DIR.trim());
  return dirs;
}

function sleep(ms) {
  return new Promise(r => setTimeout(r, ms));
}

export function detectWslHostIp() {
  if (process.platform !== 'linux') return null;
  try {
    const out = execSync('ip route', { encoding: 'utf8', timeout: 1500 });
    const match = out.match(/default\s+via\s+(\d+\.\d+\.\d+\.\d+)/);
    if (match?.[1]) return match[1];
  } catch {}
  return null;
}

export function buildCandidateCdpUrls(explicitUrl = '') {
  const candidates = [];
  const pushUnique = raw => {
    const cleaned = String(raw || '').trim().replace(/\/+$/, '');
    if (cleaned && !candidates.includes(cleaned)) candidates.push(cleaned);
  };

  if (explicitUrl) pushUnique(explicitUrl);
  if (process.env.GEMINI_CDP_URL) pushUnique(process.env.GEMINI_CDP_URL);

  pushUnique('http://127.0.0.1:9222');
  pushUnique('http://127.0.0.1:9223');

  if (process.platform === 'linux') {
    const wslHost = detectWslHostIp();
    if (wslHost) {
      pushUnique(`http://${wslHost}:9223`);
      pushUnique(`http://${wslHost}:9222`);
    }
  }
  return candidates;
}

export function isIpcUrl(baseUrl) {
  return typeof baseUrl === 'string' && baseUrl.startsWith('ipc://');
}

export function ipcDirFromUrl(baseUrl) {
  return baseUrl.slice('ipc://'.length);
}

export function rewriteWsUrl(wsUrl, baseHttpUrl) {
  if (!wsUrl) return wsUrl;
  try {
    const target = new URL(wsUrl);
    const base = new URL(baseHttpUrl);
    target.protocol = base.protocol === 'https:' ? 'wss:' : 'ws:';
    target.hostname = base.hostname;
    target.port = base.port || (base.protocol === 'https:' ? '443' : '80');
    return target.toString();
  } catch {
    return wsUrl;
  }
}

function extractWsPath(wsUrl) {
  try {
    const parsed = new URL(wsUrl);
    return parsed.pathname + parsed.search;
  } catch {
    return wsUrl;
  }
}

async function ipcRpc(ipcDir, payload, timeoutMs = 15_000) {
  const reqDir = join(ipcDir, 'requests');
  const resDir = join(ipcDir, 'responses');
  mkdirSync(reqDir, { recursive: true });
  mkdirSync(resDir, { recursive: true });

  const reqId = `r_${Date.now()}_${randomBytes(5).toString('hex')}`;
  const tmpReq = join(reqDir, `${reqId}.json.tmp`);
  const finalReq = join(reqDir, `${reqId}.json`);
  const resFile = join(resDir, `${reqId}.json`);

  writeFileSync(tmpReq, JSON.stringify(payload), 'utf8');
  renameSync(tmpReq, finalReq);

  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (existsSync(resFile)) {
      let raw;
      try {
        raw = readFileSync(resFile, 'utf8');
        try { unlinkSync(resFile); } catch {}
      } catch {
        await sleep(30);
        continue;
      }
      const parsed = JSON.parse(raw);
      if (!parsed.ok) {
        throw new Error(parsed.error || 'IPC relay request failed');
      }
      return parsed.data;
    }
    await sleep(40);
  }
  try { unlinkSync(finalReq); } catch {}
  throw new Error(`IPC relay timed out after ${timeoutMs}ms (op=${payload.op})`);
}

async function fetchJsonWithTimeout(url, options = {}, timeoutMs = 1500) {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), timeoutMs);
  try {
    const res = await fetch(url, { ...options, signal: controller.signal });
    const text = await res.text();
    if (!res.ok) {
      throw new Error(`HTTP ${res.status} ${res.statusText}: ${text.slice(0, 200)}`);
    }
    return text ? JSON.parse(text) : null;
  } finally {
    clearTimeout(timer);
  }
}

export async function discoverCdpEndpoint(explicitUrl = '') {
  const attempts = [];

  if (isIpcUrl(explicitUrl)) {
    const dir = ipcDirFromUrl(explicitUrl);
    try {
      const res = await ipcRpc(dir, { op: 'http', method: 'GET', path: '/json/version' }, 4000);
      if (res?.ok && res.json && (res.json.Browser || res.json.webSocketDebuggerUrl)) {
        return { ok: true, baseUrl: explicitUrl, version: res.json, attempts };
      }
      attempts.push({ url: explicitUrl, error: res?.text || 'Unexpected IPC /json/version response' });
    } catch (err) {
      attempts.push({ url: explicitUrl, error: err?.message || String(err) });
    }
    return { ok: false, baseUrl: null, version: null, attempts };
  }

  const candidates = buildCandidateCdpUrls(explicitUrl);
  for (const baseUrl of candidates) {
    try {
      const version = await fetchJsonWithTimeout(`${baseUrl}/json/version`, {}, 1200);
      if (version && (version.Browser || version.webSocketDebuggerUrl)) {
        return { ok: true, baseUrl, version, attempts };
      }
      attempts.push({ url: baseUrl, error: 'Unexpected /json/version payload' });
    } catch (err) {
      attempts.push({ url: baseUrl, error: err?.name === 'AbortError' ? 'Timeout (1.2s)' : (err?.message || String(err)) });
    }
  }

  // Fallback: firewall-immune WSL2 <-> Windows shared IPC bridge
  if (!explicitUrl) {
    for (const ipcDir of candidateIpcDirs()) {
      const hbFile = join(ipcDir, 'heartbeat.json');
      if (!existsSync(hbFile)) {
        attempts.push({ url: `ipc://${ipcDir}`, error: 'IPC heartbeat not found' });
        continue;
      }
      try {
        const hb = JSON.parse(readFileSync(hbFile, 'utf8'));
        const ageMs = Date.now() - Number(hb.updatedAt || 0);
        if (ageMs < 30_000) {
          const res = await ipcRpc(ipcDir, { op: 'http', method: 'GET', path: '/json/version' }, 4000);
          if (res?.ok && res.json && (res.json.Browser || res.json.webSocketDebuggerUrl)) {
            return {
              ok: true,
              baseUrl: `ipc://${ipcDir}`,
              version: res.json,
              attempts
            };
          }
          attempts.push({ url: `ipc://${ipcDir}`, error: res?.text || 'Chrome 127.0.0.1:9222 not responding via IPC' });
        } else {
          attempts.push({ url: `ipc://${ipcDir}`, error: `Stale relay heartbeat (${Math.round(ageMs / 1000)}s old)` });
        }
      } catch (err) {
        attempts.push({ url: `ipc://${ipcDir}`, error: err?.message || String(err) });
      }
    }
  }

  return { ok: false, baseUrl: null, version: null, attempts };
}

export async function listTargets(baseUrl) {
  if (isIpcUrl(baseUrl)) {
    const res = await ipcRpc(ipcDirFromUrl(baseUrl), { op: 'http', method: 'GET', path: '/json/list' }, 6000);
    return Array.isArray(res?.json) ? res.json : [];
  }
  const list = await fetchJsonWithTimeout(`${baseUrl}/json/list`, {}, 5000);
  return Array.isArray(list) ? list : [];
}

export async function createTab(baseUrl, url = 'https://gemini.google.com/app') {
  const encoded = encodeURIComponent(url);
  if (isIpcUrl(baseUrl)) {
    const dir = ipcDirFromUrl(baseUrl);
    let res = await ipcRpc(dir, { op: 'http', method: 'PUT', path: `/json/new?${encoded}` }, 8000);
    if (!res?.ok) {
      res = await ipcRpc(dir, { op: 'http', method: 'GET', path: `/json/new?${encoded}` }, 8000);
    }
    if (!res?.ok || !res.json) throw new Error(`IPC createTab failed: ${res?.text || res?.status}`);
    return res.json;
  }
  try {
    return await fetchJsonWithTimeout(`${baseUrl}/json/new?${encoded}`, { method: 'PUT' }, 8000);
  } catch {
    return await fetchJsonWithTimeout(`${baseUrl}/json/new?${encoded}`, { method: 'GET' }, 8000);
  }
}

export async function activateTab(baseUrl, targetId) {
  try {
    if (isIpcUrl(baseUrl)) {
      await ipcRpc(ipcDirFromUrl(baseUrl), { op: 'http', method: 'GET', path: `/json/activate/${encodeURIComponent(targetId)}` }, 4000);
      return;
    }
    await fetchJsonWithTimeout(`${baseUrl}/json/activate/${encodeURIComponent(targetId)}`, {}, 3000);
  } catch {}
}

export async function closeTab(baseUrl, targetId) {
  if (isIpcUrl(baseUrl)) {
    const res = await ipcRpc(ipcDirFromUrl(baseUrl), { op: 'http', method: 'GET', path: `/json/close/${encodeURIComponent(targetId)}` }, 5000);
    return Boolean(res?.ok);
  }
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), 4000);
  try {
    const res = await fetch(`${baseUrl}/json/close/${encodeURIComponent(targetId)}`, { signal: controller.signal });
    return res.ok;
  } finally {
    clearTimeout(timer);
  }
}

export class CdpSession {
  constructor(wsUrl, timeoutMs = DEFAULT_TIMEOUT_MS) {
    this.wsUrl = wsUrl;
    this.timeoutMs = timeoutMs;
    this.ws = null;
    this.nextId = 1;
    this.pending = new Map();
    this.closed = false;
  }

  async connect() {
    if (typeof WebSocket !== 'function') {
      throw new Error('Global WebSocket is unavailable; requires Node.js 22+');
    }
    return await new Promise((resolve, reject) => {
      const ws = new WebSocket(this.wsUrl);
      this.ws = ws;
      const timer = setTimeout(() => {
        try { ws.close(); } catch {}
        reject(new Error(`CDP WebSocket connect timeout: ${this.wsUrl}`));
      }, this.timeoutMs);

      const onOpen = () => {
        clearTimeout(timer);
        ws.removeEventListener('error', onEarlyError);
        resolve(this);
      };
      const onEarlyError = ev => {
        clearTimeout(timer);
        reject(new Error(`CDP WebSocket connection failed (${this.wsUrl}): ${ev?.message || 'error'}`));
      };

      ws.addEventListener('open', onOpen, { once: true });
      ws.addEventListener('error', onEarlyError, { once: true });

      ws.addEventListener('message', ev => {
        let msg;
        try {
          msg = JSON.parse(typeof ev.data === 'string' ? ev.data : String(ev.data));
        } catch {
          return;
        }
        if (typeof msg.id === 'number' && this.pending.has(msg.id)) {
          const entry = this.pending.get(msg.id);
          this.pending.delete(msg.id);
          clearTimeout(entry.timer);
          if (msg.error) {
            entry.reject(new Error(`CDP ${entry.method} error (${msg.error.code}): ${msg.error.message}`));
          } else {
            entry.resolve(msg.result);
          }
        }
      });

      ws.addEventListener('close', () => {
        this.closed = true;
        for (const [, entry] of this.pending) {
          clearTimeout(entry.timer);
          entry.reject(new Error('CDP WebSocket closed before response'));
        }
        this.pending.clear();
      });
    });
  }

  send(method, params = {}, timeoutMs = this.timeoutMs) {
    if (!this.ws || this.closed || this.ws.readyState !== WebSocket.OPEN) {
      return Promise.reject(new Error(`CDP WebSocket is not open (method=${method})`));
    }
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        reject(new Error(`CDP ${method} timed out after ${timeoutMs}ms`));
      }, timeoutMs);
      this.pending.set(id, { resolve, reject, timer, method });
      try {
        this.ws.send(JSON.stringify({ id, method, params }));
      } catch (err) {
        clearTimeout(timer);
        this.pending.delete(id);
        reject(err);
      }
    });
  }

  async evaluate(expression, { awaitPromise = true, returnByValue = true, timeoutMs = this.timeoutMs } = {}) {
    const res = await this.send('Runtime.evaluate', {
      expression,
      awaitPromise,
      returnByValue
    }, timeoutMs);
    if (res?.exceptionDetails) {
      const detail = res.exceptionDetails.exception?.description || res.exceptionDetails.text || 'JS evaluation exception';
      throw new Error(`Page JS error: ${detail}`);
    }
    return res?.result?.value;
  }

  async close() {
    this.closed = true;
    for (const [, entry] of this.pending) {
      clearTimeout(entry.timer);
      entry.reject(new Error('CDP session closed'));
    }
    this.pending.clear();
    if (this.ws) {
      try { this.ws.close(); } catch {}
      this.ws = null;
    }
  }
}

class IpcCdpSession {
  constructor(ipcDir, wsPath, timeoutMs = DEFAULT_TIMEOUT_MS) {
    this.ipcDir = ipcDir;
    this.wsPath = wsPath;
    this.timeoutMs = timeoutMs;
    this.wsId = null;
  }

  async connect() {
    const res = await ipcRpc(this.ipcDir, { op: 'cdp_open', wsPath: this.wsPath, timeoutMs: this.timeoutMs }, this.timeoutMs);
    this.wsId = res.wsId;
    return this;
  }

  async send(method, params = {}, timeoutMs = this.timeoutMs) {
    if (!this.wsId) throw new Error('IPC CDP session not connected');
    return await ipcRpc(this.ipcDir, { op: 'cdp_send', wsId: this.wsId, method, params, timeoutMs }, timeoutMs + 2000);
  }

  async evaluate(expression, { awaitPromise = true, returnByValue = true, timeoutMs = this.timeoutMs } = {}) {
    const res = await this.send('Runtime.evaluate', {
      expression,
      awaitPromise,
      returnByValue
    }, timeoutMs);
    if (res?.exceptionDetails) {
      const detail = res.exceptionDetails.exception?.description || res.exceptionDetails.text || 'JS evaluation exception';
      throw new Error(`Page JS error: ${detail}`);
    }
    return res?.result?.value;
  }

  async close() {
    if (!this.wsId) return;
    const id = this.wsId;
    this.wsId = null;
    try {
      await ipcRpc(this.ipcDir, { op: 'cdp_close', wsId: id }, 4000);
    } catch {}
  }
}

export async function withCdpPage(baseUrl, target, fn) {
  if (!target?.webSocketDebuggerUrl) {
    throw new Error(`Target ${target?.id} has no webSocketDebuggerUrl (is another DevTools attached?)`);
  }
  const session = isIpcUrl(baseUrl)
    ? new IpcCdpSession(ipcDirFromUrl(baseUrl), extractWsPath(target.webSocketDebuggerUrl))
    : new CdpSession(rewriteWsUrl(target.webSocketDebuggerUrl, baseUrl));

  await session.connect();
  try {
    await session.send('Runtime.enable');
    await session.send('Page.enable');
    return await fn(session);
  } finally {
    await session.close();
  }
}
