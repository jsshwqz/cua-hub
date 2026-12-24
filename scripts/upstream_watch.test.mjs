import assert from 'node:assert/strict';
import test from 'node:test';
import {
  collectReport,
  formatReport,
  isNewer,
  latestTag,
  parseTagVersion,
} from './upstream_watch.mjs';

function jsonResponse(status, body) {
  return {
    ok: status >= 200 && status < 300,
    status,
    async json() {
      return body;
    },
  };
}

test('parseTagVersion separates tag prefix from numeric version', () => {
  assert.deepEqual(parseTagVersion('v1.2.3'), { raw: 'v1.2.3', prefix: '', numbers: [1, 2, 3] });
  assert.deepEqual(parseTagVersion('cua-sdk-v0.6.0').prefix, 'cua-sdk-');
  assert.deepEqual(parseTagVersion('2026-07-28').numbers, [2026, 7, 28]);
  assert.equal(parseTagVersion('main').numbers, null);
});

test('isNewer ignores branch baselines and cross-line tag prefixes', () => {
  assert.equal(isNewer('main', 'v1.0.0'), false);
  assert.equal(isNewer('cua-sdk-v0.6.0', 'cua-spaces-v0.43.0'), false);
  assert.equal(isNewer('v1.17.0', '2.23.0'), true);
  assert.equal(isNewer('0.13.13', '1.0.12'), true);
  assert.equal(isNewer('2026-07-28', '2026-10-01'), true);
  assert.equal(isNewer('1.2.3', '1.2.3'), false);
});

test('latestTag stays on baseline tag line when releases/latest switches product line', async () => {
  const mockFetch = async (url) => {
    if (url.endsWith('/releases/latest')) return jsonResponse(200, { tag_name: 'cua-spaces-v0.43.0' });
    if (url.includes('/tags?')) {
      return jsonResponse(200, [{ name: 'cua-spaces-v0.43.0' }, { name: 'cua-sdk-v0.7.0' }, { name: 'cua-sdk-v0.6.0' }]);
    }
    throw new Error(`unexpected url ${url}`);
  };
  const r = await latestTag('trycua/cua', 'cua-sdk-v0.6.0', mockFetch, '');
  assert.equal(r.tag, 'cua-sdk-v0.7.0');
  assert.equal(isNewer('cua-sdk-v0.6.0', r.tag), true);
});

test('latestTag marks vanished tag line as unknown instead of false update', async () => {
  const mockFetch = async (url) => {
    if (url.endsWith('/releases/latest')) return jsonResponse(200, { tag_name: 'cua-spaces-v0.43.0' });
    return jsonResponse(200, [{ name: 'cua-spaces-v0.43.0' }, { name: 'cua-spaces-v0.43.1' }]);
  };
  const r = await latestTag('trycua/cua', 'cua-sdk-v0.6.0', mockFetch, '');
  assert.equal(r.status, 'unknown');
  assert.match(r.note, /tag line changed/);
  const rows = await collectReport(
    { github: [{ repo: 'trycua/cua', tag: 'cua-sdk-v0.6.0', affects: 'VM' }], crates: [] },
    { fetchImpl: mockFetch, token: '' },
  );
  assert.equal(rows[0].status, 'unknown');
  const md = formatReport(rows, '2026-12-24');
  assert.match(md, /\| unknown \|/);
  assert.match(md, /Monitoring notes/);
  assert.equal(md.includes('| update |'), false);
});

test('GitHub API rate-limit failure surfaces as unknown, never as ok or no-updates', async () => {
  const mockFetch = async (url) => {
    if (url.includes('api.github.com')) return jsonResponse(403, { message: 'API rate limit exceeded' });
    return jsonResponse(200, { crate: { max_stable_version: '1.54.2' } });
  };
  const rows = await collectReport(
    {
      github: [{ repo: 'xlang-ai/OpenCUA', tag: 'main', affects: 'ref' }],
      crates: [{ name: 'tokio', version: '1.54.2', affects: 'rt' }],
    },
    { fetchImpl: mockFetch, token: '' },
  );
  assert.equal(rows[0].status, 'unknown');
  assert.equal(rows[1].status, 'ok');
  const md = formatReport(rows, '2026-12-24');
  assert.match(md, /unknown: 1/);
  assert.match(md, /HTTP 403/);
});

test('branch baseline stays ok and invalid GITHUB_TOKEN retries unauthenticated on 401', async () => {
  let sawAuth = 0;
  let sawUnauth = 0;
  const mockFetch = async (url, opts = {}) => {
    if (opts.headers?.Authorization) {
      sawAuth += 1;
      return jsonResponse(401, { message: 'Bad credentials' });
    }
    sawUnauth += 1;
    if (url.endsWith('/releases/latest')) return jsonResponse(200, { tag_name: 'v1.0.0' });
    throw new Error('unexpected call');
  };
  const r = await latestTag('xlang-ai/OpenCUA', 'main', mockFetch, 'stale-token');
  assert.equal(r.tag, 'v1.0.0');
  assert.equal(sawAuth, 1);
  assert.equal(sawUnauth, 1);
  assert.equal(isNewer('main', r.tag), false);
});
