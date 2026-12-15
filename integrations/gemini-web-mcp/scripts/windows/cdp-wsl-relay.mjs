import { createHash, randomBytes } from 'node:crypto';
import { existsSync, mkdirSync, readdirSync, readFileSync, renameSync, unlinkSync, writeFileSync } from 'node:fs';
import http from 'node:http';
import net from 'node:net';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = join(__dirname, '..', '..');
const LISTEN_HOST = process.env.CDP_RELAY_HOST || '0.0.0.0';
const LISTEN_PORT = Number(process.env.CDP_RELAY_PORT || 9223);
const TARGET_HOST = process.env.CDP_TARGET_HOST || '127.0.0.1';
const TARGET_PORT = Number(process.env.CDP_TARGET_PORT || 9222);
const PID_FILE = process.env.CDP_PID_FILE || join(REPO_ROOT, 'relay.pid');

const IPC_DIR = process.env.CDP_IPC_DIR || join(REPO_ROOT, 'ipc');
const IPC_REQ_DIR = join(IPC_DIR, 'requests');
const IPC_RES_DIR = join(IPC_DIR, 'responses');
const IPC_HEARTBEAT = join(IPC_DIR, 'heartbeat.json');

mkdirSync(IPC_REQ_DIR, { recursive: true });
mkdirSync(IPC_RES_DIR, { recursive: true });

function isAllowedRemoteAddress(addr = '') {
  const ip = String(addr).replace(/^::ffff:/, '');
  if (ip === '127.0.0.1' || ip === '::1') return true;
  const parts = ip.split('.').map(Number);
  if (parts.length === 4 && parts[0] === 172 && parts[1] >= 16 && parts[1] <= 31) {
    return true;
  }
  return false;
}

// Minimal zero-dependency RFC6455 client for local Chrome CDP (works on Node 16-24)
class LocalCdpWs {
  constructor(wsPath) {
    this.wsPath = wsPath;
    this.socket = null;
    this.buf = Buffer.alloc(0);
    this.handshakeDone = false;
    this.nextId = 1;
    this.pending = new Map();
    this.closed = false;
    this.lastUsed = Date.now();
  }

  connect(timeoutMs = 10_000) {
    return new Promise((resolve, reject) => {
      const key = randomBytes(16).toString('base64');
      const expectedAccept = createHash('sha1').update(`${key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11`).digest('base64');
      const sock = net.connect(TARGET_PORT, TARGET_HOST);
      this.socket = sock;

      const timer = setTimeout(() => {
        sock.destroy();
        reject(new Error(`Local CDP WS connect timeout: ${this.wsPath}`));
      }, timeoutMs);

      sock.once('connect', () => {
        const req = [
          `GET ${this.wsPath} HTTP/1.1`,
          `Host: ${TARGET_HOST}:${TARGET_PORT}`,
          'Upgrade: websocket',
          'Connection: Upgrade',
          `Sec-WebSocket-Key: ${key}`,
          'Sec-WebSocket-Version: 13',
          '',
          ''
        ].join('\r\n');
        sock.write(req);
      });

      sock.on('data', chunk => {
        this.buf = Buffer.concat([this.buf, chunk]);
        if (!this.handshakeDone) {
          const sep = this.buf.indexOf('\r\n\r\n');
          if (sep === -1) return;
          const headerText = this.buf.subarray(0, sep).toString('ascii');
          this.buf = this.buf.subarray(sep + 4);
          if (!headerText.includes('101') || !headerText.includes(expectedAccept)) {
            clearTimeout(timer);
            sock.destroy();
            reject(new Error(`CDP WS handshake rejected: ${headerText.split('\r\n')[0]}`));
            return;
          }
          this.handshakeDone = true;
          clearTimeout(timer);
          resolve(this);
        }
        this._drainFrames();
      });

      sock.on('error', err => {
        clearTimeout(timer);
        this._failAll(err);
        if (!this.handshakeDone) reject(err);
      });

      sock.on('close', () => {
        this.closed = true;
        this._failAll(new Error('Local CDP WS closed'));
      });
    });
  }

