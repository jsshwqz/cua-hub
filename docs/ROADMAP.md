# Roadmap

## Phase 1 — Vision MVP (current)

- [x] Workspace, CI on Windows + Linux
- [x] Cross-platform capture (xcap) and input (enigo)
- [x] Anthropic Computer Use loop with official tool protocol
- [x] Rule router, risk gate, dry-run, JSONL run log
- [x] OpenAI-compatible vision provider (OpenRouter / OpenAI / Ollama / vLLM)
- [x] First end-to-end task on Windows (Start menu, visually verified)
- [x] DPI-aware coordinate mapping (model -> physical -> logical input)
- [ ] First end-to-end task on Linux
- [ ] Model adapter trait extracted from the Anthropic provider

## Phase 2 — Multi-engine

- [x] `cua-engine-code`: LLM-generated PowerShell/sh with risk-gated execution
- [x] `cua-engine-access`: Windows UIA snapshot (cached, depth-bounded)
- [x] Hybrid context: `--ui-tree` adds the tree to vision prompts
- [x] `cua-engine-access`: find/invoke controls by name or AutomationId
- [x] UIA Invoke/Value patterns and control state (Windows, verified)
- [x] AT-SPI DoAction/SetTextContents (2026-10-23 真机验证：CI 图形会话里 `invoke_control`
  触发按钮、`set_control_text` 写入 entry，probe 应用自己写回的文本证实两条路径都落地)
- [x] Linux AT-SPI2 tree + find (verified in WSL with a GTK3 window)
- [x] Linux AT-SPI action invocation (DoAction) and full CLI build on Linux
  （DoAction 见上；workspace 在 ubuntu-24.04 上 fmt/clippy/test/release build 全绿）
