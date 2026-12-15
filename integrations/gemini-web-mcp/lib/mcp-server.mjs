import { randomBytes } from 'node:crypto';
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import {
  activateTab,
  closeTab,
  createTab,
  discoverCdpEndpoint,
  listTargets,
  withCdpPage
} from './cdp-client.mjs';
import {
  buildClickSendScript,
  buildExtractResponsesScript,
  buildFocusAndClearEditorScript,
  buildInspectPageScript,
  buildWrappedPrompt,
  END_SENTINEL,
  stripEndSentinel
} from './gemini-dom.mjs';

const __dirname = dirname(fileURLToPath(import.meta.url));
const PACKAGE_ROOT = join(__dirname, '..');

const DEFAULT_GEMINI_URL = 'https://gemini.google.com/app';
const DEFAULT_WAIT_SEC = 120;
const MAX_WAIT_SEC = 300;
const DEFAULT_TIMEOUT_SEC = 360;
const MAX_TIMEOUT_SEC = 1200;

function sleep(ms) {
  return new Promise(r => setTimeout(r, ms));
}

export function readPackageVersion() {
  try {
    const pkg = JSON.parse(readFileSync(join(PACKAGE_ROOT, 'package.json'), 'utf8'));
    if (pkg?.version) return String(pkg.version);
  } catch {}
  return '1.0.0';
}

export function resolveDataDir() {
  const fromEnv = (
    process.env.GEMINI_WEB_MCP_DATA_DIR ||
    process.env.PLUGIN_DATA ||
    process.env.GEMINI_WEB_SUBAGENT_DATA_DIR ||
    ''
  ).trim();
  const dir = fromEnv || join(PACKAGE_ROOT, 'data');
  mkdirSync(dir, { recursive: true });
  return dir;
}

class SessionStore {
  constructor(dataDir) {
    this.filePath = join(dataDir, 'sessions.json');
    this.sessions = this.load();
  }

  load() {
    const empty = Object.create(null);
    if (!existsSync(this.filePath)) return empty;
    try {
      const parsed = JSON.parse(readFileSync(this.filePath, 'utf8'));
      if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) {
        return Object.assign(empty, parsed);
      }
      return empty;
    } catch {
      return empty;
    }
  }

  save() {
    try {
      mkdirSync(dirname(this.filePath), { recursive: true });
      writeFileSync(this.filePath, JSON.stringify(this.sessions, null, 2) + '\n', 'utf8');
    } catch {}
  }

  get(sessionId) {
    return Object.hasOwn(this.sessions, sessionId) ? this.sessions[sessionId] : null;
  }

  set(sessionId, info) {
    const prev = Object.hasOwn(this.sessions, sessionId) ? this.sessions[sessionId] : {};
    this.sessions[sessionId] = {
      ...prev,
      ...info,
      updatedAt: new Date().toISOString()
    };
    this.save();
  }

  delete(sessionId) {
    if (Object.hasOwn(this.sessions, sessionId)) {
      delete this.sessions[sessionId];
      this.save();
      return true;
    }
    return false;
  }

  list() {
    return { ...this.sessions };
  }
}

export const SERVER_INFO = {
  name: 'gemini-web-mcp',
  version: readPackageVersion()
};

export const PROMPTS = [
  {
    name: 'gweb',
    description: 'Ask Gemini Web (gemini.google.com) a question as an advisor subagent.',
    arguments: [
      { name: 'task', description: 'The question or task to send to Gemini Web.', required: true },
      { name: 'session_id', description: 'Optional named session tab to reuse.', required: false }
    ]
  },
  {
    name: 'gweb_review',
    description: 'Send the current plan, diff, or code context to Gemini Web for an independent second-opinion architecture review.',
    arguments: [
      { name: 'focus', description: 'Optional specific focus areas (e.g. concurrency, security, edge cases).', required: false }
    ]
  },
  {
    name: 'gweb_read',
    description: 'Pull the latest answer from the open Gemini Web tab in Chrome into the current agent context.',
    arguments: [
      { name: 'session_id', description: 'Optional session_id (defaults to active Gemini tab).', required: false }
    ]
  }
];

