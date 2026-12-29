<p align="center">
  <img src="assets/hero-banner.svg" alt="cua-hub — 面向 AI Agent 的原生 Rust 多引擎计算机操控操作系统" width="100%" />
</p>

<p align="center">
  <a href="https://github.com/jsshwqz/cua-hub/releases/latest"><img src="https://img.shields.io/github/v/release/jsshwqz/cua-hub?style=flat-square&color=38BDF8&label=release" alt="Latest Release"></a>
  <a href="https://github.com/jsshwqz/cua-hub/actions/workflows/ci.yml"><img src="https://github.com/jsshwqz/cua-hub/actions/workflows/ci.yml/badge.svg" alt="CI Status"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-34D399.svg?style=flat-square" alt="MIT License"></a>
  <img src="https://img.shields.io/badge/platform-Windows%20%7C%20Linux%20%7C%20macOS-818CF8.svg?style=flat-square" alt="Platforms">
  <img src="https://img.shields.io/badge/Rust-1.85%2B-F59E0B.svg?style=flat-square" alt="Rust 1.85+">
  <img src="https://img.shields.io/badge/MCP-8%20Super%20%7C%2018%20Core%20%7C%2060%20All-A78BFA.svg?style=flat-square" alt="MCP Tools">
  <a href="https://glama.ai/mcp/servers/jsshwqz/cua-hub"><img src="https://glama.ai/mcp/servers/jsshwqz/cua-hub/badges/score.svg" alt="Glama MCP Server"></a>
</p>

> [!IMPORTANT]
> **发布状态（2026-12-30）**：`v0.4.6` 通过 **GitHub Releases** 分发（下载下方预编译包或运行 `cua-hub update` 即可升级）。本版本上线 **`super` 档输入法式自适应动态工具池**：在 8 个常驻门面之外，按个人半衰期词频、近期动量、动作搭配与 App/任务上下文在预算内自动装入高频原子工具（默认总 schema 预算 ≤24,000 字符，个数不写死），顶层工具结果附实时 `_next_tools` 候选联想，并升级 `skill`（混合检索 `discover`、`recommend`、`invoke`、`evolve` 自进化报告）；搭配 `mcp-web-bridge v0.2.0` 可在网页 Gemini 桥接链路直接透传未列出的动态原子工具（`CUA_HUB_ADAPTIVE_TOOLS=0` 可退回纯 8 工具）。`core`（18）与 `all`（60）档位保持不变。npm 与 Official MCP Registry 当前仍为 `v0.4.1`，待维护者手动同步。

<p align="center">
  <a href="#核心亮点">核心亮点</a> ·
  <a href="#系统架构">系统架构</a> ·
  <a href="#安全执行与人机共驾闭环">HITL 闭环</a> ·
  <a href="#核心引擎矩阵">核心引擎</a> ·
  <a href="#3-分钟快速上手">快速上手</a> ·
  <a href="#最佳实践与四大实战场景范例">实战范例</a> ·
  <a href="#mcp-60-工具三档全景">MCP 工具</a> ·
  <a href="#gemini-网页版通用-mcp-gemini-web-mcp">Gemini Web MCP</a> ·
  <a href="docs/USAGE.md"><strong>完整使用手册</strong></a>
</p>

---

> **不做新的 Agent 基础模型，做面向 Agent 的计算机操控“操作系统”。**
>
> 大模型直接操控计算机往往面临四重困境：纯视觉坐标漂移、无障碍树遇到无名控件失效、浏览器自动化受困于跨域 iframe / 遮罩、系统命令缺少越权护盾。`cua-hub` 以纯原生 Rust 构建统一操作系统抽象与编排中枢，让同一任务在**视觉（Vision）**、**浏览器（CDP）**、**无障碍（Access）**、**确定性脚本（Code）**与**结构化感知（Perception）**之间无缝协同，并原生暴露 **三档按需 MCP 工具面（8 Super / 18 Core / 60 All）**、**人类演示录制微技能**、**标准跨平台 Skill 壳**与**原子 CLI**。

---

