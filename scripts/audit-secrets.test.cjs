'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const { mkdtempSync, writeFileSync, mkdirSync } = require('node:fs');
const { tmpdir } = require('node:os');
const path = require('node:path');
const { spawnSync } = require('node:child_process');

const {
  auditDirectory,
  parseArgs,
  formatMarkdown,
} = require('./audit-secrets.cjs');

function makeRepo(files) {
  const root = mkdtempSync(path.join(tmpdir(), 'backend-secret-audit-'));
  for (const [rel, content] of Object.entries(files)) {
    const full = path.join(root, rel);
    mkdirSync(path.dirname(full), { recursive: true });
    writeFileSync(full, content);
  }
  return root;
}

function git(root, args) {
  return spawnSync('git', args, { cwd: root, encoding: 'utf8', windowsHide: true });
}

function rules(report) {
  return new Set(report.findings.map((f) => f.rule));
}

test('flags hardcoded Rust secrets outside test code', () => {
  const root = makeRepo({
    'src/main.rs': [
      'fn main() {',
      '    let api_key = "AKIA0123456789ABCDEF";',
      '    let password = "Sup3rRealPasswordValue";',
      '}',
    ].join('\n'),
  });

  const report = auditDirectory(root);
  const hardcoded = report.findings.filter((f) => f.rule === 'HARDCODED_SECRET');

  assert.ok(hardcoded.length >= 2, JSON.stringify(report.findings, null, 2));
  assert.ok(hardcoded.some((f) => f.file === path.join('src', 'main.rs') && f.line === 2));
  assert.ok(hardcoded.some((f) => /password/i.test(f.message)));
});

test('known token and generic assignment do not double-report the same value', () => {
  const root = makeRepo({
    'src/main.rs': 'let k = "ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";\n',
  });

  const report = auditDirectory(root);
  const lineOne = report.findings.filter((f) => f.line === 1);

  assert.equal(lineOne.length, 1, JSON.stringify(lineOne, null, 2));
  assert.equal(lineOne[0].rule, 'HARDCODED_SECRET');
});

test('inline #[cfg(test)] modules and env lookups are suppressed', () => {
  const root = makeRepo({
    'src/lib.rs': [
      'fn real() {',
      '    let key = std::env::var("OPENAI_API_KEY").expect("missing");',
      '    let token = format!("Bearer {}", token);',
      '}',
      '',
      '#[cfg(test)]',
      'mod tests {',
      '    fn fixture() {',
      '        let k = "ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";',
      '        let password = "InlineFixturePassword99";',
      '        println!("pw={}", password);',
      '        let url = "https://example.test/cb?token=abcdef1234567890ABCDEF";',
      '    }',
      '}',
    ].join('\n'),
  });

  const report = auditDirectory(root);
  const inLib = report.findings.filter((f) => f.file.endsWith('lib.rs'));

  assert.deepEqual(inLib, [], JSON.stringify(inLib, null, 2));
});

test('flags URL query and userinfo credentials', () => {
  const root = makeRepo({
    'src/client.rs': [
      'let a = "https://api.example.com/v1?token=abcdef1234567890ABCDEF";',
      'let b = "postgres://appuser:s3cr3tDbPass99@db.internal:5432/app";',
    ].join('\n'),
  });

  const report = auditDirectory(root);
  const urlFindings = report.findings.filter((f) => f.rule === 'URL_CREDENTIALS');

  assert.equal(urlFindings.length, 2, JSON.stringify(report.findings, null, 2));
  assert.deepEqual(urlFindings.map((f) => f.line).sort(), [1, 2]);
});

test('flags sensitive values in log macros but not ordinary logs', () => {
  const root = makeRepo({
    'src/logging.rs': [
      'tracing::info!("login password={}", password);',
      'println!("token={:?}", auth_token);',
      'info!("server started on port {}", port);',
      'error!("request failed: {}", err);',
    ].join('\n'),
  });

  const report = auditDirectory(root);
  const logs = report.findings.filter((f) => f.rule === 'SECRET_IN_LOG');

  assert.deepEqual(logs.map((f) => f.line).sort(), [1, 2]);
});

test('tracked real .env is metadata-only and example env is ignored', (t) => {
  const root = makeRepo({
    '.env': 'OPENAI_API_KEY=sk-live-DISTINCTIVESECRETVALUE1234567890\n',
    '.env.example': 'OPENAI_API_KEY=\n',
  });

  const init = git(root, ['init', '-q']);
  if (init.status !== 0) {
    t.skip(`git unavailable: ${init.stderr}`);
    return;
  }
  git(root, ['add', '.env', '.env.example']);

  const report = auditDirectory(root);
  const envFindings = report.findings.filter((f) => f.rule === 'ENV_TRACKED');

  assert.equal(report.gitEnvCheck, 'available');
  assert.equal(envFindings.length, 1);
  assert.equal(envFindings[0].file, '.env');
  assert.equal(envFindings[0].line, 1);
  assert.ok(!JSON.stringify(report).includes('DISTINCTIVESECRETVALUE'));
});

