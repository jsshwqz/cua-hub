#!/usr/bin/env node
import { fileURLToPath } from 'node:url';
import { createGeminiWebMcpServer, readPackageVersion, startStdioServer } from '../lib/mcp-server.mjs';

const BIN_PATH = fileURLToPath(import.meta.url);
const IS_WIN_HOST = process.platform === 'win32';
const IS_WSL_MNT = /^\/mnt\/([a-zA-Z])\//.test(BIN_PATH);
const WIN_BIN = IS_WIN_HOST
  ? BIN_PATH
  : IS_WSL_MNT
    ? BIN_PATH.replace(/^\/mnt\/([a-zA-Z])\//, (_, d) => `${d.toUpperCase()}:\\`).replace(/\//g, '\\')
    : BIN_PATH;
const POSIX_BIN = IS_WIN_HOST
  ? BIN_PATH.replace(/^([a-zA-Z]):\\/, (_, d) => `/mnt/${d.toLowerCase()}/`).replace(/\\/g, '/')
  : BIN_PATH;
const NODE_BIN = IS_WIN_HOST ? 'node' : process.execPath;

function parseFlags(argv) {
  const flags = { cdpUrl: '' };
  const positional = [];
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === '--cdp-url' && argv[i + 1]) {
      flags.cdpUrl = argv[++i];
    } else if (a === '--stdio') {
      flags.stdio = true;
    } else if (a === '-h' || a === '--help') {
      flags.help = true;
    } else if (a === '-v' || a === '--version') {
      flags.version = true;
    } else {
      positional.push(a);
    }
  }
  return { flags, positional };
}

function printHelp() {
  console.log(`gemini-web-mcp v${readPackageVersion()} — Universal MCP server for logged-in Gemini Web

Usage:
  node ${BIN_PATH} [serve|--stdio] [--cdp-url <url>]   Start MCP stdio server (default)
  node ${BIN_PATH} doctor [--cdp-url <url>]            Test live Chrome CDP / IPC connection
  node ${BIN_PATH} config [client]                     Print ready-to-use MCP config
      clients: all (default), windows, wsl, linux, macos, codex, claude-desktop, claude-code, cursor, gemini-cli, antigravity
  node ${BIN_PATH} rules                               Print 6-line short-trigger rules for AGENTS.md / CLAUDE.md
`);
}

function printRules() {
  console.log(`# Gemini Web Short Triggers
- \`gweb <task>\` / \`问网页版 <任务>\` -> call \`gemini_web_ask\`
- \`网页版二审\` / \`让网页版审一下\` -> package current plan/diff and call \`gemini_web_ask\` (role: "架构与代码评审专家")
- \`续问网页版 <追问>\` / \`gweb+ <追问>\` -> call \`gemini_web_ask\` on the same \`session_id\` with \`new_chat: false\`
- \`读网页版\` / \`gweb read\` -> call \`gemini_web_read\`
- \`网页版状态\` / \`gweb status\` -> call \`gemini_web_status\``);
}

function printConfig(client = 'all') {
  const posixJson = {
    mcpServers: {
      gemini_web: {
        command: NODE_BIN,
        args: [POSIX_BIN],
        env: { NODE_USE_ENV_PROXY: '0' }
      }
    }
  };
  const winJson = {
    mcpServers: {
      gemini_web: {
        command: 'node',
        args: [WIN_BIN],
        env: { NODE_USE_ENV_PROXY: '0' }
      }
    }
  };
  const escapedWinBin = WIN_BIN.replace(/\\/g, '\\\\');
  const codexWinToml = `[mcp_servers.gemini_web]
command = "node"
args = ["${escapedWinBin}"]

[mcp_servers.gemini_web.env]
NODE_USE_ENV_PROXY = "0"`;

  const codexPosixToml = `[mcp_servers.gemini_web]
command = "${NODE_BIN}"
args = ["${POSIX_BIN}"]

[mcp_servers.gemini_web.env]
NODE_USE_ENV_PROXY = "0"`;

  const nativeBin = IS_WIN_HOST ? WIN_BIN : BIN_PATH;
  const nativeJson = {
    mcpServers: {
      gemini_web: {
        command: NODE_BIN,
        args: [nativeBin],
        env: { NODE_USE_ENV_PROXY: '0' }
      }
    }
  };
  const c = String(client || 'all').toLowerCase();
  if (c === 'windows') {
    console.log(JSON.stringify(winJson, null, 2));
    return;
  }
  if (c === 'cursor' || c === 'claude-desktop' || c === 'claude-code') {
    console.log(JSON.stringify(IS_WIN_HOST || IS_WSL_MNT ? winJson : nativeJson, null, 2));
    return;
  }
  if (c === 'wsl') {
    console.log(JSON.stringify(posixJson, null, 2));
    return;
  }
  if (c === 'linux' || c === 'macos' || c === 'gemini-cli' || c === 'antigravity') {
    console.log(JSON.stringify(nativeJson, null, 2));
    return;
  }
  if (c === 'codex') {
    console.log('# Windows (~/.codex/config.toml)\n' + codexWinToml + '\n\n# WSL2/Linux/macOS (~/.codex/config.toml)\n' + codexPosixToml);
    return;
  }
  console.log('=== Standard JSON (Windows) ===');
  console.log(JSON.stringify(winJson, null, 2));
  console.log('\n=== Standard JSON (WSL2 / Linux / macOS) ===');
  console.log(JSON.stringify(posixJson, null, 2));
  console.log('\n=== Standard TOML (Codex CLI on Windows) ===');
  console.log(codexWinToml);
}

async function main() {
  const { flags, positional } = parseFlags(process.argv.slice(2));
  const cmd = (positional[0] || '').toLowerCase();

  if (flags.help || cmd === 'help') {
    printHelp();
    return;
  }
  if (flags.version || cmd === 'version') {
    console.log(readPackageVersion());
    return;
  }
  if (cmd === 'config') {
    printConfig(positional[1] || 'all');
    return;
  }
  if (cmd === 'rules') {
    printRules();
    return;
  }
  if (cmd === 'doctor' || cmd === 'status') {
    const server = createGeminiWebMcpServer({ defaultCdpUrl: flags.cdpUrl });
    const res = await server.handleToolCall('gemini_web_status', { cdp_url: flags.cdpUrl });
    console.log(JSON.stringify(res, null, 2));
    process.exit(res?.status === 'connected' ? 0 : 1);
  }

  // Default / `serve` / `--stdio`
  startStdioServer({ defaultCdpUrl: flags.cdpUrl });
}

main().catch(err => {
  console.error(err?.stack || err?.message || String(err));
  process.exit(1);
});
