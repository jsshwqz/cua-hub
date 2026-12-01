<p align="center">
  <img src="assets/hero-banner.svg" alt="cua-hub — 面向 AI Agent 的原生 Rust 多引擎计算机操控操作系统" width="100%" />
</p>

<p align="center">
  <a href="https://github.com/jsshwqz/cua-hub/releases/latest"><img src="https://img.shields.io/badge/release-v0.2.0-38BDF8.svg?style=flat-square" alt="Latest Release v0.2.0"></a>
  <a href="https://github.com/jsshwqz/cua-hub/actions/workflows/ci.yml"><img src="https://github.com/jsshwqz/cua-hub/actions/workflows/ci.yml/badge.svg" alt="CI Status"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-34D399.svg?style=flat-square" alt="MIT License"></a>
  <img src="https://img.shields.io/badge/platform-Windows%20%7C%20Linux%20%7C%20macOS-818CF8.svg?style=flat-square" alt="Platforms">
  <img src="https://img.shields.io/badge/Rust-1.85%2B-F59E0B.svg?style=flat-square" alt="Rust 1.85+">
  <img src="https://img.shields.io/badge/MCP-48%20Tools%20(core%20%7C%20all)-A78BFA.svg?style=flat-square" alt="MCP 48 Tools">
</p>

<p align="center">
  <a href="#核心亮点">核心亮点</a> ·
  <a href="#系统架构">系统架构</a> ·
  <a href="#安全执行与人机共驾闭环">HITL 闭环</a> ·
  <a href="#核心引擎矩阵">核心引擎</a> ·
  <a href="#3-分钟快速上手">快速上手</a> ·
  <a href="#mcp-48-工具全景">MCP 工具</a> ·
  <a href="docs/USAGE.md"><strong>完整使用手册</strong></a>
</p>

---

> **不做新的 Agent 基础模型，做面向 Agent 的计算机操控“操作系统”。**
>
> 大模型直接操控计算机往往面临四重困境：纯视觉坐标漂移、无障碍树遇到无名控件失效、浏览器自动化受困于跨域 iframe / 遮罩、系统命令缺少越权护盾。`cua-hub` 以纯原生 Rust 构建统一操作系统抽象与编排中枢，让同一任务在**视觉（Vision）**、**浏览器（CDP）**、**无障碍（Access）**、**确定性脚本（Code）**与**结构化感知（Perception）**之间无缝协同，并原生暴露 **48 个标准化 MCP 工具**与**原子 CLI**。

---

## 核心亮点

| 能力维度 | 关键特性 | 工程价值 |
| :--- | :--- | :--- |
| **多引擎智能路由** | `cua-router` 评分路由 + `Orchestrator` 跨引擎变量流水线 + 故障重规划 | 浏览器抓取、本地脚本、桌面 GUI 自动协同，拒绝全程盲目截屏。 |
| **原生 Rust CDP 内核** | 支持 `ephemeral`、`persistent`、`cdp_attach`、`steel_api` 四模式与 OOPIF 穿透 | 可直连已登录真机 Chrome 且退出绝不关原标签；支持 `--secret-env` 无痕注密。 |
| **Antigravity 式 HITL** | `CallUser` 原语 + CAPTCHA / 登录 / 2FA / 支付拦截自动进入 `paused_human` | 绝不尝试暴力绕过验证墙；保留截图现场并在 Console / MCP `resume_task` 一键续跑。 |
| **纵深安全防御** | `HostGuard` + `FORBIDDEN_APPS` + AES-256-GCM Vault + 128-bit Nonce 隔离 | 防误伤宿主与密码库；屏蔽间接 Prompt 注入；JSONL 审计实时脱敏。 |
| **自愈缓存与回读裁决** | `StateDb::element_cache` 唯一命中缓存 + `changed / unchanged / unverifiable` | 网页微改版自动回退自愈；动作未生效绝不伪造成功；双层防卡键保护。 |
| **按需零常驻 & 原子 CLI** | Stdio 按需拉起 + `--tools core\|all` + `browser-ctl` / `desktop-ctl` / `mcp-config` | 不用即停零后台损耗；`--tools core` 精简至 15 个高频工具大幅省 Token。 |

---

## 系统架构

<p align="center">
  <img src="assets/architecture.svg" alt="cua-hub v0.2.0 分层系统架构" width="100%" />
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

### 1. 下载预编译包或源码构建

