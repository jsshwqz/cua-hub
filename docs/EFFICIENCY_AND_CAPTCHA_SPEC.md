# CUA-Hub 效率优化与验证码闭环工程规格 (RFC)

- **文档状态**：Draft（待开发代理评审并分阶段实施）
- **目标模块**：`cua-core`、`cua-router`、`cua-engine-browser`、`Web Console (:8787)`、MCP Server
- **核心目标**：在不破坏 `cua-hub` 跨平台、模型无关（Agent-Agnostic）定位的前提下，解决长任务上下文膨胀、单步串行延迟过高、以及浏览器高频触发验证码卡死三大痛点。

---

## 1. 架构原则与安全不变量（硬性约束）

任何实现不得违反以下四条红线：

1. **零外部运行时依赖**：新增持久化存储必须静态编译进单文件二进制（如 SQLite `bundled`），不引入独立数据库服务。
2. **安全网闸不可绕过**：批量动作（Action Batching）中的任何子动作仍须经过现有的 `policy::confirm` 三级风险门禁，不得借打包绕过高危拦截。
3. **回读裁决权威性**：所有执行状态仍以底层 `verdict`（`changed / unchanged / unverifiable`）为准，禁止盲信模型预测结果。
4. **向后兼容**：现有 38 个 MCP 工具的入参、出参及默认行为保持不变，新能力以新增工具或环境变量开关方式平滑接入。

---

## 2. 模块一：嵌入式 SQLite 冷热记忆库（解决上下文膨胀）

### 2.1 技术选型

- 在 `cua-core` 中引入 `rusqlite`（开启 `bundled` 特性），默认数据文件路径：`~/.cua-hub/state.db`（可通过 `CUA_HUB_DB_PATH` 覆盖）。
- 逐步将现有零散的 `steps.jsonl` 审计日志收口至 SQLite（保留导出 `steps.jsonl` 的兼容接口以支持 `replay_run`）。

### 2.2 核心表结构设计

```sql
-- 1. 任务运行主表（支撑 list_runs / task_status）
CREATE TABLE IF NOT EXISTS runs (
    run_id          TEXT PRIMARY KEY,
    goal            TEXT NOT NULL,
    engine          TEXT NOT NULL,
    status          TEXT NOT NULL, -- running | paused_human | completed | failed | cancelled
    pause_reason    TEXT,
    created_at      INTEGER NOT NULL,
    updated_at      INTEGER NOT NULL
);

-- 2. 执行步骤明细表（冷数据存储，替代零散 steps.jsonl）
CREATE TABLE IF NOT EXISTS run_steps (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    run_id          TEXT NOT NULL,
    step_index      INTEGER NOT NULL,
    action_json     TEXT NOT NULL,
    verdict         TEXT NOT NULL, -- changed | unchanged | unverifiable
    summary         TEXT NOT NULL, -- 供热上下文读取的精简单行摘要
    screenshot_path TEXT,          -- 仅存本地路径，不存大体积 BLOB
    token_usage     INTEGER DEFAULT 0,
    created_at      INTEGER NOT NULL,
    FOREIGN KEY (run_id) REFERENCES runs(run_id)
);

-- 3. 跨引擎任务黑板（支撑 orchestrate 步骤间变量传递，避免塞满 Prompt）
CREATE TABLE IF NOT EXISTS task_kv (
    run_id          TEXT NOT NULL,
    key             TEXT NOT NULL,
    value_json      TEXT NOT NULL,
    updated_at      INTEGER NOT NULL,
    PRIMARY KEY (run_id, key)
);

-- 4. 高频控件定位缓存（减少重复全树扫描）
CREATE TABLE IF NOT EXISTS element_cache (
    scope_key       TEXT NOT NULL, -- 应用进程名或域名
    target_hash     TEXT NOT NULL,
    target_json     TEXT NOT NULL,
    hit_count       INTEGER DEFAULT 1,
    last_used_at    INTEGER NOT NULL,
    PRIMARY KEY (scope_key, target_hash)
);
```

### 2.3 上下文冷热裁剪策略

