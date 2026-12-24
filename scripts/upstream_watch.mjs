// Compare the tracked upstreams against integrations/upstreams.json and print
// a markdown report. Local dry-runs exit 0; the workflow comments on `update`
// rows and fails the job on `unknown` rows, so API/rate-limit/tag-line failures
// are never reported as a clean "no upstream updates".
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

export function parseTagVersion(tag) {
  if (!tag) return null;
  const raw = String(tag);
  const m = raw.match(/\d+(?:[.-]\d+)*/);
  if (!m) return { raw, prefix: raw, numbers: null };
  // `v1.2.3` and `1.2.3` share prefix "", while `cua-sdk-v` and `cua-spaces-v` stay distinct.
  const prefix = raw.slice(0, m.index).replace(/v$/i, '');
  const numbers = m[0]
    .split(/[.-]/)
    .map((x) => parseInt(x, 10))
    .filter(Number.isFinite);
  return { raw, prefix, numbers };
}

function compareNumbers(a, b) {
  for (let i = 0; i < Math.max(a.length, b.length); i++) {
    const x = a[i] ?? 0;
    const y = b[i] ?? 0;
    if (x !== y) return x - y;
  }
  return 0;
}

export function isNewer(baseline, latest) {
  const a = parseTagVersion(baseline);
  const b = parseTagVersion(latest);
  // Branch baselines (e.g. "main") and cross-product tag lines are never compared as versions.
  if (!a || !b || !a.numbers || !b.numbers) return false;
  if (a.prefix !== b.prefix) return false;
  return compareNumbers(b.numbers, a.numbers) > 0;
}

function pickLatestTagOnLine(tagNames, baseline) {
  const b = parseTagVersion(baseline);
  if (!b || !b.numbers) return tagNames[0] ?? null;
  let best = null;
  let bestParsed = null;
  for (const name of tagNames) {
    const p = parseTagVersion(name);
    if (!p || !p.numbers || p.prefix !== b.prefix) continue;
    if (!bestParsed || compareNumbers(p.numbers, bestParsed.numbers) > 0) {
      best = name;
      bestParsed = p;
    }
  }
  return best;
}

async function ghJson(repoPath, fetchImpl, token) {
  const url = `https://api.github.com${repoPath}`;
  const doFetch = async (useToken) => {
    const headers = {
      Accept: 'application/vnd.github+json',
      'User-Agent': 'cua-hub-upstream-watch',
    };
    if (useToken && token) headers.Authorization = `Bearer ${token}`;
    return fetchImpl(url, { headers });
  };
  try {
    let res = await doFetch(true);
    // A stale local GITHUB_TOKEN must not break local dry-runs.
    if (res.status === 401 && token) res = await doFetch(false);
    const json = await res.json().catch(() => null);
    return {
      ok: res.ok,
      status: res.status,
      json,
      error: res.ok ? null : `HTTP ${res.status}`,
    };
  } catch (err) {
    return { ok: false, status: 0, json: null, error: err?.message || String(err) };
  }
}

export async function latestTag(repo, baseline, fetchImpl = fetch, token = process.env.GITHUB_TOKEN || process.env.GH_TOKEN || '') {
  const rel = await ghJson(`/repos/${repo}/releases/latest`, fetchImpl, token);
  const b = parseTagVersion(baseline);

  if (rel.ok && rel.json?.tag_name) {
    const releaseTag = rel.json.tag_name;
    const l = parseTagVersion(releaseTag);
    // Branch baselines track a moving ref and are not compared with release versions.
    if (!b || !b.numbers || !l || l.prefix === b.prefix) {
      return { tag: releaseTag, error: null };
    }
    // Product renamed its release tag prefix (e.g. cua-sdk-* -> cua-spaces-*).
    const tagsRes = await ghJson(`/repos/${repo}/tags?per_page=100`, fetchImpl, token);
    if (tagsRes.ok && Array.isArray(tagsRes.json)) {
      const sameLine = pickLatestTagOnLine(tagsRes.json.map((t) => t.name), baseline);
      if (sameLine) return { tag: sameLine, error: null };
    }
    return {
      tag: releaseTag,
      status: 'unknown',
      error: null,
      note: `tag line changed: latest release is ${releaseTag} but baseline line "${b.prefix}" was not found in recent tags; review baseline manually`,
    };
  }

  const tagsRes = await ghJson(`/repos/${repo}/tags?per_page=100`, fetchImpl, token);
  if (tagsRes.ok && Array.isArray(tagsRes.json) && tagsRes.json.length > 0) {
    const names = tagsRes.json.map((t) => t.name);
    const best = b && b.numbers ? pickLatestTagOnLine(names, baseline) : names[0];
    if (best) return { tag: best, error: null };
    return {
      tag: names[0],
      status: 'unknown',
      error: null,
      note: `no recent tag matches baseline line "${b.prefix}"`,
    };
  }

  const details = [];
  if (rel.error && rel.status !== 404) details.push(`releases/latest: ${rel.error}`);
  if (tagsRes.error) details.push(`tags: ${tagsRes.error}`);
  return {
    tag: null,
    error: details.join('; ') || 'no releases or tags found',
  };
}