从 [GitHub Releases](https://github.com/jsshwqz/cua-hub/releases/latest) 下载对应系统的预编译包并放入 `PATH`（或运行 `cargo build --release -p cua-cli --bin cua-hub` 源码构建），然后执行环境自检：

```bash
cua-hub doctor
```

### 2. 一键接入任意 AI Agent（推荐 Stdio 按需模式，不用即停）

```bash
# 按客户端生成配置 JSON（支持 antigravity / claude-desktop / claude-code / cursor / codex / json）
# 推荐日常使用 --tools core（仅暴露 15 个核心工具，省 Token）；需要全部 48 个工具传 --tools all
cua-hub mcp-config --client claude-desktop --tools core
```

生成示例：

```json
{
  "mcpServers": {
    "cua-hub": {
      "command": "/path/to/cua-hub",
      "args": ["serve", "--tools", "core"]
    }
  }
}
```

### 3. 运行任务、原子控制与 Web 控制台

```bash
# 自然语言任务（默认自动路由引擎；--yes 放行中危确认）
cua-hub run "打开记事本并写入系统巡检结果" --yes

# 浏览器直连已登录 Chrome，或原子操控 DOM
cua-hub browser-ctl open --session work --transport cdp_attach --cdp-url http://127.0.0.1:9222
cua-hub browser-ctl state --session work
cua-hub browser-ctl type --session work "input[type=password]" --secret-env PORTAL_PASS
cua-hub browser-ctl close --session work

# 跨引擎编排流水线
cua-hub orchestrate "抓取页面版本发布说明并保存到本地报告" --yes

# 启动本地 Web 交互控制台（实时屏幕、SQLite 历史回溯、paused_human 一键恢复）
cua-hub console --bind 127.0.0.1:8787
```

---

## MCP 48 工具全景

通过 `cua-hub serve --tools core` 仅暴露标有 **`[core]`** 的 **15 个核心工具**；默认 `--tools all` 暴露全部 **48 个工具**（支持 `then` 确定性动作链、`stop_on_unchanged` 与 `CUA_HUB_MCP_TOKEN` 鉴权）：

<details>
<summary><strong>点击展开全部 48 个 MCP 工具按层分类清单</strong></summary>

#### 1. 任务编排、HITL 恢复与审计回放（10 个）
- **`run_task`** `[core]`：阻塞式多引擎自然语言任务执行，返回 `RuntimeLedger`（耗时、Token、拦截与暂停统计）。
- **`start_task`** / **`task_status`** / **`task_cancel`** `[core]`：后台长任务非阻塞启动、状态轮询与即时终止。
- **`browser_task`** `[core]`：隔离或附着 CDP 浏览器执行网页任务，内置人类拦截墙检测。
- **`resume_task`** `[core]`：恢复处于 `paused_human` 状态（验证码 / 登录 / 2FA / `call_user`）的任务。
- `orchestrate`：跨引擎多阶段流水线编排与步骤间变量传递。
- `resume_chain`：在外部鼠标/键盘打断 `then` 链路后，先刷新观测再从最后已验证步骤安全续跑。
- `list_runs` / `replay_run`：历史运行审计记录查询与基于 `steps.jsonl` 的确定性回放。

#### 2. 细粒度 CDP 浏览器会话（8 个）
- **`browser_open`** `[core]` / **`browser_close`** `[core]`：打开或安全分离浏览器会话（支持 4 种传输模式）。
- **`browser_state`** `[core]`：读取 URL、标题、紧凑 `<frame>-<backendNodeId>` 无障碍候选与可选截图。
- **`browser_click`** `[core]` / **`browser_type`** `[core]`：滚动对齐、遮挡检查、`secret_env` 无痕输入与唯一命中自愈缓存。
- `browser_navigate`：经安全 Scheme 门禁校验的页面跳转。
- `browser_console` / `browser_network`：读取最近 3 次导航环形缓冲区内的控制台日志与脱敏网络事件。

#### 3. 屏幕捕获、窗口与全局观测（9 个）
- **`capture_screen`** `[core]` / `capture_window` / `screen_info`：物理主屏、WGC 被遮蔽窗口Surface直采与 DPI 坐标读取。
- **`window_state`** `[core]`：核心观测原语，返回统一差分（`mode=diff`）无障碍树、焦点信息与稳定 `element_index`。
- `list_windows` / `list_apps` / `launch_app` / `focus_window`：受 `HostGuard` 与 `FORBIDDEN_APPS` 保护的窗口与应用调度。
- `wait_for_change`：基于图像哈希差分的窗口变化阻断等待。

#### 4. 精准无障碍控件与语义操作（8 个）
- **`invoke_element`** `[core]` / **`set_element_value`** `[core]`：按快照内 `element_index` 执行语义调用或直接赋值，支持 `element_cache` 回退。
- `accessibility_tree` / `find_control` / `control_state`：有界全局无障碍树检索、精确身份定位与状态查询。
- `invoke_control` / `set_control_text` / `perform_secondary_action`：支持容器限定、歧义中断及 `Expand` / `Select` 等次级模式。

#### 5. 物理键鼠输入与剪贴板（13 个）
- `window_input`：原子置顶 -> 窗口内相对坐标校验点击 -> 文本输入 -> 可选回车。
- `click` / `move` / `drag` / `scroll` / `mouse_down` / `mouse_up`：物理像素级光标驱动与拖拽控制。
- `type_text` / `key` / `key_down` / `key_up`：Unicode 注入、组合键与动作后效果回读裁决。
- `clipboard_get` / `clipboard_set`：跨平台剪贴板读写（Linux 保持持久化防清空）。

</details>

---

## 核心技术契约与安全红线

1. **读动编号归一体系**：感知层生成的编号直接绑定底层 `window_state` 的 `element_index`，消除坐标映射漂移。
2. **严格目标身份寻址**：通过 `{"name", "role", "container", "nth"}` 精确定位；多目标歧义直接中断报错并列出候选，绝不盲猜。
3. **动作回读裁决 & 自愈缓存**：每次操作回读控件状态或像素哈希（`changed` / `unchanged` / `unverifiable`）；唯一非 `<canvas>`、非跨域 `<iframe>` 命中写入 SQLite `element_cache`。
4. **物理卡键双重防泄漏**：意图登记 + OS 物理扫描对账，任务异常退出时自动清扫未释放的修饰键。
5. **三级风险门禁 & `HostGuard`**：只读静默放行，中危需 `--yes` / 客户端授权，高危强制 `--allow-high` / MCP Elicitation；`HostGuard` 与 `FORBIDDEN_APPS` 严防误伤宿主与密码工具。
6. **128-bit Nonce 隔离 & `SecretVault`**：非受信界面文本统一包在随机 nonce 标签中防注入；`aws-lc-rs` AES-256-GCM 密文保管与日志脱敏。

---

## 平台支持矩阵

| 操作系统 | 架构 | 预编译包 | 验证状态 | 说明 |
| :--- | :--- | :--- | :--- | :--- |
| **Windows** | `x86_64` | `cua-hub-windows-x64-0.2.0.zip` | ✅ 生产真机 + CI 通过 | 支持 Win10 / Win11、Per-Monitor V2 DPI 与 WGC 截屏 |
| **Linux** | `x86_64` | `cua-hub-linux-x64-0.2.0.tar.gz` | ✅ 生产真机 + CI 通过 | Ubuntu 24.04 / Debian 13，原生 AT-SPI2 + Wayland/X11 |
| **macOS** | `aarch64` (Apple Silicon) | `cua-hub-macos-arm64-0.2.0.tar.gz` | ✅ `macos-15` CI 构建 | 原生 Apple Silicon 编译包 |
| **macOS** | `x86_64` (Intel) | `cua-hub-macos-x64-0.2.0.tar.gz` | ✅ `macos-15` 交叉构建 | 在 `macos-15` 面向 Intel 架构交叉构建 |

---

## 文档中心

- 📘 **[完整使用手册 (`docs/USAGE.md`)](docs/USAGE.md)** —— 安装部署、MCP 按需配置、4 模式浏览器、HITL 恢复、环境变量与排错指南。
- 🏗️ **[系统核心架构设计 (`docs/DESIGN.md`)](docs/DESIGN.md)** —— 坐标体系换算、多引擎数据流、无障碍总线与底层协议设计。
- 🗺️ **[技术演进路线图 (`docs/ROADMAP.md`)](docs/ROADMAP.md)** —— 阶段目标、演进脉络与功能清单。
- 🔄 **[上游生态同步指南 (`docs/UPGRADING.md`)](docs/UPGRADING.md)** —— 依赖库与行业前沿协议跟踪准则。
- 🏭 **[工业软件集成手册 (`docs/INDUSTRIAL.md`)](docs/INDUSTRIAL.md)** —— 面向 FreeCAD 等复杂工程软件的规则包与接入模板。
- 📜 **[版本变更日志 (`CHANGELOG.md`)](CHANGELOG.md)** —— `0.2.0` 及历史各版本详细变更记录。
- 🧩 **[Agent 技能规范 (`integrations/skill/SKILL.md`)](integrations/skill/SKILL.md)** —— 面向 AI Agent 挂载的桌面操控行为准则。

---

## 开源许可证

本项目基于 [MIT License](LICENSE) 开源。
