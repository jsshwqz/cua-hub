#!/usr/bin/env node
// @ts-check
/**
 * Read-only static secret-handling auditor for Rust, backend, desktop, and
 * local-first repositories. Zero runtime dependencies.
 *
 * Checks:
 *  - HARDCODED_SECRET  - provider token formats or secret assignments outside test code
 *  - SECRET_IN_LOG     - sensitive values interpolated into logs/errors/panics
 *  - URL_CREDENTIALS   - credentials embedded in URL userinfo or query parameters
 *  - ENV_TRACKED       - real .env credential paths tracked by git (contents never read)
 *
 * This is a heuristic review aid, not a replacement for gitleaks, GitHub secret
 * scanning, code review, or credential rotation after a real leak.
 *
 * Usage:
 *   node scripts/audit-secrets.js [repo-path] [--json] [--no-git]
 */

'use strict';

const { existsSync, readdirSync, readFileSync, statSync } = require('node:fs');
const { execFileSync } = require('node:child_process');
const path = require('node:path');

const TOOL_NAME = 'backend-secret-audit';
const SCHEMA_VERSION = '1.0.0';
const MAX_FILE_BYTES = 512 * 1024;

const IGNORED_DIRS = new Set([
  '.git',
  'node_modules',
  'target',
  'dist',
  'build',
  'out',
  'coverage',
  '.next',
  '.nuxt',
  '.svelte-kit',
  '.astro',
  '.vercel',
  '.output',
  '.turbo',
  '.cache',
  'vendor',
  '__pycache__',
  '.venv',
  'venv',
]);

const SCAN_EXTS = new Set([
  // General source and templates.
  '.js', '.jsx', '.mjs', '.cjs', '.ts', '.tsx', '.mts', '.cts',
  '.html', '.htm', '.astro', '.vue', '.svelte', '.njk', '.ejs', '.hbs',
  '.erb', '.twig', '.php', '.tmpl',
  // Config/data files that may contain high-confidence tokens or URLs.
  '.json', '.toml', '.conf',
  // Backend/local-first artifacts.
  '.rs', '.jsonl', '.har',
]);

// Assignment/log heuristics are limited to source-code files. Markup, JSON,
// HAR, and JSONL are still scanned for known tokens and credential URLs.
const CODE_EXTS = new Set([
  '.rs', '.js', '.jsx', '.mjs', '.cjs', '.ts', '.tsx', '.mts', '.cts',
  '.py', '.go', '.java', '.kt', '.kts', '.swift', '.c', '.h',
  '.cpp', '.cc', '.hpp', '.cs', '.php', '.rb',
]);

const SECRET_KEY_NAMES =
  '(?:api[_-]?key|apikey|secret(?:[_-]?key)?|access[_-]?key|secret[_-]?token|auth[_-]?token|access[_-]?token|refresh[_-]?token|id[_-]?token|password|passwd|private[_-]?key|client[_-]?secret|credential)';

// `key = "literal"`, `key: "literal"`, or Rust-style `key: Type = "literal"`.
// The gap cannot cross a quote, which avoids matching across HTML attributes.
const ASSIGNMENT_SECRET_REGEX = new RegExp(
  `\\b${SECRET_KEY_NAMES}\\b\\s*(?::[^\\n"'=]{0,60}=\\s*|[:=]\\s*)["'\`]([^"'\\n]{8,})["'\`]`,
  'gi'
);

// High-confidence provider token formats. Kept narrow to limit false positives.
const KNOWN_TOKEN_PATTERNS = [
  { label: 'GitHub token', regex: /\b(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9_]{20,}\b/g },
  { label: 'AWS access key id', regex: /\b(?:AKIA|ASIA)[0-9A-Z]{16}\b/g },
  { label: 'OpenAI-style API key', regex: /\bsk-[A-Za-z0-9_-]{20,}\b/g },
  { label: 'Google API key', regex: /\bAIza[0-9A-Za-z_-]{35}\b/g },
  { label: 'Slack token', regex: /\bxox[baprs]-[0-9A-Za-z-]{10,}\b/g },
  { label: 'Private key block', regex: /-----BEGIN (?:RSA |EC |OPENSSH |DSA |PGP )?PRIVATE KEY-----/g },
];