  _sendFrame(opcode, payloadBuf) {
    if (!this.socket || this.closed) throw new Error('Local CDP WS not open');
    const mask = randomBytes(4);
    const len = payloadBuf.length;
    let header;
    if (len < 126) {
      header = Buffer.alloc(6);
      header[0] = 0x80 | opcode;
      header[1] = 0x80 | len;
      mask.copy(header, 2);
    } else if (len < 65536) {
      header = Buffer.alloc(8);
      header[0] = 0x80 | opcode;
      header[1] = 0x80 | 126;
      header.writeUInt16BE(len, 2);
      mask.copy(header, 4);
    } else {
      header = Buffer.alloc(14);
      header[0] = 0x80 | opcode;
      header[1] = 0x80 | 127;
      header.writeBigUInt64BE(BigInt(len), 2);
      mask.copy(header, 10);
    }
    const masked = Buffer.alloc(len);
    for (let i = 0; i < len; i++) {
      masked[i] = payloadBuf[i] ^ mask[i % 4];
    }
    this.socket.write(Buffer.concat([header, masked]));
  }

  _drainFrames() {
    while (this.buf.length >= 2) {
      const b0 = this.buf[0];
      const b1 = this.buf[1];
      const opcode = b0 & 0x0f;
      const masked = (b1 & 0x80) !== 0;
      let len = b1 & 0x7f;
      let offset = 2;
      if (len === 126) {
        if (this.buf.length < 4) return;
        len = this.buf.readUInt16BE(2);
        offset = 4;
      } else if (len === 127) {
        if (this.buf.length < 10) return;
        len = Number(this.buf.readBigUInt64BE(2));
        offset = 10;
      }
      const maskLen = masked ? 4 : 0;
      if (this.buf.length < offset + maskLen + len) return;
      const payload = Buffer.alloc(len);
      const dataStart = offset + maskLen;
      if (masked) {
        const m = this.buf.subarray(offset, offset + 4);
        for (let i = 0; i < len; i++) payload[i] = this.buf[dataStart + i] ^ m[i % 4];
      } else {
        this.buf.copy(payload, 0, dataStart, dataStart + len);
      }
      this.buf = this.buf.subarray(dataStart + len);

      if (opcode === 0x9) {
        // Ping -> Pong
        try { this._sendFrame(0xA, payload); } catch {}
      } else if (opcode === 0x8) {
        this.close();
        return;
      } else if (opcode === 0x1) {
        let msg;
        try { msg = JSON.parse(payload.toString('utf8')); } catch { continue; }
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
      }
    }
  }

  send(method, params = {}, timeoutMs = 20_000) {
    this.lastUsed = Date.now();
    if (!this.socket || this.closed) {
      return Promise.reject(new Error(`Local CDP WS closed (method=${method})`));
    }
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        reject(new Error(`CDP ${method} timed out after ${timeoutMs}ms`));
      }, timeoutMs);
      this.pending.set(id, { resolve, reject, timer, method });
      try {
        this._sendFrame(0x1, Buffer.from(JSON.stringify({ id, method, params }), 'utf8'));
      } catch (err) {
        clearTimeout(timer);
        this.pending.delete(id);
        reject(err);
      }
    });
  }

  _failAll(err) {
    for (const [, entry] of this.pending) {
      clearTimeout(entry.timer);
      entry.reject(err);
    }
    this.pending.clear();
  }

  close() {
    this.closed = true;
    this._failAll(new Error('Local CDP WS closed'));
    if (this.socket) {
      try { this.socket.destroy(); } catch {}
      this.socket = null;
    }
  }
}

function localCdpHttp(method, path) {
  return new Promise((resolve, reject) => {
    const req = http.request(
      {
        hostname: TARGET_HOST,
        port: TARGET_PORT,
        path,
        method: method || 'GET',
        headers: { host: `${TARGET_HOST}:${TARGET_PORT}` },
        timeout: 8000
      },
      res => {
        const chunks = [];
        res.on('data', c => chunks.push(c));
        res.on('end', () => {
          const text = Buffer.concat(chunks).toString('utf8');
          let json = null;
          try { json = text ? JSON.parse(text) : null; } catch {}
          resolve({ ok: (res.statusCode || 500) < 400, status: res.statusCode || 500, json, text });
        });
      }
    );
    req.on('timeout', () => {
      req.destroy(new Error('Local CDP HTTP timeout'));
    });
    req.on('error', reject);
    req.end();
  });
}

const ipcSessions = new Map();

