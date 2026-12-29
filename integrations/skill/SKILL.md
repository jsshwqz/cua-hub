---
name: cua-hub
description: Drive Windows, Linux, and macOS desktops, industrial CAD/PLC apps (EPLAN, STEP 7-Micro/WIN SMART, FreeCAD), and 4-mode Chromium CDP browsers safely via MCP or CLI — Text-First sense/window_state with instant active_dialog, 1-30 step run_flow with zero-token self-healing & automatic repeated-dialog drain, demo recorder micro-skills, and Antigravity HITL pause/resume.
version: "0.4.6"
author: jsshwqz
license: MIT
compatibility: Requires the `cua-hub` native binary (`v0.4.6+`) installed from GitHub Releases (`cua-hub serve --tools super|core|all`). The legacy npm `npx cua-hub` entry may lag behind. Works on Windows 10/11, Linux (X11/Wayland + AT-SPI2), and macOS.
---

# cua-hub — Computer Use Operating System for AI Agents

`cua-hub` bridges AI agents to the host desktop (Windows UIA, Linux AT-SPI2, WGC/PrintWindow capture, physical input, human takeover) and a 4-mode native Chromium CDP engine through MCP (`cua-hub serve`) or atomic CLI subcommands (`browser-ctl`, `desktop-ctl`, `skill`, `run`, `orchestrate`).

## 1. Quick Setup & Tool Profile Selection (Zero Boot Daemon)

`cua-hub` runs **on demand** over `stdio` (spawns when the Agent starts, exits cleanly when done):

```bash
# Recommended: --tools super (8 base facades + learned adaptive atomic pool, default schema budget <=24,000 chars — ~73% smaller than all)
cua-hub mcp-config --client antigravity --tools super
# Other clients: claude-desktop, claude-code, cursor, codex, json
# Other profiles: --tools core (18 tools), --tools all (60 tools, 100% backward-compatible)

# One-command self-update (verifies SHA256SUMS.txt + syncs local SKILL.md)
cua-hub update
```

| Profile | Tools | Schema Budget | Best For |
| :--- | :--- | :--- | :--- |
| **`super`** *(Recommended)* | 8 facades (`sense`, `run_flow`, `extract`, `browser`, `skill`, `human`, `app_fast`, `raw`) **+ adaptive high-frequency atomic tools** | **<=24k chars default budget** (env `CUA_HUB_SUPER_BUDGET_CHARS`, `9k..80k`) | Daily coding/desktop/browser agents wanting low context cost without losing direct atomic tools |
| **`core`** | 18 essential desktop, CDP browser, task & `pointer_control` tools | ~5.2k tokens | Legacy MCP clients expecting flat tool names (`window_state`, `browser_open`, etc.) |
| **`all`** | Full 60-tool catalog (`super` + `core` + fine-grained mouse/key/replay) | ~10k tokens | Deep debugging, custom canvas mouse-down/up sequences, run replay |

---

## 2. Golden Operating Rules

0. **Adaptive Dynamic Tools in `--tools super` (IME-like learning + live `_next_tools`)**:
   - `super` keeps the 8 facades stable and dynamically lists your most-used/recent/context-matching atomic tools (personal decayed frequency + session momentum + tool pairing + current app/domain). Tool count is budget-driven, not fixed at 8.
   - You can ALWAYS call any of the 60 tools directly by exact name via `tools/call` (the server never blocks unlisted atomic tool names), or via `skill { action: "invoke", tool: "<name>", args: {...} }`. Use `human { action: "status" | "acquire" | ... }` directly for `pointer_control` operations.
   - Find tools with `skill { action: "discover", query: "<keywords>" }` (supports multi-word queries and Chinese synonyms like `截图`, `点击`) or `skill { action: "recommend", goal: "<what you want to do>" }`.
   - Read the compact **`_next_tools`** array attached to top-level tool results: it is a live "candidate strip" of likely next-step tools tailored to the current context (works mid-session without re-fetching `tools/list`).
   - Usage habits persist across processes in `tool_usage_profile.json` next to `control_prefs.json`. `skill { action: "evolve" }` consolidates decayed memory and reports promoted/demoted direct tools. Set `CUA_HUB_ADAPTIVE_TOOLS=0` to fall back to the classic fixed 8-tool list.

1. **Text-First Wide Read + Instant `active_dialog` (`sense` / `window_state` — No Piecemeal Polling)**:
   - Always inspect UIA/AX structure before screenshots (`include_screenshot: false`), and **read wide & deep in a single round**: pass `include_related: true`, `interactive_only: true`, `max_nodes: 400`, and `depth: 16`.
   - Even when `include_related` is omitted, `window_state` / `sense` automatically expands an active modal popup and returns a top-level **`active_dialog`** summary (`title`, `body`, `buttons`, `high_risk`, `auto_learnable`) so you can dismiss a first-time popup immediately in 1 turn without an extra `sense` or screenshot round-trip.
   - Oversized trees (>6KB) automatically spill to `data/snapshots/<id>.txt` with an inline interactive summary so wide reads never blow up context. Issue independent reads (`sense`, `extract { mode: "batch" }`, `clipboard_get`) **in parallel in the same turn**.
   - Element indexes (`index:12`) belong strictly to their `observation_id`. Request screenshots (`include_screenshot: true` or `raw { action: "capture_window" }`) only for `<canvas>` / schematic viewports / visual layout verification.
