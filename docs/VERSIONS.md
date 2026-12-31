# 仓库内的版本对照与演进历史

本文档记录仓库内历史分支的定位对照，以及 `main` 主干从 `0.1.3` 到 `0.4.7` 的核心版本演进里程碑。

---

## 1. 历史并行分支对照

当前仓库主要分支与原型定位：

| 版本 | 分支 / 路径 | 定位 | 主要特征 |
| :--- | :--- | :--- | :--- |
| **cua-hub** | `main` | **主力生产实现（持续演进）** | 五大引擎全栈编排、失败重试与动态重规划、三档按需 MCP 工具面（`8 Super / 18 Core / 60 All`，支持 `skill discover/invoke/retro/prune/update`；stdio + HTTP）、确定性回放、Windows / Ubuntu 双平台 CI 自动化构建。 |
| **cua-mcp** | `muse-vm-phase0-1` | 独立谱系原型运行时 | 探索了常驻剪贴板、键鼠保持与释放、`screen_info`、坐标越界校验等原语，技术成果已被 `main` 完全吸收。 |
| **CUA-Forge** | `cua-forge/` | 探索性轻量单文件原型 | 基于 xcap + enigo 的微型原型，仅提供基础 move/click/type 原语，用于快速验证极简无头场景。 |

---

## 2. 主干里程碑演进 (Release History)

`cua-hub` 主干遵循语义化版本控制，各里程碑技术演进如下：

