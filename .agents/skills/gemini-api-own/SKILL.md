---
name: gemini-api-own
description: Write code that calls the Gemini API or integrate Gemini into cua-hub / InnoForge (Rust/REST focus). Use for Gemini/哈吉米 API integration, multi-turn chat, function calling, structured output, vision/image input, image generation, transcription, TTS, embeddings/RAG, Decisions API, and managed/deep-research agents. Verify current models and SDK from official docs at task time; do not hardcode volatile model whitelists.
---

# Gemini API（自有精简技能）

写调用 Gemini API 的代码、或把 Gemini 接进 cua-hub / InnoForge 时用这一份。
2026-12-29 自建，起因是核实谷歌开源 gemini-skills 一文后决定不装六个包、
只留自己用得上的。原则：**知识用文字，调用用 Rust；易变的东西不写死。**

## 第一条：先查现行文档，再写代码

模型名、SDK 包名与版本、接口形态改得快，凭记忆写必过期。开工前先核对
官方文档现行说法（ai.google.dev 的 Gemini API 文档与模型列表），把查到的
模型 ID、SDK 版本、接口入口写进本次任务记录，并注明查证日期。
本技能故意不列模型清单——清单写在这里，三个月后就是错的。

- 新代码优先用官方现行推荐的接口形态；老接口只在维护存量代码时用，
  并在交付时说明迁移代价。
- 用户明确指定某个模型时按用户指定的写；若该模型已下线或改名，
  明说并给出替代，不要悄悄换掉。

## 现行接口硬约束（2026-12-29 核实）

核实来源：`google-gemini/gemini-skills` 上游提交 `f4f25e3`（2026-12-18，Apache-2.0，规则自行改写），
并通过在线检索核对了 `ai.google.dev` 官方库说明、Interactions 默认化说明与密钥文档。
查证当日当前云主机直连 `aistudio.google.com` 返回 503，具体参数细节在写代码前仍须按第一节在线复核。
找文档入口优先查官方总索引 `https://aistudio.google.com/llms.txt`。

- **现行主力接口是 Interactions API**：2026 年 6 月起已成官方默认接口。REST 为
  `POST /v1/interactions`（beta 功能走 `POST /v1beta/interactions`）；老接口
  `POST /v1beta/models/{model}:generateContent` 只在维护存量代码时用，并说明迁移代价。
- **多轮与留存绑定**：Interactions 默认 `store=True`（付费层留存 55 天、免费层 1 天）。
  用 `previous_interaction_id` 串服务端历史必须保持 `store=True`；设 `store=False` 会同时
  禁用 `previous_interaction_id` 和 `background=True`。
- **`v1` 与 `v1beta` 路由 404 坑**：官方 SDK >= 3.0.0 默认走稳定 `v1`，但语音 `speechConfig`、
  音频转写、音乐、Decisions API、Managed Agents 等只在 `v1beta` 开放；漏指定 `v1beta` 会报
  HTTP 404 或 400 `Unknown name 'speechConfig'`（SDK 可用 `GOOGLE_GENAI_API_VERSION=beta`
  或初始化参数开启）。Rust 走 REST 时把 API 版本放配置，按端点要求选路径，别全局写死一个版本。
- **废弃黑名单（黑名单耐过期，白名单不写死）**：维护新代码禁用旧模型族 `gemini-2.5-*`、
  `gemini-2.0-*`、`gemini-1.5-*`，旧嵌入模型 `text-embedding-004`、`embedding-001`，
  及旧 SDK `google-generativeai`、`@google/generative-ai`。用户点名旧模型仍按前文处理：
  明说已废弃、给现行替代，不悄悄换掉。
- **返回结构是 `steps` 数组**（不是 `candidates[].content.parts`）：常见步骤类型有
  `user_input`、`model_output`、`thought`（思考签名在 `thought.signature` 字段）、
  `function_call`（`id`/`name`/`arguments`）、`function_result`（回填传 `call_id`/`name`/`result`）。
  最终文本取末尾连续 `model_output` 步骤的 text 拼接。结构化输出参数为顶层 `response_format`，
  具体 schema 格式查当次在线文档。
- **流式 SSE 事件**：`interaction.created` → 多组 `step.start` / `step.delta` / `step.stop` →
  `interaction.completed`（用量在 `event.interaction.usage`）。delta 类型含 `text` 与
  `thought_signature`（同样原样累积回传）。Rust 反序列化遇到未知 step/event/delta 类型应容错跳过，
  不要因新增字段直接解析失败中断流。

## 分能力入口与必避坑（覆盖常规 API 全家桶，写前抓对应 `.md` 页）