2. **Anticipatory `run_flow` Chaining + Zero-Wait Repeated-Dialog Auto-Drain**:
   - **Automatic repeated-dialog memory (v0.4.0+)**: Once you dismiss a benign alert/confirmation popup (non-high-risk, no editable form fields) via `Return`/`Escape`/button click (in `run_flow` or standalone `raw`/`key`/`click`), `cua-hub` automatically remembers its fingerprint in-session and **drains the 2nd..16th consecutive identical repeat locally in milliseconds with 0 LLM calls** (varying-ID alerts promote after 2 identical dismissals; destructive/payment/CAPTCHA/2FA/password dialogs are ALWAYS blocked). Use `human { action: "dialog_rules", op: "list" | "add" | "remove" | "clear_session", rule: {...} }` to inspect or pin persistent rules.
   - **Predict the UI state machine**: when triggering actions known to open dialogs or confirmation prompts (New, Open, Save, Overwrite, Properties, Import, Compile), chain the **entire cross-dialog sequence** inside **one** 2–30 step `run_flow`: use `wait_for -> fill_form / key Return` for guaranteed dialogs, and use **`{ "op": "if_dialog", "combo": "Return", "timeout_ms": 900 }`** (optional `title_contains`/`text_contains`/`selector`) for conditional popups so `Return` is ONLY sent when a popup actually appears (zero stray keys into CAD/PLC editors!). Set `observe_after: true` when you need the post-flow state — **never click once and burn another round-trip taking screenshots or re-sensing predictable popups**.
   - Prefer semantic selectors (`role:Button && id:SaveBtn`, `role:MenuItem && name:Export && container:File`, `ref:f0-42`, `css:#submit`, `text=Confirm`) with `background_preferred: true` (non-focus-stealing UIA patterns / background CDP first).
   - `self_heal: true` (default) recovers locally with **0 LLM tokens** when controls shift: `StateDb::element_cache` -> live UIA/AT-SPI or Browser AX anchor match (strictly guarded against fuzzy-matching destructive `Delete`/`Remove`/`删除`/`格式化` buttons) -> window-relative `rel_xy` fallback.
3. **Keyboard-First & Focus Discipline (Milliseconds vs. Mouse Coordinate Hunting)**:
   - **Use keyboard whenever possible**: prefer shortcuts (`ctrl+s`, `ctrl+o`, `ctrl+f`, `f5`), form navigation (`Tab`, `Shift+Tab`, `Space`), and **instant modal dialog dismissal (`Return` to confirm default OK/Yes, `Escape` to cancel, `alt+y` / `alt+n` / `alt+o` mnemonics)** instead of scanning trees and moving the mouse to click `OK`/`Cancel` buttons.
   - **Focus rules**:
     - Background UIA pattern steps (`invoke`, `set_value` with `background_preferred: true`) require **no foreground focus** and do not steal focus.
     - Physical keyboard steps (`key`, `type`) go to the OS foreground window: place `{ "op": "focus", "window": "..." }` **once at step 0** of `run_flow` when switching to an app. Modal confirmation popups spawned by an already-focused window **automatically receive OS keyboard focus** — send `{ "op": "key", "combo": "Return" }` (or `"Escape"`) directly without re-querying focus or clicking the dialog.
4. **Human Demo Recorder -> Parameterized Micro-Skills (`skill`)**:
   - For repetitive or domain-specific GUI sequences, let the human demonstrate once (`Ctrl+Alt+R`, `[● 录制]`/`[■ 停止]` on the supervision bar, or `skill { action: "record_start", name: "..." }` -> `skill { action: "record_stop" }`).
   - `demo_recorder` resolves live UIA controls before menus/dialogs close, extracts typed literals into `{{param}}` variables with `defaults`, isolates password fields into `secret_env`, and saves to `data/skills/<name>.json` for 0-token replay via `skill { action: "run", name: "...", vars: {...} }`.
5. **Safe 4-Mode CDP Browser & Zero-Leak Secrets**:
   - Prefer `cdp_attach` (`cdp_url: "http://127.0.0.1:9222"`) to reuse the user's logged-in browser (`browser_close` detaches without closing user tabs).
   - Inject credentials exclusively via `secret_env: "ENV_VAR_NAME"` inside `run_flow` / `browser_fill_form` / `browser_type` — never put plaintext passwords or tokens in tool arguments.
