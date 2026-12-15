import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import { mkdtempSync, rmSync } from 'node:fs';
import http from 'node:http';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createGeminiWebMcpServer } from '../lib/mcp-server.mjs';
import { END_SENTINEL, stripEndSentinel } from '../lib/gemini-dom.mjs';

const __dirname = dirname(fileURLToPath(import.meta.url));
const PKG_ROOT = join(__dirname, '..');

function encodeWsText(text) {
  const p = Buffer.from(text, 'utf8');
  if (p.length < 126) return Buffer.concat([Buffer.from([0x81, p.length]), p]);
  const h = Buffer.alloc(4);
  h[0] = 0x81; h[1] = 126; h.writeUInt16BE(p.length, 2);
  return Buffer.concat([h, p]);
}

function decodeWsFrames(buf) {
  const messages = [];
  let off = 0;
  while (off + 2 <= buf.length) {
    const op = buf[off] & 0x0f;
    const masked = (buf[off + 1] & 0x80) !== 0;
    let len = buf[off + 1] & 0x7f;
    let hdr = 2;
    if (len === 126) {
      if (off + 4 > buf.length) break;
      len = buf.readUInt16BE(off + 2);
      hdr = 4;
    }
    const mLen = masked ? 4 : 0;
    if (off + hdr + mLen + len > buf.length) break;
    const p = Buffer.alloc(len);
    for (let i = 0; i < len; i++) {
      p[i] = masked ? (buf[off + hdr + mLen + i] ^ buf[off + hdr + (i % 4)]) : buf[off + hdr + i];
    }
    off += hdr + mLen + len;
    if (op === 1) messages.push(p.toString('utf8'));
  }
  return { messages, remaining: buf.subarray(off) };
}

function startMockCdpServer() {
  let stateMode = 'logged_in';
  let responseCount = 0;
  let pollTicks = 0;
  const openSockets = new Set();

  const server = http.createServer((req, res) => {
    const port = server.address().port;
    const tab = {
      id: 'TAB_1',
      type: 'page',
      title: 'Google Gemini',
      url: 'https://gemini.google.com/app',
      webSocketDebuggerUrl: `ws://127.0.0.1:${port}/devtools/page/TAB_1`
    };
    if (req.url === '/json/version') {
      res.writeHead(200, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify({ Browser: 'Chrome-Mock', webSocketDebuggerUrl: `ws://127.0.0.1:${port}/devtools/browser/1` }));
      return;
    }
    if (req.url === '/json/list') {
      res.writeHead(200, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify([tab]));
      return;
    }
    if (req.url?.startsWith('/json/new')) {
      res.writeHead(200, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify(tab));
      return;
    }
    res.writeHead(200, { 'Content-Type': 'application/json' });
    res.end('{"ok":true}');
  });

  server.on('connection', s => { openSockets.add(s); s.on('close', () => openSockets.delete(s)); });
  server.on('upgrade', (req, sock) => {
    openSockets.add(sock);
    sock.on('close', () => openSockets.delete(sock));
    const acc = createHash('sha1').update(`${req.headers['sec-websocket-key']}258EAFA5-E914-47DA-95CA-C5AB0DC85B11`).digest('base64');
    sock.write(`HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ${acc}\r\n\r\n`);
    let accBuf = Buffer.alloc(0);
    sock.on('data', chunk => {
      accBuf = Buffer.concat([accBuf, chunk]);
      const { messages, remaining } = decodeWsFrames(accBuf);
      accBuf = remaining;
      for (const raw of messages) {
        const m = JSON.parse(raw);
        let result = {};
        if (m.method === 'Input.insertText') pollTicks = 0;
        if (m.method === 'Runtime.evaluate') {
          const expr = m.params.expression || '';
          if (expr.includes('hasCaptcha')) {
            result = {
              result: {
                value: stateMode === 'logged_in'
                  ? { href: 'https://gemini.google.com/app', title: 'Google Gemini', hasEditor: true, hasCaptcha: false, needsLogin: false, isGenerating: false, responseCount }
                  : { href: 'https://accounts.google.com', title: 'Sign in', hasEditor: false, hasCaptcha: false, needsLogin: true, isGenerating: false, responseCount: 0 }
              }
            };
          } else if (expr.includes('Editor not found')) {
            result = { result: { value: { ok: true } } };
          } else if (expr.includes('send-button')) {
            responseCount += 1;
            result = { result: { value: { clicked: true } } };
          } else if (expr.includes('totalResponses')) {
            pollTicks += 1;
            const generating = pollTicks < 2;
            const text = responseCount > 0 ? `回答正文\n\n=GEMINI_WEB_END=` : '';
            result = {
              result: {
                value: {
                  href: 'https://gemini.google.com/app/test',
                  title: 'Test - Gemini',
                  totalResponses: responseCount,
                  isGenerating: generating,
                  responses: text ? [{ text, hasCopyBtn: !generating }] : []
                }
              }
            };
          }
        }
        sock.write(encodeWsText(JSON.stringify({ id: m.id, result })));
      }
    });
  });

  return new Promise(resolve => {
    server.listen(0, '127.0.0.1', () => {
      resolve({
        url: `http://127.0.0.1:${server.address().port}`,
        setMode: m => { stateMode = m; },
        close: () => new Promise(r => {
          for (const s of openSockets) { try { s.destroy(); } catch {} }
          openSockets.clear();
          if (typeof server.closeAllConnections === 'function') server.closeAllConnections();
          server.close(() => r());
        })
      });
    });
  });
}