- **嵌入向量与 RAG**（查 `embeddings.md`、`file-search.md`）：
  新多模态索引用 `gemini-embedding-2`（文本/图/音/视频/文档同一空间），纯文本老索引用
  `gemini-embedding-001`。默认 3072 维，常用 768/1536/3072（参数 `output_dimensionality` /
  `outputDimensionality`）；索引库必须同时存模型 ID 和维度，严禁混存不同空间向量。
  `gemini-embedding-2` 文本检索把任务写进文本前缀（如 `task: question answering | query: ...`
  对 `title: ... | text: ...`），不发 `task_type`；`gemini-embedding-001` 才用 `task_type`
  （`RETRIEVAL_DOCUMENT` 对 `RETRIEVAL_QUERY`）。`gemini-embedding-2` 接口直接请求出的向量已归一化，
  手动截断后或 `gemini-embedding-001` 低于 3072 维时必须自行 L2 归一化。
  **批量暗坑**：`gemini-embedding-2` 会把一次传入的多条输入聚合成**一条**向量，不能传一组 chunk
  就按返回数组下标一一对应——分块逐个嵌入（限并发或走 Batch API），保证幂等与 ID 对应。
  用托管 File Search 时，引用在 `model_output` 的 `file_citation` 注释中，且用
  `previous_interaction_id` 追问时每轮都要重传 File Search 工具、库名和过滤条件。
  语料小且稳定就直接放上下文，别为了 RAG 而 RAG。
- **图像生成/编辑（Nano Banana 系）**（查 `image-generation.md`）：付费层能力。图片字节在
  `output_image.data`（base64）与 `mime_type`。基础尺寸可走 `v1`，但透明背景 `background`、
  `mime_type` 指定 `image/png`、`8K`、放大/分层 SVG `image_config.task`、硬蒙版 `annotations`
  必须 `v1beta`（SDK >= 3.8.0）。按官方要求图像生成省略 `max_output_tokens`（写前在线复核）。
- **语音转写（查 `transcribe.md`）**：仅 `v1beta`。1–8 小时长音频用 `background=True` 后轮询
  交互状态，别同步干等 HTTP 超时；只有开启说话人分离（限 ≤15 分钟）才切成 15 分钟段。
  字时间戳 `start_index`/`end_index` 是 **UTF-8 字节偏移**，切中文文本先按字节切再转字符串。
  裸 PCM `audio/l16` 必须带 `;rate=<Hz>`；无头 `alaw`/`mulaw` 直接 400，先包 WAV。
  `smart` 语音编辑 `source_text` 与字时间戳/说话人分离互斥。
- **语音合成 TTS（查 `speech-generation.md`）**：`speechConfig` 必须 `v1beta`。音频字节在
  `output_audio`。非流式默认返回 WAV，流式分片常见裸 `audio/l16`（需按采样率自行封 WAV 头）；
  当前模型 ID 与多说话人参数以在线模型页为准。
- **校准决策 Decisions API（查 `decisions-api.md`）**：是/否概率、单选、量表评分用
  `gemini-decision-2`（REST `POST /v1beta/decisions`），0 输出 token，直接返回校准概率与
  `confidence`，别再用提示词让模型猜 JSON 布尔值替代校准判断。老版升级若写死 `[0.01, 0.99]`
  概率区间断言，注意新版满量程是 `[0, 1]`，阈值需重校。
- **托管 Agent（含 Antigravity Agent）与 Deep Research**（查 `managed-agents-quickstart.md`、
  `agents.md`、`deep-research.md`）：全部仅 `v1beta`。托管 Agent 需 `environment="remote"`
  （或环境 ID/配置）配沙箱；Deep Research 需 `background=True` 并轮询交互 ID 到
  `completed`/`failed`/`cancelled`，轮询间隔 ≥5–10 秒且设总超时上限，遇到 `requires_action`、
  `incomplete` 按文档处理。Preview Agent ID 带日期后缀、极易变，禁止抄旧教程里的死字符串，
  开工从 `agents.md` 查现行 ID。

## 不默认内嵌的专项（保留边界，但给了现成资料入口，立项时不瞎写）

实时音视频、生成式视频、3D 世界与音乐仍不在默认代码生成范围；用户明确立项要用时，**先把上游
对应专项 `SKILL.md` 拉下来通读 + 在线核对文档**，再给方案：

| 专项 | 上游专项技能路径（google-gemini/gemini-skills 仓内） | 核心在线文档 | 费用/安全第一眼提醒 |
|---|---|---|---|
| 实时音视频 Live | `skills/gemini-live-api-dev/` | `https://aistudio.google.com/docs/live-api.md` | 前端只发临时令牌（ephemeral token），绝不下发长期 API Key |
| 视频生成 Omni | `skills/gemini-omni-flash-api/` | `https://aistudio.google.com/docs/omni.md` | 长耗时任务，严格设超时与预算上限 |
| 3D 交互世界 Genie | `skills/genie-4-live-world/` | `https://aistudio.google.com/docs/genie.md` | 会话结束显式调用 `complete()` 停止计费，禁止只断开连接就不管 |
| 音乐生成 Lyria | `gemini-api-dev` 内 Lyria 段 | `https://aistudio.google.com/docs/music-generation.md` | 参考音频仅接受纯器乐，带人声/哼唱上传会报 `PROHIBITED_CONTENT` |

## Rust 落地补充（与下文 cua-hub 段一起执行）