## 核心亮点

| 能力维度 | 关键特性 | 工程价值 |
| :--- | :--- | :--- |
| **极速底层热路径** | 零像素显示指标、去重截屏（`3→1`）、线程局部 UIA 复用 & 窗口直达、单次 `SendInput` 批量注入 | 桌面控件与高频键鼠操作提速 **3×～20×**，Console/MCP 后台 CPU 降 **70%+**。 |
| **System 1/2 & 多动作浏览器** | Text-First 按需截图、`f0-N` `ref_id` 直连、单轮 4 步预测执行、可选 System 1 快慢脑 + PromptCache | 浏览器任务提速 **3×～5×**，Token 成本直降 **60%～80%**；支持 `browser_fill_form` / `browser_extract` / 8-URL 后台多标签批量提取。 |
| **8 工具极速面 & 本地自愈 `run_flow`** | `--tools super`（8 正交门面常驻 + 词频/上下文自学习原子池，Schema 预算 ≤24,000 字符可调）+ `run_flow` 单次 1–30 步混合工作流 + 三级零 Token 本地自愈（`self_heal`） + `data/snapshots/` 大树自动落盘 | 往返次数直降 **5×～10×**，Prompt 成本省 **80%+**；控件微改版自动靠 `element_cache` / 锚点模糊匹配 / `rel_xy` 毫秒级恢复（内置高危按钮熔断守卫）。 |
| **人类演示录制 → 零模型微技能** | `Ctrl+Alt+R` / 控制条 `[● 录制]/[■ 停止]` / MCP `skill(record_start/stop)` 实时采集键鼠与弹窗 UIA 语义，一键编译为带 `{{param}}` 默认值的 `run_flow` 微技能 | 人类演示 10 秒即可教会 AI 复杂行业软件宏操作；密码框自动转 `secret_env`；复跑 **0 LLM 调用、0 Token**。 |
| **标准 Skill 与一键更新** | 原生提供 `skills/cua-hub/SKILL.md` + `.claude-plugin/plugin.json` + `cua-hub update`（`SHA256SUMS.txt` 校验） | 一套仓库兼容各大 Skill/Plugin 市场；支持 Windows `.old` 安全热替换并同步更新本机 Skill。 |
| **可视教学光标与人机切权** | 平滑弧线轨迹（Teach Mode）+ `WDA_EXCLUDEFROMCAPTURE` AI 专属光环/波纹 + `Ctrl+Alt+M` / 控制条 `[AI 控]/[人工控]` + `pointer_control` | 人类可清晰观摩 AI 鼠标操作轨迹，且一键锁权给人类后 AI 彻底停手、绝不抢鼠标。 |
| **Antigravity 式 HITL** | `CallUser` 原语 + CAPTCHA / 登录 / 2FA / 支付拦截自动进入 `paused_human` | 绝不尝试暴力绕过验证墙；保留截图现场并在 Console / MCP `resume_task` 一键续跑。 |
| **纵深安全防御与按需 MCP** | `HostGuard` + `FORBIDDEN_APPS` + AES-256-GCM + 128-bit Nonce 隔离 + Stdio 按需 `--tools core\|all` | 防误伤宿主与密码库；不用即停零常驻；`--tools core` 仅暴露 18 个核心工具大幅省 Token。 |

---

## 系统架构

<p align="center">
  <img src="assets/architecture.svg" alt="cua-hub 分层系统架构" width="100%" />
</p>

---

## 安全执行与人机共驾闭环

<p align="center">
  <img src="assets/hitl-flow.svg" alt="cua-hub 安全执行与 Antigravity 式 HITL 闭环" width="100%" />
</p>

---

## 核心引擎矩阵