function writeIpcResponse(reqId, payload) {
  const tmpPath = join(IPC_RES_DIR, `${reqId}.json.tmp`);
  const finalPath = join(IPC_RES_DIR, `${reqId}.json`);
  writeFileSync(tmpPath, JSON.stringify(payload), 'utf8');
  renameSync(tmpPath, finalPath);
}

async function handleIpcRequest(reqObj) {
  const { op } = reqObj;
  if (op === 'http') {
    const res = await localCdpHttp(reqObj.method || 'GET', reqObj.path || '/json/version');
    return { ok: true, data: res };
  }
  if (op === 'cdp_open') {
    const wsPath = String(reqObj.wsPath || '').trim();
    if (!wsPath.startsWith('/devtools/')) throw new Error(`Invalid wsPath: ${wsPath}`);
    const wsId = `ws_${randomBytes(6).toString('hex')}`;
    const conn = new LocalCdpWs(wsPath);
    await conn.connect(reqObj.timeoutMs || 10_000);
    ipcSessions.set(wsId, conn);
    return { ok: true, data: { wsId } };
  }
  if (op === 'cdp_send') {
    const conn = ipcSessions.get(reqObj.wsId);
    if (!conn || conn.closed) throw new Error(`Unknown or closed wsId: ${reqObj.wsId}`);
    const result = await conn.send(reqObj.method, reqObj.params || {}, reqObj.timeoutMs || 20_000);
    return { ok: true, data: result };
  }
  if (op === 'cdp_close') {
    const conn = ipcSessions.get(reqObj.wsId);
    if (conn) {
      conn.close();
      ipcSessions.delete(reqObj.wsId);
    }
    return { ok: true, data: { closed: true } };
  }
  throw new Error(`Unknown IPC op: ${op}`);
}

const inFlightReqs = new Set();
function pollIpcQueue() {
  let files;
  try {
    files = readdirSync(IPC_REQ_DIR).filter(f => f.endsWith('.json'));
  } catch {
    return;
  }
  for (const file of files) {
    if (inFlightReqs.has(file)) continue;
    inFlightReqs.add(file);
    const fullPath = join(IPC_REQ_DIR, file);
    const reqId = file.slice(0, -5);
    (async () => {
      try {
        const raw = readFileSync(fullPath, 'utf8');
        try { unlinkSync(fullPath); } catch {}
        const reqObj = JSON.parse(raw);
        const resp = await handleIpcRequest(reqObj);
        writeIpcResponse(reqId, resp);
      } catch (err) {
        try { unlinkSync(fullPath); } catch {}
        try {
          writeIpcResponse(reqId, { ok: false, error: err?.message || String(err) });
        } catch {}
      } finally {
        inFlightReqs.delete(file);
      }
    })();
  }
}

function writeHeartbeat() {
  try {
    const tmp = `${IPC_HEARTBEAT}.tmp`;
    writeFileSync(tmp, JSON.stringify({
      pid: process.pid,
      target: `http://${TARGET_HOST}:${TARGET_PORT}`,
      relayPort: LISTEN_PORT,
      updatedAt: Date.now()
    }), 'utf8');
    renameSync(tmp, IPC_HEARTBEAT);
  } catch {}
  // Evict idle IPC WebSocket sessions (>15m)
  const now = Date.now();
  for (const [wsId, conn] of ipcSessions) {
    if (conn.closed || now - conn.lastUsed > 15 * 60_000) {
      conn.close();
      ipcSessions.delete(wsId);
    }
  }
}

