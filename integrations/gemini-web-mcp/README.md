# gemini-web-mcp

> Zero-dependency, cross-platform MCP server that turns your logged-in **Gemini Web (`gemini.google.com`)** into an advisor / research subagent for **any** MCP-compatible AI coding agent (**Antigravity, Claude Code, Codex CLI, Cursor, Windsurf, Cline, Gemini CLI, Claude Desktop**, etc.).

## Features

- **Zero dependencies**: Pure Node.js (`>= 22`, built-in `fetch` & `WebSocket`). No `npm install`, no Puppeteer/Playwright binary downloads.
- **Cross-OS & WSL2-native**:
  - **Windows / macOS / Linux**: Connects directly to local Chrome CDP (`http://127.0.0.1:9222`).
  - **WSL2 → Windows Chrome**: Includes a zero-dependency TCP + **firewall-immune shared-directory IPC relay** (`scripts/windows/cdp-wsl-relay.mjs`) so WSL2 agents seamlessly drive your Windows Chrome even behind Windows Defender Firewall, VPNs, or WARP.
- **Named multi-turn sessions**: Reuse the same Gemini tab via `session_id` across follow-ups—and even across different MCP clients sharing `data/sessions.json`.
- **Background polling for long tasks**: Automatically backgrounds long generations (e.g. Deep Research) with `job_id` + `gemini_web_poll` so MCP calls never time out.
- **High-fidelity Markdown extraction**: Converts rendered Gemini responses (fenced code blocks with language tags, tables, lists, headings, links) cleanly to Markdown without touching your system clipboard.
- **Strict HITL safety**: Never reverse-engineers private APIs, never scrapes cookies, and never bypasses logins or CAPTCHAs—immediately pauses with `needs_human_login` / `needs_human_verification` for human action.
- **Standard MCP Tools + MCP Prompts**:
  - **Tools**: `gemini_web_status`, `gemini_web_ask`, `gemini_web_poll`, `gemini_web_read`, `gemini_web_sessions`
  - **Prompts**: `gweb`, `gweb_review`, `gweb_read`

---

## Quick Start

### Step 1: Sign in once (clean normal Chrome, no debug flags)

> **Why two steps?** Google OAuth often rejects completing sign-in on a Chrome instance launched directly with `--remote-debugging-port` (causing a redirect loop back to the logged-out page). Signing in once in normal Chrome with an isolated `--user-data-dir`, closing Chrome, and then relaunching with `--remote-debugging-port=9222` persists the login session reliably.

- **Windows**: Double-click `scripts\windows\login-gemini-first.cmd` → sign in to `https://gemini.google.com/app` → close that Chrome window normally.
- **macOS / Linux**: Run `./scripts/unix/login-gemini-first.sh` → sign in → close Chrome normally.

### Step 2: Launch Chrome with CDP enabled

- **Windows (also starts WSL2 IPC/TCP relay)**: Double-click `scripts\windows\start-gemini-chrome.cmd`
- **macOS / Linux**: Run `./scripts/unix/start-gemini-chrome.sh`

Verify connectivity anytime:
```bash
node bin/gemini-web-mcp.mjs doctor
```

### Step 3: Add to any MCP client

Print tailored snippets for your platform:
```bash
node bin/gemini-web-mcp.mjs config
```

#### Standard JSON (Claude Code / Cursor / Windsurf / Claude Desktop / Gemini CLI / Antigravity)
```json
{
  "mcpServers": {
    "gemini_web": {
      "command": "node",
      "args": ["/path/to/gemini-web-mcp/bin/gemini-web-mcp.mjs"],
      "env": {
        "NODE_USE_ENV_PROXY": "0"
      }
    }
  }
}
```

#### Standard TOML (Codex CLI — `~/.codex/config.toml`)
```toml
[mcp_servers.gemini_web]
command = "node"
args = ["/path/to/gemini-web-mcp/bin/gemini-web-mcp.mjs"]

[mcp_servers.gemini_web.env]
NODE_USE_ENV_PROXY = "0"
```

#### Remote Linux Server (SSH reverse tunnel)
Forward your local Chrome CDP port `9222` to a remote Linux box:
```bash
ssh -R 9222:127.0.0.1:9222 user@your-server
```

---

## Optional Short Triggers (`AGENTS.md` / `CLAUDE.md`)

Run `node bin/gemini-web-mcp.mjs rules` to print a 6-line trigger block you can paste into any agent's rules file (`gweb <task>`, `问网页版 <任务>`, `网页版二审`, `读网页版`, etc.).

---

## Environment Variables

| Variable | Description |
| :--- | :--- |
| `GEMINI_CDP_URL` | Explicit CDP endpoint override (e.g. `http://127.0.0.1:9222` or `ipc:///path/to/ipc`). |
| `GEMINI_CDP_IPC_DIR` | Override shared IPC directory for WSL2 ↔ Windows relay. |
| `GEMINI_WEB_MCP_DATA_DIR` | Override directory for `sessions.json` (default: `<repo>/data`). |
| `NODE_USE_ENV_PROXY` | Set to `"0"` so local CDP requests bypass system HTTP proxies. |

---

## Disclaimer & Compliance

This tool automates your **own** local Chromium browser over standard Chrome DevTools Protocol (CDP). It does not extract cookies, spoof requests, reverse-engineer undocumented endpoints, or bypass authentication/CAPTCHAs. Users are responsible for complying with Google's Terms of Service and usage limits.

## License

MIT — see [LICENSE](./LICENSE).
