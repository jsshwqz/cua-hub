# cua-hub 完整使用手册 (v0.4.5)

本手册面向开发者与 AI Agent 使用者，覆盖安装与一键自更新、标准跨平台 Skill 挂载、MCP 客户端接入（推荐按需无常驻）、System 1/2 极速浏览器引擎、零模型轨迹微技能编译、桌面原子控制及安全护栏配置。

> **发布状态声明（2026-12-29）**：`v0.4.5` 通过 GitHub Releases 分发，运行 `cua-hub update` 或下载 GitHub Releases 压缩包即可升级。升级到 `v0.4.5+` 后启用租约读写容错、跨重启时钟时间戳清洗、静默摘钩看门狗与 `lease_health`/`hook_liveness` 接管诊断；自 `v0.4.4` 起启用全策略（含 `unrestricted`）人工接管硬门禁、输入钩子回调瘦身与热键健康如实上报（`hotkey_health`）、`Ctrl+Alt+M` 冲突时备用热键池（`Ctrl+Alt+P`/`K`/`F9`）与 `CUA_HUB_CONTROL_HOTKEY` 自定义、`operator_hold` 防 AI 偷解人工锁、`human`/`pointer_control` 的 `self_test` 拟人自测，以及纯 ASCII 中文输入法防串字、`focus_window` 前台真值回读、`window_state` 快照主按钮保留与 `sense` 参数别名容错。npm 与 Official MCP Registry 当前仍提供 `v0.4.1`，待手动同步后更新。

---

## 目录

