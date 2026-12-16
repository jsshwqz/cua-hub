# CUA-Hub v0.3 效率整改与架构升级执行方案（Agent 自动顺序实施规格书）

* **基线版本**：`jsshwqz/cua-hub v0.2.7`（主分支实测源码核对）

* **参考对标**：OpenAI Skydive（双速解耦、穿透屏幕批注）、`walidboulanouar/freefall`（1ms 语法短路、差分帧环、死钩子自熔断、四级代码门控）、`saadkamal/opensky`（鼠标微移在途动作吊销）、`DeskDive`（常驻帧源极速抓屏）

* **核心目标**：在不破坏现有三档 MCP 接口兼容性与纵深安全网闸的前提下，消除本机热路径五大隐形延迟税（单步桌面/网页操作从 `300~570 ms` 压至 `15~45 ms`、单窗抓屏从 `85 ms` 压至 `5 ms` 内），并将多步常规子任务的云端大模型往返次数削减 `70%+`。

## 零、 Agent 自动顺序执行状态机与 GitHub Issue 评论记账协议

本文件既是技术设计规格书，也是 **Coding Agent（Claude Code / Codex / Orca / Antigravity）的自动串行任务队列**。把本文件保存到仓库 `docs/EFFICIENCY_V2_UPGRADE_PLAN.md`（可选同步用 `gh issue create --title "[任务卡] v0.3 效率整改与架构升级（01-12 顺序执行）" --body-file docs/EFFICIENCY_V2_UPGRADE_PLAN.md` 创建总控 Issue）后，本地 Agent 必须严格按以下**单棒状态机循环**自动顺序执行：

1. **严格按编号顺序领单（严禁跳号或跨号大爆炸合改）**：

   * 扫描下方「第二节：顺序执行总控队列表」，始终只认领**状态为 `[ ]` 的最小序号工单**（严格遵循 `01 -> 02 -> 03 -> 04 -> 05 -> 06 -> 07 -> 08 -> 09 -> 10 -> 11 -> 12` 顺序，且其「前置依赖」列必须全部已是 `[x]`）。

