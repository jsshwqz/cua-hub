# cua-hub

> **Native Rust multi-engine computer use operating system for AI agents** (Vision, 4-mode CDP Browser, Windows UIA / Linux AT-SPI2, Security Guardrails & Antigravity HITL).

This npm package is a lightweight launcher for the prebuilt native Rust `cua-hub` binary. On first run it downloads the matching release archive for your OS/arch from [GitHub Releases](https://github.com/jsshwqz/cua-hub/releases), verifies it against `SHA256SUMS.txt`, caches it locally, and starts `cua-hub` with clean stdio forwarding for MCP clients.

## Quick Start (MCP Clients)

Use `npx` in any MCP client (`Antigravity`, `Claude Desktop`, `Claude Code`, `Cursor`, `Codex`) — no manual binary install required:

```json
{
  "mcpServers": {
    "cua-hub": {
      "command": "npx",
      "args": ["-y", "cua-hub", "serve", "--tools", "core"]
    }
  }
}
```

Pass `--tools all` instead of `--tools core` when low-level mouse/key primitives or `replay_run` are needed.

## CLI & Diagnostics

```bash
# Check local environment (display, Chrome/CDP, UIA / AT-SPI2, OCR)
npx -y cua-hub doctor

# Auto-generate MCP config for your client
npx -y cua-hub mcp-config --client antigravity --tools core
```

## Cross-Platform Skill

Install the accompanying `SKILL.md` for Claude Code, Cursor, Codex, Windsurf, or Antigravity:

```bash
npx skills add jsshwqz/cua-hub
```

Or inside Claude Code:

```text
/plugin marketplace add jsshwqz/cua-hub
/plugin install cua-hub@cua-hub
```

## Security & Verification

- Downloads only from official `https://github.com/jsshwqz/cua-hub/releases` assets (override via `CUA_HUB_RELEASE_BASE_URL` for offline/enterprise mirrors, or `CUA_HUB_BIN` to point to a local binary).
- Every archive is strictly verified against `SHA256SUMS.txt` before extraction.
- Download logs go strictly to `stderr` so MCP `stdout` JSON-RPC streams are never polluted.

See full documentation and source code at <https://github.com/jsshwqz/cua-hub>.

---

## 中文简介

`cua-hub` 是面向 AI Agent 的原生 Rust 跨平台计算机操控中间件（融合视觉、4 模式原生 CDP 浏览器、Windows UIA / Linux AT-SPI2 无障碍、脚本沙箱与 Antigravity 式 HITL 暂停恢复）。

本 npm 包为轻量级自动引导壳：首次运行自动按系统架构从 GitHub Releases 拉取对应预编译二进制、校验 `SHA256SUMS.txt` 并缓存到本地；全程日志仅输出到 `stderr`，可直接用于各类 MCP 客户端一键接入。