| 版本 | 发布日期 | 核心技术里程碑与重大特性 |
| :--- | :--- | :--- |
| **v0.4.7** | 2026-12-31 | **托盘幽灵图标清理与工具子进程隐藏窗口（PR #158）**：托盘图标改用固定 `NIF_GUID` 身份并在新持锁者启动时先 `NIM_DELETE` 自清历史强杀残留，补齐 `HudCmd::Shutdown`、通道断开/`WM_QUIT` 退出与 `main` 返回前同步注销（有界等待），杜绝正常退出与 `TerminateProcess` 后累积 `IDI_APPLICATION` 死图标；工具 shell、Tesseract OCR、CDP 辅助 `powershell`/`taskkill`/`tasklist` 统一加 `CREATE_NO_WINDOW`，消除每次执行闪出任务栏窗口图标。 |
| **v0.4.6** | 2026-12-30 | **`super` 档输入法式自适应动态工具池与 `mcp-web-bridge v0.2.0` 动态透传（PR #151）**：新增 `tool_adapt` 离线学习引擎（半衰期词频、近期动量、原子动作搭配、App/领域上下文、任务目标关键词与成功率质量系数，持久化画像 `tool_usage_profile.json` 跨进程增量合并与原子落盘）；`tools/list` 在 8 常驻门面外按 schema 预算自动装入原子池（默认 ≤24,000 字符，个数不写死），顶层结果附 `_next_tools` 候选联想；`skill` 新增 `recommend`/`evolve` 并升级混合检索 `discover`；协议声明 `cua_hub_dynamic_tools` 能力，配合桥接未命中路由原子工具透传与 `/prompt` 长枚举预览。 |
| **v0.4.5** | 2026-12-29 | **接管租约读写加固、跨重启热键修复与钩子活性看门狗（PR #149）**：租约读取失败保留上一份好锁防瞬时 IO 误解 `manual_hold`，落盘 `MoveFileEx` 有界重试防静默丢写；清洗跨重启持久化的 `GetTickCount64` 字段防物理热键被去重吞掉/交还宽限期卡死/暂停不恢复；按真实进程创建时间+存活状态识别死属主与 PID 复用（绝不自动清锁），新增 `lease_health`/`hook_liveness` 与 `self_test.hardening_checks`；注入计数与钩子回调观测比对识别 Windows 静默摘钩并自动交还人工。 |
| **v0.4.4** | 2026-12-29 | **人工接管防失效/防抢鼠标、AI 拟人自测与桌面输入焦点人体工学（PR #144–#145，零新增 MCP 工具）**：全策略（含 `unrestricted`）挂载输入钩子并硬拦 `manual_hold`；钩子回调瘦身为原子判断+消息投递防超时摘钩，全局热键 350ms 去重防双通道翻转；`hotkey_health` 如实上报 `RegisterHotKey` 错误码、`hooks_healthy` 与推荐切换键；`Ctrl+Alt+M` 冲突时备用键池（P/K/F9）与 `CUA_HUB_CONTROL_HOTKEY` 自定义（支持 F1–F12）；`operator_hold` 阻止 AI 在人工接管时通过 `acquire`/`toggle` 偷解锁；`human`/`pointer_control` 新增 `self_test`（`SendInput`+一次性 cookie 穿透 `INJECTED` 过滤完成真实上锁/恢复闭环自测）。同时包含纯 ASCII `KEYEVENTF_UNICODE` 防拼音输入法串字与 `ime_modified_text` 事后校验、`focus_window` 真值回读、`window_state` 截断保留主按钮、`sense` 参数别名与未知参数告警。 |
| **v0.4.3** | 2026-12-28 | **AI 视角浏览器操控反馈失真五项修复（PR #142，零新增 MCP 工具）**：`browser_extract` 批量模式逐条真值汇总；浏览器副作用工具纳入 `manual_hold` 门禁（参数/安全校验后、执行前拦截，只读工具放行）；`browser open` 单次导航与如实错误回报；网络错误页（`chrome-error`）真实网络诊断与错误现场保留；`browser_click` 改用同步局部 MutationObserver + 有界异步探针观测 DOM/URL/标题/弹窗/目标移除，区分真实变化、背景文本噪音（`effect=unverifiable`）与未生效（`unchanged`），根治 `browser_chain(stop_on_unchanged)` 误杀与 AI 重复点击。 |
| **v0.4.2** | 2026-12-27 | **多进程手动接管可靠性与人工模式持久化（PR #136–#137，零新增 MCP 工具）**：跨进程共享人工接管租约（命名互斥锁 + 磁盘 prefs 同步）与严格锁序、交还宽限期；悬浮条按钮按 client 坐标触发不再预锁，裸修饰键不误锁、全局热键低级钩子去重与松修饰键延迟、光标在自有悬浮条上不计物理接管；新增持久 `motion_manual` 使手动切换极速/教学优先于启动环境变量；新增默认关闭的 `approval-defaults`（工具参数 > 环境变量 > JSON > false，不绕过 `manual_hold`）；新增 CI `secret-audit` 门禁与跨平台 clippy/测试环境隔离修复。 |
| **v0.4.1** | 2026-12-24 | **审计修复集中落地与自更新/弹窗健壮性加固（PR #128–#132，零新增 MCP 工具）**：修复 WinForms 合并进主窗 UIA 树时 `active_dialog` 顶层摘要缺失；`browser open` 兼容 `url` 别名并校验协议、`human`/`extract` Schema 与实现一致；`run_flow` 的 `secret_env` 失败分支强制脱敏；自更新启动即清扫超 24h 陈旧 `.new` 并在回环死代理拒连时回退直连（非回环代理永不绕过）；纠正 `super` Schema `<1.8k` 宣传并注明 `--tools` 仅过滤工具列表非权限沙箱。 |
| **v0.4.0** | 2026-12-22 | **Windows 弹窗根因修复、零配置重复弹窗自动快消与首次弹窗 `active_dialog` 直出（零新增 MCP 工具）**：修复 Windows `related_windows` 误填类名 `#32770` 与 `focused=false` 导致 `auto_dialogs` 失配问题；新增 `dialog_guard` 会话记忆与最多 16 次连续安全弹窗本地循环排空（覆盖 `run_flow` 与独立 `key`/`click`/`raw`、含报错排空自动重试、防死循环校验及 CAPTCHA/2FA/破坏性硬拦截）；`window_state`/`sense` 自动展开活跃模态窗并直出 `active_dialog`，`human(action="dialog_rules")` 支持 MCP 管理弹窗规则。 |
| **v0.3.9** | 2026-12-21 | **自更新解压子进程 stdio 隔离与 Windows 无黑框加固（PR #116）**：`extract_archive` 强制 `Stdio::null()` 隔离 `stdin`/`stdout`、捕获 `stderr` 报错并在 Windows 启用 `CREATE_NO_WINDOW`，经 `windows-latest` `.zip` 与 Ubuntu `.tar.gz` 双平台真实解压单测通过。 |
| **v0.3.8** | 2026-12-21 | **Agent 内手动检查/一键热更新（PR #114，零新增 MCP 工具）**：新增零 `stdout` 污染的 `updater::run_update_structured()`，在 `skill` 工具内新增 `action="update"`（`dry_run: true` 仅检查、`false` 自动校验 `SHA256SUMS.txt` 热替换并同步已装 `SKILL.md`），MCP `initialize` 与 DSH 插件 `cua_hub_skill` 同步支持 `retro`/`prune`/`update`。 |
| **v0.3.7** | 2026-12-21 | **多 Agent 可靠自更新与可见更新通知（PR #112，零新增 MCP 工具）**：按可执行文件路径隔离 `~/.cua-hub/update-state.json` 与锁文件并共享 15m 最新标签缓存；免 API 限流 302 探测 + 20s/120s 硬超时 + 强制 `SHA256SUMS.txt` + 1h 正常/15m 失败退避；修复 Windows Git Bash `tar` 解 `.zip` 失败（`System32\tar.exe` + PowerShell `Expand-Archive` 兜底）与连续热替换 `.old` 锁冲突；通过 MCP `initialize` / 单次 `_cua_hub_update_notice`、`cua-hub doctor` 与 Windows 托盘徽标显式呈现更新状态，Skill 同步新增 `.cursor/skills/cua-hub`。 |
| **v0.3.6** | 2026-12-21 | **2026 主流 CUA 对齐、零等待安全弹窗快通与零 Token 复盘（PR #106–#110，零新增 MCP 工具）**：全链路 Unicode Bidi 防注入净化、浏览器域名白名单/HTTPS 策略与分级应用授权+TTL；浏览器非消耗 `state_changes` 侧信道与 `root_ref`/`query` 局部子树感知（真 Chrome 验证）；`run_flow` `auto_dialogs` 安全重复弹窗零等待快通与本机 Ollama/LM Studio 免 Key System 1 快脑解封；原生 `Action::Zoom` 局部高分放大、Anthropic `computer_20260801`、OpenAI Responses API 与 Google Gemini GA 视觉适配器；有界 SQLite 自动裁剪（`prune_stale`）与零 LLM Token 复盘诊断（`skill(action="retro"|"prune")` / `cua-hub retro`）。 |
| **v0.3.5** | 2026-12-21 | **浏览器单趟感知与真回读、桌面/Flow 载荷瘦身与 Diff 提速（PR #102–#104）**：`page_location()` + 单趟 `ax_snapshot()` 消除双倍 `getFullAXTree` 与多余 `candidates`；`click_ref`/`type_ref` 接入真实回读、原生原型 setter 与非可写控件拒绝；修复 `click()` 中 `raw.starts_with` JS 拼写错与 `secret_env` 失败错误脱敏；`run_flow` 新增 `{{extracted.*}}` 安全数据插值、`observe_after` 补 `interactive_only: true` 并精简非零 `timings`；`window_state` 去掉非落盘/差分样板噪音；`elements::unified_diff` 首尾裁剪 + `< 70%` 门限；工作区零 Cargo 警告，`publish-npm.yml` 等待延至 240s。 |
| **v0.3.4** | 2026-12-21 | **点名命令前缀预批准、视觉越界防护与 CI 守卫加固**：新增 `--allow-prefix` / `CUA_HUB_ALLOW_PREFIXES`（完整 token 边界、拒元字符/穿越/包装器与思维链来源）；视觉解析器改用 `try_from` 防整数回绕并钳制 `wait` 60s，`runner.rs` 截图失败 5 次重试熔断；非 Windows `launch_app` 改报 `Error::Unsupported`；升级 `xcap 0.10.1`、`actions/setup-node@v7` 并在 `ci.yml` 增加 `manifests` 守卫任务。 |
| **v0.3.3** | 2026-12-21 | **`skill` 动态发现、工具预算守卫与 Agent Plugins 1.1.0**：`--tools super` 保持 8 入口，新增 `discover`/`invoke` 按需搜索并调用全部 52 个原子工具；三档封顶 `8 / 18 / 60` 与 schema 字符预算守卫；新增根目录 `plugin.json`/`mcp.json` 与 `scripts/validate-a7s-manifests.mjs`。GitHub Releases、npm 与 Official MCP Registry 同步发布。 |
| **v0.3.2** | 2026-12-17 | **修复旧版监督条复现**：普通 `InputOnly` 挂载只启用热键/抢占钩子与穿透极光 HUD，旧版顶部控制条保持休眠不闪烁，仅显式 `--supervise`/录制/`Ctrl+Alt+O` 时弹出。（2026-12-20 补发 npm 与 MCP Registry，现已被 `v0.3.3` 覆盖。） |
| **v0.3.1** | 2026-12-17 | **GitHub Releases 后台自动更新**：`serve` / `console` 常驻定期校验 `SHA256SUMS.txt` 并热替换；修复 `publish-npm.yml` “假成功”逻辑，改为仅手动触发且缺 `NPM_TOKEN` 必报错。 |
| **v0.3.0** | 2026-12-16 | **全链路效率与架构大升级（UPG-01..UPG-12，PR #87）**：事件驱动低级钩子泵、O(1) 三级 UIA 解析与窗口见证、异步 160ms 飞线光标、常驻 WGC 热池、15ms 早退探测、五段式耗时遥测与 `cua-hub bench`、零模型直通宏、统一 System 1 快脑及穿透防截屏批注覆盖层。 |
| **v0.2.7** | 2026-12-15 | **零依赖 `gemini-web-mcp` 集成与依赖升级（PR #85）**：新增纯 Node 22+ 通用 Gemini Web MCP（含 Windows-WSL2 文件 IPC 中继与六矩阵 CI）；加固 `ai-code-review.yml` 并批量升级核心依赖。 |
| **v0.2.6** | 2026-12-08 | **极光 HUD、托盘单实例开关与 `if_dialog`**：四边 `4px` 穿透极光边线与原创第 2 虚拟指针；Windows 托盘全局单实例互斥与跨进程 400ms 热同步；新增条件弹窗安全键盘原语 `if_dialog` 及通用应用发现扩展（PR #81）。 |
| **v0.2.5** | 2026-12-06 | **生态规范与实战范式包**：打磨 `SKILL.md` / `README.md` 四大端到端实战剧本，对齐 `8 Super / 18 Core / 60 All` 工具全景表，并新增 `docs/ECOSYSTEM_SUBMISSIONS.md`。 |
| **v0.2.4** | 2026-12-06 | **人类演示录制微技能与零 Token 自愈**：新增 `cua_io::recorder` / `demo_recorder`（`Ctrl+Alt+R` → 参数化 `run_flow` 微技能，密码框自动转 `secret_env`）与 `run_flow` 三级零 Token 本地自愈；加固 `publish-npm.yml` 传播轮询与重试。 |
| **v0.2.3** | 2026-12-06 | **8 工具 Super MCP 与声明式 `run_flow`**：推出 `--tools super`（< 1.8k Tokens）及 `snapshot_spill` 大树落盘，新增 1–30 步混合工作流引擎 `run_flow`，强化剪贴板重试、UIA 防卡死与 DSH 插件（14 工具）。 |
| **v0.2.2** | 2026-12-03 | **人机控制权开关与教学光标**：新增平滑弧线光标、捕获隐形 AI 状态光环、`manual_hold` / `Ctrl+Alt+M` 防抢锁与核心工具 `pointer_control`（MCP 52 工具 / Core 18 工具）。 |
| **v0.2.1** | 2026-12-01 | **极速热路径、System 1/2 与一键自更新**：零像素显示指标、截屏 3→1 去重、UIA 线程复用、批量 `SendInput`、浏览器 `ref_id` 与多动作预测、批量表单/8-URL 并发提取、轨迹微技能编译、标准 `SKILL.md` 与 `cua-hub update`。 |
| **v0.2.0** | 2026-11-30 | **安全基座、HITL 与 4 模式 CDP 内核**：`HostGuard` / `FORBIDDEN_APPS` / `SecretVault` / Nonce 反注入隔离，`paused_human` + `resume_task`，CDP 4 模式（`ephemeral`/`persistent`/`cdp_attach`/`steel_api`）及模块化 MCP 与原子 CLI。 |
| **v0.1.8** | 2026-11-04 | **桌面监督模式与人机安全闭环**：<br>· 新增交互式监督控制条（`--supervise`）：开=控制条+接管钩子全开，关=纯后台；支持 ⏻（纯后台）、✕（优雅结束）、拖拽与坐标跨进程持久化恢复。<br>· 截屏隐形保留（`WDA_EXCLUDEFROMCAPTURE`），agent 执行输入瞬间动态临时穿透，避免误触控制条。<br>· 人工接管（Takeover）：低级输入钩子识别物理输入，触动即暂停；2.5s 空闲自续，带 `Ctrl+Alt+H/X/O` 全局热键。<br>· 崩溃键鼠无条件释放（D1）：任务起点自动清扫按键泄漏（`release_stuck`），`InputGuard` RAII 防死锁。<br>· `find_control` 与 `control_state` 接入动态遍历限额（`max_nodes`/`max_depth`）与未达截断诊断。 |
| **v0.1.7** | 2026-11-02 | **读动编号归一与视觉解析收官**：<br>· 新增 `cua-engine-perception` 感知引擎：SoM 标注、包含感知 IoU 几何去重、双后端 OCR 支持。<br>· 读动编号彻底归一：感知注册表编号与 `window_state` `element_index` 严格同源对齐。<br>· 浏览器引擎模型错误有界重试与 `Failed` 终态审计保全。<br>· `window_state` 装死窗口降级保留 `unreadable` 审计账本（#54）。 |
| **v0.1.6** | 2026-10-25 | **精准身份寻址与动作回读裁决**：<br>· `target` 严格身份寻址（支持正则与 AutomationId，歧义强制阻断）。<br>· 动作效果回读裁决机制（`changed` / `unchanged` / `unverifiable`）。<br>· 物理按键保持泄漏双重防御（意图登记 + OS 状态扫描对账）。<br>· 浏览器 CDP 增强：内联滚动自动化、同源 iframe 深度穿透与光标移动指示。 |
| **v0.1.5** | 2026-10-23 | **确认链防绕过与协议防腐**：<br>· 严格三级风险网闸与二次确认链，消除白名单逃逸漏洞（#8）。<br>· 修复 Anthropic 会话解析失败导致的毒化中断（#9）。<br>· 浏览器进程拉起安全守卫（LaunchGuard 避免幽灵进程泄漏，#10）。 |
| **v0.1.4** | 2026-10-23 | **观测提速与 Linux AT-SPI 原生支持**：<br>· Linux AT-SPI D-Bus 直接通信，支持按进程 PID 查找窗口与控件。<br>· 桌面级 UIA 缓存请求优化（遍历耗时从 36s 优化至 0.7s）。<br>· `steps.jsonl` 记录坐标缩放比率，支持跨 DPI 确定性重放。 |
| **v0.1.3** | 2026-10-23 | **观测契约确立与 MCP 全功能开放**：<br>· 确立 `window_state` 作为主观测原语，支持增量 diff 与弹层窗口捕获。<br>· 吸收 `cua-mcp` 的常驻剪贴板、鼠标长按/释放、`screen_info` 与物理越界保护。 |

---

## 3. 历史并入与演进记录

2026-10-21 从 `muse-vm-phase0-1` 并入 `main`：

- `clipboard_get` / `clipboard_set`（arboard 常驻实例，解决 X11 内容随进程消失）
- `mouse_down` / `mouse_up`、`key_down` / `key_up`（共享 Enigo 实例，支持 Shift 多选、Ctrl 拖拽）
- `screen_info`（主屏尺寸、原点、DPI、光标位置）
- 坐标越界校验：指向类动作在执行前拒绝屏幕外坐标

未并入项：
- `gemini-cua-forge` 的非标准 stdio 协议（与 MCP 规范不兼容）
- `muse` 的 `cua-web` / `cua-bench` 骨架代码
- `muse` 的三档粗粒度模式（`main` 采用了更精确细致的参数形态分级与 `--allow-high` 网闸机制）

---

## 4. 选型指南

- **生产与深度集成**：统一使用 `main` 分支（即最新发布的 Release 版本），具备完整的 5 引擎协同、完善的 MCP 工具集与严格的安全保证。
- **极简原型研究**：参考 `cua-forge/`，了解最小化屏幕捕获与动作注入的基本形态。