export const TOOLS = [
  {
    name: 'gemini_web_status',
    description:
      'Check connectivity to local/Windows Chrome CDP (direct TCP or WSL2 IPC bridge), inspect open gemini.google.com tabs, verify whether the user is signed in, and list bound subagent sessions and running background jobs.',
    inputSchema: {
      type: 'object',
      properties: {
        cdp_url: {
          type: 'string',
          description: 'Optional CDP endpoint override (e.g. http://127.0.0.1:9222 or ipc:///path/to/ipc).'
        }
      }
    }
  },
  {
    name: 'gemini_web_ask',
    description:
      'Delegate a question, architecture review, research prompt, or Gem task to Gemini Web (gemini.google.com) via the user\'s logged-in Chrome CDP session. Reuses a named session_id tab for multi-turn follow-ups, supports custom Gem URLs, detects login/CAPTCHA gates cleanly (HITL, never bypasses), and automatically continues long tasks (e.g. Deep Research) in the background so you can poll with gemini_web_poll.',
    inputSchema: {
      type: 'object',
      properties: {
        prompt: {
          type: 'string',
          description: 'Complete task or question for Gemini Web. Include all needed context since Gemini Web cannot read local files.'
        },
        role: {
          type: 'string',
          description: 'Optional subagent role label (e.g. "架构评审专家", "Deep Researcher").'
        },
        session_id: {
          type: 'string',
          description: 'Named session key (e.g. "arch-review", "research-1"). Reuses the same Chrome tab across follow-ups. Defaults to "default".'
        },
        new_chat: {
          type: 'boolean',
          description: 'If true, opens a fresh Gemini chat (/app or gem_url) instead of continuing the existing tab.'
        },
        gem_url: {
          type: 'string',
          description: 'Optional Gemini Gem URL or specific chat URL (must be on gemini.google.com).'
        },
        use_sentinel: {
          type: 'boolean',
          description: 'Append a clean end-of-response marker for reliable completion detection (default: true; stripped from returned answer).'
        },
        wait_sec: {
          type: 'number',
          description: 'Seconds to wait synchronously before returning a background job_id (default: 120, range: 0-300).'
        },
        timeout_sec: {
          type: 'number',
          description: 'Total maximum seconds to wait for Gemini to finish generating (default: 360, max: 1200).'
        },
        cdp_url: {
          type: 'string',
          description: 'Optional CDP endpoint override.'
        }
      },
      required: ['prompt']
    }
  },
  {
    name: 'gemini_web_poll',
    description:
      'Wait for or check the status of a running background Gemini Web job returned by gemini_web_ask.',
    inputSchema: {
      type: 'object',
      properties: {
        job_id: {
          type: 'string',
          description: 'The job_id returned by gemini_web_ask.'
        },
        wait_sec: {
          type: 'number',
          description: 'Seconds to wait for completion before returning current status (default: 30, range: 0-180).'
        }
      },
      required: ['job_id']
    }
  },
  {
    name: 'gemini_web_read',
    description:
      'Read the latest response(s) from an existing Gemini Web tab or named session without sending a new prompt.',
    inputSchema: {
      type: 'object',
      properties: {
        session_id: {
          type: 'string',
          description: 'Named session key (defaults to "default" or first open gemini.google.com tab).'
        },
        target_id: {
          type: 'string',
          description: 'Optional exact Chrome CDP target ID from gemini_web_status.'
        },
        limit: {
          type: 'number',
          description: 'Number of most recent model responses to extract (default: 1, max: 10).'
        },
        cdp_url: {
          type: 'string',
          description: 'Optional CDP endpoint override.'
        }
      }
    }
  },
  {
    name: 'gemini_web_sessions',
    description:
      'Manage named Gemini Web subagent sessions (list bound tabs, open a dedicated tab, unbind without closing user tabs, or close a session tab).',
    inputSchema: {
      type: 'object',
      properties: {
        action: {
          type: 'string',
          enum: ['list', 'open', 'unbind', 'close'],
          description: 'Operation to perform (default: "list").'
        },
        session_id: {
          type: 'string',
          description: 'Target session_id for open/unbind/close.'
        },
        url: {
          type: 'string',
          description: 'Optional gemini.google.com URL when action is "open".'
        },
        cdp_url: {
          type: 'string',
          description: 'Optional CDP endpoint override.'
        }
      }
    }
  }
];

