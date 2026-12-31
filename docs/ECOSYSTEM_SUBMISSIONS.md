# cua-hub 生态市场发布与提交清单（v0.4.7）
> 版本说明：仓库与 GitHub Releases 当前版本为 `0.4.7`；下表中 `0.4.1` 为 npm 与 Official MCP Registry 当前已在线发布的真实最新版本（本版本暂未同步发布至 npm / Registry，待维护者手动触发 `publish-npm.yml`）。


本文档汇总 `cua-hub` 在各大国内外 MCP 与 Agent Skills 生态市场的已生效注册状态及网页端一键填报清单。

---

## 1. 已自动化生效渠道（CI / OIDC / npm 持续同步）

| 渠道 | 包名 / 标识 | 最新版本 | 安装或核验方式 |
| :--- | :--- | :--- | :--- |
| **Official MCP Registry** | `io.github.jsshwqz/cua-hub` | `0.4.1` | `curl -fsSL "https://registry.modelcontextprotocol.io/v0/servers?search=io.github.jsshwqz/cua-hub"` |
| **npmjs.org (MCP Launcher)** | `cua-hub` | `0.4.1` | `npx -y cua-hub@latest serve --tools super` |
| **npmjs.org (DSH Plugin)** | `dsh-plugin-cua-hub` | `0.4.1` | `npm view dsh-plugin-cua-hub version` |
| **Claude Code Plugin / Skills** | `jsshwqz/cua-hub` | `0.4.7` | `/plugin marketplace add jsshwqz/cua-hub` 或 `npx skills add jsshwqz/cua-hub` |
| **Agent Plugins 1.1.0 清单** | `plugin.json` / `mcp.json` | `0.4.7` | `node scripts/validate-a7s-manifests.mjs` |
| **Glama MCP Directory** | `jsshwqz/cua-hub` | 自动同步 | `https://glama.ai/mcp/servers/jsshwqz/cua-hub` |
| **mcp.so (`chatmcp/mcpso`)** | `io.github.jsshwqz/cua-hub` | 已提交 Issue | 见 `https://github.com/chatmcp/mcpso/issues` |

---

## 2. ModelScope 魔搭社区 MCP 广场提交清单（`https://modelscope.cn/mcp`）

> **注意**：`cua-hub` 需要直接操控用户本机桌面（Windows UIA / Linux AT-SPI2）与本机 Chromium 浏览器，在魔搭 MCP 广场创建时请选择 **「本地 / 仅分发展示（Local Stdio MCP）」**，**切勿勾选纯云端无桌面函数计算托管**。

### 填报字段（可直接复制）

- **MCP 服务名称（中文）**：`cua-hub 原生多引擎桌面与浏览器操控中枢`
- **英文标识 / Server ID**：`cua-hub`（Official Registry ID：`io.github.jsshwqz/cua-hub`）
- **源码仓库地址**：`https://github.com/jsshwqz/cua-hub`
- **开源许可证**：`MIT`
- **分类（Categories）**：`浏览器自动化 (Browser Automation)` / `开发者工具 (Developer Tools)` / `系统与桌面操控 (OS & Desktop Automation)`
- **标签（Tags）**：`computer-use`, `mcp`, `browser`, `cdp`, `uia`, `at-spi2`, `rpa`, `hitl`, `rust`
- **一句话简介（<= 100 字）**：
  > 纯原生 Rust 构建的 AI Agent 计算机操控操作系统：融合 8 工具高密度 Super MCP、1-30 步声明式 `run_flow`（带零 Token 本地自愈）、人类演示录制微技能、4 模式 CDP 浏览器与人机切权护栏。

- **标准客户端配置 JSON（推荐 `--tools super` 极速省 Token 模式）**：
  ```json
  {
    "mcpServers": {
      "cua-hub": {
        "command": "npx",
        "args": [
          "-y",
          "cua-hub@latest",
          "serve",
          "--tools",
          "super"
        ]
      }
    }
  }
  ```

- **备选配置 JSON（传统平铺 18 核心工具 `--tools core`）**：
  ```json
  {
    "mcpServers": {
      "cua-hub": {
        "command": "npx",
        "args": [
          "-y",
          "cua-hub@latest",
          "serve",
          "--tools",
          "core"
        ]
      }
    }
  }
  ```

- **可选环境变量说明**：
  | 变量名 | 是否必填 | 默认值 | 用途说明 |
  | :--- | :--- | :--- | :--- |
  | `CUA_HUB_TOOLS` | 否 | `all` | 工具暴露档位：`super`（8 常驻门面 + 词频自适应原子池，Schema 预算默认 ≤24,000 字符）、`core`（18 工具）、`all`（60 工具） |
  | `CUA_HUB_CONTROL_POLICY` | 否 | `auto_yield` | 人机鼠标控制权策略：`manual`（人工锁死防抢）、`auto_yield`、`unrestricted` |
  | `CUA_HUB_POINTER_MOTION` | 否 | `smooth` | 鼠标轨迹模式：`smooth`（教学弧线+光环）或 `instant`（瞬移） |
  | `OPENAI_API_KEY` / `ANTHROPIC_API_KEY` | 否 | 空 | 仅在调用内置 `run_task` / `browser_task` 子循环时需要；宿主 Agent 直驱 `sense`/`run_flow`/`browser` 无需配置任何 Key |

---

## 3. 腾讯 SkillHub / ClawHub 提交清单（AgentSkills `SKILL.md` 规范）

本仓库根目录已按标准 AgentSkills 目录规范内置 `skills/cua-hub/SKILL.md`（含完整 YAML Frontmatter：`name`、`description`、`version: "0.4.7"`、`author`、`license`、`compatibility`）。

### 核对项清单

- [x] 独立技能目录：`skills/cua-hub/SKILL.md`（无外部碎文件依赖，单文件自包含）
- [x] YAML Frontmatter 合规：含 `name: cua-hub`、`description`、`version: "0.4.7"`、`author: jsshwqz`、`license: MIT`
- [x] 覆盖 OpenClaw / Claude Code / Antigravity / Cursor / Codex 通用触发描述与 4 大场景 JSON 范例（含工业 CAD/PLC 软件、已登录浏览器 `cdp_attach` 提取、多标签并发抽取、HITL 验证墙安全交接）
- [x] 安全声明完备：严禁绕过 CAPTCHA/2FA/支付墙、严禁明文传口令（强制 `secret_env`）、严禁触碰 `FORBIDDEN_APPS` 密码库

### 提交方式一：通过 `skillhub` / `clawhub` CLI 一键发布

```bash
# 1. 登录腾讯 SkillHub / ClawHub 账号
skillhub login

# 2. 在仓库根目录直接发布 skills/cua-hub 目录
skillhub skill publish ./skills/cua-hub
```

### 提交方式二：网页端 GitHub 导入或 Zip 上传

1. **关联 GitHub 仓库导入**：填入仓库 `https://github.com/jsshwqz/cua-hub`，技能子目录指定 `skills/cua-hub`。
2. **或生成标准 Zip 包手动上传**：
   ```bash
   (cd skills && zip -r ../cua-hub-skill-0.4.7.zip cua-hub/)
   ```
3. **用户侧安装验证命令**：
   ```bash
   skillhub install cua-hub
   # 或通用生态命令：
   npx skills add jsshwqz/cua-hub
   ```
