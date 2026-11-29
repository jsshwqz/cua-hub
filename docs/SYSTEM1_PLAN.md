# System 1 / System 2 双模型规划（browser_task 提速）

状态：规划稿（未实施） · 日期：2026-11-21
范围：`cua-engine-browser`；不触碰桌面引擎与 primitive 工具面（见"非目标"）。

## 1. 背景与动机

MachinePulse 的 karpo-browser（Apache-2.0，2026-11 开源）把浏览器 Agent 拆成两层：
**System 2**（通用大模型）负责理解任务、给值、核对结果；**System 1**（小型"决策模型"）
负责高频的"下一步点哪个元素"选择题，单次决策 ~0.9s。其自测数据（Browserbase v2，
102 题，**注意为厂商自报、自建基准，未参与第三方排行**）：

- 约 78% 的网页操作交给 System 1，仅占整体耗时的 14%、成本的 13%；
- 平均成功率 89%、平均 201s/题、$0.096/题；
- 对比榜首 Claude 组合快 ~1.9 倍、成本 ~1/13。

这套分工与本项目 `browser_task` 的循环**完全同构**，且我们的执行层比它更完备
（见 §2.2），值得把"模式"搬进来而不是搬"实现"进来。

关键事实（已核实 karpo-browser 仓库 README）：

- 它**不绑定**自家 27B Act 模型。System 1 走 OpenRouter 上的通用决策模型
  （`typesafe/jev-1.14`、`google/gemini-decision-1`、`openai/gpt-6-luna-decisions`）
  或任一自托管端点。**无需本地 GPU**。
- 该仓库极新（1 commit、1 star），直接作为依赖风险大；本文只取其架构。

## 2. 现状盘点

### 2.1 现有 browser 循环（每步一次通用 LLM 往返）

`crates/cua-engine-browser/src/agent.rs:473-645` 的 `run_task`：

1. `page_summary()`（`cdp.rs:931`）：innerText 截 3000 字符 + `ax_summary()`
   （`cdp.rs:948`，扁平 `- role: name` 行，上限 120 节点 / 5000 字符，
   **节点身份被丢弃**）；
2. 截图 JPEG（quality 70）base64 + 最近 6 条历史，拼进一个 prompt；
3. **一次** `chat/completions` 调用（`ask()`，`agent.rs:888`；`OpenAiConfig`
   来自 `cua-engine-vision/src/openai.rs`，env：`OPENAI_API_KEY`/`OPENROUTER_API_KEY`、
   `CUA_HUB_OPENAI_BASE_URL`、`CUA_HUB_MODEL`），温度 0，要求回一个 JSON 动作
   （navigate/click/type/press/eval/wait/scroll/wait_for/tab_*/done/fail）；
4. `action.risk()` 分级 → `cua_core::policy::confirm` 门（`agent.rs:586`）；
5. `execute()`（`agent.rs:685`）：selector 走 CSS / `text=`（`FIND_ELEMENT_JS`
   搜索同源 iframe），click 内化 scrollIntoView + 遮挡检测 + 状态读回 verdict；
6. 读回 note 进历史，睡 400ms，进入下一步。

多步任务中，第 3 步的通用模型往返（秒级）是主要耗时；CDP 动作本身与 400ms
settle 与模型无关，省不掉。

### 2.2 我们已有、karpo-browser 没有的东西

- **确定性动作验证**：click/type 回答 `effect=changed|unchanged|unverifiable`
  （元素自身状态读回），不是模型置信度——System 1 的"校准概率"补不了这层，也不
  需要它补；
- **风险门与确认体系**：risk 分级 + `yes`/`allow_high`/approver（dry_run 报告层级）；
- **运行留痕**：steps.jsonl + outcome.json + replay。

因此集成点只有一处：**把第 3 步里"低风险、常规"的动作选择从通用模型挪给决策模型**，
其余全部复用。

## 3. 目标与非目标

目标：

1. `browser_task` 支持 System 1 快路径：常规 click/type 步骤由决策模型从编号元素
   表中选一个，低置信度或非常规动作回落到现有通用模型路径；
2. 全程默认关闭（显式 env/参数开启），风险门、读回 verdict、留痕行为不变；
3. 用自建基准（同一任务集 A/B）回答"值不值"，不引用文章数字。

非目标（V1 明确不做）：

- **不引入 karpo-browser npm 依赖**：会丢掉我们的风险门/读回/replay，且其成熟度
  不足以做核心依赖；M0 仅作参考实现跑对照数据；
- **不改桌面引擎**（`runner.rs`/vision）：Karpo Act 模型是网页域训练的，对 UIA/AT-SPI
  树不迁移；桌面端是否有收益留待浏览器端验证后另立规划；