- [x] Identity addressing: `target` (name/role/container/nth) on both backends,
  ambiguous targets refused instead of picked, actions fire on the walked node
  ((bus, path) on AT-SPI, RawViewWalker element on UIA), `name` kept as
  shorthand (PR #37)
- [ ] UI-TARS via Ollama as a local vision backend
- [ ] Router scoring: route by app, task shape, and engine health
- [ ] Engine fallback on repeated failure
- [x] Visual element parsing contract (#18 P1-1 batch B1): `cua-engine-perception`
  — element table (id / kind / 0–1 normalized bbox / interactivity / content /
  source), model view carrying no coordinates by construction, set-of-mark
  rendering (boxes + numbered tags, built-in 3x5 digit font). Producers land
  in later batches (B2 geometric merge, B3 OCR anchoring, B4 two-backend merge)
- [x] Geometric merge rules (B2): faithful port of OmniParser's
  `remove_overlap_new` — containment-aware IoU keeps the smaller box, OCR text
  inside an icon becomes its content, an icon inside an OCR box is dropped as
  a false positive; two pinned deviations fix the original's double-absorb
- [x] OCR anchor (B3): `OcrBackend` trait with two backends (Windows Media.Ocr
  zero-deployment, tesseract CLI on Linux; `CUA_HUB_OCR_BACKEND` switch),
  `OcrBox.confidence`, and the three SOC fixes — ambiguity listed explicitly
  instead of taking the last hit, confidence floor applied, not-found is an
  ordinary value
- [x] Accessibility+vision two-backend merge (B4): unified registry — access
  controls first (semantic truth), OCR inside an unnamed control feeds its
  content (smallest container wins), reading-order numbering, and
  `filter_relevant` task-keyword trimming for large desktops; contract grows
  `ElementKind::Control` and `Source::Access`

## Phase 3 — Browser and orchestration

- [x] `cua-engine-browser` over CDP (navigate/click/type/eval, isolated profile)
- [x] Router delegates URL tasks to the browser engine
- [x] Cross-engine plans (planner → browser/code/vision, `{{var}}` hand-off)
- [x] Failure recovery: same-engine retry with budget headroom, then re-plan
- [ ] Persistent task state, resume after crash
- [x] MCP server over stdio exposing run_task / capture / tree / find / invoke
- [x] MCP over HTTP (loopback-only by default)
- [x] Async background jobs (start_task / task_status / task_cancel)
- [x] MCP elicitation for high-risk actions over stdio (accept/decline verified)
- [ ] HTTP-side confirmation channel

## Phase 4 — Product

- [x] Web console: live screen preview, start/cancel jobs, hosts /mcp
- [ ] Streaming video and operator takeover
- [x] Run history and deterministic replay (`runs` / `replay`, MCP tools)
- [ ] Fine-tune pipeline for a local model (replace API calls for hot paths)
- [ ] SDK for Rust, Python, TypeScript

## Phase 4 — 观测契约与操控可靠性（2026-10-23，已发布 0.1.3）

- [x] 遮挡窗口整窗捕获：`PrintWindow(PW_RENDERFULLCONTENT)` + 物理矩形 + `source`/`hash` 自证
- [x] 坐标空间统一：进程启动即 Per-Monitor V2 DPI 感知，UIA 矩形 / 截图 / 输入注入同一物理像素
- [x] 点击时序：move → 稳定 → press → 保持 → release
- [x] `window_state` 观测原语：截图 + 窗口内元素树 + `observation_id` 作用域令牌
- [x] 稳定元素编号（结构签名）+ 无障碍树 unified diff + `baseline_reset` 语义
- [x] 弹层元素树并入同一次观测（`# related window` 小节、覆盖去重、节点记录所属窗口）
- [x] 每张图自带 `screenshot_id` 与原点，弹层坐标由服务端换算
- [x] `perform_secondary_action`（Expand/Collapse/Raise/Scroll/Toggle/Select/Focus/Invoke + 回读状态）
- [x] `list_apps` / `launch_app`（开始菜单发现、等待窗口、`matched_by` 三级识别）
- [x] `selected_text` / `document_text` / `selected_elements`（Text 模式多候选探测）
- [x] Windows.Graphics.Capture 后端（PrintWindow 全黑时降级；`CUA_HUB_CAPTURE_BACKEND=wgc` 强制）
- [x] 无障碍树深度修复：按层 `FindAllBuildCache`（`TreeScope_Children` 会把树压成一层）
- [x] 控件状态改读缓存属性（`GetCachedPatternAs` 在真实 provider 上取不到选中/值）
- [x] 安全策略对齐四档确认模型（交还用户 / 动作时确认 / 点名预批准 / 无需确认）
- [x] 确认链闭合（issue #8，0.1.4 之后）：命令分级改为"只读免打扰 / 未列名需决定 / 高危要明示许可"，
  MCP 的 `run_task`、`start_task`、`orchestrate` 不再默认 `yes: true`，编排路径接上确认通道；
  绕过例子（`rd /s /q`、`Remove-Item -Force -Recurse`、双空格、`curl … | bash`、`-EncodedCommand`）
  全部成为测试，并用旧二进制做过逐格对照
- [x] 风险分级仍基于形状而非意图：`allow_high` 是一把大开关，一旦给出就不区分具体命令；
  已补齐按命令前缀的点名预批准（`--allow-prefix` / `CUA_HUB_ALLOW_PREFIXES`，PR #99：完整 token 边界、拒元字符/穿越/包装器与思维链来源，对齐四档模型里的"点名预批准"那一档）
- [x] `window_input` 的窗口相对坐标补上门禁（issue #12 第 3 项）：`x`/`y` 以前只做 `as i32`
  截断 + `saturating_add` 就注入，越界等于点到屏幕任意位置，而答复照样声称落在那个窗口里、
  工具自述"绝不落到无关应用"。现在必须在窗口自身矩形内，越界回 `offset_outside_window`，
  只给一个轴也拒绝（旧代码静默忽略半个点仍回 ok:true）。算术走 i64：`as i32` 会把
  2^32+50 折回 50，正好又"看起来在窗口内"。真机两向都跑了（两个无关窗口各自写自己的
  TextChanged 日志当独立 oracle）：修复前的二进制把文字逐字打进了那个无关窗口，修复后同一发被拒。
  同批把 `invoke_control` 回退点击缺的退化矩形检查补上（`(0,0,0,0)` 的"中心"是屏幕左上角像素），
  三处回退点击统一走 `control_center()`，下一个调用点没法再忘记查。
- [x] 无鉴权远程绑定会大声说（issue #12 第 4 项）：穿过 `CUA_HUB_ALLOW_REMOTE=1` 这道 opt-in
  之后以前只打一行普通 `listening`；现在非回环 + 无 token 打醒目横幅 + `tracing::warn!`。
  回环或已设 token 不打——把假警告刷在每次正常启动上，只会让人跳过真警告那一条。
- [x] 浏览器动作过同一道确认门（issue #12 第 1 项，契约见 #12 评论 6394674200）：
  浏览器 enum **不**并入 `cua_core::Action`（DESIGN.md 的理由成立），改为在自家 enum 上加
  `risk(page_url)`，执行前走 `cua_core::policy::confirm` —— 门本体从 `cua-cli/runner.rs` 提到
  cua-core，两个引擎共用一套梯子（重复一份梯子正是两个入口对"`yes` 买到什么"说法不一的方式）。
  档位：`Eval` 一律 High；`Navigate` 跨站 Medium / 同站 Low；`Click` 指向提交控件 Medium、其余 Low；
  `Type` Low，但 **`Press Enter` 一律 Medium**（表单里它就是提交）；`Wait`/`Scroll`/`Tab` 类 Low；
  判不出来按 Medium。`yes`/`allow_high`/`approver` 由 `BrowserRunOptions` 传入，四个入口全接上、默认关；
  `dry_run` 打印档位；被拦就**整轮停下**（下一步的计划会建立在"这页我没动过"之上）。
  **一处没按契约字面做**：`TabNew` 带 url 我按导航判（跨站 Medium），契约写的是"Tab 类 Low"——
  代码与测试按前者，改哪边请指一句。
  真端到端（本机 Chrome + 本地桩模型，无需 API key）：eval 无许可→拦；`--allow-high`→执行；
  `press Enter` 无许可→拦；`--yes`→执行；`wait`→不打扰。
- [x] 从思维链提取的动作降档使用（issue #12 第 2 项）：回退保留、不拒绝，但
  ① `Action::RunCommand` 加 `from_reasoning`（`serde(default)`，老 `steps.jsonl` 仍可回放），
  `risk()` 在该位升一档、High 封顶；② `describe()` 标出 `(from reasoning)`，确认提示里看得见来源；
  ③ 浏览器侧 `ask()` 返回 `(action, ActionSource)`，回退时 `warn!`（旧代码是**静默**解析思维链的）。
  代价如实写明：**只在思维链里出现的 `ls` 也要一次决定**（Low→Medium）——这是"升一档"的字面后果，
  我没给读操作开例外，开了就不是升档而是另造一套形状判据。
- [x] `window_input` 在 Linux 改为**明确降级**（契约第 3 项）：`focus_window` /
  `perform_secondary_action` 原把"本平台没实现"标成 `Error::InvalidAction`（那是"引擎给了非法动作"），
  于是每答 `focus_failed` + `retry:true`，一个引人反复重试的假可重试。现在标 `Error::Unsupported`，
  `window_input` 据此回 `code:"unsupported"` + `retry:false` + 下一步提示。
  **还剩**：给 X11 实现窗口激活（`_NET_ACTIVE_WINDOW`），或让 `window_input` 在无聚焦能力时
  降级成"不聚焦、只按坐标注入"并说明——那是补能力，不在这条契约里。
  `cua-io/apps.rs` 的 `launch_app` 同族误标已在 PR #98 修复（返回 `Error::Unsupported` 与 `code:"unsupported", retry:false`）。
- [x] 浏览器 click / type 给回读裁决，富文本走 insertText（急件契约三项，issue #12 评论 6396246834）：
  click 读元素自己的 `checked`/`selected`/`aria-expanded`/`disabled`/`value` 前后对比 →
  `changed`/`unchanged`，元素什么都不发布时退 viewport 像素对比，再不行 `unverifiable` ——
  **这条路径不再有 `OK`**。type 写完回读 `value`，**不相等就报 `FAILED:`**，读不到报 `unverifiable`。
  contenteditable 先 `collapse(false)` 把光标放末尾不留选区，再 `Input.insertText`（不覆盖已有内容、
  会触发框架监听），回读用三条标准（非空 + 长度对得上 + 关键句在中段），普通输入框仍用相等。
  `Effect` 词汇表从 cua-engine-access 降到 `cua_core::policy`（两边同一套词，不是两套同义词）。
  验证入库为真机测试 `readback_verdicts_on_a_real_page`（`#[ignore]`，起真 Chrome + 临时 fixture 页）：
  3 项定向 + 2 条负控（会被大写的 input、会自清空的内容区）本机实测通过。
  **本轮没做**：像素回退只比字节（动画会造假 `changed`，故仅在元素无状态时启用且话术如实写）；
  `press`/`wait_for` 的裁决仍按原文案。
- [x] `then:[…]` 服务端动作链：一次调用按序跑确定性图元动作，只回一份逐步 trace
  加一次观测；步骤继承 `observation_id`/`window`，失败即停在 `stopped_at`，
  模型驱动工具与嵌套 `then` 一律拒绝（本机实测 5 次调用 → 2 次，字节省 55%）
- [x] Linux 桌面级 AT-SPI 树的真机验证（2026-10-23，InstaBox 云机 Debian 13 + Xfce；
  `cua-hub tree` 119→151 节点、`find` 按名定位准确。注意口径：那是**桌面级** `snapshot()`，
  不是窗口级；窗口级与动作路径见下一条）
- [x] Linux 窗口级 `snapshot_window` + `DoAction` + `SetTextContents` 真机验证
  —— 2026-10-23 由 `linux-atspi.yml` 结项：Xvfb + openbox + at-spi2-core + GTK3 probe 窗口，
  MCP 服务在作业里真跑。断言含窗口级树 6 个节点、三个命名控件都在树内、帧内标签证明
  这不是桌面级整树、截图回来了一张、`set_control_text` 写入 18 字符、`invoke_control`
  触发按钮，最后由 probe 应用自己写回的文件确认文本真的进了控件。过程中修掉一个真 bug：
  `SetTextContents` 的回包是 bool，解码成 `()` 会让"应用已经写入"被报成"控件没有该模式"。
  issue #16 同期解决：`window_state` 先按**进程号**认窗口——AT-SPI 接口本身不报 pid，
  但每个应用挂在一条总线连接上，`GetConnectionUnixProcessID` 能把总线名换成与窗口列表
  同一个 pid，因此 WM_CLASS 与无障碍应用名不一致（Python 脚本、Electron 一类）也能命中，
  名字匹配退为兜底。CI 用 `PROBE_IDENTITY=mismatch` 造出两边名字确实不同的应用并断言
  树仍然完整（run `39915558784`，0 failed）。
- [x] 观测主序是否全面切 WGC：**结论是不切**，保留 PrintWindow 为主、WGC 兜底。
  同一轮交替实测（release 二进制，`capture_window` max_edge 1280）里 WGC 每次都慢
  2.1~5.8 倍（记事本 147→858ms、Chrome 628→1338ms、微信 211→912ms），
  而本机五个窗口（含三个 Chromium 合成窗口）PrintWindow 全都不空白，兜底从未触发。
  慢不在 WGC 本身，而在我们的实现：当前每次捕获都新建 D3D device + frame pool +
  session，约 0.7~1.2 秒固定开销。真要切主序，先做会话复用再谈。
  配套改动：WGC 拒绝时把**失败阶段**报出来（观测里新增 `backend_error`），
  以前 `capture_or_error` 写明了阶段却被调用方丢成 `None`，等于没有诊断。
- [x] 浏览器进程与 profile 目录不再残留（issue #10）：`launch` 在 spawn 之后失败原本
  直接返回，`Child` 还没进 `BrowserSession`，清理逻辑根本跑不到；现在由 `PendingBrowser`
  守卫接管——直到 session 真的建起来，进程与目录的所有权都在它手上，落不回就杀+删。
  顺带关掉两个连带问题：profile 目录名从 `pid-port`（可预测、且 `create_dir_all`
  会**复用**上一次泄漏的目录，lib.rs 号称的 isolated profile 在失败路径上不成立）
  改为 pid+进程内计数+亚秒时钟并用 `create_dir` 创建（已存在就换名重试）。
  **真机量出来还有一层**：`Child::kill()` 杀的是我们 spawn 的那个进程，而 Edge 会
  re-exec 出真正的浏览器再让原进程退出——本机一次正常收尾的 smoke 之后仍剩
  8 个 msedge 进程和 717 个文件的目录，`remove_dir_all` 因目录被占用而失败、
  又被 `let _` 吞掉。收尾改为按 `--user-data-dir` 反查仍在用该 profile 的浏览器进程
  并杀掉，再带重试删目录；删不掉就 `warn` 说明留在临时目录，不再假装成功。
  验证：本机三向负控——把守卫改成空实现，2 条测试立刻红（进程仍活 / 目录仍留）；把
  `claim_profile_dir` 退回 `create_dir_all`，`a_stale_profile_is_never_adopted` 红
  （"an occupied profile directory was handed out again"）；把收尾改回"只 kill + 删"，
  真机那条 `--ignored` 测试报 "profile survived the session drop"。
  修复后 workspace 执行数 **102 → 109**，真机 smoke 从 8 进程 + 717 文件目录降到 0 + 0。
- [ ] Linux 平台完整性（issue #11）**第一批**已做：`find` 不再在第一个精确命中处早停
  （同名 Label 会压过 Button，而 Label 没有动作）、`app_matches` 不再让空应用名命中任何查询、
  `state()`/`focused_element` 在 Linux 从"静默 `Ok(None)`"改为明确的 `Unsupported`
  （观测里多带 `focused_element_note`）。
  **第 1 项也已做**：Linux 的浏览器发现——候选是相对名而 `exists()` 查的是 CWD 不是 PATH，
  装着 `/usr/bin/chromium` 的机器不设 `CUA_HUB_BROWSER` 就报"no Chrome/Edge found"；
  现在按 PATH 找、返回绝对路径，并把"存在"收紧成"是文件且可执行"。
- [x] Linux 的 `control_state`（issue #11 第 3 项）：接到 `org.a11y.atspi.Accessible.GetState`
  ——无入参、回 `au`（按 `AtspiStateType` 序号排的 u32 位图，32 号以上落在第二个字）。
  字段口径与 Windows 一致；`toggle`/`expanded` 只在控件自称可勾选/可展开时出现，
  没观察到的状态不写成 `off`；`value`/`range_value` 明确留空（在 Text / Value 接口后面）。
  序号表照 at-spi2-core 的 `atspi-constants.h` 数出来：第一份文档给的 VISIBLE/HORIZONTAL
  各差一位，而这种错位不会报错，只会把一个状态读成另一个。probe 因此让 GTK 自己写
  `toggled` 信号当独立 oracle——总线的数字不等于控件的真相。
  **还差**：~~`invoke` 后的效果校验（第 8 项）~~ 已做，见下面第 8 项一条——第 7 项（写死的 600/10 与 `None` 的含义）见再下面一条。
- [x] 动作路径同样上期限，并且不再把沉默说成"不支持"（#28 自留边界的收尾）：
  `DoAction` / `SetTextContents` / `GetState` 走同一个 `timed` 期限；结果分三类
  （答了 / 没这个接口 / 没人答），只有第三类变成 `Error::Lookup` 并写明
  "这不是'控件没有该模式'"。顺手修掉同族的一处：旧写法 `.is_ok()` 把工具包
  **明确拒绝**（回 `false`）也当成触发成功，现在只认 `Answered(true)`。
  证明放在能确定性触发的那一层（`classify` 拆成纯函数 + 两条本机单测），
  CI 那三条只当不变量守卫并在脚本注释里说明它们为什么不算证据。
  **还差**：动作路径"沉默 → `Err`"那根**接线本身**没有钉子——实测把 `invoke_with` 里的
  `if let Some(reason) = silence { .. }` 整段删掉，本机 24 条测试仍全绿（`invoke_with` 要真总线
  才能跑，本机没有可控的装死目标）。第 8 项要么把这段决定抽成纯函数补钉，要么在真机上造一个
  可控装死目标；我倾向前者，不依赖 CI 时序。
  **已按前者关掉**（第 8 项那条）：判定抽成 `action_miss(...)` 纯函数 + 三条本机单测
  （沉默优先于截断、走完且没找到才是合法的 `Ok(None)`）。仍然没有钉子的是"遍历真的调用了它"
  这一层——那一格只有真机能看，靠 CI 里那三条守卫守着，脚本注释已写明它们为什么不算证据。
- [x] `invoke` 之后给出效果裁决（issue #11 第 8 项，契约定为**报告，不改成功语义**）：
  `invoke` / `set_value` 返回 `ActionReport { node, effect, state }`，`effect` =
  `changed` / `unchanged` / `unverifiable`，由共用纯函数 `judge_effect` 从控件自己发布的状态前后对比得出。
  三条口径是这套裁决的全部要点：① 读不回**不是**"没变"（否则会把调用方劝退一次正当的重试）；
  ② 普通按钮没有 toggle/expanded，只能说 `unverifiable`，不能说 `unchanged`——后者一旦常见到
  就是假阴性洪水，而一个经常错的判据会被忽略，原 bug 正是这样被信任下来的；
  ③ 回读失败不推翻已答的动作，所以读不到时是 `unverifiable` 而不是 `Err`。
  `set_control_text` 用 `judge_text_effect` 判"字段里是不是要的那段文字"；Linux 没接 Text 接口，
  因此那边诚实报 `unverifiable`，不拿 `SetTextContents` 回 true 冒充写进去了。
  验证分三层：本机 10 条纯函数单测；**Windows 真机**用 WinForms 自写日志当独立 oracle
  （自禁用按钮→`changed`、只写日志的按钮→`unverifiable` 且动作确实发生、效果落在别的控件→`unverifiable`）；
  **Linux 真机**给夹具加 `Gtk.MenuButton`，断言是 `effect=changed` 当且仅当菜单项进了树——
  跟独立的树证据比，而不是跟自己的回复比。
  **`unchanged` 至今没有真机样本**：GTK 的 MenuButton 被 `DoAction` 真的开了菜单（走 `changed`），
  Windows 的普通按钮不发布状态位（走 `unverifiable`）。那一格目前只有本机单测钉住语义，
  补它需要一个"发布状态、能走 Invoke、答了却不动"的真实控件（审计那台 Xfce 面板就是这种），
  不是能凭空造的夹具——把夹具改成"故意不开"是在造我想让它红的样本，不算证据。
- [x] AT-SPI 读不到时不再无声（issue #11 第 6 项，契约定为**带诊断的部分成功**）：
  `UiSnapshot` 多一本 `unreadable` 账（bus + 对象路径 + 哪几个读没应答），
  `accessibility_tree` 树尾点名（最多 6 条再给计数）、`window_state` 里条件性出现
  `accessibility.unreadable`；单次调用最多等 1200ms（一开始按 zbus 5 `method_timeout` 写的，不是 4 的
  `general_timeout`）。关键是**把"没人答"和"这控件没这接口"分开**——
  `UnknownInterface`/`UnknownProperty`/`NotSupported` 不记账，否则每个 panel 都是"故障"，
  真装死的应用反倒被淹。**超时不是 zbus 给的**：blocking API 的 `Proxy::call` 只 `block_on`，
  `method_timeout` 只在 async `Connection::call` 里生效，实测对端 `SIGSTOP` 后设了 1200ms
  的连接 180s 都没回来（run `40118056194`）。所以期限自己实现——每次节点读跑在克隆连接的
  工作线程上、调用方只等 1200ms，加 30s 的"这家人聋过"名单避免每棵窗都再敲一次门（取消不了的
  线程因此被限成每 30 秒最多一个），另外整趟遍历有 6s 总预算、超了就点名第一个没被尝试的节点。
  CI 图形作业新增一个阶段：起两个 probe、`SIGSTOP` 一个、先用纯 X11 的 `list_windows` 证明
  服务器活着（0.01s），再取桌面树，断言"活着的仍在树里 + 说不出读不到的不行 + 整体 <10s"；
  修复前第一条就过、后两条红，这正是原 bug 的形状（观测"成功"，只是静默少了一块）。
  UIA 侧没做同一本账，恒空并注明原因。
- [x] `invoke` / `set_value` 不再把"没走到"说成"没有那个模式"（issue #11 第 7 项）：
  两者原本各自写死 600/10，而 `Ok(None)` 在文档里等于"控件没有该模式"、调用方据此降级成坐标点击
  ——桌面大一点、搜索被截断，就会被误报成"不支持"。现在 `invoke_with`/`set_value_with` 把上限交给
  调用方（默认仍是 600/10，收敛到一处常量），工具侧 `invoke_control`/`set_control_text` 新增可选
  `max_nodes`/`max_depth`；**被截断又没找到 → 返回 `Err` 并写清走了多少节点、上限多少、树仍截断**，
  `None` 恢复成它真正表达的东西。UIA 的遍历不按节点预算走，那边的数字是"忽略"而不是"假装生效"。
  CI 每场景配一对：预算 1 必须报"没走到"、默认预算必须成功——红绿因此只归因于预算本身。
- [x] `find_control` 与 `control_state` 接入遍历预算（`max_nodes`/`max_depth`）与截断诊断：
  消除原写死的 400/8 硬编码，统一接入 `action_limits` 并暴露工具 Schema；Windows 与 Linux 统一透传
  限额至遍历底层，在搜索耗尽截断时如实返回 "did not reach"，消除未达与不存在的二义性。
- [ ] 连续感知层（帧流 / 变化检测 / ROI / 本地 CV-OCR / 稳定 ID 场景图）——用户明确"暂不做"

## Phase 5 — 架构闭环与全链路归一（2026-11-02，已发布 v0.1.7）

- [x] 视觉元素解析能力链（P1-1 B1-B4）：
  - 契约规范（`cua-engine-perception`）：`ElementTable`、无坐标 `model_view()` 结构性保证、点阵 SoM 渲染。
  - 包含感知 IoU 几何合并：重叠保留小框、文字并入图标、假阳性丢弃。
  - 多后端 OCR 支持：Windows 原生 `Windows.Media.Ocr`（零依赖毫秒级）+ Linux `tesseract` CLI 纯函数解析。
  - 双源统一注册表：无障碍控件优先、无名按钮 OCR 增强、阅读序编号、相关性关键词智能裁剪。
- [x] 智能体循环工具面接线：
  - `run_task` / `start_task` / `orchestrate` / CLI `run` 新增 `--ui-elements` 原生支持。
  - 运行时当帧图像零成本复用 OCR、无坐标纯文本提示词注入。
- [x] 读动编号彻底归一（PR #60）：
  - `ui_elements` 呈现编号与 `window_state` 的 `element_index` 严格统一，彻底消灭二元映射错位。
  - 按窗口隔离分段（`# window`），纯视觉未吸收元素以 `- text` 无编号哨兵行渲染。
- [x] 浏览器引擎高可用与模型错误重试（PR #55）：
  - 遇到非 JSON、空回复或动作解析失败时进行有界带退避重试，自动附带修复提示。
  - 重试耗尽以 `Failed` 终态收尾，保全 `steps.jsonl` 与 `outcome.json` 审计链条。
- [x] 审计与一致性补全：
  - `window_state` 装死窗口降级模式保留 `unreadable` 审计账本（#54）。
  - 全套 GitHub Actions CI 自动依赖更新与转公开后的自动化构建验证恢复。