test('untracked .env is not reported as tracked', (t) => {
  const root = makeRepo({
    '.env': 'OPENAI_API_KEY=sk-live-DISTINCTIVESECRETVALUE1234567890\n',
  });

  const init = git(root, ['init', '-q']);
  if (init.status !== 0) {
    t.skip(`git unavailable: ${init.stderr}`);
    return;
  }

  const report = auditDirectory(root);
  assert.equal(rules(report).has('ENV_TRACKED'), false);
});

test('--no-git disables tracked env index check', (t) => {
  const root = makeRepo({ '.env': 'TOKEN=abcdef1234567890ABCDEF\n' });
  const init = git(root, ['init', '-q']);
  if (init.status !== 0) {
    t.skip(`git unavailable: ${init.stderr}`);
    return;
  }
  git(root, ['add', '.env']);

  const report = auditDirectory(root, { gitEnv: false });
  assert.equal(report.gitEnvCheck, 'disabled');
  assert.equal(rules(report).has('ENV_TRACKED'), false);
});

test('Rust target build directory is ignored', () => {
  const root = makeRepo({
    'target/debug/build/leak.rs': 'let k = "ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";\n',
    'src/main.rs': 'fn main() {}\n',
  });

  const report = auditDirectory(root);
  assert.equal(
    report.findings.some((f) => f.file.includes('target')),
    false,
    JSON.stringify(report.findings)
  );
});

test('HTML password inputs and i18n attributes are not treated as assignments', () => {
  const root = makeRepo({
    'templates/settings.html': [
      '<input type="password" id="epo-secret" data-i18n-placeholder="settings.epoSecretPlaceholder" autocomplete="off">',
      '<input type="password" id="google-client-secret" placeholder="GOCSPX-xxxxxxxxxxxx">',
    ].join('\n'),
  });

  const report = auditDirectory(root);
  assert.deepEqual(report.findings, [], JSON.stringify(report.findings, null, 2));
});

test('test suppression survives braces inside char and byte literals', () => {
  const root = makeRepo({
    'src/edge.rs': [
      'fn prod() {',
      '    let close = b"}";',
      "    let c = '{';",
      '}',
      '',
      '#[tokio::test]',
      'async fn login_with_token() {',
      '    let url = "https://x/?token=abcdef1234567890ABCDEF";',
      '}',
    ].join('\n'),
  });

  const report = auditDirectory(root);
  assert.deepEqual(report.findings, [], JSON.stringify(report.findings, null, 2));
});

test('secrets in production code after a closed test item are still reported', () => {
  const root = makeRepo({
    'src/after_test.rs': [
      '#[test]',
      'fn fixture() {',
      '    let url = "https://x/?token=test-fixture-1234567890";',
      '}',
      '',
      'fn production() {',
      '    let url = "https://x/?token=ghp_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";',
      '}',
    ].join('\n'),
  });

  const report = auditDirectory(root);
  assert.ok(report.findings.length >= 1, 'expected a production finding');
  assert.ok(report.findings.every((f) => f.line === 7), JSON.stringify(report.findings, null, 2));
});

test('empty supported-file set includes an applicability notice', () => {
  const root = makeRepo({ 'README.md': '# not scanned by this focused auditor\n' });
  const report = auditDirectory(root, { gitEnv: false });

  assert.equal(report.scannedFiles, 0);
  assert.match(report.notices.join('\n'), /No supported source/);
  assert.match(formatMarkdown(report), /does not prove that no secrets exist/i);
});

test('parseArgs supports JSON, --no-git, help, and a positional path', () => {
  assert.deepEqual(parseArgs(['.', '--json']), {
    asJson: true,
    gitEnv: true,
    help: false,
    targetArg: '.',
  });
  assert.equal(parseArgs(['/repo', '--no-git']).gitEnv, false);
  assert.equal(parseArgs(['--help']).help, true);
  assert.equal(parseArgs([]).targetArg, '.');
  assert.throws(() => parseArgs(['--unknown']), /Unsupported option/);
  assert.throws(() => parseArgs(['one', 'two']), /Only one repository path/);
});

test('missing target directory throws', () => {
  const missing = path.join(tmpdir(), `backend-secret-audit-missing-${Date.now()}`);
  assert.throws(() => auditDirectory(missing), /Target directory does not exist/);
});