| 引擎 | 触发与路由条件 | 技术底座 | 核心优势 |
| :--- | :--- | :--- | :--- |
| **Vision 视觉引擎** | 默认路由 / `--engine vision` | Anthropic Computer Use / OpenAI 兼容网关 / 本地 VLM | 跨应用通用 GUI 交互；支持 `PromptCache` 断点复用与 `BatchPrune` 经济裁剪；自动 DPI 物理折算。 |
| **Browser 浏览器引擎** | 含 URL / 网页关键词，或 `browser` / `browser-ctl` | 原生 Rust Chromium DevTools Protocol (CDP) | 4 模式传输、OOPIF & Shadow DOM 穿透、8 个细粒度 MCP 工具、环形网络/控制台日志、`secret_env` 注入。 |
| **Access 无障碍引擎** | 含无障碍 / 控件名 / `AutomationId` 关键词，或 `--engine access` | Windows UIA（含超时与挂死探针） / Linux AT-SPI2 | 毫秒级语义直达；自动闭合注入 `ui_tree` 与 `ui_elements`；支持 `InvokeElement` / `SetElementValue`。 |
| **Code 脚本引擎** | 含命令 / 脚本 / 诊断 / 批量数据处理等关键词 | PowerShell / Bash 确定性执行沙箱 | 比纯视觉截屏快两个数量级；全量经由三级风险门禁定级校验。 |
| **Perception 感知引擎** | `ui_elements: true` 或 Access 路由自动激活 | Set-of-Mark 点阵标注 + `Media.Ocr` / Tesseract + IoU 去重 | 将视觉像素与无障碍树统一编号归一，大模型只按编号决策，消除绝对坐标幻觉。 |

---

## 3 分钟快速上手

> 📘 完整配置、按需启停方案与实战范例请查阅 **[完整使用手册 (`docs/USAGE.md`)](docs/USAGE.md)**。

### 1. 安装与接入（推荐 GitHub Releases，不依赖 npm）

`cua-hub` 的官方主分发渠道是 **GitHub Releases**，直接下载预编译包即可使用，不依赖 npm 登录或 npm 注册表：