function validateGeminiUrl(rawUrl) {
  const value = String(rawUrl || '').trim();
  if (!value) return DEFAULT_GEMINI_URL;
  let parsed;
  try {
    parsed = new URL(value);
  } catch {
    throw new Error(`Invalid URL: ${value}`);
  }
  if (!/^https?:$/i.test(parsed.protocol) || !/(^|\.)gemini\.google\.com$/i.test(parsed.hostname)) {
    throw new Error(`URL must be on gemini.google.com (got: ${parsed.hostname})`);
  }
  return parsed.toString();
}

function isGeminiPageTarget(t) {
  return t && t.type === 'page' && typeof t.url === 'string' && /gemini\.google\.com/i.test(t.url);
}

function buildNotConnectedDiagnostic(discovery) {
  return {
    status: 'cdp_unreachable',
    error: 'Could not reach Chrome DevTools Protocol (CDP) endpoint.',
    probed: discovery.attempts,
    how_to_fix: [
      '1. Windows: run scripts\\windows\\start-gemini-chrome.cmd (starts Chrome CDP on 9222 + WSL2 IPC/TCP relay).',
      '2. macOS / Linux: run ./scripts/unix/start-gemini-chrome.sh (or launch Chrome with --remote-debugging-port=9222 --user-data-dir=<profile>).',
      '3. Ensure you are signed in to https://gemini.google.com in that Chrome window, then retry gemini_web_status.'
    ]
  };
}