1. [安装与环境自检](#1-安装与环境自检)
2. [接入 AI Agent（MCP 服务与按需启停）](#2-接入-ai-agentmcp-服务与按需启停)
3. [浏览器自动化实战（4 模式 CDP 与敏感凭证注入）](#3-浏览器自动化实战4-模式-cdp-与敏感凭证注入)
4. [桌面自动化、原子 CLI 与 `then` 动作链](#4-桌面自动化原子-cli-与-then-动作链)
5. [人机共驾（HITL）与 Web 控制台](#5-人机共驾hitl与-web-控制台)
6. [安全机制、策略锁与环境变量](#6-安全机制策略锁与环境变量)
7. [常见问题排查](#7-常见问题排查)

---

## 1. 安装与环境自检

### 方式 A：下载 GitHub Releases 预编译包（推荐）

前往 [Releases 页面](https://github.com/jsshwqz/cua-hub/releases/latest) 下载对应平台压缩包并加入系统 `PATH`：

- **Windows (`x86_64`)**：`cua-hub-windows-x64-0.4.5.zip` → 解压到如 `D:\Tools\cua-hub\` 并把目录加入 `PATH`
- **Linux (`x86_64`)**：`cua-hub-linux-x64-0.4.5.tar.gz` → `tar -xzf cua-hub-linux-x64-0.4.5.tar.gz && sudo mv cua-hub /usr/local/bin/`
- **macOS (`Apple Silicon / Intel`)**：`cua-hub-macos-arm64-0.4.5.tar.gz` 或 `cua-hub-macos-x64-0.4.5.tar.gz`

### 一键本地自更新与标准 Skill 同步 (`update`)

已安装用户无需重新手动下载，随时在终端（或让你的 AI Agent）执行一条命令即可：

```bash
# 仅检查是否有新版本
cua-hub update --check

# 一键拉取 GitHub Releases 最新版，校验 SHA256SUMS.txt 后安全替换当前程序并同步更新本机 SKILL.md
cua-hub update
```

- **Windows 安全热替换**：即使当前 MCP 会话正占用旧 `cua-hub.exe`，更新器也会自动将其重命名为 `.old` 再写入新版本，下一次新会话即刻生效。
- **后台自动更新（不依赖 npm）**：`cua-hub serve` 与 `cua-hub console` 会在后台定期检查 GitHub Releases 最新正式版（默认每 6 小时一次，单实例锁防重复下载）；发现新版后自动下载、校验 `SHA256SUMS.txt`、替换当前二进制并同步已安装的 `SKILL.md`，下次启动生效。网络或替换失败只记录到 stderr，不会影响当前服务，并在后续周期重试；设置环境变量 `CUA_HUB_AUTO_UPDATE=0` 可关闭，`CUA_HUB_UPDATE_CHECK_INTERVAL_SECS` 可调整检查间隔（秒，常驻进程最低按 60 秒执行）。
- **跨平台标准 Skill 目录**：仓库根目录内置标准 `skills/cua-hub/SKILL.md` 与 `.claude-plugin/plugin.json`；执行 `cua-hub update` 时会自动同步更新 `~/.gemini/config/skills/cua-hub/`、`~/.claude/skills/cua-hub/`、`~/.codex/skills/cua-hub/` 与 `~/.agents/skills/cua-hub/` 中已安装的技能文件。

### 方式 B：源码编译（Rust 1.85+）

```bash
git clone https://github.com/jsshwqz/cua-hub.git
cd cua-hub
cargo build --release -p cua-cli --bin cua-hub
```

> Linux 编译前置依赖（Ubuntu / Debian）：
> `sudo apt-get install -y libwayland-dev libpipewire-0.3-dev libclang-dev libegl-dev libgbm-dev libdrm-dev tesseract-ocr`

### 运行环境自检 (`doctor`)

```bash
cua-hub doctor
```

自检会一次性核查主屏幕物理分辨率与 DPI 缩放、键鼠注入权限、模型 API 密钥（`ANTHROPIC_API_KEY` / `OPENAI_API_KEY` / `OPENROUTER_API_KEY`）以及规则路由连通性。

---

## 2. 接入 AI Agent（MCP 服务与按需启停）

`cua-hub` 原生提供 **Stdio 按需模式** 与 **HTTP 共享模式**，**默认无需注册开机自启**：

### 2.1 Stdio 按需模式（强烈推荐，不用即停）

在支持 MCP 的客户端中配置 `cua-hub serve`。**Agent 启动时自动拉起进程，对话或客户端退出时自动释放，零后台常驻**：

```bash
# 一键生成各主流客户端配置 JSON（按客户端自动匹配 mcpServers / mcp_servers 结构）
cua-hub mcp-config --client antigravity --tools all
cua-hub mcp-config --client claude-desktop --tools core
cua-hub mcp-config --client claude-code --tools core
cua-hub mcp-config --client cursor --tools all
cua-hub mcp-config --client codex --tools core
```

示例输出（以 `claude-desktop` + `--tools core` 为例）：

```json
{
  "mcpServers": {
    "cua-hub": {
      "command": "D:\\Tools\\cua-hub\\cua-hub.exe",
      "args": ["serve", "--tools", "core"]
    }
  }
}
```

### 2.2 `--tools super` / `--tools core` / `--tools all` 工具集选择

| 参数 | 暴露工具数量 | 适用场景 |
| :--- | :--- | :--- |
| `--tools super`（推荐默认） | **8 个常驻门面 + 词频自适应原子池** | 8 门面（`sense` / `run_flow` / `extract` / `browser` / `skill` / `human` / `app_fast` / `raw`）常驻；额外直出工具由个人词频、时间衰减、上下文搭配与 App 语境自动学习决定（总 schema 预算默认 ≤24,000 字符，`CUA_HUB_SUPER_BUDGET_CHARS` 可调），顶层结果附 `_next_tools` 实时候选联想；`CUA_HUB_ADAPTIVE_TOOLS=0` 退回纯 8 工具。 |
| `--tools core` | **18 个核心高频工具** | `run_task` / `start_task` / `task_status` / `task_cancel` / `browser_task` / `resume_task` / `capture_screen` / `window_state` / `invoke_element` / `set_element_value` / `browser_open` / `browser_state` / `browser_click` / `browser_type` / `browser_fill_form` / `browser_extract` / `browser_close` / `pointer_control`。 |
| `--tools all`（CLI 默认） | **全部 60 个工具** | 仅在需要细粒度像素/原子工具（`drag`、`mouse_down`、`window_input`）、多标签顺序批量提取（`browser_batch_extract`）、网络/控制台环形日志或历史回放时启用。 |

也可通过环境变量 `CUA_HUB_TOOLS=super`（或 `core` / `all`）覆盖默认值。

### 2.3 HTTP 共享模式（多 Agent 复用同一端点）

```bash
# 建议同时设置 Bearer 鉴权密钥
export CUA_HUB_MCP_TOKEN="your-secret-token"
cua-hub serve --http 127.0.0.1:8765 --tools all
```

对应生成 HTTP 客户端配置：

```bash
cua-hub mcp-config --client codex --http http://127.0.0.1:8765/mcp
```

如需注册系统级常驻/自启模板（仅在专用服务器场景推荐），可通过以下命令生成而不强制启用：

```bash
cua-hub autostart render-template --target systemd --tools core
cua-hub autostart render-template --target powershell --tools all
```

---

## 3. 浏览器自动化实战（4 模式 CDP 与敏感凭证注入）

`cua-hub` 内置原生 Rust Chromium DevTools Protocol (CDP) 引擎，支持 **4 种传输模式**，统一适配 `browser` CLI、`browser-ctl` 原子命令和 MCP `browser_open` / `browser_task`：

| 模式 (`transport`) | 说明与典型场景 | 关键参数 |
| :--- | :--- | :--- |
| `ephemeral`（默认） | 全新隔离临时浏览器 Profile，退出即自动清理，适合一次性抓取与无状态测试 | `--headed`（显示窗口） |
| `persistent` | 持久化本地用户目录（保留登录态、Cookie 与扩展），自动检测锁冲突 | `--profile-dir <DIR>` |
| `cdp_attach` | 附着到用户**已经开启调试端口的真机 Chrome/Edge**，关闭会话时绝不强关原标签页 | `--cdp-url http://127.0.0.1:9222` |
| `steel_api` | 接入自托管 [Steel](https://github.com/steel-dev/steel-browser) 浏览器池 WebSocket 接口 | `--steel-api <URL>` |

### `browser-ctl` 原子命令工作流

```bash
# 1. 打开或附着会话（如附着已开启 --remote-debugging-port=9222 的本机 Chrome）
cua-hub browser-ctl open --session work --transport cdp_attach --cdp-url http://127.0.0.1:9222

# 2. 导航并读取紧凑无障碍候选与文本
cua-hub browser-ctl navigate --session work "https://example.com/login"
cua-hub browser-ctl state --session work

# 3. 安全注入密码：使用 --secret-env 读取环境变量，真实密码永不进入大模型上下文或日志
export MY_PORTAL_PASS="s3cr3t!"
cua-hub browser-ctl type --session work "input[type=password]" --secret-env MY_PORTAL_PASS
cua-hub browser-ctl click --session work "button[type=submit]"

# 4. 一次批量填写表单与结构化抽取数据
cua-hub browser-ctl fill-form --session work --fields-json '[{"ref_id":"f0-4","text":"alice"},{"ref_id":"f0-6","secret_env":"MY_PORTAL_PASS"}]'
cua-hub browser-ctl extract --session work --mode tables

# 5. 读取最近 3 次导航内的控制台错误与脱敏网络请求（Authorization/Cookie 等自动打码）
cua-hub browser-ctl console --session work --limit 30
cua-hub browser-ctl network --session work --limit 50

# 6. 关闭或安全分离会话
cua-hub browser-ctl close --session work
```

### 自然语言浏览器任务与 System 1/2 双模型

```bash
# 默认启用 Text-First 按需截图 + 单轮多动作预测执行
cua-hub browser "打开 Hacker News 提取今日前三篇文章标题" \
  --start-url "https://news.ycombinator.com" --yes

# 可选开启 System 1 快决策模型：常规点击/输入走极速文本模型，低置信度或 eval 自动回落 System 2
cua-hub browser "填写报名表并提交" --system1 "google/gemini-2.5-flash" --yes
```

---

## 4. 桌面自动化、轨迹微技能与 `then` 动作链

### 4.1 多引擎任务与零 LLM 微技能编译 (`skill compile / run`)

```bash
# 自动路由桌面/脚本/视觉/无障碍引擎
cua-hub run "查询本机磁盘剩余空间并汇总" --yes

# 强制指定无障碍语义引擎（自动注入 ui_tree 与 ui_elements）
cua-hub run "在计算器中依次点击 1 + 2 =" --engine access --yes

# 跨引擎流水线编排
cua-hub orchestrate "从目标网页获取发布版本号并保存到 D:\release.txt" --yes

# 将跑通的历史轨迹编译成参数化微技能（纯 Rust 毫秒级复跑，0 LLM Token）
cua-hub skill compile my-macro --run-dir .runs/20261201-120000 --param target=report
cua-hub skill list
cua-hub skill run my-macro --var target=invoice --yes

# 确定性审计流回放（支持 --dry-run 预览）
cua-hub replay .runs/20261130-120000 --dry-run
```

### 4.2 `desktop-ctl` 原子命令行

```bash
# 列出当前窗口与已安装应用
cua-hub desktop-ctl windows --query "Notepad"
cua-hub desktop-ctl apps

# 启动与聚焦窗口（受 FORBIDDEN_APPS 与 HostGuard 保护）
cua-hub desktop-ctl launch "notepad"
cua-hub desktop-ctl focus "记事本"

# 管理应用白名单（存储在 data/app-approvals.json）
cua-hub desktop-ctl approve-app "notepad"
cua-hub desktop-ctl list-approved-apps
cua-hub desktop-ctl revoke-app "notepad"
```

### 4.3 MCP `then` 确定性动作链与防漂移

调用任意非模型类 MCP 工具时，可附带 `then` 数组把多步确定性动作合并为**一次网络往返**执行：

```json
{
  "name": "invoke_element",
  "arguments": {
    "observation_id": "obs-12",
    "window": 657266,
    "index": 4,
    "stop_on_unchanged": true,
    "settle_ms": 150,
    "observe": { "include_screenshot": false },
    "then": [
      { "do": "set_element_value", "index": 7, "text": "hello world" },
      { "do": "key", "combo": "Return" }
    ]
  }
}
```

- `stop_on_unchanged: true`：任一步执行后回读状态为 `effect=unchanged` 时立刻中止链路，防止后续盲操失控。
- **外部输入暂停 (`external_input_detected`)**：如人类在执行间隙移动鼠标或按键，链路立即暂停并返回 `resume_token`；确认画面后调用 `resume_chain` 即可从 `last_verified_step + 1` 恢复。
- **跨源/焦点漂移检测**：意外跳转到陌生域名或窗口焦点漂移时及时中断并告警。

---

## 5. 人机共驾（HITL）与 Web 控制台

### 5.1 启动本地 Web 控制台

```bash
cua-hub console --bind 127.0.0.1:8787
```

浏览器打开 `http://127.0.0.1:8787`（如设置了 `CUA_HUB_MCP_TOKEN`，访问 `/?token=...`），即可使用：

- **实时主屏 JPEG 监控**（显示分辨率、DPI 缩放、光标坐标）
- **在线发起任务**（支持选择引擎与 `--yes` 自动确认开关）
- **SQLite 运行历史（`Runs` & `Steps`）**：实时查看每步动作类型、效果裁决（`changed`/`unchanged`/`paused_human`）与 Token 消耗（`RuntimeLedger`）
- **`paused_human` 接管横幅**：遇到人工介入时顶部自动高亮提示原因，提供**「已处理，继续执行 (Resume)」**与**「终止 (Cancel)」**按钮

### 5.2 CAPTCHA / 登录 / 支付安全交接流程

当引擎遇到以下场景时，**绝不尝试破解或绕过**：
1. 浏览器/视觉策略识别到验证码、登录墙、2FA 或结算付款页（`detect_human_handoff_wall`），或模型主动发出 `call_user` 动作；
2. 任务立即保存当前现场截图、`pause.json` 与 SQLite `status = 'paused_human'`；
3. 人工在浏览器/桌面完成验证或登录后，通过 Web 控制台点击 **Resume** 或由 Agent 调用 MCP 工具 `resume_task { "run_id": "..." }` 清除暂停锁继续推进。

---

## 6. 安全机制、策略锁与环境变量

### 六大内置安全边界

1. **`HostGuard` 与 `FORBIDDEN_APPS`**：阻止对 `cua-hub` 自身进程、祖先宿主终端/IDE，以及 1Password / Bitwarden / KeePass / Keychain 等密码管理工具执行窗口操控。
2. **三级风险确认门禁**：
   - 只读命令静默通过；
   - 中危操作（提交表单、跨域跳转、普通命令）默认询问，可通过 `--yes` 或 `CUA_HUB_YES=1` 放行；
   - 高危操作（`eval` 任意 JS、系统破坏性命令）必须显式传入 `--allow-high` 或通过 MCP Elicitation 人工审批，`--yes` 无法越权。
3. **128-bit CSPRNG 隔离**：页面 DOM、网页文本、无障碍树和 OCR 文本均包在带随机 nonce 的 `<cua-untrusted-...>` 标签内送入模型，阻断提示词注入。
4. **`SecretVault` & `SecretRedactor`**：基于 `aws-lc-rs` 提供 AES-256-GCM 密文保管接口，所有审计 JSONL 日志与终端输出自动清洗 `Bearer` Token 与常见 API Key。
5. **策略锁 (`CUA_HUB_LOCK_POLICY=1`)**：开启后禁止运行时修改 `app-approvals.json` 应用白名单。
6. **监督控制条**：桌面运行默认挂载防截屏控制条（`Ctrl+Alt+O` 显隐，点击 `✕` 优雅中止），真人动键鼠自动暂停；无头批处理可传 `--no-supervise` 或设置 `CUA_HUB_SUPERVISE=0`。

### 完整环境变量参考

| 环境变量 | 默认值 | 说明 |
| :--- | :--- | :--- |
| `ANTHROPIC_API_KEY` | - | Anthropic 原生 Computer Use API 密钥 |
| `OPENAI_API_KEY` / `OPENROUTER_API_KEY` | - | OpenAI 兼容或 OpenRouter 网关密钥 |
| `CUA_HUB_OPENAI_BASE_URL` | `https://api.openai.com/v1` | 自定义 OpenAI 兼容接口地址 |
| `CUA_HUB_MODEL` | `gpt-4o-mini` | 默认视觉/规划模型 |
| `CUA_HUB_TOOLS` | `all` | MCP 工具集配置（`core` 或 `all`） |
| `CUA_HUB_MCP_TOKEN` | - | HTTP / Console 强制 Bearer Token |
| `CUA_HUB_ALLOW_REMOTE` | `0` | 允许非回环绑定（需配合反向代理鉴权） |
| `CUA_HUB_STATE_DB` | `data/cua-hub.db` | SQLite 运行状态与自愈缓存数据库路径 |
| `CUA_HUB_APPROVALS_PATH` | `data/app-approvals.json` | 受控应用白名单文件路径 |
| `CUA_HUB_LOCK_POLICY` | `0` | 设为 `1` 锁定应用白名单只读 |
| `CUA_HUB_BROWSER_MAX_TOKENS` | `700` | 浏览器单步规划输出 Token 上限 |
| `CUA_HUB_BROWSER_TEXT_FIRST` | `1` | 设为 `1` 开启浏览器文本优先按需截图（设为 `0` 强制每步附截图） |
| `CUA_HUB_PROMPT_CACHE` | auto | 对 Anthropic/OpenRouter 自动开启提示词缓存断点（`1` 强制启用） |
| `CUA_HUB_BROWSER_SYSTEM1_MODEL` | - | 可选 System 1 快决策模型标识（空=关闭）；支持同前缀 `_BASE_URL` / `_API_KEY` / `_THRESHOLD` |
| `CUA_HUB_SKILLS_DIR` | `data/skills` | `cua-hub skill compile/run` 持久化目录 |
| `CUA_HUB_BROWSER_INDICATE_MOUSE` | `true` | 有头浏览器执行前系统光标提示 |
| `CUA_HUB_OCR_BACKEND` | `auto` | OCR 后端：`auto` / `windows` / `tesseract` / `none` |
| `CUA_HUB_OCR_LANG` | `eng` | Tesseract 语言包（如 `eng+chi_sim`） |
| `CUA_HUB_YES` | `0` | 设为 `1` 免询问放行中危操作 |
| `CUA_HUB_SUPERVISE` | `1` | 设为 `0` 关闭桌面监督控制条 |

---

## 7. 常见问题排查

- **Windows 下提示浏览器 Profile 目录被锁 (`SingletonLock`)**：目标 Chrome/Edge 目录正被用户窗口占用；改用 `cdp_attach` 附着已打开的调试端口（`--cdp-url http://127.0.0.1:9222`），或指定独立的 `--profile-dir`。
- **高分屏点击偏移**：`cua-hub` 启动即启用 Per-Monitor V2 DPI 感知；若跨多块不同缩放比显示器，请先运行 `cua-hub doctor` 确认各屏物理坐标范围。
- **Linux 下无障碍树为空**：确保桌面会话已开启 `AT-SPI2` D-Bus（Wayland/X11），可运行 CI 同款探针或设置 `NO_AT_BRIDGE=0` 后重试 `cua-hub doctor`。
- **误将普通测试/运维命令阻断**：先用 `--dry-run` 查看动作风险定级；中危动作加 `--yes`，需执行脚本清理/注册等高危动作时确认无误后再显式加 `--allow-high`。