const URL_QUERY_SECRET_REGEX =
  /[?&](?:api[_-]?key|apikey|token|access[_-]?token|auth[_-]?token|secret|client[_-]?secret|password|passwd)=([^"'\s&<>\\]{8,})/gi;

const URL_USERINFO_REGEX =
  /\b[a-z][a-z0-9+.-]*:\/\/[^\s/"'`<>@]{1,64}:([^\s/"'`<>@]{6,128})@/gi;

const LOG_MACRO_REGEX =
  /\b(?:tracing::)?(?:trace|debug|info|warn|error)!|\b(?:println|eprintln|panic)!\s*\(/i;

const SENSITIVE_IDENT_REGEX = new RegExp(`\\b${SECRET_KEY_NAMES}\\b`, 'i');

// Obvious non-secret literal values: env interpolation, templates, fixtures.
const PLACEHOLDER_VALUE_REGEX =
  /^(?:\s*$|\$\{|<|%[A-Z_]|\{)|(?:env::var|process\.env|getenv)|example|placeholder|dummy|fake|mock|sample|changeme|your[_-]|x{4,}|\*{3,}|redacted|test/i;

const TRACKED_ENV_BASENAME_REGEX = /^\.env(?:\.[^.]+)?$/i;
const TRACKED_ENV_SAFE_SUFFIX_REGEX = /\.(?:example|sample|template|dist|test|tests|ci|local-example)$/i;

/**
 * Recursively collect supported files. Symlinks are not followed.
 * @param {string} rootDir
 * @returns {string[]}
 */
function collectFiles(rootDir) {
  /** @type {string[]} */
  const out = [];

  /** @param {string} dir */
  function walk(dir) {
    let entries;
    try {
      entries = readdirSync(dir, { withFileTypes: true });
    } catch {
      return;
    }

    for (const entry of entries) {
      if (entry.isSymbolicLink()) continue;
      const full = path.join(dir, entry.name);

      if (entry.isDirectory()) {
        if (IGNORED_DIRS.has(entry.name)) continue;
        walk(full);
      } else if (entry.isFile()) {
        const ext = path.extname(entry.name).toLowerCase();
        if (!SCAN_EXTS.has(ext)) continue;

        try {
          const st = statSync(full);
          if (st.size > 0 && st.size <= MAX_FILE_BYTES) out.push(full);
        } catch {
          // Ignore unreadable files.
        }
      }
    }
  }

  walk(rootDir);
  return out;
}

const TEST_ATTRIBUTE_LINE_REGEX =
  /#\[\s*(?:cfg\([^)]*\btest\b|(?:tokio::)?test\b|async_test\b)/;

/**
 * Best-effort detection of lines belonging to inline Rust test code.
 * This is line-oriented on purpose: it is not a Rust parser, but it is
 * insensitive to braces inside strings/comments for the common layouts.
 * @param {string} content
 * @returns {boolean[]} indexed by 0-based line
 */
function computeTestSuppressedLines(content) {
  const lines = content.split(/\r?\n/);
  const suppressed = new Array(lines.length).fill(false);
  const HEADER_REGEX = /\b(?:fn|mod)\s+[A-Za-z_][A-Za-z0-9_]*/;

  const headerHasTestAttribute = (headerIndex) => {
    for (let j = headerIndex - 1; j >= 0; j--) {
      const trimmed = lines[j].trim();
      if (trimmed === '') break;

      const isAttributeOrDoc =
        /^#\[/.test(trimmed) ||
        /^\/\//.test(trimmed) ||
        /^\/\*/.test(trimmed) ||
        /^\*/.test(trimmed);

      if (!isAttributeOrDoc) break;
      if (TEST_ATTRIBUTE_LINE_REGEX.test(lines[j])) return true;
    }
    return TEST_ATTRIBUTE_LINE_REGEX.test(lines[headerIndex]);
  };

  let inTestModule = false;
  let inTestFunction = false;

  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];

    if (HEADER_REGEX.test(line)) {
      const hasTestAttribute = headerHasTestAttribute(i);

      if (/\bmod\s+[A-Za-z_]/.test(line) && line.includes('{')) {
        inTestModule = hasTestAttribute;
      }
      if (/\bfn\s+[A-Za-z_]/.test(line)) {
        inTestFunction = hasTestAttribute || inTestModule;
      }
    }

    suppressed[i] =
      inTestModule || inTestFunction || TEST_ATTRIBUTE_LINE_REGEX.test(line);

    // rustfmt closes top-level items (including a top-level `mod tests`) in column 0.
    if (/^}\s*$/.test(line)) {
      inTestModule = false;
      inTestFunction = false;
    }
  }

  return suppressed;
}

/**
 * @param {string} value
 * @returns {boolean} true when a matched literal is clearly a placeholder/env reference.
 */
function isPlaceholderSecretValue(value) {
  if (!value) return true;
  const v = value.trim();
  if (!v) return true;
  if (PLACEHOLDER_VALUE_REGEX.test(v)) return true;
  if (/^(?:password|passwd|secret|token|api[_-]?key)$/i.test(v)) return true;
  return false;
}

/**
 * Detect a sensitive value being interpolated into a log/error/panic/format macro.
 * Conservative on purpose: requires either a labeled format placeholder or a
 * sensitive trailing format argument.
 * @param {string} line
 */
function lineLeaksSecretInLog(line) {
  if (!LOG_MACRO_REGEX.test(line)) return false;

  const labeledPlaceholder = new RegExp(
    `${SECRET_KEY_NAMES}\\b[^"']{0,12}[:=]\\s*\\{+\\??`,
    'i'
  );
  if (labeledPlaceholder.test(line)) return true;

  const formatString = line.match(/["'`]([^"'`]*)["'`]/);
  if (formatString && /\{[^}]*\}/.test(formatString[1])) {
    const afterFormat = line.slice((formatString.index ?? 0) + formatString[0].length);
    if (SENSITIVE_IDENT_REGEX.test(afterFormat)) return true;
  }

  return false;
}

/**
 * Run secret-handling checks against one text file.
 * @param {string} rel relative file path for reports
 * @param {string} content
 * @returns {Array<{rule:string, severity:'high'|'medium'|'low'|'info', file:string, line:number, message:string, recommendation:string}>}
 */
function scanFile(rel, content) {
  /** @type {ReturnType<typeof scanFile>} */
  const findings = [];
  const suppressed = computeTestSuppressedLines(content);
  const lines = content.split(/\r?\n/);
  const isCodeFile = CODE_EXTS.has(path.extname(rel).toLowerCase());

  const push = (rule, severity, lineNo, message, recommendation) => {
    findings.push({ rule, severity, file: rel, line: lineNo, message, recommendation });
  };

  lines.forEach((rawLine, idx) => {
    if (suppressed[idx]) return;

    const lineNo = idx + 1;
    const line = rawLine;

    for (const { label, regex } of KNOWN_TOKEN_PATTERNS) {
      const re = new RegExp(regex.source, regex.flags);
      let m;
      while ((m = re.exec(line)) !== null) {
        if (isPlaceholderSecretValue(m[0])) continue;
        push(
          'HARDCODED_SECRET',
          'high',
          lineNo,
          `${label} appears as a literal outside recognized test code.`,
          'Remove the literal, load it from an environment variable or secret manager, and rotate the exposed credential.'
        );
      }
    }

    if (isCodeFile) {
      const assignmentRe = new RegExp(ASSIGNMENT_SECRET_REGEX.source, 'gi');
      let am;
      while ((am = assignmentRe.exec(line)) !== null) {
        const value = am[1] ?? '';
        if (isPlaceholderSecretValue(value)) continue;

        // Provider-specific token rules already report high-confidence formats.
        const isKnownToken = KNOWN_TOKEN_PATTERNS.some(({ regex }) =>
          new RegExp(regex.source, regex.flags).test(value)
        );
        if (isKnownToken) continue;

        const key = am[0].match(SENSITIVE_IDENT_REGEX)?.[0] ?? 'secret';
        push(
          'HARDCODED_SECRET',
          'high',
          lineNo,
          `Possible hardcoded value for "${key}" outside recognized test code.`,
          'Read credentials from the environment or a secret store; keep only non-secret config in source and rotate any committed value.'
        );
      }
    }

    const queryRe = new RegExp(URL_QUERY_SECRET_REGEX.source, 'gi');
    let qm;
    while ((qm = queryRe.exec(line)) !== null) {
      if (isPlaceholderSecretValue(qm[1])) continue;
      push(
        'URL_CREDENTIALS',
        'medium',
        lineNo,
        'Credential embedded in a URL query string; URLs may be retained in logs, history, traces, and referrer headers.',
        'Pass tokens via an Authorization header or request body instead of the query string, and rotate the credential if the URL was logged.'
      );
    }

    const userInfoRe = new RegExp(URL_USERINFO_REGEX.source, 'gi');
    let um;
    while ((um = userInfoRe.exec(line)) !== null) {
      if (isPlaceholderSecretValue(um[1])) continue;
      push(
        'URL_CREDENTIALS',
        'medium',
        lineNo,
        'Credential embedded in URL userinfo (user:password@host).',
        'Use a credential helper, token header, or environment-based connection URL instead of embedding secrets in source.'
      );
    }

    if (isCodeFile && lineLeaksSecretInLog(line)) {
      push(
        'SECRET_IN_LOG',
        'medium',
        lineNo,
        'A sensitive value may be interpolated into a log, error, panic, or debug message.',
        'Redact or omit secrets before formatting output; use a typed wrapper that masks credentials in Debug/Display and logs only non-sensitive identifiers.'
      );
    }
  });

  return findings;
}

/**
 * List real .env-style paths tracked by git without reading file contents.
 * @param {string} root
 * @returns {{available:boolean, files:string[]}}
 */
function listTrackedEnvFiles(root) {
  if (!existsSync(path.join(root, '.git'))) {
    return { available: false, files: [] };
  }

  let stdout;
  try {
    stdout = execFileSync(
      'git',
      ['ls-files', '-z', '--cached', '--', '.env', '.env.*'],
      { cwd: root, timeout: 5000, encoding: 'utf8', windowsHide: true }
    );
  } catch {
    return { available: false, files: [] };
  }

  /** @type {string[]} */
  const files = [];
  for (const rel of stdout.split('\0').filter(Boolean)) {
    const base = path.basename(rel);
    if (!TRACKED_ENV_BASENAME_REGEX.test(base)) continue;
    if (TRACKED_ENV_SAFE_SUFFIX_REGEX.test(base)) continue;
    files.push(rel.split(path.sep).join('/'));
  }

  return { available: true, files };
}

/**
 * Audit a directory.
 * @param {string} targetDir
 * @param {{gitEnv?:boolean}} [options]
 */
function auditDirectory(targetDir, options = {}) {
  const checkGitEnv = options.gitEnv !== false;
  const absRoot = path.resolve(targetDir);

  if (!existsSync(absRoot)) {
    throw new Error(`Target directory does not exist: ${absRoot}`);
  }

  const files = collectFiles(absRoot);
  /** @type {ReturnType<typeof scanFile>} */
  const findings = [];

  for (const full of files) {
    const rel = path.relative(absRoot, full);
    const isTestOrFixture =
      /(?:^|\/)(?:__tests__|tests?|fixtures?|examples?|mocks?)\//i.test(rel) ||
      /\.(?:test|spec)\.[cm]?[jt]sx?$/i.test(rel);

    if (isTestOrFixture) continue;

    let content;
    try {
      content = readFileSync(full, 'utf8');
    } catch {
      continue;
    }

    findings.push(...scanFile(rel, content));
  }

  let gitEnvCheck = 'disabled';
  if (checkGitEnv) {
    const trackedEnv = listTrackedEnvFiles(absRoot);
    gitEnvCheck = trackedEnv.available ? 'available' : 'unavailable';

    if (trackedEnv.available) {
      for (const envFile of trackedEnv.files) {
        findings.push({
          rule: 'ENV_TRACKED',
          severity: 'high',
          file: envFile,
          line: 1,
          message: 'A non-template .env credential file appears to be tracked by git.',
          recommendation:
            'Remove it from the index with `git rm --cached <file>`, ignore it in .gitignore, purge history if it contained real secrets, and rotate those credentials.',
        });
      }
    }
  }

  const notices = [];
  if (files.length === 0) {
    notices.push(
      'No supported source, config, JSONL, or HAR files were found. Verify the target path and supported extensions; an empty result is not a clean-security bill for arbitrary file types.'
    );
  }
  if (checkGitEnv && gitEnvCheck === 'unavailable') {
    notices.push('Tracked-.env check was skipped because git metadata or the git executable was unavailable.');
  }

  const severityOrder = { high: 0, medium: 1, low: 2, info: 3 };
  findings.sort((a, b) => severityOrder[a.severity] - severityOrder[b.severity]);

  const summary = { high: 0, medium: 0, low: 0, info: 0 };
  for (const f of findings) summary[f.severity]++;

  return {
    tool: TOOL_NAME,
    schemaVersion: SCHEMA_VERSION,
    root: absRoot,
    scannedFiles: files.length,
    gitEnvCheck,
    notices,
    summary,
    findings,
  };
}

/**
 * @param {ReturnType<typeof auditDirectory>} report
 */
function formatMarkdown(report) {
  const lines = [
    '# Backend Secret Audit Report',
    '',
    `- **Repository**: \`${report.root}\``,
    `- **Files scanned**: ${report.scannedFiles}`,
    `- **Tracked .env check**: ${report.gitEnvCheck}`,
    `- **Findings**: ${report.summary.high} high · ${report.summary.medium} medium · ${report.summary.low} low · ${report.summary.info} info`,
    '',
  ];

  for (const notice of report.notices || []) {
    lines.push(`> ${notice}`);
    lines.push('');
  }

  if (report.findings.length === 0) {
    lines.push('No heuristic backend secret-handling findings were detected. This does not prove that no secrets exist.');
    return lines.join('\n');
  }

  lines.push('| Severity | Rule | Location | Issue | Recommendation |');
  lines.push('| :--- | :--- | :--- | :--- | :--- |');

  for (const f of report.findings) {
    const escapeCell = (value) => String(value).replace(/\|/g, '\\|').replace(/\r?\n/g, ' ');
    lines.push(
      `| **${f.severity.toUpperCase()}** | \`${f.rule}\` | \`${f.file}:${f.line}\` | ${escapeCell(f.message)} | ${escapeCell(f.recommendation)} |`
    );
  }

  return lines.join('\n');
}

const HELP_TEXT = `Usage: node scripts/audit-secrets.js [repository-path] [options]

Options:
  --json      Output machine-readable JSON.
  --no-git    Skip the tracked-.env git index check.
  --help, -h  Show this help.

The auditor reads supported text files and git path metadata only. It never
executes project code, accesses the network, or prints .env file contents.`;

/**
 * @param {string[]} argv
 * @returns {{asJson:boolean, gitEnv:boolean, help:boolean, targetArg:string}}
 */
function parseArgs(argv) {
  /** @type {string[]} */
  const positional = [];
  const options = { asJson: false, gitEnv: true, help: false, targetArg: '.' };

  for (const arg of argv) {
    if (arg === '--json') {
      options.asJson = true;
    } else if (arg === '--no-git') {
      options.gitEnv = false;
    } else if (arg === '--help' || arg === '-h') {
      options.help = true;
    } else if (arg.startsWith('-')) {
      throw new Error(`Unsupported option: ${arg}`);
    } else {
      positional.push(arg);
    }
  }

  if (positional.length > 1) {
    throw new Error('Only one repository path may be provided.');
  }

  options.targetArg = positional[0] || '.';
  return options;
}

function main(argv = process.argv.slice(2)) {
  const options = parseArgs(argv);
  if (options.help) {
    console.log(HELP_TEXT);
    return;
  }

  const report = auditDirectory(options.targetArg, { gitEnv: options.gitEnv });
  console.log(options.asJson ? JSON.stringify(report, null, 2) : formatMarkdown(report));
}

if (require.main === module) {
  try {
    main();
  } catch (err) {
    console.error(`Error: ${err instanceof Error ? err.message : String(err)}`);
    process.exit(1);
  }
}

module.exports = {
  TOOL_NAME,
  SCHEMA_VERSION,
  auditDirectory,
  collectFiles,
  scanFile,
  computeTestSuppressedLines,
  listTrackedEnvFiles,
  parseArgs,
  formatMarkdown,
};