// HTTP + WebSocket TCP relay (works when WSL2 -> Windows TCP is allowed)
const server = http.createServer((clientReq, clientRes) => {
  const remoteIp = clientReq.socket.remoteAddress || '';
  if (!isAllowedRemoteAddress(remoteIp)) {
    clientRes.writeHead(403, { 'Content-Type': 'text/plain' });
    clientRes.end('Forbidden: only localhost and WSL2 subnet (172.16.0.0/12) are allowed.\n');
    return;
  }

  const incomingHost = clientReq.headers.host || `${TARGET_HOST}:${LISTEN_PORT}`;
  const fwdHeaders = { ...clientReq.headers, host: `${TARGET_HOST}:${TARGET_PORT}` };
  delete fwdHeaders.origin;

  const proxyReq = http.request(
    {
      hostname: TARGET_HOST,
      port: TARGET_PORT,
      path: clientReq.url,
      method: clientReq.method,
      headers: fwdHeaders
    },
    proxyRes => {
      const contentType = String(proxyRes.headers['content-type'] || '');
      const isJson = contentType.includes('application/json') || (clientReq.url || '').startsWith('/json');

      if (!isJson) {
        clientRes.writeHead(proxyRes.statusCode || 502, proxyRes.headers);
        proxyRes.pipe(clientRes);
        return;
      }

      const chunks = [];
      proxyRes.on('data', chunk => chunks.push(chunk));
      proxyRes.on('end', () => {
        const raw = Buffer.concat(chunks).toString('utf8');
        const rewritten = raw.replaceAll(`ws://${TARGET_HOST}:${TARGET_PORT}/`, `ws://${incomingHost}/`)
          .replaceAll(`ws://localhost:${TARGET_PORT}/`, `ws://${incomingHost}/`);
        const body = Buffer.from(rewritten, 'utf8');
        const headers = { ...proxyRes.headers };
        delete headers['content-length'];
        delete headers['transfer-encoding'];
        headers['content-length'] = String(body.length);
        clientRes.writeHead(proxyRes.statusCode || 200, headers);
        clientRes.end(body);
      });
    }
  );

  proxyReq.on('error', err => {
    if (!clientRes.headersSent) {
      clientRes.writeHead(502, { 'Content-Type': 'application/json' });
      clientRes.end(JSON.stringify({
        error: 'Chrome CDP upstream unreachable',
        target: `http://${TARGET_HOST}:${TARGET_PORT}`,
        detail: err.message
      }));
    }
  });

  clientReq.pipe(proxyReq);
});

server.on('upgrade', (req, clientSocket, head) => {
  const remoteIp = clientSocket.remoteAddress || '';
  if (!isAllowedRemoteAddress(remoteIp)) {
    clientSocket.write('HTTP/1.1 403 Forbidden\r\nConnection: close\r\n\r\n');
    clientSocket.destroy();
    return;
  }

  const upstream = net.connect(TARGET_PORT, TARGET_HOST, () => {
    const lines = [`${req.method} ${req.url} HTTP/1.1`];
    for (let i = 0; i < req.rawHeaders.length; i += 2) {
      const k = req.rawHeaders[i];
      const v = req.rawHeaders[i + 1];
      const lower = k.toLowerCase();
      if (lower === 'host') {
        lines.push(`Host: ${TARGET_HOST}:${TARGET_PORT}`);
      } else if (lower === 'origin') {
        continue;
      } else {
        lines.push(`${k}: ${v}`);
      }
    }
    lines.push('', '');
    upstream.write(lines.join('\r\n'));
    if (head && head.length) upstream.write(head);

    upstream.pipe(clientSocket);
    clientSocket.pipe(upstream);
  });

  upstream.on('error', () => {
    try {
      clientSocket.write('HTTP/1.1 502 Bad Gateway\r\nConnection: close\r\n\r\n');
    } catch {}
    clientSocket.destroy();
  });

  clientSocket.on('error', () => upstream.destroy());
});

server.on('error', err => {
  if (err?.code === 'EADDRINUSE') {
    console.error(`[cdp-wsl-relay] TCP port ${LISTEN_PORT} already in use; continuing with IPC-only mode (${IPC_DIR}).`);
    return;
  }
  console.error(`[cdp-wsl-relay] HTTP server error: ${err?.message || err}`);
});

function startIpcLoop() {
  if (process.env.CDP_SKIP_PID_FILE !== '1') {
    try { writeFileSync(PID_FILE, `${process.pid}\n`, 'utf8'); } catch {}
  }
  writeHeartbeat();
  setInterval(pollIpcQueue, 80);
  setInterval(writeHeartbeat, 2500);
}

startIpcLoop();
server.listen(LISTEN_PORT, LISTEN_HOST, () => {
  console.log(`[cdp-wsl-relay] listening on ${LISTEN_HOST}:${LISTEN_PORT} + IPC (${IPC_DIR}) -> ${TARGET_HOST}:${TARGET_PORT} (pid=${process.pid})`);
});

function cleanup() {
  for (const [, conn] of ipcSessions) conn.close();
  ipcSessions.clear();
  try { unlinkSync(PID_FILE); } catch {}
  try { if (existsSync(IPC_HEARTBEAT)) unlinkSync(IPC_HEARTBEAT); } catch {}
  process.exit(0);
}
process.once('SIGINT', cleanup);
process.once('SIGTERM', cleanup);