async function testStdioToolsAndPrompts() {
  const child = spawn(process.execPath, [join(PKG_ROOT, 'bin', 'gemini-web-mcp.mjs')], {
    stdio: ['pipe', 'pipe', 'pipe']
  });
  let out = '';
  child.stdout.on('data', d => { out += d.toString('utf8'); });

  const reqs = [
    { jsonrpc: '2.0', id: 1, method: 'initialize', params: { protocolVersion: '2024-11-05' } },
    { jsonrpc: '2.0', id: 2, method: 'tools/list', params: {} },
    { jsonrpc: '2.0', id: 3, method: 'prompts/list', params: {} },
    { jsonrpc: '2.0', id: 4, method: 'prompts/get', params: { name: 'gweb', arguments: { task: 'hello' } } }
  ];
  for (const r of reqs) child.stdin.write(JSON.stringify(r) + '\n');
  child.stdin.end();

  await new Promise(r => child.on('close', r));
  const lines = out.trim().split('\n').map(l => JSON.parse(l));
  assert.equal(lines.length, 4);
  assert.equal(lines[0].result.serverInfo.name, 'gemini-web-mcp');
  assert.equal(lines[1].result.tools.length, 5);
  assert.equal(lines[2].result.prompts.length, 3);
  assert.ok(lines[3].result.messages[0].content.text.includes('hello'));
}

async function main() {
  const dataDir = mkdtempSync(join(tmpdir(), 'gemini-web-mcp-test-'));
  const mock = await startMockCdpServer();
  try {
    const mcp = createGeminiWebMcpServer({ dataDir });
    const ask = await mcp.handleToolCall('gemini_web_ask', {
      prompt: 'hi',
      session_id: 's1',
      cdp_url: mock.url,
      wait_sec: 15
    });
    assert.equal(ask.status, 'completed');
    assert.equal(ask.answer, '回答正文');
    assert.equal(stripEndSentinel(`x\n${END_SENTINEL}`), 'x');
    assert.equal(stripEndSentinel('x\n=GEMINI_WEB_END='), 'x');

    mock.setMode('needs_login');
    const hitl = await mcp.handleToolCall('gemini_web_ask', {
      prompt: 'hi',
      session_id: 's1',
      cdp_url: mock.url,
      wait_sec: 15
    });
    assert.equal(hitl.status, 'needs_human_login');

    await testStdioToolsAndPrompts();
    console.log('UNIVERSAL GEMINI-WEB-MCP TESTS PASSED');
  } finally {
    await mock.close();
    rmSync(dataDir, { recursive: true, force: true });
  }
}

main().catch(err => {
  console.error(err);
  process.exit(1);
});