export function createGeminiWebMcpServer({ dataDir = resolveDataDir(), defaultCdpUrl = '' } = {}) {
  const store = new SessionStore(dataDir);
  const jobs = new Map();
  const targetLocks = new Map();

  function acquireTargetLock(targetId, fn) {
    const prev = targetLocks.get(targetId) || Promise.resolve();
    let release;
    const next = new Promise(r => { release = r; });
    const chained = prev.then(() => next);
    targetLocks.set(targetId, chained);
    return prev.then(async () => {
      try {
        return await fn();
      } finally {
        release();
        if (targetLocks.get(targetId) === chained) {
          targetLocks.delete(targetId);
        }
      }
    });
  }

  async function resolveOrOpenTarget(baseUrl, { sessionId = 'default', targetId = '', newChat = false, gemUrl = '' } = {}) {
    const targets = await listTargets(baseUrl);
    const desiredUrl = validateGeminiUrl(gemUrl || DEFAULT_GEMINI_URL);

    if (targetId) {
      const exact = targets.find(t => t.id === targetId && t.type === 'page');
      if (exact) return { target: exact, created: false };
    }

    const saved = store.get(sessionId);
    let target = saved?.targetId ? targets.find(t => t.id === saved.targetId && t.type === 'page') : null;

    if (!target && sessionId === 'default' && !gemUrl) {
      target = targets.find(isGeminiPageTarget) || null;
    }

    let created = false;
    if (!target) {
      target = await createTab(baseUrl, desiredUrl);
      created = true;
      await sleep(1800);
      const refreshed = await listTargets(baseUrl);
      target = refreshed.find(t => t.id === target.id) || target;
    }

    store.set(sessionId, {
      targetId: target.id,
      url: target.url || desiredUrl,
      title: target.title || ''
    });

    const gemBase = desiredUrl.replace(/\/+$/, '');
    const alreadyOnGem = Boolean(gemUrl && target.url && (target.url === desiredUrl || target.url.startsWith(`${gemBase}/`)));
    if (!created && (newChat || (gemUrl && !alreadyOnGem))) {
      await withCdpPage(baseUrl, target, async page => {
        await page.send('Page.navigate', { url: desiredUrl });
      });
      await sleep(2200);
      const refreshed = await listTargets(baseUrl);
      target = refreshed.find(t => t.id === target.id) || target;
      store.set(sessionId, { targetId: target.id, url: target.url || desiredUrl, title: target.title || '' });
    }

    return { target, created };
  }

  async function waitForPageReady(page, maxWaitMs = 15_000) {
    const deadline = Date.now() + maxWaitMs;
    let lastState = null;
    while (Date.now() < deadline) {
      lastState = await page.evaluate(buildInspectPageScript());
      if (lastState?.needsLogin || lastState?.hasCaptcha || lastState?.hasEditor) {
        return lastState;
      }
      await sleep(600);
    }
    return lastState;
  }

  async function runGeminiJob(job) {
    job.status = 'running';
    job.startedAt = Date.now();

    try {
      const discovery = await discoverCdpEndpoint(job.cdpUrl || defaultCdpUrl);
      if (!discovery.ok) {
        job.status = 'error';
        job.result = buildNotConnectedDiagnostic(discovery);
        return;
      }

      const { target } = await resolveOrOpenTarget(discovery.baseUrl, {
        sessionId: job.sessionId,
        newChat: job.newChat,
        gemUrl: job.gemUrl
      });
      job.targetId = target.id;

      await acquireTargetLock(target.id, async () => {
        await activateTab(discovery.baseUrl, target.id);

        await withCdpPage(discovery.baseUrl, target, async page => {
          const ready = await waitForPageReady(page, 18_000);
          if (!ready) {
            throw new Error('Could not inspect Gemini Web page state.');
          }
          if (ready.hasCaptcha) {
            job.status = 'needs_human_verification';
            job.result = {
              status: 'needs_human_verification',
              job_id: job.id,
              session_id: job.sessionId,
              target_id: target.id,
              url: ready.href,
              reason: 'Detected a CAPTCHA / anti-bot verification challenge on the page.',
              hint: 'Please complete the verification manually in your Chrome window, then retry.'
            };
            return;
          }
          if (ready.needsLogin || !ready.hasEditor) {
            job.status = 'needs_human_login';
            job.result = {
              status: 'needs_human_login',
              job_id: job.id,
              session_id: job.sessionId,
              target_id: target.id,
              url: ready.href,
              reason: ready.needsLogin
                ? 'Gemini Web requires Google account sign-in.'
                : 'Gemini chat input editor did not appear within 18s (page may require sign-in or consent).',
              hint: 'Close the debug Chrome window, run scripts/windows/login-gemini-first.cmd (or scripts/unix/login-gemini-first.sh) without debugging flags to sign in cleanly, close Chrome, then re-run start-gemini-chrome.'
            };
            return;
          }

          const baselineCount = ready.responseCount || 0;
          const beforeExtract = await page.evaluate(buildExtractResponsesScript(1));
          const baselineLastText = beforeExtract?.responses?.[0]?.text || '';

          const focused = await page.evaluate(buildFocusAndClearEditorScript());
          if (!focused?.ok) {
            throw new Error(`Failed to focus Gemini editor: ${focused?.reason || 'unknown'}`);
          }

          const wrappedPrompt = buildWrappedPrompt(job.prompt, {
            role: job.role,
            useSentinel: job.useSentinel
          });

          await page.send('Input.insertText', { text: wrappedPrompt });
          await sleep(350);

          const clickRes = await page.evaluate(buildClickSendScript());
          if (!clickRes?.clicked) {
            await page.send('Input.dispatchKeyEvent', {
              type: 'keyDown',
              key: 'Enter',
              code: 'Enter',
              windowsVirtualKeyCode: 13,
              nativeVirtualKeyCode: 13
            });
            await page.send('Input.dispatchKeyEvent', {
              type: 'keyUp',
              key: 'Enter',
              code: 'Enter',
              windowsVirtualKeyCode: 13,
              nativeVirtualKeyCode: 13
            });
          }

          const deadline = Date.now() + job.timeoutSec * 1000;
          let sawNewResponse = false;
          let lastText = '';
          let stablePolls = 0;
          let latestSnapshot = null;

          while (Date.now() < deadline) {
            await sleep(1200);
            const snap = await page.evaluate(buildExtractResponsesScript(1));
            latestSnapshot = snap;

            const currentCount = snap?.totalResponses || 0;
            const currentEntry = snap?.responses?.[0] || { text: '', hasCopyBtn: false };
            const currentText = currentEntry.text || '';

            if (currentCount > baselineCount || (currentText && currentText !== baselineLastText)) {
              sawNewResponse = true;
            }

            if (sawNewResponse && currentText) {
              job.partialPreview = stripEndSentinel(currentText).slice(0, 600);
              job.charCount = currentText.length;

              const hasSentinel = job.useSentinel && /={1,4}\s*GEMINI_WEB_END\s*={1,4}/i.test(currentText);
              if (currentText === lastText) {
                stablePolls += 1;
              } else {
                lastText = currentText;
                stablePolls = 0;
              }

              if (!snap.isGenerating) {
                if (hasSentinel && stablePolls >= 1) break;
                if (currentEntry.hasCopyBtn && stablePolls >= 2) break;
                if (stablePolls >= 3) break;
              }
            }
          }

          const finalRaw = latestSnapshot?.responses?.[0]?.text || lastText || '';
          const finalClean = stripEndSentinel(finalRaw);
          const timedOut = Date.now() >= deadline && (!sawNewResponse || latestSnapshot?.isGenerating);

          store.set(job.sessionId, {
            targetId: target.id,
            url: latestSnapshot?.href || target.url,
            title: latestSnapshot?.title || target.title
          });

          if (!sawNewResponse || !finalClean) {
            job.status = 'error';
            job.result = {
              status: 'timeout_no_response',
              job_id: job.id,
              session_id: job.sessionId,
              target_id: target.id,
              url: latestSnapshot?.href || target.url,
              elapsed_ms: Date.now() - job.startedAt,
              error: 'No model response appeared before timeout. Check Chrome to see if Gemini showed an error or rate limit.'
            };
            return;
          }

          job.status = timedOut ? 'partial_timeout' : 'completed';
          job.result = {
            status: job.status,
            job_id: job.id,
            session_id: job.sessionId,
            target_id: target.id,
            url: latestSnapshot?.href || target.url,
            title: latestSnapshot?.title || target.title,
            elapsed_ms: Date.now() - job.startedAt,
            char_count: finalClean.length,
            answer: finalClean
          };
        });
      });
    } catch (err) {
      job.status = 'error';
      job.result = {
        status: 'error',
        job_id: job.id,
        session_id: job.sessionId,
        error: err?.message || String(err)
      };
    } finally {
      job.finishedAt = Date.now();
      for (const waiter of job.waiters) waiter();
      job.waiters.clear();
    }
  }

  function waitForJob(job, waitSec) {
    if (job.finishedAt || waitSec <= 0) return Promise.resolve();
    return new Promise(resolveWait => {
      const timer = setTimeout(() => {
        job.waiters.delete(done);
        resolveWait();
      }, waitSec * 1000);
      const done = () => {
        clearTimeout(timer);
        resolveWait();
      };
      job.waiters.add(done);
    });
  }

  function formatJobSnapshot(job) {
    if (job.finishedAt && job.result) {
      return job.result;
    }
    return {
      status: 'running',
      job_id: job.id,
      session_id: job.sessionId,
      target_id: job.targetId || null,
      elapsed_ms: Date.now() - job.startedAt,
      char_count: job.charCount || 0,
      partial_preview: job.partialPreview || '',
      hint: `Gemini Web is still generating. Call gemini_web_poll({ job_id: "${job.id}" }) to continue waiting without resending.`
    };
  }

  async function handleToolCall(name, args = {}) {
    const cdpOverride = String(args.cdp_url || defaultCdpUrl || '').trim();

    if (name === 'gemini_web_status') {
      const discovery = await discoverCdpEndpoint(cdpOverride);
      if (!discovery.ok) {
        return buildNotConnectedDiagnostic(discovery);
      }
      const targets = await listTargets(discovery.baseUrl);
      const geminiTabs = targets.filter(isGeminiPageTarget);
      const tabStates = [];
      for (const tab of geminiTabs.slice(0, 6)) {
        let state = null;
        try {
          state = await withCdpPage(discovery.baseUrl, tab, p => p.evaluate(buildInspectPageScript()));
        } catch (err) {
          state = { inspectError: err?.message || String(err) };
        }
        tabStates.push({
          target_id: tab.id,
          title: tab.title,
          url: tab.url,
          state
        });
      }

      const activeJobs = [...jobs.values()]
        .filter(j => !j.finishedAt)
        .map(j => ({ job_id: j.id, session_id: j.sessionId, elapsed_ms: Date.now() - j.startedAt, char_count: j.charCount || 0 }));

      return {
        status: 'connected',
        cdp_url: discovery.baseUrl,
        browser: discovery.version?.Browser || 'Chrome',
        total_tabs: targets.filter(t => t.type === 'page').length,
        gemini_tabs: tabStates,
        bound_sessions: store.list(),
        active_jobs: activeJobs
      };
    }

    if (name === 'gemini_web_ask') {
      const prompt = String(args.prompt || '').trim();
      if (!prompt) {
        return { status: 'error', error: 'prompt is required and cannot be empty.' };
      }
      const parseBoundedSec = (raw, fallback, minV, maxV) => {
        if (raw === null || raw === undefined || raw === '') return fallback;
        const n = Number(raw);
        return Number.isFinite(n) ? Math.max(minV, Math.min(maxV, n)) : fallback;
      };
      const sessionId = String(args.session_id || 'default').trim() || 'default';
      const waitSec = parseBoundedSec(args.wait_sec, DEFAULT_WAIT_SEC, 0, MAX_WAIT_SEC);
      const timeoutSec = parseBoundedSec(args.timeout_sec, DEFAULT_TIMEOUT_SEC, 15, MAX_TIMEOUT_SEC);
      const gemUrl = args.gem_url ? validateGeminiUrl(args.gem_url) : '';

      const job = {
        id: `gw_${randomBytes(6).toString('hex')}`,
        prompt,
        role: String(args.role || '').trim(),
        sessionId,
        newChat: Boolean(args.new_chat),
        gemUrl,
        useSentinel: args.use_sentinel !== false,
        timeoutSec,
        cdpUrl: cdpOverride,
        status: 'queued',
        startedAt: Date.now(),
        finishedAt: null,
        targetId: null,
        partialPreview: '',
        charCount: 0,
        result: null,
        waiters: new Set()
      };
      jobs.set(job.id, job);

      if (jobs.size > 40) {
        for (const [oldId, oldJob] of jobs) {
          if (oldJob.finishedAt) {
            jobs.delete(oldId);
            if (jobs.size <= 32) break;
          }
        }
      }

      runGeminiJob(job);
      await waitForJob(job, waitSec);
      return formatJobSnapshot(job);
    }

    if (name === 'gemini_web_poll') {
      const jobId = String(args.job_id || '').trim();
      const job = jobs.get(jobId);
      if (!job) {
        return { status: 'error', error: `Unknown job_id: ${jobId}` };
      }
      const waitSec = (args.wait_sec === null || args.wait_sec === undefined || args.wait_sec === '')
        ? 30
        : Math.max(0, Math.min(180, Number.isFinite(Number(args.wait_sec)) ? Number(args.wait_sec) : 30));
      await waitForJob(job, waitSec);
      return formatJobSnapshot(job);
    }

    if (name === 'gemini_web_read') {
      const discovery = await discoverCdpEndpoint(cdpOverride);
      if (!discovery.ok) return buildNotConnectedDiagnostic(discovery);

      const sessionId = String(args.session_id || 'default').trim() || 'default';
      const targets = await listTargets(discovery.baseUrl);
      let target = null;
      if (args.target_id) {
        target = targets.find(t => t.id === args.target_id && t.type === 'page') || null;
      }
      if (!target) {
        const saved = store.get(sessionId);
        if (saved?.targetId) target = targets.find(t => t.id === saved.targetId && t.type === 'page') || null;
      }
      if (!target) {
        target = targets.find(isGeminiPageTarget) || null;
      }
      if (!target) {
        return { status: 'error', error: `No open gemini.google.com tab found for session "${sessionId}".` };
      }

      const limit = Math.max(1, Math.min(10, Number(args.limit) || 1));
      const extracted = await withCdpPage(discovery.baseUrl, target, page =>
        page.evaluate(buildExtractResponsesScript(limit))
      );

      return {
        status: 'ok',
        session_id: sessionId,
        target_id: target.id,
        url: extracted?.href || target.url,
        title: extracted?.title || target.title,
        is_generating: Boolean(extracted?.isGenerating),
        total_responses: extracted?.totalResponses || 0,
        responses: (extracted?.responses || []).map(r => stripEndSentinel(r.text))
      };
    }

    if (name === 'gemini_web_sessions') {
      const action = String(args.action || 'list').trim();
      const sessionId = String(args.session_id || '').trim();

      if (action === 'list') {
        return { status: 'ok', sessions: store.list() };
      }
      if (!sessionId) {
        return { status: 'error', error: `session_id is required for action "${action}".` };
      }
      if (action === 'unbind') {
        const removed = store.delete(sessionId);
        return { status: 'ok', action: 'unbind', session_id: sessionId, removed };
      }

      const discovery = await discoverCdpEndpoint(cdpOverride);
      if (!discovery.ok) return buildNotConnectedDiagnostic(discovery);

      if (action === 'open') {
        const { target, created } = await resolveOrOpenTarget(discovery.baseUrl, {
          sessionId,
          newChat: true,
          gemUrl: args.url || DEFAULT_GEMINI_URL
        });
        await activateTab(discovery.baseUrl, target.id);
        return { status: 'ok', action: 'open', session_id: sessionId, created, target_id: target.id, url: target.url };
      }

      if (action === 'close') {
        const saved = store.get(sessionId);
        let closed = false;
        if (saved?.targetId) {
          closed = await closeTab(discovery.baseUrl, saved.targetId).catch(() => false);
        }
        store.delete(sessionId);
        return { status: 'ok', action: 'close', session_id: sessionId, closed };
      }

      return { status: 'error', error: `Unsupported action: ${action}` };
    }

    throw new Error(`Unknown tool: ${name}`);
  }

  function handlePromptGet(name, args = {}) {
    if (name === 'gweb') {
      const task = String(args.task || '').trim();
      const sid = String(args.session_id || '').trim();
      return {
        description: 'Delegate task to Gemini Web subagent',
        messages: [
          {
            role: 'user',
            content: {
              type: 'text',
              text: `Call gemini_web_ask${sid ? ` with session_id="${sid}"` : ''} to ask Gemini Web the following task, then summarize its answer concisely:\n\n${task}`
            }
          }
        ]
      };
    }
    if (name === 'gweb_review') {
      const focus = String(args.focus || '').trim();
      return {
        description: 'Second-opinion architecture review via Gemini Web',
        messages: [
          {
            role: 'user',
            content: {
              type: 'text',
              text: `Package our current plan/diff/code context clearly and call gemini_web_ask with role="架构与代码评审专家" and new_chat=true.${focus ? ` Focus especially on: ${focus}.` : ''} Then present Gemini Web's findings and your assessment.`
            }
          }
        ]
      };
    }
    if (name === 'gweb_read') {
      const sid = String(args.session_id || '').trim();
      return {
        description: 'Read latest Gemini Web tab response',
        messages: [
          {
            role: 'user',
            content: {
              type: 'text',
              text: `Call gemini_web_read${sid ? ` with session_id="${sid}"` : ''} to pull the latest response from the user's open Gemini Web Chrome tab into our conversation.`
            }
          }
        ]
      };
    }
    throw new Error(`Unknown prompt: ${name}`);
  }

  async function dispatchMessage(msg) {
    if (!msg || typeof msg !== 'object') return null;
    const hasId = Object.hasOwn(msg, 'id') && msg.id !== undefined;
    const { id, method, params } = msg;

    if (method === 'initialize') {
      const protocolVersion = typeof params?.protocolVersion === 'string'
        ? params.protocolVersion
        : '2024-11-05';
      return {
        jsonrpc: '2.0',
        id,
        result: {
          protocolVersion,
          capabilities: { tools: {}, prompts: {} },
          serverInfo: SERVER_INFO
        }
      };
    }

    if (method === 'notifications/initialized' || method === 'notifications/cancelled') {
      return null;
    }

    if (method === 'ping') {
      return hasId ? { jsonrpc: '2.0', id, result: {} } : null;
    }

    if (method === 'tools/list') {
      return { jsonrpc: '2.0', id, result: { tools: TOOLS } };
    }

    if (method === 'prompts/list') {
      return { jsonrpc: '2.0', id, result: { prompts: PROMPTS } };
    }

    if (method === 'prompts/get') {
      try {
        const result = handlePromptGet(params?.name, params?.arguments || {});
        return { jsonrpc: '2.0', id, result };
      } catch (err) {
        return { jsonrpc: '2.0', id, error: { code: -32602, message: err?.message || String(err) } };
      }
    }

    if (method === 'tools/call') {
      try {
        const payload = await handleToolCall(params?.name, params?.arguments || {});
        const isError = payload?.status === 'error' || payload?.status === 'cdp_unreachable';
        return {
          jsonrpc: '2.0',
          id,
          result: {
            content: [{ type: 'text', text: JSON.stringify(payload, null, 2) }],
            isError
          }
        };
      } catch (err) {
        return {
          jsonrpc: '2.0',
          id,
          result: {
            content: [{ type: 'text', text: JSON.stringify({ status: 'error', error: err?.message || String(err) }, null, 2) }],
            isError: true
          }
        };
      }
    }

    if (hasId) {
      return { jsonrpc: '2.0', id, error: { code: -32601, message: `Method not found: ${method}` } };
    }
    return null;
  }

  return { dispatchMessage, handleToolCall };
}