- **热上下文（发送给大模型）**：
  - 始终保留：系统提示词 + 任务目标 + 最近 **1~2 步** 的高保真截图或 `window_state(mode=diff)` 差分。
  - 更早的历史步骤：从 `run_steps` 读取 `summary` 字段拼装为紧凑文本列表（如 `[Step 1] 打开设置 (changed)`），**强制剥离历史图片与完整 AX 树**。
- **按需取回**：在 `orchestrate` 模式下，大模型仅在 Prompt 中看到 `task_kv` 的 Key 列表，需要具体值时按需读取，确保 20+ 步长任务的单次请求 Token 数保持近似恒定。

---

## 3. 模块二：单轮多动作批量执行（Action Batching）

### 3.1 新增原语与 MCP 工具：`batch_actions`

解决连续填表、勾选、提交时“每步截一次图、等一次模型”的串行耗时问题。

**输入参数（JSON Schema 概要）：**

```json
{
  "type": "object",
  "required": ["actions"],
  "properties": {
    "actions": {
      "type": "array",
      "maxItems": 10,
      "items": {
        "type": "object",
        "required": ["tool", "args"],
        "properties": {
          "tool": { "type": "string" },
          "args": { "type": "object" }
        }
      }
    },
    "stop_on_error": { "type": "boolean", "default": true },
    "settle_ms": { "type": "integer", "default": 150, "minimum": 50, "maximum": 2000 }
  }
}
```

### 3.2 批处理准入与熔断规则

1. **允许入批的原子动作**：`set_control_text`、`set_element_value`、`type_text`、`invoke_control`、`invoke_element`、`click`、`key`、`scroll`。
2. **强制断批（拒绝打包或作为批尾截断）**：
   - 触发页面重载或跨上下文跳转的动作（如 `navigate`、`launch_app`）。
   - 命中 `Medium/High Risk` 且未预先授权的动作（防止中途卡住阻塞整批）。
3. **中途熔断逻辑**：
   - 每执行完一个子动作，等待 `settle_ms`，执行轻量本地检查（不调大模型、不截全屏）：
     - 目标窗口是否丢失焦点或关闭；
     - `verdict` 是否为 `unchanged`（若配置严格校验）；
     - 浏览器引擎是否命中验证码特征。
   - **一旦第 $k$ 步失败或触发熔断**：立刻中止后续 $k+1 \dots n$ 步，仅在此时捕获一次最新画面/差分，返回结构化中断报告：
     ```json
     {
       "status": "partial_failed",
       "executed_count": 2,
       "failed_at_index": 2,
       "reason": "verdict_unchanged | focus_lost | captcha_detected | risk_blocked",
       "latest_state": { "...": "最新窗口/页面状态快照" }
     }
     ```

---

## 4. 模块三：浏览器持久化、反检测与验证码人工接管

### 4.1 持久化登录态（减少 90% 验证码触发）

- 新增环境变量：`CUA_HUB_BROWSER_PROFILE_DIR`（默认为空，沿用临时目录；配置路径或设 `CUA_HUB_BROWSER_PERSIST=1` 时默认指向 `~/.cua-hub/browser-profile`）。
- 启动 Chromium 时传入 `--user-data-dir=<PROFILE_DIR>`，复用本地 Cookie、LocalStorage 与登录态。
- **并发防冲突**：启动前检测 Profile 目录下的 `SingletonLock`，若已被占用则明确报错提示，不强行破坏用户数据。

### 4.2 CDP 自动化特征抹除（Stealth）

- 启动参数调整：
  - 移除 `--enable-automation`；
  - 追加 `--disable-blink-features=AutomationControlled`。
- 文档初始化注入：创建 CDP Page 后、首次导航前，调用 `Page.addScriptToEvaluateOnNewDocument` 注入：
  ```javascript
  Object.defineProperty(navigator, 'webdriver', { get: () => undefined });
  ```
- **注意**：仅做基础反自动化特征清理，不引入黑产级指纹伪造库，保持代码干净可维护。

### 4.3 验证码检测与人工接管状态机（Human-in-the-Loop）

不试图用大模型硬解复杂滑块/Turnstile，而是复用现有 `Web Console (:8787)` 实现 2 秒人工点选后无缝续跑。

**1. 轻量检测钩子（`cua-engine-browser`）：**