2. **单棒六步原子闭环（每完成 1 个编号即落盘 1 次 Commit / 小 PR）**：

   * **Step A（锁单）**：将总控表中当前序号状态改为 `[/]`，仅允许修改该工单「文件白名单」列出的源码文件与对应测试文件。

   * **Step B（编码与负控单测）**：按第三节对应编号的具体改法实施，并至少新增 1 条能钉住该缺陷的回归测试（改回旧逻辑即红）。

   * **Step C（本地三件套硬门禁）**：依次执行 `cargo fmt --all -- --check`、`cargo clippy --all-targets -- -D warnings`、`cargo test --workspace`，任何一项报错必须在当前工单内修绿，未全绿前严禁进入下一编号。

   * **Step D（回填账本与原子提交）**：将总控表该序号状态更新为 `[x]` 并填入短 Commit 号/测试通过数，执行独立提交：`git commit -m "perf(UPG-XX): <简短说明>"`。

   * **Step E（GitHub 评论区自动同步，若已绑定总控 Issue 号 `<ISSUE_ID>`）**：参考本仓 `#18` / `#47` 拆条记账传统，执行 `gh issue comment <ISSUE_ID> --body "**[UPG-XX 完成]** Commit: \`<sha>\` | 改动文件: ... | 门禁结果: 三件套全绿 | 下一步自动启动: UPG-YY"`，将分批进度自动写入仓库 Issue 评论区留痕（若拆分为独立 PR，仓库现有的 `ai-code-review.yml`还会自动在 PR 评论区触发`aion-code\` 代码审查）。

   * **Step F（免打扰自动续跑）**：当前序号全绿落盘后，**不要停下等待人工确认**，立即自动循环回到第 1 步认领下一个 `[ ]` 编号，直至用户指定的编号区间（或全部 `01~12`）全部变为 `[x]`；仅在连续两次无法修绿门禁或触碰安全红线歧义时才暂停汇报。

3. **一键启动本地 Agent 的标准口令（直接复制发送给 Agent）**：

   ```
   请读取 docs/EFFICIENCY_V2_UPGRADE_PLAN.md，严格遵循其中「第零节：Agent 自动顺序执行状态机」与「第一节：全局执行红线」，从 01 号工单（UPG-01）开始按编号严格串行推进。每完成一个编号必须跑通 fmt/clippy/test 三件套、更新文档状态表并单独 git commit（若我提供了总控 Issue 号，同步用 gh issue comment 回写该棒完成账单），全绿后无需问我，自动继续执行下一个编号。
   
   ```

## 一、 Coding Agent 全局执行红线（硬性不变量）

执行本方案的编码 Agent 在修改任何文件前，必须遵守以下五条铁律：

1. **零新增外部守护进程依赖**：保持纯 Rust 单文件静态编译交付（继续复用已集成的 `rusqlite` bundled、`windows` crate、`enigo`、`xcap`），严禁引入外部数据库或 Python 运行时依赖。

2. **安全门禁与防呆不可降级**：任何快路径（`Instant` 瞬发、UIA 直达、`System 1` 快脑、语法短路）都必须完整穿过现有的 `cua_core::policy::confirm`、`HostGuard`、`FORBIDDEN_APPS` 以及 `flow::is_destructive_label` 高危词根地板。

3. **MCP 协议 100% 向后兼容**：`--tools super`（8 工具）、`--tools core`（18 工具）、`--tools all`（60 工具）现有入参和返回核心字段保持兼容；新增参数一律提供安全默认值。

4. **Win32 COM 与钩子线程安全**：`IUIAutomationElement` 严禁跨 OS 线程裸传（跨线程或跨轮缓存只存 `RuntimeId: Vec<i32>`、窗口 `HWND`、`rect` 与结构 `signature`，或限定于 `thread_local!`）；`WH_KEYBOARD_LL` / `WH_MOUSE_LL` 回调内只允许原子读写（耗时严格控制在 `0.1 ms` 内，严禁锁竞争或阻塞调用）。

5. **分批原子提交与测试门禁**：严格按 `01 -> 12` 编号顺序推进，单工单三件套未全绿前禁止触碰下一编号代码。

## 二、 顺序执行总控队列表（01 \~ 12 严格串行账本）

| 执行序号与工单 | 状态 | 前置依赖 | 所属批次 | 文件白名单（v0.2.7 行号） | 核心整改动作与量化验收标准 | 
| ----- | ----- | ----- | ----- | ----- | ----- | 
| **01 · `UPG-01`** | `[x]` (c6627df) | 无 | Batch 1（P0） | `crates/cua-io/src/takeover.rs:350-351, 398-448` | **钩子泵去睡眠与死钩子自锁**：用 `MsgWaitForMultipleObjectsEx` 替换 `sleep(40ms)`，加 `HookLoopGuard` 异常退出自动 `hand_to_human()`；全局键鼠唤醒 `< 0.1 ms` | 
| **02 · `UPG-02`** | `[x]` (5f71d96) | `01` | Batch 1（P0） | `crates/cua-cli/src/elements.rs:135-165` `crates/cua-cli/src/mcp/super_tools.rs:286-291, 324-330` `crates/cua-cli/src/mcp/flow.rs:1493-1501` | **保住 Diff 基线 + `sense` 默认瘦身**：`extract` 改为强制输出全树但保留 `WindowEntry.indexes`；`sense(window)` 默认 `interactive_only: true`；索引 100% 存活、快照体积降 `60%+` | 
| **03 · `UPG-03`** | `[x]` (4390c94) | `02` | Batch 1（P0） | `crates/cua-engine-access/src/lib.rs:1530-1646, 2465-2569` `crates/cua-cli/src/mcp/tools_desktop.rs:1802-1977` | **UIA 索引三级 O(1) 直达**：优先 `rect` 中心 `ElementFromPointBuildCache` + 签名校验，次选 `AutomationId` 条件直达，兜底签名匹配早退；单步从 `320 ms` 压至 `< 18 ms` | 
| **04 · `UPG-04`** | `[x]` (96e44ed) | `03` | Batch 1（P0） | `crates/cua-cli/src/mcp/tools_desktop.rs:535-537, 675-725` `crates/cua-engine-access/src/lib.rs:1593-1609` | **砍掉隐式全屏抓图税**：借子弹窗 `HWND` 集与焦点变化做 O(1) `Changed` 见证；`verify_crop` 默认 `false`（显式开启时优先抓目标窗口而非全屏），单次点击省 `80~150 ms` | 
| **05 · `UPG-05`** | `[x]` (487948e) | `04` | Batch 2（P0） | `crates/cua-io/src/control.rs:63-71, 165-179` `crates/cua-io/src/input.rs:66-199` `crates/cua-io/src/cursor_overlay.rs:102-175` `crates/cua-engine-browser/src/cdp.rs:37, 128-135` | **执行与动画异步解耦**：默认 `PointerMotion::Instant` 且 `POINTER_DWELL = 0 ms`，主线程瞬发注入，由 `cua-cursor-overlay` 线程异步画 160ms 飞线波纹；每次点击立省 `250~450 ms` | 
| **06 · `UPG-06`** | `[x]` (14aa724) | `05` | Batch 2（P0） | `crates/cua-io/src/wgc.rs:21-183` `crates/cua-cli/src/mcp/tools_desktop.rs:382-393` | **常驻 WGC 显卡池与行块拷贝**：`thread_local!` 复用 `ID3D11Device` 与 6 窗口 LRU 热帧池（5s 回收），移除 `put_pixel` 循环，新增结构哈希；热窗口抓屏 `< 6 ms` | 
| **07 · `UPG-07`** | `[x]` (f69dfff) | `06` | Batch 2（P1） | `crates/cua-router/src/lib.rs:80-110, 135-140` `crates/cua-cli/src/mcp/flow.rs:18, 382-385` `crates/cua-cli/src/runner.rs:109, 534` `crates/cua-cli/src/orchestrator.rs:345` | **默认路由归位 + 15ms 早退探针**：常规桌面任务默认走 `Access`（`Vision` 兜底）；将 `600 ms / 60 ms` 死睡改为 `15 ms` 结构哈希早退轮询；5 步流等待压至 `< 180 ms` | 
| **08 · `UPG-08`** | `[x]` (9a1072d) | `01, 05` | Batch 3（P1） | `crates/cua-io/src/takeover.rs:43-53, 276-332` `crates/cua-cli/src/mcp/flow.rs:349-385` `crates/cua-cli/src/mcp/chain.rs:650-670` | **瞬发防重影代际熔断**：`mouse_proc` 捕获非注入 `WM_MOUSEMOVE > 12 px` 或双击 `Esc` 递增 `abort_epoch`，`run_flow` / `chain` 当步前即刻截断在途队列并返回 `resume_token` | 
| **09 · `UPG-09`** | `[x]` (e30dc6c) | `06, 07` | Batch 3（P1） | `crates/cua-core/src/state.rs:31-44` `crates/cua-cli/src/mcp/flow.rs:341` `crates/cua-cli/src/main.rs` | **五段式耗时遥测与基准套件**：落盘 `resolve / capture / inject / settle / verify` 毫秒明细至 `run_steps.timings_json`，新增 `cua-hub bench` 输出 30 轮 `p50 / p95` 报表 | 
| **10 · `UPG-10`** | `[x]` (424cde2) | `07` | Batch 3（P1） | `crates/cua-router/src/lib.rs` `crates/cua-cli/src/skill_compiler.rs:20-40` `crates/cua-cli/src/mcp/super_tools.rs:285-299` | **零模型语法短路与微技能自荐**：高频滚屏/切窗/网页导航 `< 2 ms` 直编动作过风险门；`CompiledSkill` 记录 `target_app`，`sense` 自动附带匹配微技能提示 | 
| **11 · `UPG-11`** | `[x]` (1d85d79) | `02, 04, 08` | Batch 4（P2） | `crates/cua-engine-browser/src/system1.rs` `crates/cua-cli/src/mcp/flow.rs` | **跨桌面与网页统一 `System 1` 快脑**：`run_flow` 新增 `op: "sub_goal"`，复用 Top-50 纯文本编号候选表在进程内自闭环 3\~6 步常规操作，高危词根熔断、低置信度回落宿主 | 
| **12 · `UPG-12`** | `[x]` (aba7d3d) | `01, 03, 08` | Batch 4（P2） | `crates/cua-io/src/annotate_overlay.rs`（新增） `crates/cua-io/src/lib.rs` `crates/cua-cli/src/mcp/super_tools.rs` `crates/cua-cli/src/mcp/flow.rs` | **Win32 穿透防截屏批注 `annotate`**：绘制 `box / circle / arrow / step / card` 自动贴合 `index:N` 控件矩形，严禁覆盖 `IsPassword` 密码框，支持物理 `Esc` 一键清屏 | 

## 三、 按编号逐项实施细则（01 \~ 12 编码契约）

### 编号 `01`（`UPG-01`）— 修复 `takeover.rs` 消息泵 `sleep(40ms)` 与死钩子故障自锁

* **目标文件**：`crates/cua-io/src/takeover.rs`

* **现状缺陷**：第 `350-351` 行未校验 `SetWindowsHookExW` 返回句柄，第 `447` 行 `std::thread::sleep(Duration::from_millis(40))` 阻塞了低层钩子宿主线程消息泵。

* **编码契约**：

  1. 校验 `_kb_hook` 与 `_mouse_hook` 结果；若安装失败，打 `tracing::error!` 并置安全标记。

  2. 定义 `struct HookLoopGuard(Arc<TakeoverState>);`，在 `Drop` 中若 `!self.0.is_stopped()` 且监督开启，自动调用 `self.0.hand_to_human()` 闭锁。

  3. 用 `MsgWaitForMultipleObjectsEx(None, 40, QS_ALLINPUT, MWMO_INPUTAVAILABLE)` 替换 `std::thread::sleep(Duration::from_millis(40))`，有输入消息立即进 `PeekMessageW`，40ms 超时照常执行 `state.auto_resume_if_idle()`。

* **单棒门禁**：`cargo test -p cua-io takeover && cargo clippy -p cua-io --all-targets -- -D warnings`

### 编号 `02`（`UPG-02`）— 保住 `elements.rs` 稳定索引基线 + `sense` 默认只读可交互节点

* **目标文件**：`crates/cua-cli/src/elements.rs`、`crates/cua-cli/src/mcp/super_tools.rs`、`crates/cua-cli/src/mcp/flow.rs`、`crates/cua-cli/src/mcp/tools_desktop.rs`

* **现状缺陷**：`super_tools.rs:327` 与 `flow.rs:1499` 的 `extract` 传入 `disable_diffing: true`，触发 `elements.rs:162-164` 的 `guard.remove(&scope_id)` 清空窗口稳定索引；`sense(window)` 未默认开启 `interactive_only: true`。

* **编码契约**：

  1. 在 `elements.rs` 将 `disable_diffing` 语义改为「本次强制返回 `TreeMode::Full` 全量文本，但照常保留并增量更新 `WindowEntry.indexes` 与 `baseline`」（仅在新增显式 `reset_baseline: true` 时才 `guard.remove`）。

  2. 在 `super_tools.rs:288`（`sense` 的 `"window"` 分支）增加 `map.entry("interactive_only").or_insert(json!(true));`。

  3. 新增负控单测 `extract_preserves_stable_element_indexes_across_subsequent_sense`。

* **单棒门禁**：`cargo test -p cua-cli elements && cargo test -p cua-cli mcp`

### 编号 `03`（`UPG-03`）— UIA 索引动作三级直达（消灭 `RawViewWalker` 二次全树扫描）

* **目标文件**：`crates/cua-engine-access/src/lib.rs`、`crates/cua-cli/src/mcp/tools_desktop.rs`

* **现状缺陷**：`tools_desktop.rs:1820-1831, 1926-1938` 将已解析的 `UiNode` 降级为名字字符串，调用 `walk_raw_root` 重扫全窗口节点且无早退。

* **编码契约**：

  1. 在 `cua-engine-access` 暴露 `invoke_resolved_node(window_id: Option<u32>, node: &UiNode)` 与 `set_value_resolved_node(window_id: Option<u32>, node: &UiNode, text: &str)`。

  2. 内部按三级漏斗寻址：① 取 `node.rect` 中心点调 `ElementFromPointBuildCache`（最多向父级回溯 2 层）核对 `control_type` 与 `automation_id/name` 命中即直调 Pattern（`< 5 ms`）；② 若未命中且 `!node.automation_id.is_empty()`，在窗口根下用 `CreatePropertyCondition(UIA_AutomationIdPropertyId)` + `FindAllBuildCache` 唯一匹配直达；③ 回退树遍历时核对 `node.signature`，一旦相等立即在 `visit` 闭包返回 `true` 早退终止遍历。

  3. `tools_desktop.rs` 的 `invoke_element` 与 `set_element_value` 优先走上述直达入口，失配时再走 `element_cache` 与 `self_heal`。

* **单棒门禁**：`cargo test -p cua-engine-access && cargo test -p cua-cli`

### 编号 `04`（`UPG-04`）— 砍掉 `Effect::Unverifiable` 默认全屏截图税

* **目标文件**：`crates/cua-cli/src/mcp/tools_desktop.rs`、`crates/cua-engine-access/src/lib.rs`

* **现状缺陷**：`tools_desktop.rs:535, 688-723` 对普通按钮的 `Effect::Unverifiable` 无条件调 `capture_primary()` 截取整块主屏。

* **编码契约**：

  1. 动作前后对比极轻量窗口见证（前台 `HWND` + `cua_io::related_windows(pid, win_id, 8)` 子弹窗 ID 集）：若弹窗新增/消失或前台切换，直接判 `Effect::Changed` 并跳过 `EFFECT_SETTLE_MS` 休眠。

  2. 新增可选布尔参数 `verify_crop`（默认 `false`）：默认不抓图直接返回文本与结构状态；仅当 `verify_crop: true` 时优先调目标窗口 `capture_window` 局部裁剪，失败才回退 `capture_primary()`。

* **单棒门禁**：`cargo test -p cua-cli`

### 编号 `05`（`UPG-05`）— 物理/CDP 瞬发执行 + 第 2 虚拟指针异步飞线动画

* **目标文件**：`crates/cua-io/src/control.rs`、`crates/cua-io/src/input.rs`、`crates/cua-io/src/cursor_overlay.rs`、`crates/cua-engine-browser/src/cdp.rs`

* **编码契约**：

  1. `control.rs:169` 默认 `PointerMotion::Instant`（保留 `Ctrl+Alt+T` 与 `CUA_HUB_POINTER_MOTION=smooth` 切回慢放教学档）。

  2. `cursor_overlay.rs` 新增 `CursorCmd::AnimateAction { from, to, kind, label, duration_ms: 160 }`：主线程 0ms 瞬发完成输入，将坐标投递至 `cua-cursor-overlay` 后台线程异步插值渲染双翼虚拟指针飞线与波纹。

  3. `input.rs` 在 `Instant` 档下将 `dwell` 压至 `10 ms`、单击按压保持压至 `12 ms`；`cdp.rs:133` 在 `Instant` 档下跳过 `POINTER_DWELL (300ms)` 睡眠。

* **单棒门禁**：`cargo test -p cua-io && cargo test -p cua-engine-browser`

### 编号 `06`（`UPG-06`）— WGC 常驻 `ID3D11Device` 热帧池 + 行块拷贝 + 结构哈希

* **目标文件**：`crates/cua-io/src/wgc.rs`、`crates/cua-cli/src/mcp/tools_desktop.rs`

* **编码契约**：

  1. `wgc.rs` 使用 `thread_local!` 常驻 `(ID3D11Device, ID3D11DeviceContext, IDirect3DDevice)` 与最多 6 个活跃 `HWND` 的 LRU 热捕获会话池（空闲 5s 或窗口失效自动 `Close()`，尺寸变化调 `pool.Recreate`）。

  2. 将 `wgc.rs:167-177` 逐像素 `out.put_pixel` 双重循环替换为预分配缓冲区行切片 4 字节块式 `BGRA -> RGBA` 转换。

  3. `tools_desktop.rs` 新增免抓屏 `window_structural_hash(window)`，供非视觉等待高频调用。

* **单棒门禁**：`cargo test -p cua-io && cargo test -p cua-cli`

### 编号 `07`（`UPG-07`）— 修正 `RuleRouter` 默认引擎路由 + 全局 `15ms` 早退探针

* **目标文件**：`crates/cua-router/src/lib.rs`、`crates/cua-cli/src/mcp/flow.rs`、`crates/cua-cli/src/mcp/chain.rs`、`crates/cua-cli/src/runner.rs`、`crates/cua-cli/src/orchestrator.rs`

* **编码契约**：

  1. `cua-router/src/lib.rs` 常规桌面任务默认路由至 `EngineKind::Access`（`fallbacks: vec![EngineKind::Vision]`），仅在命中明确画布/游戏/纯像素词表时直走 `Vision`（同步更新 `generic_task_routes_to_access` 单测）。

  2. 用 `settle_until_ui_ready(win_id, budget_ms)`（每 `15 ms` 探测结构哈希与弹窗稳定度，稳定即早退；纯属性赋值间隔 `0~5 ms`）替换 `flow.rs` / `chain.rs` / `runner.rs`（默认 `600ms -> 150ms`）中的死睡 `sleep`。

* **单棒门禁**：`cargo test -p cua-router && cargo test -p cua-cli`

### 编号 `08`（`UPG-08`）— 瞬发模式 `WM_MOUSEMOVE` 物理抢占与 `ABORT_EPOCH` 在途队列吊销

* **目标文件**：`crates/cua-io/src/takeover.rs`、`crates/cua-cli/src/mcp/flow.rs`、`crates/cua-cli/src/mcp/chain.rs`

* **编码契约**：

  1. `TakeoverState` 增加 `abort_epoch: AtomicU64`、`agent_busy: AtomicBool` 与起点锚点，并支持 1 秒内双击物理 `VK_ESCAPE` 急停。

  2. `mouse_proc` 补充 `WM_MOUSEMOVE` 分支：当 `supervision_enabled() && state.is_agent_busy() && !is_injected_mouse_event(ms.flags)` 且相对锚点曼哈顿距离 `> 12 px` 时，立即调 `note_human_input` 并 `abort_epoch.fetch_add(1)`。

  3. `flow.rs` 与 `chain.rs` 启动时记录 `epoch0`，每步执行前与底层注入前核对 `abort_epoch() != epoch0`，一旦触发立即中止后续步骤并返回 `resume_token`。

* **单棒门禁**：`cargo test -p cua-io && cargo test -p cua-cli`

### 编号 `09`（`UPG-09`）— 五段式性能遥测时钟与 `cua-hub bench` 离线基准命令

* **目标文件**：`crates/cua-core/src/state.rs`、`crates/cua-cli/src/mcp/flow.rs`、`crates/cua-cli/src/main.rs`

* **编码契约**：

  1. 记录每步 `StepTimings { resolve_ms, capture_ms, inject_ms, settle_ms, verify_ms }` 输出至 `RuntimeLedger` 并幂等迁移写入 `state.db` 的 `run_steps.timings_json` 列。

  2. 新增 `cua-hub bench [--rounds 30] [--json]` CLI 子命令，输出核心热路径 `p50 / p95 / max` 毫秒报表。

* **单棒门禁**：`cargo test -p cua-core && cargo test -p cua-cli`

### 编号 `10`（`UPG-10`）— 零模型高频语法短路与微技能自动推荐

* **目标文件**：`crates/cua-router/src/lib.rs`、`crates/cua-cli/src/skill_compiler.rs`、`crates/cua-cli/src/demo_recorder.rs`、`crates/cua-cli/src/mcp/super_tools.rs`

* **编码契约**：

  1. `cua-router` 新增 `try_instant_macro`：中英文高频滚屏、翻页、缩放、切窗、撤销、浏览器刷新/前进/后退/新建标签页 `< 2 ms` 直编为 `run_flow` 步骤并过 `policy::confirm` 执行。

  2. `CompiledSkill` 新增 `#[serde(default)] pub target_app: String` 与 `triggers: Vec<String>`（录制编译时自动写入 `app` 名）；`sense(window)` 自动在响应中回显匹配当前进程名的本地微技能列表 `matched_skills`。