6. **Antigravity HITL, Teach Mode & Control Arbitration (`human` / `pointer_control`)**:
   - Never attempt to solve or bypass CAPTCHAs, 2FA/login challenges, or payment walls. Insert `{ "op": "pause_for_human", "reason": "..." }` in `run_flow` (or wait on `paused_human`) and resume via `human { action: "resume_chain", resume_token }` / `human { action: "resume_task", run_id }`.
   - Respect Human control ownership (`Ctrl+Alt+M` toggles `[AI 控]`/`[人工控]`; `Ctrl+Alt+V` or the Windows System Tray icon cycles zero-obstruction click-through `visual_mode`: `ambient` 4-edge aurora glow + 2nd pointer / `cursor_only` / `border_only` / `off`; `Ctrl+Alt+T` toggles smooth Teach glide; `Ctrl+Alt+O` toggles the full supervision bar). Never target `FORBIDDEN_APPS` (password vaults) or host terminals (`HostGuard`).

---

## 3. End-to-End Scenario Playbooks

### Scenario A — Industrial CAD / PLC Software (EPLAN, STEP 7-Micro/WIN SMART, FreeCAD)

Engineering tools combine standard Win32/UIA ribbons & property dialogs with custom graphical schematic/ladder canvases:

1. **Wide-read window + any owned modal dialogs in ONE call (zero screenshot)**:
   ```json
   {
     "tool": "sense",
     "arguments": {
       "target": "window",
       "window": "EPLAN",
       "include_related": true,
       "interactive_only": true,
       "max_nodes": 400,
       "depth": 16
     }
   }
   ```
2. **Anticipate dialogs & confirm via keyboard in ONE `run_flow` batch (no mid-flow screenshot/re-sense)**:
   ```json
   {
     "tool": "run_flow",
     "arguments": {
       "window": "SMART",
       "observe_after": true,
       "steps": [
         { "op": "focus", "window": "SMART" },
         { "op": "key", "combo": "ctrl+s" },
         { "op": "if_dialog", "title_contains": "Save", "combo": "Return", "timeout_ms": 1000 },
         { "op": "key", "combo": "ctrl+f" },
         { "op": "wait_for", "control": "role:Edit && name:Find what", "timeout_ms": 2500 },
         { "op": "set_value", "selector": "role:Edit && name:Find what", "text": "Q0.0" },
         { "op": "key", "combo": "Return" }
       ]
     }
   }
   ```
3. **Learn complex symbol placement / ladder rungs from a 10-second human demo**:
   - Call `skill { action: "record_start", name: "insert_motor_circuit" }` (hands mouse/keyboard lease to Human).
   - Human places the macro/rung once in EPLAN or SMART and presses `Ctrl+Alt+R` (or clicks `[■ 停止]`).
   - Call `skill { action: "record_stop", name: "insert_motor_circuit" }` -> inspect extracted `params` (`defaults`) -> replay for 20 channels in seconds with `skill { action: "run", name: "insert_motor_circuit", vars: { "tag_name": "KM2" } }`!

### Scenario B — Logged-In Web Portal Form Fill + Zero-Screenshot Table Extraction

```json
{
  "tool": "browser",
  "arguments": { "action": "open", "session_id": "erp", "transport": "cdp_attach", "cdp_url": "http://127.0.0.1:9222" }
}
```
```json
{
  "tool": "run_flow",
  "arguments": {
    "session_id": "erp",
    "steps": [
      { "op": "navigate", "url": "https://erp.internal.example/orders" },
      {
        "op": "fill_form",
        "fields": [
          { "selector": "#date_from", "text": "2026-12-01" },
          { "selector": "#api_token", "secret_env": "ERP_QUERY_TOKEN" }
        ],
        "submit": true
      },
      { "op": "wait_for", "text_contains": "Total Orders", "timeout_ms": 8000 },
      { "op": "extract", "mode": "tables", "limit": 50, "save_as": "orders_table" }
    ]
  }
}
```

### Scenario C — Parallel Multi-URL Background Extraction (Zero Focus Stealing)

```json
{
  "tool": "extract",
  "arguments": {
    "source": "browser",
    "mode": "batch",
    "urls": [
      "https://docs.example.com/plc-instructions",
      "https://docs.example.com/modbus-registers"
    ],
    "limit": 30
  }
}
```

### Scenario D — Clean HITL Hand-Off on Login / 2FA / Confirmation Gate

```json
{
  "tool": "run_flow",
  "arguments": {
    "session_id": "portal",
    "steps": [
      { "op": "navigate", "url": "https://portal.example.com/settings" },
      { "op": "pause_for_human", "reason": "Please complete SSO + 2FA in the open browser tab, then ask me to continue." },
      { "op": "extract", "mode": "fields", "save_as": "profile_fields" }
    ]
  }
}
```
When the user confirms completion, resume seamlessly from step 2 without re-running step 0:
```json
{ "tool": "human", "arguments": { "action": "resume_chain", "resume_token": "flow-pause-1" } }
```