每次页面加载完成或动作执行后，通过 CDP 快速评估 DOM/iframe 特征（耗时 < 20ms）：

- iframe `src` 或域名匹配：`challenges.cloudflare.com`、`google.com/recaptcha`、`hcaptcha.com`、`geetest`、`captcha`；
- 页面标题或正文命中典型拦截页特征（如 `Just a moment...`、`Verify you are human`、`安全验证`）。

**2. 状态流转：**

```text
[Running] ──(命中验证码钩子)──► [PausedForHuman]
                                      │
          ┌───────────────────────────┴───────────────────────────┐
          ▼                                                       ▼
  1. SQLite 更新 runs.status = 'paused_human'            2. MCP 侧返回挂起状态 /
     Web Console (:8787) 弹出高亮横幅与实时画面             触发 Elicitation 提示
          │                                                       │
          └───────────────────────────┬───────────────────────────┘
                                      ▼
                    [人类在 Web Console 或本地浏览器点击完成]
                                      │
                         (点击 Console "继续任务" 按钮 /
                          调用 resume_task API)
                                      ▼
                      [复检验证码特征已消失 -> 恢复 Running]
```

- **新增控制接口**：
  - Web Console HTTP API：`POST /api/runs/{run_id}/resume`、`POST /api/runs/{run_id}/cancel`。
  - MCP 工具（可选补充）：`resume_task(run_id)`，允许上层 Agent 在用户确认后远程唤醒挂起任务。
- **超时保护**：挂起默认等待 `300s`（可通过 `CUA_HUB_HUMAN_TIMEOUT_SECS` 配置），超时未处理则自动标记 `failed` 并释放资源，避免僵尸进程。

---

## 5. 新增环境变量汇总

| 环境变量 | 默认值 | 说明 |
| :--- | :--- | :--- |
| `CUA_HUB_DB_PATH` | `~/.cua-hub/state.db` | SQLite 状态与记忆库路径 |
| `CUA_HUB_CONTEXT_RECENT_IMAGES` | `2` | 热上下文中最多保留的最近截图步数 |
| `CUA_HUB_BROWSER_PROFILE_DIR` | 空（临时隔离） | 持久化浏览器 User-Data-Dir 路径 |
| `CUA_HUB_BROWSER_STEALTH` | `1` | 是否启用基础 CDP 反自动化检测特征清理 |
| `CUA_HUB_HUMAN_TIMEOUT_SECS` | `300` | 验证码挂起等待人工接管的超时秒数 |

---

## 6. 分阶段实施计划与验收标准

请开发代理按以下顺序逐个里程碑交付，每个里程碑完成后需附带单元测试或可复现验证记录：

- **M1：SQLite 记忆库与上下文裁剪**
  - **交付物**：`cua-core` 集成 `rusqlite (bundled)`，落表 `runs / run_steps / task_kv / element_cache`，接入热上下文裁剪。
  - **验收标准**：连续跑一个 15 步任务，第 15 步发给大模型的输入 Token 较第 3 步增长不超过 30%；`list_runs` 可直接从 SQLite 查询历史。
- **M2：批量动作（`batch_actions`）**
  - **交付物**：`cua-core` 批处理执行器 + 中途熔断逻辑 + MCP 工具注册。
  - **验收标准**：在测试页连续填写 5 个输入框并点击提交，单轮 `batch_actions` 耗时较 5 次串行调用提速 $\ge 3\times$；故意传入第 3 步不存在的控件，系统须在第 3 步精准中断并返回 `executed_count: 2`。
- **M3：浏览器持久化、Stealth 与验证码接管闭环**
  - **交付物**：`cua-engine-browser` Profile 持久化、CDP 特征清理、验证码检测钩子，以及 `Web Console (:8787)` 挂起提醒与恢复按钮。
  - **验收标准**：
    1. 重启 `cua-hub` 后访问已登录站点，无需重新登录；
    2. 在 `bot.sannysoft.com` 等基础检测页，`navigator.webdriver` 显示为 `undefined` / 通过；
    3. 触发测试验证码页时，任务自动进入 `paused_human` 并在 Web Console 提示，人工点击通过并点“继续”后任务无缝跑完。