export async function latestCrate(name, fetchImpl = fetch) {
  try {
    const r = await fetchImpl(`https://crates.io/api/v1/crates/${name}`, {
      headers: { 'User-Agent': 'cua-hub-upstream-watch' },
    });
    if (!r.ok) return { version: null, error: `HTTP ${r.status}` };
    const j = await r.json();
    const version = j?.crate?.max_stable_version ?? j?.crate?.newest_version ?? null;
    return { version, error: version ? null : 'response missing crate version' };
  } catch (e) {
    return { version: null, error: e?.message || String(e) };
  }
}

export async function collectReport(cfg, options = {}) {
  const fetchImpl = options.fetchImpl || fetch;
  const token = options.token ?? process.env.GITHUB_TOKEN ?? process.env.GH_TOKEN ?? '';
  const rows = [];
  for (const item of cfg.github) {
    const r = await latestTag(item.repo, item.tag, fetchImpl, token);
    const status =
      r.status ?? (!r.tag ? 'unknown' : isNewer(item.tag, r.tag) ? 'update' : 'ok');
    rows.push({
      kind: 'github',
      name: item.repo,
      baseline: item.tag,
      latest: r.tag,
      status,
      affects: item.affects,
      note: r.note || (r.error ? `fetch failed: ${r.error}` : undefined),
    });
  }
  for (const item of cfg.crates) {
    const r = await latestCrate(item.name, fetchImpl);
    const status = r.version ? (isNewer(item.version, r.version) ? 'update' : 'ok') : 'unknown';
    rows.push({
      kind: 'crate',
      name: item.name,
      baseline: item.version,
      latest: r.version,
      status,
      affects: item.affects,
      note: r.error ? `fetch failed: ${r.error}` : undefined,
    });
  }
  return rows;
}

export function formatReport(rows, dateStr = new Date().toISOString().slice(0, 10)) {
  const lines = [];
  const updates = rows.filter((r) => r.status === 'update');
  const unknowns = rows.filter((r) => r.status === 'unknown');
  lines.push(`# Upstream watch — ${dateStr}`);
  lines.push(
    `\nTracked: ${rows.length} · updates: ${updates.length}` +
      (unknowns.length ? ` · unknown: ${unknowns.length}` : '') +
      '\n',
  );
  lines.push('| type | name | baseline | latest | status | affects |');
  lines.push('|------|------|----------|--------|--------|---------|');
  for (const r of rows) {
    lines.push(
      `| ${r.kind} | ${r.name} | ${r.baseline} | ${r.latest ?? '?'} | ${r.status} | ${r.affects} |`,
    );
  }
  const noted = rows.filter((r) => r.note);
  if (noted.length) {
    lines.push('\n## Monitoring notes');
    for (const r of noted) lines.push(`- **${r.name}**: ${r.note}`);
  }
  if (updates.length) {
    lines.push('\n## Adopt');
    lines.push('1. Read the upstream release notes for the rows marked `update`.');
    lines.push('2. Change only the adapter or dependency, not the core interfaces.');
    lines.push('3. Run `node scripts/mcp_smoke.mjs`, `node scripts/mcp_elicit_test.mjs`,');
    lines.push('   `cargo run -p cua-engine-browser --example browser_smoke`, then CI.');
    lines.push('4. Update `integrations/upstreams.json` and CHANGELOG after merging.');
  }
  return lines.join('\n') + '\n';
}

async function main() {
  const cfg = JSON.parse(fs.readFileSync('integrations/upstreams.json', 'utf8'));
  const rows = await collectReport(cfg);
  console.log(formatReport(rows).trimEnd());
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main().catch((err) => {
    console.error(err);
    process.exit(1);
  });
}