- **不改 primitive 工具面**：宿主 Agent（ZCode 等）直接驱动 `click`/`window_state` 时
  决策发生在宿主循环，cua-hub 插不进去；
- `orchestrate` 不动。

## 4. 方案设计

### 4.1 编号元素表（M1，`cdp.rs`）

新增 `ax_candidates()`（替代 prompt 里的 `ax_summary()` 用法，后者保留不动）：

- 从 `Accessibility.getFullAXTree` 取节点，保留 `backendDOMNodeId`/frame 信息
  （现实现丢弃了它们，`cdp.rs:948-970`）；
- 过滤：跳过 `ignored`、`generic`/`none`、空 name（同现规则）；优先保留可交互角色
  （link/button/textbox/combobox/checkbox/menuitem/tab/...）；
- 每个候选在**建表时**做一次 selector 唯一性验证：`text=<name>` 唯一 → 直接用；
  重名或取不到 → 由 backendDOMNodeId 生成 CSS 路径兜底（必要时给 `FIND_ELEMENT_JS`
  加第 N 个匹配的支持）。这一步多一次 eval，换来执行期零歧义；
- 上限 `CUA_HUB_BROWSER_SYSTEM1_MAX_CANDIDATES`（默认 60，够小又不截断常规页）。

产出 `Vec<BrowserCandidate { index, role, name, selector }> `，prompt 里渲染为
编号列表。执行期把决策模型选中的 index 映射回 selector，走**现有的** `execute()`
路径——scrollIntoView、遮挡检测、verdict、NOT_FOUND 处理全部原样生效。

### 4.2 SystemOneClient trait（M2，`agent.rs` 或新模块）

```rust
#[async_trait]
pub trait SystemOneClient: Send + Sync {
    /// 从编号候选中选一个动作；返回 (index, action, confidence, usage)。
    async fn decide(&self, ctx: &SystemOneContext) -> Result<SystemOneDecision>;
}
```

- **OpenRouter 实现**（M2 主体）：走通用决策模型。⚠️ 其 wire format 尚未核实
  （karpo-browser README 未给出 schema），M0 先用真实请求钉死格式再写解析；
  概率/置信度字段以实测为准；
- 自托管实现留接口不实现（karpo 自家协议或 vLLM 起的服务）；
- 请求里**不上传截图**（决策模型走文本），payload 显著小于现路径；
- 顺带捕获 response `usage`（现路径丢弃了它），为成本核算留数据。

### 4.3 循环集成与回落规则（M3，`run_task`）

每步的决策顺序（开关关闭时行为与现在逐字节一致）：

```
观察 → 建候选表
  ├─ 表为空、System1 调用失败、或 confidence < 阈值
  │        → 落回现有 ask()（System 2，含截图），日志记 fallback 原因
  └─ 命中 → 映射 selector → 走现有 risk/confirm → execute() → verdict
```

- **System 1 的动作面收窄为**：click（编号元素）、type（编号元素）、press。
  navigate/eval/tab_*/scroll/done/fail 一律由 System 2 出——动作面窄了，
  `action.risk()` 的现有映射继续成立，submit 形态目标照旧 Medium、照旧要 `yes`；
- `done` 判定不做在 System 1（V1 不给它 Yes/No 通道，避免误收尾；评测后再议）；
- 阈值 `CUA_HUB_BROWSER_SYSTEM1_THRESHOLD`（默认 0.85，基准后校准；误点后 System 2 纠错成本高，宁可多回落不可误选）；
- **回落不是降级**：回落步与普通 System 2 步完全同权，历史、留痕、确认门都一样。

### 4.4 配置面

| 开关 | 含义 | 默认 |
|---|---|---|
| `CUA_HUB_BROWSER_SYSTEM1_MODEL` | System 1 模型名（空=关闭） | 关闭 |
| `CUA_HUB_BROWSER_SYSTEM1_BASE_URL` / `_API_KEY` | 不设则沿用现 env | 沿用 |
| `CUA_HUB_BROWSER_SYSTEM1_THRESHOLD` | 回落阈值 | 0.7 |
| `CUA_HUB_BROWSER_SYSTEM1_MAX_CANDIDATES` | 候选上限 | 60 |

CLI：`cua-hub browser` 加 `--system1 <model>`（`main.rs:136` 的 Browser 子命令）；
MCP：`browser_task` 加可选 `system1_model` 参数（`mcp.rs:2777`）。参数优先于 env。

### 4.5 留痕与 dry_run

