#!/usr/bin/env node
'use strict';

// Gate wrapper around scripts/audit-secrets.cjs (vendored from
// https://github.com/jsshwqz/backend-secret-audit, MIT).
// Blocks on high-severity findings; reports medium findings as warnings.

const fs = require('node:fs');
const { auditDirectory, formatMarkdown } = require('./audit-secrets.cjs');

function runGate(targetDir = '.') {
  const report = auditDirectory(targetDir);

  if (process.env.GITHUB_STEP_SUMMARY) {
    fs.appendFileSync(process.env.GITHUB_STEP_SUMMARY, formatMarkdown(report) + '\n');
  }

  for (const notice of report.notices || []) {
    console.log(`Notice: ${notice}`);
  }

  for (const f of report.findings) {
    const level = f.severity === 'high' ? 'error' : 'warning';
    console.log(`::${level} file=${f.file},line=${f.line},title=${f.rule}::${f.message} ${f.recommendation}`);
  }

  console.log(
    `Summary: high=${report.summary.high} medium=${report.summary.medium} ` +
      `low=${report.summary.low} gitEnvCheck=${report.gitEnvCheck}`
  );

  if (report.summary.high > 0) {
    console.error('FAIL: high-severity secret-handling findings detected. Remove/rotate secrets and re-run.');
    return 1;
  }

  console.log('PASS: no high-severity secret-handling findings.');
  return 0;
}

if (require.main === module) {
  process.exit(runGate(process.argv[2] || '.'));
}

module.exports = { runGate };