- **下载预编译包（全平台推荐）**：从 [GitHub Releases](https://github.com/jsshwqz/cua-hub/releases/latest) 下载对应系统的压缩包，解压后放入 `PATH`（如 `D:\Tools\cua-hub\` 或 `/usr/local/bin/`），然后自检：
  ```bash
  cua-hub doctor
  ```
- **配置 MCP 客户端（使用已安装的二进制，不走 npm）**：
  ```json
  {
    "mcpServers": {
      "cua-hub": {
        "command": "D:\\Tools\\cua-hub\\cua-hub.exe",
        "args": ["serve", "--tools", "super"]
      }
    }
  }
  ```
  也可运行 `cua-hub mcp-config --client antigravity --tools super` 生成对应客户端的配置。
- **自动更新（GitHub Releases）**：`cua-hub serve` / `cua-hub console` 启动后会在后台定期检查最新正式版（默认每 6 小时一次），发现新版后自动下载、校验 `SHA256SUMS.txt` 并安全替换二进制，**下次启动生效**，不会阻塞 MCP 服务启动。也可手动执行 `cua-hub update --check` / `cua-hub update`。设置 `CUA_HUB_AUTO_UPDATE=0` 可关闭后台自动更新，`CUA_HUB_UPDATE_CHECK_INTERVAL_SECS` 可调整检查间隔。
  > npm 上的 `npx cua-hub` 旧入口版本可能滞后，请以 GitHub Releases 安装包为准。
- **跨平台 Skill 市场（Claude Code / Cursor / Codex / Antigravity / `skills.sh`）**：
  ```bash
  npx skills add jsshwqz/cua-hub
  ```
- **Claude Code 插件市场**：
  ```text
  /plugin marketplace add jsshwqz/cua-hub
  /plugin install cua-hub@cua-hub
  ```
- **DeepSeek Harness（DSH）插件市场**：在 DSH **Plugins → Add plugin** 搜索 `cua-hub`（[dsh-plugin-cua-hub](integrations/dsh-plugin/README.md)），或命令行安装：
  ```bash
  dsh plugin --profile web add https://github.com/jsshwqz/cua-hub/tree/main/integrations/dsh-plugin
  ```
- **Gemini 网页版通用子 Agent MCP（`integrations/gemini-web-mcp`）**：零依赖 Node.js MCP 服务端，通过本机 Chrome CDP + WSL2 防火墙免疫 IPC 通道，将已登录的 Gemini 网页版（`gemini.google.com`）接入 Antigravity、Claude Code、Codex、Cursor、Gemini CLI 等任意 MCP 客户端（详见 [gemini-web-mcp README](integrations/gemini-web-mcp/README.md)）。
- **源码构建**：`cargo build --release -p cua-cli --bin cua-hub`。

### 2. 一键接入任意 AI Agent（推荐 Stdio 按需模式，不用即停）

```bash
# 按客户端生成配置 JSON（支持 antigravity / claude-desktop / claude-code / cursor / codex / json）
# 推荐日常使用 --tools super（8 个正交超级工具，紧凑 Schema ≤9,000 字符 / 约 2.1k Tokens）；传统平铺客户端传 --tools core（18 工具）或 --tools all（60 工具）
cua-hub mcp-config --client antigravity --tools super

# 随时一键升级二进制与已安装的本机 Skill（自动校验 SHA256SUMS.txt）
cua-hub update
```

生成示例：

```json
{
  "mcpServers": {
    "cua-hub": {
      "command": "/path/to/cua-hub",
      "args": ["serve", "--tools", "super"]
    }
  }
}
```

### 3. 运行任务、极速浏览器、轨迹微技能与控制台

```bash
# 自然语言任务（默认自动路由引擎；--yes 放行中危确认）
cua-hub run "打开记事本并写入系统巡检结果" --yes

# System 1/2 双模型极速浏览器任务（常规点击走文本决策模型，低置信度无缝回落 System 2）
cua-hub browser "在后台提取今日订单表格" --system1 "google/gemini-2.5-flash" --yes

# 浏览器直连已登录 Chrome，一次批量填表并结构化抽取数据（支持 --secret-env 无痕注密）
cua-hub browser-ctl open --session work --transport cdp_attach --cdp-url http://127.0.0.1:9222
cua-hub browser-ctl fill-form --session work --fields-json '[{"selector":"#user","text":"alice"},{"selector":"#pw","secret_env":"PORTAL_PASS"}]'
cua-hub browser-ctl extract --session work --mode tables
cua-hub browser-ctl close --session work

# 人类现场演示录制（按 Ctrl+Alt+R 或回车结束）→ 自动生成参数化 0-Token 微技能并泛化复跑
cua-hub skill record insert_plc_rung --description "插入标准电机启保停梯形图网络"
cua-hub skill run insert_plc_rung --var coil_tag=Q0.1 --yes

# 或把跑通的轨迹编译为“零大模型 Token”确定性微技能
cua-hub skill compile daily-export --run-dir .runs/20261201-120000 --param keyword=订单
cua-hub skill run daily-export --var keyword=账单 --yes

# 启动本地 Web 交互控制台（实时屏幕、SQLite 历史回溯、paused_human 一键恢复）
cua-hub console --bind 127.0.0.1:8787
```

---

## 最佳实践与四大实战场景范例

1. **工业电气 CAD / PLC 工程软件协同（EPLAN、西门子 STEP 7-Micro/WIN SMART、FreeCAD）**：
   - **读结构免截图**：先调 `sense { target: "window", window: "EPLAN" }` 读取菜单树与属性框（超 6KB 自动落盘 `data/snapshots/`），仅在校验原理图/梯形图画布连线时按需 `capture_window`。
   - **人演一次，AI 批量复跑**：遇到复杂元器件宏放置或固定网络模板，调用 `skill { action: "record_start", name: "motor_loop" }`（自动切人工控锁死防抢），人工操作 10 秒后按 `Ctrl+Alt+R`，再调 `skill { action: "record_stop" }` 即固化为带 `{{param}}` 与 `rel_xy` 本地自愈的微技能，AI 随后可零 Token 循环生成数十路回路。
2. **已登录企业内网 / Web 系统无感取数（`cdp_attach` + `secret_env`）**：
   - 通过 `browser { action: "open", transport: "cdp_attach", cdp_url: "http://127.0.0.1:9222" }` 附着用户当前浏览器，配合 `run_flow` 内置 `fill_form`（口令全程走 `secret_env` 零上下文暴露）+ `extract { mode: "tables" }`，单次往返直出结构化表格 JSON，关闭会话只解绑不关用户标签页。
3. **后台多页批量调研（`extract` `mode: "batch"`）**：
   - 一次传入最多 8 个文档/商品/工单 URL，在隔离后台标签页顺序批量抽取结构化文本或表格，不抢占前台焦点。
4. **验证码 / 2FA / 支付墙安全交接（`pause_for_human`）**：
   - 在 `run_flow` 关键认证节点前声明 `{ "op": "pause_for_human", "reason": "请完成扫码或二步验证" }`，流程安全挂起并返回 `resume_token`；用户完成后调 `human { action: "resume_chain", resume_token }` 从断点紧接续跑。

---

## MCP 60 工具三档全景

- **`--tools super`（推荐）**：**8 个高密度正交超级工具常驻**（`sense`、`run_flow`、`extract`、`browser`、`skill`、`human`、`app_fast`、`raw`）+ **输入法式的词频/上下文自学习原子工具池**（个数不固定，按使用频率、时间衰减、会话近期热度、动作搭配和 App/任务语境自动升降级，在 **≤24,000 字符** Schema 预算内能装多少装多少，较 `all` 的约 8.9 万字符仍省约 73% 上下文）：
  - **实时候选联想 `_next_tools`**：每次顶层工具调用结果自动附带当前上下文最可能接下来用到的 4 个原子工具及必填参数提示——无需客户端重新拉 `tools/list` 即可实时跟随场景调整。
  - **全量 52 原子工具永远可达**：`tools/call` 服务端不按档位拦截已知工具名，可直接点名调用；或通过 `skill(action="invoke", tool="<名>", args={...})`、`skill(action="discover", query="...")`（支持多关键词与中文同义词混合排序）、`skill(action="recommend", goal="...")` 调用。
  - **自进化与持久化**：学习习惯跨进程增量合并落盘到 `control_prefs.json` 同目录的 `tool_usage_profile.json`（可用 `CUA_HUB_TOOL_USAGE_PATH` 指定）；`skill(action="evolve")` 立即压缩整理衰减记忆、输出晋级/降级工具与易失败工具报告。
  - **可调开关**：`CUA_HUB_SUPER_BUDGET_CHARS`（`9,000..=80,000`，默认 `24,000`）调总预算；`CUA_HUB_ADAPTIVE_TOOLS=0` 退回固定纯 8 工具模式（Schema ≤9,000 字符）。
- **`--tools core`**：暴露标有 **`[core]`** 的 **18 个核心平铺工具**（紧凑 Schema 实测 26,748 字符 / 约 6.1k `o200k_base` tokens）。
- **`--tools all`（默认）**：暴露全部 **60 个工具**（紧凑 Schema 实测 88,749 字符 / 约 20.7k `o200k_base` tokens，支持 `then` 动作链、`stop_on_unchanged` 与 `CUA_HUB_MCP_TOKEN` 鉴权；注：`--tools` 只控制 `tools/list` 暴露档位以节省上下文，服务端不按档位拦截已知工具名的 `tools/call`，需要工具隔离时请在宿主客户端工具白名单配置）：

<details>
<summary><strong>点击展开全部 60 个 MCP 工具（8 Super + 52 原子工具）按层分类清单</strong></summary>

#### 0. 高密度正交超级工具面（常驻 8 门面 + 动态原子池，`--tools super`）
- **`sense`** `[super]`：统一 Text-First 感知（`desktop`、`window`、`browser`、`screen`），超大树自动落盘 `data/snapshots/`。
- **`run_flow`** `[super]`：单次往返执行 1–30 步桌面/浏览器确定性工作流，支持语义选择器、`secret_env`、`background_preferred` 与三级零 Token 本地自愈（`self_heal`）。
- **`extract`** `[super]`：零截图结构化直抽（浏览器 `tables`/`fields`/`links`/`text`/`batch`，桌面 `window_text`/`clipboard`）。
- **`browser`** `[super]`：4 模式原生 CDP 会话统一入口（`open`/`navigate`/`state`/`click`/`type`/`fill_form`/`extract`/`batch_extract`/`console`/`network`/`close`）。
- **`skill`** `[super]`：人类演示录制（`record_start`/`record_stop`/`record_status`）与零 Token 参数化微技能管理（`list`/`inspect`/`compile`/`run`/`delete`）。
- **`human`** `[super]`：人机控制权切换、教学平滑光标配置及 HITL 断点恢复（`status`/`acquire`/`release`/`toggle`/`configure`/`resume_chain`/`resume_task`）。
- **`app_fast`** `[super]`：非视觉极速系统原语（窗口列表、应用启停、焦点激活、剪贴板、屏幕指标）。
- **`raw`** `[super]`：面向画布与自绘控件的像素级逃生舱（坐标点击、拖拽、滚轮、按下/抬起、窗口截屏、次级动作）。

#### 1. 任务编排、HITL 恢复与人机控制权（11 个）
- **`run_task`** `[core]`：阻塞式多引擎自然语言任务执行，返回 `RuntimeLedger`（耗时、Token、拦截与暂停统计）。
- **`start_task`** / **`task_status`** / **`task_cancel`** `[core]`：后台长任务非阻塞启动、状态轮询与即时终止。
- **`browser_task`** `[core]`：隔离或附着 CDP 浏览器执行网页任务，支持 `system1_model`、Text-First、多动作预测与人类拦截墙检测。
- **`resume_task`** `[core]`：恢复处于 `paused_human` 状态（验证码 / 登录 / 2FA / `call_user`）的任务。
- **`pointer_control`** `[core]`：查询或切换人机键鼠控制权归属（`acquire` / `release` / `toggle`），并配置教学平滑光标（`smooth` / `instant`）、捕获隐形 AI 光环（`visual_cursor`）与防抢策略（`manual` / `auto_yield` / `unrestricted`）。
- `orchestrate`：跨引擎多阶段流水线编排与步骤间变量传递。
- `resume_chain`：在外部鼠标/键盘打断 `then` 链路后，先刷新观测再从最后已验证步骤安全续跑。
- `list_runs` / `replay_run`：历史运行审计记录查询与基于 `steps.jsonl` 的确定性回放。

#### 2. 细粒度 CDP 浏览器会话与批量提取（11 个）
- **`browser_open`** `[core]` / **`browser_close`** `[core]`：打开或安全分离浏览器会话（支持 4 种传输模式）。
- **`browser_state`** `[core]`：读取 URL、标题、紧凑 `<frame>-<backendNodeId>` 无障碍候选与可选截图。
- **`browser_click`** `[core]` / **`browser_type`** `[core]`：滚动对齐、遮挡检查、`secret_env` 无痕输入与唯一命中自愈缓存。
- **`browser_fill_form`** `[core]`：单次往返批量填写多个表单字段（支持 `ref_id`、`selector` 与 `secret_env`）。
- **`browser_extract`** `[core]`：免截图单次 CDP 抽取结构化 JSON（`tables`、`fields`、`links`、`text`）。
- `browser_batch_extract`：在隔离后台标签页顺序批量提取最多 8 个 URL 的结构化数据，不干扰原标签。
- `browser_navigate`：经安全 Scheme 门禁校验的自适应快加载页面跳转。
- `browser_console` / `browser_network`：读取最近 3 次导航环形缓冲区内的控制台日志与脱敏网络事件。

#### 3. 屏幕捕获、窗口与全局观测（9 个）
- **`capture_screen`** `[core]` / `capture_window` / `screen_info`：零编码损耗 `observe_fast` 主屏捕获、WGC 被遮蔽窗口直采与零像素 `primary_display_metrics` 读取。
- **`window_state`** `[core]`：核心观测原语，返回统一差分（`mode=diff`）无障碍树、焦点信息与稳定 `element_index`。
- `list_windows` / `list_apps` / `launch_app` / `focus_window`：受 `HostGuard` 与 `FORBIDDEN_APPS` 保护的窗口与应用调度。
- `wait_for_change`：基于图像哈希差分的窗口变化阻断等待。

#### 4. 精准无障碍控件与语义操作（8 个）
- **`invoke_element`** `[core]` / **`set_element_value`** `[core]`：按快照内 `element_index` 执行窗口句柄直达语义调用或直接赋值，支持 `element_cache` 回退。
- `accessibility_tree` / `find_control` / `control_state`：有界全局无障碍树检索、精确身份定位与状态查询。
- `invoke_control` / `set_control_text` / `perform_secondary_action`：支持容器限定、歧义中断及 `Expand` / `Select` 等次级模式。

#### 5. 物理键鼠输入与剪贴板（13 个）
- `window_input`：原子置顶 -> 窗口内相对坐标校验点击 -> 文本输入 -> 可选回车。
- `click` / `move` / `drag` / `scroll` / `mouse_down` / `mouse_up`：物理像素级光标驱动与拖拽控制。
- `type_text` / `key` / `key_down` / `key_up`：Unicode 注入（Windows 支持单次 `SendInput` 批量注入）、组合键与动作后效果回读裁决。
- `clipboard_get` / `clipboard_set`：跨平台剪贴板读写（Linux 保持持久化防清空）。

</details>

---

## 核心技术契约与安全红线

1. **读动编号归一体系**：感知层生成的编号直接绑定底层 `window_state` 的 `element_index`，消除坐标映射漂移。
2. **严格目标身份寻址**：通过 `{"name", "role", "container", "nth"}` 精确定位；多目标歧义直接中断报错并列出候选，绝不盲猜。
3. **动作回读裁决 & 自愈缓存**：每次操作回读控件状态或像素哈希（`changed` / `unchanged` / `unverifiable`）；唯一非 `<canvas>`、非跨域 `<iframe>` 命中写入 SQLite `element_cache`。
4. **物理卡键双重防泄漏**：意图登记 + OS 物理扫描对账，任务异常退出时自动清扫未释放的修饰键。
5. **三级风险门禁 & `HostGuard`**：只读静默放行，中危需 `--yes` / 客户端授权，高危强制 `--allow-high` / MCP Elicitation；`HostGuard` 与 `FORBIDDEN_APPS` 严防误伤宿主与密码工具。
6. **128-bit Nonce 隔离 & `SecretVault`**：非受信界面文本统一包在随机 nonce 标签中防注入；`aws-lc-rs` AES-256-GCM 密文保管、日志脱敏与发布包 `SHA256SUMS.txt` 强校验。

---

## Gemini 网页版通用 MCP（`gemini-web-mcp`）

仓库内置零依赖独立生态组件 **[`integrations/gemini-web-mcp`](integrations/gemini-web-mcp/README.md)**（纯 Node.js `>= 22`，无需 `npm install` 或 Playwright），直接复用你本机已登录的 **Gemini 网页版（`gemini.google.com`）**，通过 Chrome CDP（及 Windows ↔ WSL2 防火墙免疫共享目录 IPC 中继）为 **Antigravity、Claude Code、Codex CLI、Cursor、Windsurf、Gemini CLI、Claude Desktop** 等任意 MCP 客户端提供网页版深度调研、架构二审与自定义 Gem 能力：

- **3 步零依赖接入**：
  1. **首次普通登录**：Windows 双击 `integrations/gemini-web-mcp/scripts/windows/login-gemini-first.cmd`（macOS/Linux 运行 `./scripts/unix/login-gemini-first.sh`），登录 `gemini.google.com` 后关闭窗口。
  2. **启动 CDP Chrome**：Windows 双击 `start-gemini-chrome.cmd`（macOS/Linux 运行 `./scripts/unix/start-gemini-chrome.sh`），运行 `node bin/gemini-web-mcp.mjs doctor` 确认连通。
  3. **一键生成配置与快捷口令**：运行 `node bin/gemini-web-mcp.mjs config` 输出各客户端 JSON/TOML，运行 `node bin/gemini-web-mcp.mjs rules` 打印 `gweb` / `问网页版` / `网页版二审` / `读网页版` 快捷触发规则。
- **内置 5 工具 + 3 Prompt**：`gemini_web_status`、`gemini_web_ask`（长任务自动后台）、`gemini_web_poll`、`gemini_web_read`、`gemini_web_sessions`，严守 HITL 不绕过登录与验证码。
- 👉 详细配置、环境变量与排错指南见 **[Gemini Web MCP 完整中英双语手册 (`integrations/gemini-web-mcp/README.md`)](integrations/gemini-web-mcp/README.md)**。

---

## 平台支持矩阵

| 操作系统 | 架构 | 预编译包 | 验证状态 | 说明 |
| :--- | :--- | :--- | :--- | :--- |
| **Windows** | `x86_64` | `cua-hub-windows-x64-0.4.6.zip` | ✅ CI (MSVC) 通过 | 支持 Win10 / Win11、Per-Monitor V2 DPI 与 WGC 截屏 |
| **Linux** | `x86_64` | `cua-hub-linux-x64-0.4.6.tar.gz` | ✅ CI + 真实 Chromium E2E 通过 | Ubuntu 24.04 / Debian 13，原生 AT-SPI2 + Wayland/X11 |
| **macOS** | `aarch64` (Apple Silicon) | `cua-hub-macos-arm64-0.4.6.tar.gz` | ✅ `macos-15` CI 构建 | 原生 Apple Silicon 编译包 |
| **macOS** | `x86_64` (Intel) | `cua-hub-macos-x64-0.4.6.tar.gz` | ✅ `macos-15` 交叉构建 | 在 `macos-15` 面向 Intel 架构交叉构建 |

---

## 文档中心

- 📘 **[完整使用手册 (`docs/USAGE.md`)](docs/USAGE.md)** —— 安装、一键更新、标准 Skill、MCP 按需配置、System 1/2、轨迹编译与排错指南。
- 🧩 **[标准 Agent Skill (`skills/cua-hub/SKILL.md`)](skills/cua-hub/SKILL.md)** & **[Plugin 清单 (`.claude-plugin/plugin.json`)](.claude-plugin/plugin.json)** —— 跨平台 Skill/Plugin 市场标准封装与四大实战场景范例。
- ✨ **[Gemini 网页版通用 MCP (`integrations/gemini-web-mcp/README.md`)](integrations/gemini-web-mcp/README.md)** —— 零依赖 Node 22+ 接入已登录 Gemini 网页版，支持 Windows/macOS/Linux/WSL2 任意 MCP 客户端。
- 🌐 **[生态市场发布与提交清单 (`docs/ECOSYSTEM_SUBMISSIONS.md`)](docs/ECOSYSTEM_SUBMISSIONS.md)** —— Official MCP Registry、npm、mcp.so、ModelScope MCP 广场与腾讯 SkillHub 上架指南。
- 🏗️ **[系统核心架构设计 (`docs/DESIGN.md`)](docs/DESIGN.md)** —— 坐标体系换算、多引擎数据流、无障碍总线与底层协议设计。
- 🗺️ **[技术演进路线图 (`docs/ROADMAP.md`)](docs/ROADMAP.md)** —— 阶段目标、演进脉络与功能清单。
- 🔄 **[上游生态同步指南 (`docs/UPGRADING.md`)](docs/UPGRADING.md)** —— 依赖库与行业前沿协议跟踪准则。
- 🏭 **[工业软件集成手册 (`docs/INDUSTRIAL.md`)](docs/INDUSTRIAL.md)** —— 面向 FreeCAD / EPLAN / PLC 等复杂工程软件的规则包与接入模板。
- 📜 **[版本变更日志 (`CHANGELOG.md`)](CHANGELOG.md)** —— `0.4.6` 及历史各版本详细变更记录。

---

## 开源许可证

本项目基于 [MIT License](LICENSE) 开源。