- steps.jsonl 每行增加 `source: "system1"|"system2"`、`confidence`、
  `system1_model`；既有字段不动，replay/审计不受影响；
- `dry_run` 报告每步"将走哪条路径 + 层级"，与现有 dry_run 语义一致；
- 被确认门拦下的 System 1 步骤与现在被拦的 System 2 步骤行为完全相同
  （停跑而非跳过，`agent.rs:594-602` 的语义保留）。

## 5. 安全不变量（不可妥协）

1. System 1 输出与 System 2 输出过**同一个** `cua_core::policy::confirm` 门；
   不存在"小模型所以免确认"的通道；
2. 默认关闭；开启也只降低**延迟**，不降低确认门槛；
3. 不给 System 1 任何 eval/navigate/paid/credential 形态的动作面；
4. 读回 verdict 判定真伪的权力不交给模型置信度——verdict 仍来自元素状态。

## 6. 里程碑

| 里程碑 | 内容 | 验收标准 |
|---|---|---|
| **M0 侦察**（0.5–1 天） | ① 用真实请求核实 OpenRouter 决策模型的 wire format（含概率字段），结论写回本文档；② 可选：npm 装 karpo-browser 在 2–3 个基准任务上跑一遍，拿一份对照数据 | wire format 已钉死；go/no-go 结论明确 |
| **M1 编号元素表** | `ax_candidates()` + selector 唯一化 + 单测 | 3 个 fixture 页面全部候选可解析，重名走 CSS 兜底；现有测试全绿 |
| **M2 SystemOneClient** | trait + OpenRouter 实现 + env 配置 + usage 捕获 | mock HTTP 单测过（对齐本仓库"不进网也测 body"的风格）；默认关闭经测试确认 |
| **M3 循环集成** | 快路径 + 回落规则 + 留痕 + dry_run + CLI/MCP 参数 | 全量测试绿；dry_run 能报路径；一个真实任务手动冒烟通过 |
| **M4 基准** | 测评集 + A/B 报告（见 §7） | 达到 §7 门槛则建议转正，否则调阈值或停在 opt-in |
| **M5 缓议** | 桌面端探索 / orchestrate / primitive 排序工具 | 另立规划 |

## 7. 评测计划（M4）

- **任务集**：10–15 个真实任务（搜索提取、表单填写、翻页、多标签），存
  `tests/browser_bench/tasks/*.json`；无登录流（凭证不入库）；
- **方法**：同一 System 2 模型，system1 关/开各跑 2 轮（对齐本仓库链式调用测量
  的两轮惯例）；从 steps.jsonl / outcome.json 汇总；
- **指标**：成功率、步数、总耗时、`source` 分布（system1 命中率/回落率）、
  token 用量（M2 起 usage 可得）、估算成本；
- **转正门槛**（三条同时满足）：
  1. 成功率不低于关（差距 ≤1 任务）；
  2. 例行步骤为主的任务总耗时提速 ≥1.3×；
  3. 回落率 <40%（否则快路径不划算）。
- 不达标动作：先调阈值重测一轮；仍不达标则停在 opt-in 并在本文档记录结论。

## 8. 风险与对策

| 风险 | 对策 |
|---|---|
| 通用决策模型没做过网页动作专训（文章 89% 用的是自家 27B Act），网页选步准确率未知 | M0 先拿 karpo-browser 实测对照；M4 门槛把关；不达标就 opt-in 闲置，不影响主路径 |
| OpenRouter 决策模型 wire format 未核实 | M0 用真实请求钉死；trait 隔离，实现可换 |
| 置信度校准未知（ECE 2.3% 是 Karpo 31B 的数字，非通用） | 阈值由自家基准校准，不采文章数字 |
| 页面在建表与执行之间变化，selector 失配 | 建表时唯一性验证 + 现有 NOT_FOUND/读回路径兜底（该步失败进历史，下一步重规划，与今天 selector 失配的处理一致） |
| ax 树 120 节点截断漏掉目标 | 候选上限独立可调；`document_text`/`max_nodes` 经验沿用 |
| 成本核算缺 usage | M2 顺带捕获 response usage，主路径也可受益 |

## 9. 预期与验收口径

- 收益假设：例行步骤从"通用模型秒级往返"降到"决策模型亚秒往返"，多步任务整体
  1.5–3×；CDP 动作 + 400ms settle 是下限，超出即为模型往返压缩量；
- 文章的 89%/201s/$0.096 是**其自建基准的自报数据**，本文档不引用为预期值；
  一切以 §7 自测为准；
- 若 M4 显示无收益，结论同样是产出：文档记录"为什么不适用"，功能保持 opt-in
  不删（开关成本为零）。