- **无官方 Rust SDK**：2026-12-29 核官方库页（`ai.google.dev/gemini-api/docs/libraries`），
  官方 SDK 仅 Python（`google-genai`）、JS/TS（`@google/genai`）、Go（`google.golang.org/genai`）、
  Java。第三方 Rust crate 要先核实底层走的是 Interactions `steps` 还是老 `generateContent`
  （例如有的热门 crate 仍主打已废弃的 2.5 接口），未验证前优先用项目现有 `reqwest` + `serde`
  自写薄 REST 客户端，不随便引入重型依赖。
- **密钥传递方式**：环境变量名优先用官方标准的 `GEMINI_API_KEY` 或 `GOOGLE_API_KEY`；
  REST 调用优先放请求头 `x-goog-api-key`（写前按在线 API key 文档确认），避免把 `?key=`
  拼进 URL 导致密钥进代理/网关日志。
- **结构化输出本地校验**：Rust 侧定义 `serde` 强类型结构体反序列化当第一道校验，失败不进库、
  不执行后续动作，走有限次数修复或明确中文报错。
- **HTTP 错误分类映射**：400=参数/版本路径/字段名错（先查是否该走 `v1beta`）；401/403=密钥无效、
  权限不足或需付费层；404=模型 ID 错、模型下线或 `v1`/`v1beta` 端点错配；429=限流/配额超限；
  5xx=服务端临时故障。仅 429 与 5xx 做带抖动指数退避且次数封顶的重试；内容拦截单独识别并如实告知用户。

## 常用机器可读文档入口（比翻网页 HTML 准）

概览 `https://aistudio.google.com/docs/interactions-overview.md`、
思考签名 `https://aistudio.google.com/docs/thought-signatures.md`、
函数调用 `https://aistudio.google.com/docs/function-calling.md`、
结构化输出 `https://aistudio.google.com/docs/structured-output.md`、
文本 `https://aistudio.google.com/docs/text-generation.md`、
流式 `https://aistudio.google.com/docs/streaming.md`、
迁移对照 `https://aistudio.google.com/docs/migrate-to-interactions.md`、
最新模型 `https://aistudio.google.com/docs/latest-model.md`、
模型列表网页 `https://ai.google.dev/models`、
官方文档总索引 `https://aistudio.google.com/llms.txt`、
OpenAPI `https://aistudio.google.com/api-reference/interactions.openapi.json`。

## 选模型按活选，不按名气选

- 日常对话、分类、抽取、批量处理：选快而便宜的档。
- 复杂推理、长代码审查、多文件分析：选强档，并说明贵在哪。
- 视觉理解（截图、照片）：确认所选模型支持图像输入再写代码。
- 嵌入向量 / RAG：单独确认嵌入模型与维度，别和对话模型混用。
- 实时音视频、视频生成、3D 世界生成：本技能不覆盖，真要用时单独立项评估，
  不要顺手塞进现有工具集。

## 密钥与费用

- API 密钥只走环境变量或安全存储，绝不写进代码、仓库、聊天和日志。
- Google AI Pro / Ultra 订阅不等于 API 额度；API 调用单独计费，
  上线前先确认计费方式、免费层限额和超额行为。
- 给调用加费用熔断：单次 token 上限、每日预算、超时与重试次数封顶。
  重试只对可重试错误（限流、服务端错误）做，带退避，不无限重试。

## 写调用代码的固定检查单

1. 多轮对话：历史怎么传、服务端状态还是客户端拼历史，按现行文档确认；
   系统指令、工具定义等参数若是每轮作用域，每轮都要重传，别假设服务端记住。
2. 思考签名一类不透明字段：原样保存、原样回传，不解析、不丢弃、不改写。
3. 函数调用：自己写执行循环——模型出调用意图，本地校验参数后执行，
   结果回填再继续；工具参数按不可信输入处理，执行前过权限检查。
4. 结构化输出：用 schema 约束并在本地再校验一遍，校验不过走修复或报错，
   不要直接把模型输出当可信数据入库。
5. 流式输出：处理中断、半截 JSON 和取消；落盘/入库等副作用等完整结果再做。
6. 文件与多模态输入：确认大小、格式、保留时长与隐私口径，
   私人文件不上云，除非用户明确同意。
7. 错误处理：区分参数错误、限流、配额、模型不存在、内容拦截，
   分别给出可读的中文报错，不把原始堆栈甩给用户。

## 接进 cua-hub 时（Rust 层）

- 做成一个可发现的工具入口，子能力靠 discover 暴露，不新增一堆常驻工具，
  守工具预算（一进一出）。
- 模型名、接口版本、超时、预算放配置文件，不写死在代码里；
  谷歌改版时改配置，不重新编译。
- 与现有模型线（如商汤）并排，统一请求/响应结构，方便多模型对照与审查；
  审查用干净上下文，不让模型自证。
- 先写 mock 测试和录制的响应夹具，再接真密钥联调；
  联调结果报实测数字，不报“应该能用”。

## 更新维护

- 每次真用之前顺手核对一次官方模型列表与 SDK 版本，过期就改本文件并记日期。
- 发现官方技能包有值得借鉴的新做法时，只记观察、自己改写，不整包搬运。
- 本文件只保留我们真用到的；用不上的能力不预先写进来。