export function startStdioServer(options = {}) {
  const server = createGeminiWebMcpServer(options);
  let useContentLength = false;
  let rawBuffer = Buffer.alloc(0);

  const writeResponse = obj => {
    if (!obj) return;
    const json = JSON.stringify(obj);
    if (useContentLength) {
      const body = Buffer.from(json, 'utf8');
      process.stdout.write(`Content-Length: ${body.length}\r\n\r\n`);
      process.stdout.write(body);
    } else {
      process.stdout.write(`${json}\n`);
    }
  };

  const handleParsed = parsed => {
    return server.dispatchMessage(parsed)
      .then(res => { if (res) writeResponse(res); })
      .catch(err => {
        if (parsed && Object.hasOwn(parsed, 'id')) {
          writeResponse({
            jsonrpc: '2.0',
            id: parsed.id,
            error: { code: -32603, message: err?.message || 'Internal error' }
          });
        }
      });
  };

  let inFlight = 0;
  let stdinEnded = false;
  const maybeExitAfterEnd = () => {
    if (stdinEnded && inFlight === 0) {
      setTimeout(() => {
        if (inFlight === 0) process.exit(0);
      }, 60);
    }
  };

  const trackAndHandle = msg => {
    inFlight += 1;
    Promise.resolve(handleParsed(msg)).finally(() => {
      inFlight -= 1;
      maybeExitAfterEnd();
    });
  };

  const drainBuffer = () => {
    while (rawBuffer.length > 0) {
      const headPreview = rawBuffer.subarray(0, Math.min(rawBuffer.length, 64)).toString('ascii');
      if (/^(Content-Length|Content-Type):/i.test(headPreview)) {
        useContentLength = true;
        const sepIdx = rawBuffer.indexOf('\r\n\r\n');
        if (sepIdx === -1) return;
        const headers = rawBuffer.subarray(0, sepIdx).toString('ascii');
        const m = headers.match(/Content-Length:\s*(\d+)/i);
        if (!m) {
          rawBuffer = rawBuffer.subarray(sepIdx + 4);
          continue;
        }
        const len = Number(m[1]);
        const total = sepIdx + 4 + len;
        if (rawBuffer.length < total) return;
        const body = rawBuffer.subarray(sepIdx + 4, total).toString('utf8');
        rawBuffer = rawBuffer.subarray(total);
        try {
          trackAndHandle(JSON.parse(body));
        } catch {
          writeResponse({ jsonrpc: '2.0', id: null, error: { code: -32700, message: 'Parse error' } });
        }
        continue;
      }

      const nlIdx = rawBuffer.indexOf(0x0a);
      if (nlIdx === -1) return;
      const line = rawBuffer.subarray(0, nlIdx).toString('utf8').trim();
      rawBuffer = rawBuffer.subarray(nlIdx + 1);
      if (!line) continue;
      try {
        trackAndHandle(JSON.parse(line));
      } catch {
        writeResponse({ jsonrpc: '2.0', id: null, error: { code: -32700, message: 'Parse error' } });
      }
    }
  };

  process.stdout.on('error', () => {});
  process.stdin.on('data', chunk => {
    rawBuffer = Buffer.concat([rawBuffer, Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk, 'utf8')]);
    drainBuffer();
  });
  process.stdin.on('end', () => {
    stdinEnded = true;
    const trailing = rawBuffer.toString('utf8').trim();
    if (trailing && !/^(Content-Length|Content-Type):/i.test(trailing)) {
      try { trackAndHandle(JSON.parse(trailing)); } catch {}
    }
    maybeExitAfterEnd();
  });
  process.once('SIGINT', () => process.exit(0));
  process.once('SIGTERM', () => process.exit(0));
}
