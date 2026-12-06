---
name: cua-hub
description: Drive Windows, Linux, and macOS desktops or browsers safely via MCP tools or CLI — screenshot, window_state (mode=diff), UIA/AT-SPI2 semantic controls, 4-mode native CDP browser, then chains, and Antigravity HITL pause/resume. Use when the user asks to inspect/operate desktop apps, automate web pages, capture windows, or replay recorded runs.
version: "0.2.4"
license: MIT
compatibility: Requires the `cua-hub` native binary (`v0.2.4+`) installed in PATH or configured via MCP (`cua-hub serve --tools super|core|all`). Works on Windows 10/11, Linux (X11/Wayland + AT-SPI2), and macOS.
---

# cua-hub — Computer Use Operating System for Agents

`cua-hub` exposes the host desktop and a 4-mode native Chromium CDP engine through MCP (`cua-hub serve`) or atomic CLI commands (`browser-ctl`, `desktop-ctl`, `run`, `orchestrate`).

## Quick Setup & On-Demand Lifecycle (Zero Boot Daemon)

1. Generate MCP config for your client (stdio runs **on demand** when the Agent starts and exits cleanly when done):
   ```bash
   cua-hub mcp-config --client antigravity --tools super
   # Other clients: claude-desktop, claude-code, cursor, codex, json
   # Profiles: --tools super (8 orthogonal tools, <1.8k tokens), core (18 tools), all (60 tools)
   ```
2. Prefer `--tools super` (8 high-density tools: `sense`, `run_flow`, `extract`, `browser`, `skill`, `human`, `app_fast`, `raw`) for maximum speed and minimal token overhead; `--tools core` and `--tools all` remain 100% backward-compatible.
3. Keep `cua-hub` and this skill updated locally in one command:
   ```bash
   cua-hub update
   ```

## Golden Operating Rules

1. **Observe Before Acting (`window_state`)**:
   - Prefer `window_state { window, include_text: true, include_screenshot: false }` + `invoke_element` / `set_element_value` over raw screen coordinates.
   - Element indexes belong strictly to the returned `observation_id`; follow `mode=diff` and refresh if `mode=baseline_reset`.
2. **Batch Multi-Step Workflows with `run_flow` (or `then`)**:
   - Prefer `run_flow` to execute 1–30 deterministic desktop/browser steps in ONE MCP round-trip (`focus`, `click`, `invoke`, `type`, `set_value`, `fill_form`, `key`, `secondary`, `navigate`, `wait_for`, `assert`, `extract`, `clipboard_set`, `clipboard_get`, `pause_for_human`), using semantic selectors (`role:Button && name:Save`, `id:...`, `ref:f0-42`, `css:...`) and `background_preferred: true` (non-focus-stealing UIA patterns / background CDP first).
   - Oversized accessibility trees (>6KB) auto-spill to `data/snapshots/` returning an actionable preview + file path so large pages never blow up context.
   - Legacy `then: [{"do": "...", ...}]` chains remain supported; if paused (`paused: true`), call `human { action: "resume_chain", resume_token }` or `resume_chain { resume_token }`.
3. **Browser Sessions (`browser_*` / `browser-ctl`)**:
   - Prefer `cdp_attach` (`cdp_url: "http://127.0.0.1:9222"`) when operating a user's logged-in browser; `browser_close` detaches safely without closing user tabs.
   - Prefer `browser_state` `<frame>-<backendNodeId>` refs (`f0-42`) for `browser_click` / `browser_type` / `browser_fill_form`.
   - Use `browser_fill_form` for multi-field forms (supports `secret_env` per field), `browser_extract` (`tables`/`fields`/`links`/`text`) for zero-screenshot data extraction, and `browser_batch_extract` for up to 8 URLs.
   - Always inject passwords/tokens via `secret_env` (never pass raw secrets in `text` or prompts).
4. **Zero-LLM Micro-Skills & Human Demo Recorder (`skill` MCP tool / `cua-hub skill`)**:
   - Record human demonstrations (`Ctrl+Alt+R`, `[● 录制]`/`[■ 停止]`, or `skill { action: "record_start" | "record_stop" | "record_status" }`) or compile `run_flow` steps (`skill { action: "compile", name, steps, params }`) into parameterized micro-skills under `data/skills/`, and replay them with zero LLM tokens and local self-healing (`self_heal: true`) via `skill { action: "run", name, vars }`.
5. **Antigravity HITL (`paused_human`), Teach Cursor & Control Switch**:
   - Never bypass CAPTCHAs, login/2FA prompts, or checkout payment walls. When paused (`paused_human`), instruct the user to complete the gate and resume via `resume_task { run_id }` or Web Console (`cua-hub console --bind 127.0.0.1:8787`).
   - Use `pointer_control` (`status`, `acquire`, `release`, `toggle`, `configure`) or `cua-hub desktop-ctl control` to arbitrate Human/AI mouse ownership (`manual` vs `auto_yield`) and toggle Teach Mode (`motion: "smooth"`, `visual_cursor: true` for capture-immune AI halo & click ripples). Global hotkeys on Windows: `Ctrl+Alt+M` switches Human/AI control lease, `Ctrl+Alt+T` toggles Teach cursor, `Ctrl+Alt+O` toggles the supervision bar.
   - `HostGuard` and `FORBIDDEN_APPS` block targeting self/ancestor terminals or password managers; high-risk actions always require explicit user confirmation (`--allow-high` / MCP Elicitation).
