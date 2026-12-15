# gemini-web-mcp

> Zero-dependency, cross-platform MCP server that turns your logged-in **Gemini Web (`gemini.google.com`)** into an advisor / research subagent for **any** MCP-compatible AI coding agent (**Antigravity, Claude Code, Codex CLI, Cursor, Windsurf, Cline, Gemini CLI, Claude Desktop**, etc.).
>
> **中文简介**：零外部依赖（仅需 Node.js `>= 22`，无需 `npm install`、无需下载 Playwright/Puppeteer），直接复用你本机已登录的 Chrome Gemini 网页版，为任意 MCP AI 编程工具提供“网页版深度调研 / 第二意见评审 / 自定义 Gem”能力，原生支持 Windows、macOS、Linux 与 WSL2（内置防火墙免疫共享目录 IPC 通道）。

---

## 中文快速上手（3 步零依赖接入）

> **前置条件**：已安装 **Node.js `>= 22`** 与 **Chrome / Edge** 浏览器，且能正常访问 `https://gemini.google.com/app`。

```bash
git clone https://github.com/jsshwqz/cua-hub.git
cd cua-hub/integrations/gemini-web-mcp
```

1. **第 1 步：首次用普通 Chrome 登录一次（防 Google OAuth 循环跳转）**
   - **Windows**：双击 `scripts\windows\login-gemini-first.cmd` → 在弹出的独立 Chrome 窗口中登录 `https://gemini.google.com/app` → 正常关闭该窗口。
   - **macOS / Linux**：运行 `./scripts/unix/login-gemini-first.sh` → 登录完成后正常关闭窗口。
   - *说明：登录态会保存在独立的本地 `chrome-profile/` 目录（已写入 `.gitignore`），之后无需反复登录。*
2. **第 2 步：启动带 CDP 调试端口的 Chrome（Windows 会自动拉起 WSL2 中继）**
   - **Windows**：双击 `scripts\windows\start-gemini-chrome.cmd`（需停止中继时双击 `scripts\windows\stop-gemini-relay.cmd`）。
   - **macOS / Linux**：运行 `./scripts/unix/start-gemini-chrome.sh`。
   - 随时运行连通性自检：`node bin/gemini-web-mcp.mjs doctor`（看到 `ok: true` 即打通）。
3. **第 3 步：一键生成并粘贴 MCP 客户端配置**
   - 运行 `node bin/gemini-web-mcp.mjs config`（或指定客户端：`windows` / `wsl` / `linux` / `macos` / `codex` / `claude-desktop` / `claude-code` / `cursor` / `gemini-cli` / `antigravity`），把输出的 JSON/TOML 粘贴到你的 AI 客户端配置中即可。
   - **可选快捷口令**：运行 `node bin/gemini-web-mcp.mjs rules` 打印 6 行规则粘贴进 `AGENTS.md` / `CLAUDE.md` / `GEMINI.md`，之后直接对 AI 说：
     - `gweb 对比 Rust 与 Go 的异步运行时选型` 或 `问网页版 帮我调研 XXX`
     - `网页版二审` / `让网页版审一下`（把当前方案或 Diff 发给网页版做架构评审）
     - `续问网页版 把第 2 点展开讲讲`（复用同一标签页多轮追问）
     - `读网页版`（直接拉回你浏览器里刚打开的 Gemini 回复）

### 5 个 MCP 工具与常见排错

| 工具 / Prompt | 用途 | 关键参数 |
| :--- | :--- | :--- |
| `gemini_web_status` | 检查 Chrome CDP / WSL2 IPC 连通性与已打开的 Gemini 标签页 | `cdp_url`（可选） |
| `gemini_web_ask` | 向 Gemini 网页版发问并回读 Markdown（长任务自动转后台返回 `job_id`） | `prompt`、`session_id`、`new_chat`、`role`、`gem_url`、`wait_sec` |
| `gemini_web_poll` | 轮询长任务（如 Deep Research）的实时生成进度与最终全文 | `job_id`、`wait_sec` |
| `gemini_web_read` | 直接读取指定会话/标签页的最新一轮回复 | `session_id`、`target_id` |
| `gemini_web_sessions` | 查看或清理已绑定的多轮会话（`data/sessions.json`） | `action`（`list`/`clear`） |
| Prompts | `gweb`、`gweb_review`、`gweb_read` | 客户端支持 `/` 斜杠提示时直接调用 |

- **常见排错**：
  - **`doctor` 报未连接**：确认已先执行第 2 步启动脚本；若挂了系统代理，务必保留配置里的 `"NODE_USE_ENV_PROXY": "0"` 避免本机 `127.0.0.1:9222` 流量误走代理。
  - **提示 `needs_human_login` / `needs_human_verification`**：本工具严禁绕过登录或验证码，直接在弹出的 Chrome 窗口手动完成登录/人机校验后让 AI 重试即可。

---

## Features (English Reference)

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
