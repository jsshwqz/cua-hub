# cua-hub

> **Native Rust multi-engine computer use operating system for AI agents** (Vision, 4-mode CDP Browser, Windows UIA / Linux AT-SPI2, 1–30 step `run_flow` with zero-token self-healing, Human Demo Recorder & Antigravity HITL).

This npm package is a lightweight launcher for the prebuilt native Rust `cua-hub` binary. On first run it downloads the matching release archive for your OS/arch from [GitHub Releases](https://github.com/jsshwqz/cua-hub/releases), verifies it against `SHA256SUMS.txt`, caches it locally, and starts `cua-hub` with clean stdio forwarding for MCP clients.

## Quick Start (MCP Clients)

Use `npx` in any MCP client (`Antigravity`, `Claude Desktop`, `Claude Code`, `Cursor`, `Codex`) — no manual binary install required:

```json
{
  "mcpServers": {
    "cua-hub": {
      "command": "npx",
      "args": ["-y", "cua-hub", "serve", "--tools", "super"]
    }
  }
}
```

- `--tools super` *(Recommended)*: Exposes **8 orthogonal super-tools** (`sense`, `run_flow`, `extract`, `browser`, `skill`, `human`, `app_fast`, `raw`) within **9,000 compact schema chars** (measured 7,964 chars / ~2.1k tokens on v0.4.0, ~90% smaller schema than `all`).
- `--tools core`: Exposes **18 flat core tools** (`window_state`, `invoke_element`, `browser_open`, `pointer_control`, etc.).
- `--tools all`: Exposes the complete **60-tool** catalog.

## CLI, Demo Recording & Diagnostics

```bash
# Check local environment (display, Chrome/CDP, UIA / AT-SPI2, OCR)
npx -y cua-hub doctor

# Auto-generate MCP config for your client
npx -y cua-hub mcp-config --client antigravity --tools super

# Record a live human desktop demonstration (Ctrl+Alt+R or Enter to stop) into a 0-token parameterized skill
npx -y cua-hub skill record export_report
npx -y cua-hub skill run export_report --var file_name=Q4_2026.csv
```

## Cross-Platform Skill

Install the accompanying `SKILL.md` (with Golden Rules & industrial CAD/browser/HITL playbooks) for Claude Code, Cursor, Codex, OpenClaw, or Antigravity:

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

`cua-hub` 是面向 AI Agent 的原生 Rust 跨平台计算机操控操作系统（融合 `--tools super` 8 工具极速面、`run_flow` 多步工作流与零 Token 本地自愈、`Ctrl+Alt+R` 人类演示录制微技能、4 模式原生 CDP 浏览器、Windows UIA / Linux AT-SPI2 无障碍与 Antigravity 式 HITL 暂停恢复）。

本 npm 包为轻量级自动引导壳：首次运行自动按系统架构从 GitHub Releases 拉取对应预编译二进制、强校验 `SHA256SUMS.txt` 并缓存到本地；全程日志仅输出到 `stderr`，可直接用于各类 MCP 客户端一键接入。
