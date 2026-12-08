# dsh-plugin-cua-hub

> Native Rust computer use, human demo recorder, and 4-mode CDP browser bridge for **DeepSeek Harness (`dsh`)** — powered by [cua-hub](https://github.com/jsshwqz/cua-hub).

## Install

### Inside DSH Desktop / `dsh web`

1. Open **Plugins → Add plugin** (or search **`cua-hub`** in **dsh-market**).
2. Or install from GitHub:
   ```sh
   dsh plugin --profile desktop add dsh-plugin-cua-hub
   ```

## How Binary Resolution Works

When a tool is invoked for the first time, the plugin starts `cua-hub serve --tools <super|core|all>` over stdio using the first available binary:

1. Configured `binaryPath` (in plugin config)
2. `CUA_HUB_BIN` environment variable
3. `cua-hub` found on `PATH`
4. Version-pinned cache (`~/.cache/cua-hub/bin/v0.2.6/` or `%LOCALAPPDATA%\cua-hub\bin\v0.2.6\`)
5. Automatic download from official [GitHub Releases](https://github.com/jsshwqz/cua-hub/releases) with strict `SHA256SUMS.txt` verification

## Registered Tools (14)

| Tool | Purpose |
| :--- | :--- |
| `cua_hub_list_windows` | List visible windows (`id`, `title`, `app`, bounds, focused) |
| `cua_hub_window_state` | Observe window accessibility tree (diffed, >6KB auto-spill) + optional screenshot |
| `cua_hub_invoke_element` | Invoke UI control by `observation_id` + `element_index` |
| `cua_hub_set_element_value` | Set text/value on UI control by `element_index` |
| `cua_hub_browser_open` | Open/attach 4-mode CDP browser (`ephemeral` / `persistent` / `cdp_attach` / `steel_api`) |
| `cua_hub_browser_navigate` | Navigate active browser tab to validated URL |
| `cua_hub_browser_state` | Read compact browser AX tree (`f0-N` refs) + optional screenshot |
| `cua_hub_browser_click` | Click browser element by `ref_id` or selector |
| `cua_hub_browser_type` | Type into browser element (supports `secret_env`) |
| `cua_hub_browser_close` | Close or detach browser session safely |
| `cua_hub_pointer_control` | Switch Human/AI control lease & configure smooth teach pointer / halo |
| `cua_hub_run_flow` | Execute 1–30 deterministic desktop/browser steps in 1 round-trip with 0-token local self-healing |
| `cua_hub_skill` | Record human demos (`record_start`/`record_stop`/`record_status`), compile & replay 0-token micro-skills |
| `cua_hub_call` | Call any `cua-hub` MCP tool (`sense`, `extract`, `browser`, `human`, `app_fast`, `raw`, etc.) |

## Config Options

- `binaryPath` (`string`, default `""`): Custom path to local `cua-hub` / `cua-hub.exe`.
- `toolset` (`"super" | "core" | "all"`, default `"all"`): Passed to `cua-hub serve --tools`.
- `timeoutMs` (`number`, default `60000`): Per-tool MCP call timeout in ms.
- `cacheDir` (`string`, default `""`): Override binary download cache directory.

---

## 中文说明

`dsh-plugin-cua-hub` 是 DeepSeek Harness (`dsh`) 的原生 DSH 插件包，通过 stdio MCP 桥接原生 Rust 引擎 [cua-hub](https://github.com/jsshwqz/cua-hub)，共注册 **14 个高可用工具**（覆盖桌面 UIA / AT-SPI2、`cua_hub_run_flow` 多步自愈工作流、`cua_hub_skill` 人类演示录制与零 Token 微技能复跑、人机控制权切换 `cua_hub_pointer_control`、4 模式原生 CDP 浏览器，以及可直调全部 60 个底层能力的 `cua_hub_call` 入口）。首次调用时自动复用本机 `cua-hub` 或从 GitHub Releases 下载并校验 `SHA256SUMS.txt` 后启动。