* **单棒门禁**：`cargo test -p cua-router && cargo test -p cua-cli`

### 编号 `11`（`UPG-11`）— 桌面 UIA + 浏览器 CDP 统一的进程内 `System 1` 快脑原语（`op: "sub_goal"`）

* **目标文件**：`crates/cua-engine-browser/src/system1.rs`、`crates/cua-cli/src/mcp/flow.rs`

* **编码契约**：

  1. 扩展 `System1Config` 支持 `CUA_HUB_SYSTEM1_MODEL` 全局配置，接受浏览器 `[f0-N]` 或桌面 `elements.rs` 稳定 `[index]` 纯文本候选表（上限 50 项，零截图）。

  2. `flow.rs` 新增 `op: "sub_goal"`（默认 `max_steps = 5`, `threshold = 0.80`）：仅允许快脑输出常规 `click/invoke`、`type/set_value`、`key`、`done`；每步强制过 `is_destructive_label` 高危词根拦截与 `policy::confirm`，低置信度或连续 `Unchanged` 立即携带已完成账本与最新快照安全回落宿主 `System 2`。

* **单棒门禁**：`cargo test -p cua-engine-browser && cargo test -p cua-cli`

### 编号 `12`（`UPG-12`）— 原生 Win32 穿透防截屏「屏幕圈选批注 `annotate`」（Teach 模式）

* **目标文件**：`crates/cua-io/src/annotate_overlay.rs`（新增）、`crates/cua-io/src/lib.rs`、`crates/cua-cli/src/mcp/super_tools.rs`、`crates/cua-cli/src/mcp/flow.rs`

* **编码契约**：

  1. 复用 `WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WDA_EXCLUDEFROMCAPTURE` 分层穿透窗口，支持 `box`、`circle`、`arrow`、`step 1..N`、`clear` 五种几何批注原语及 `selector: "index:N"` 动态控件矩形吸附。

  2. 绑定控件前强制检查 `UIA_IsPasswordPropertyId (30019)` 与 `HostGuard`，严禁在密码框或受保护窗口上方绘制；按下物理 `Esc` 自动清屏；同步暴露于 `human(action="annotate")` 与 `run_flow(op="annotate")`。

* **单棒门禁**：`cargo test --workspace && cargo clippy --all-targets -- -D warnings`