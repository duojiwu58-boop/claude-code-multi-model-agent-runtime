# 原生供应商配置

在 `%USERPROFILE%\.claude\bridge-providers` 下为每个供应商创建一个 JSON 文件。可使用 `CLAUDE_BRIDGE_PROVIDERS_DIR` 指定其他目录。扩展名为 `.example.json` 的文件属于示例，启用时改为普通 `.json`。管理器支持重载、选择与测试；测试会向所选文件对应的上游发送一个真实的小请求。

启动时，单个原生配置无效（包括 JSON 错误、缺少 `model` 或密钥环境变量缺失）会记录警告并跳过，其余配置仍可使用。**安全保护**：原生 `bridge-providers` 配置始终优先于自动导入的历史 `settings - *.json` 配置，无论原生配置处于有效、损坏、已禁用（`enabled: false`）、缺少字段或跳过状态，都不会被同名历史配置静默接管；同时 `bridge-state.json` 记录 `active_profile_source`（`native`/`legacy`，不保存任何 API Key 或凭证），防止原原生配置删除后被同名历史配置接管。如果先前已选定的活动供应商配置加载失败、被禁用、来源冲突、被删除或状态文件损坏/不可读，桥接器**严禁自动回退到其他供应商**，也不会覆盖原先保存的 `active_profile`；此时 `/v1/messages` 等业务请求返回 HTTP 503，`/health`（最小化错误码 `routing_issue_code`）与 `/admin/status` 报告原因，模型中心会提示告警并要求用户手动重新选择可用配置。管理接口重载仍严格校验所有原生配置，失败时保留当前有效路由。

| 字段 | 用途 |
| --- | --- |
| `protocol` | `gemini`、`openai` 或 `anthropic`。已有 `gemini-interactions`、`openai-chat`、`openai-responses`、`responses`、`messages` 等同协议别名可继续使用。省略时按 OpenAI 处理。 |
| `base_url` | Gemini 可填 `https://generativelanguage.googleapis.com/v1beta`，入站路径决定实际 API 版本。OpenAI 填 SDK 的基地址，如 `https://api.openai.com/v1`。Anthropic 可填 `https://api.anthropic.com`。可保留供应商路径前缀。 |
| `endpoint` | 可选，为该配置指定完整的主创建端点。Chat、Responses、Messages、Interactions 的子资源可沿用覆盖路径，其他资源按 `base_url` 定位。 |
| `model`、`name` | `model` 用于管理器显示、连通性测试和下述 Messages 路由，`name` 可选。其他原生请求使用客户端提交的模型。 |
| `identity`、`identity_override` | `identity` 指定 Messages 系统提示中的模型身份（不影响实际发往上游的 `model` 字段）。设 `identity_override: true` 可使用配置的 `model` 作为默认身份；设 `false` 只关闭身份提示，保留模型路由。模型中心提供三态「身份覆盖」管理（`继承配置文件` / `强制开启` / `强制关闭`），运行时覆盖按规范文件名保存在 `bridge-state.json`，不修改用户原配置文件；选择「继承配置文件」会清除运行时覆盖并恢复 JSON 文件配置。 |
| `reasoning_effort` | 可选的配置文件初始推理档位（支持 DeepSeek、Gemini 锁定以及 OpenAI 初始默认档位）。在模型中心修改后以界面选择为准；选择「模型默认（`default`）」会清除静态覆盖，发往 OpenAI 时省略 `reasoning.effort` / `reasoning_effort` 而非发送字符串 `"default"`。 |
| `reasoning_context` | 仅适用于支持该能力的 OpenAI Responses 模型（如 `gpt-6.3-astra`、`gpt-6.2`）：可选 `auto`、`current_turn`、`all_turns`；未设置时省略并交由上游默认处理。 |
| `context_window` | 可选的上下文窗口覆盖值（token）。OpenAI 适配链路在最终请求（含续接历史与更新项）组装完成后，结合模型上下文窗口、最大输入上限与最大输出上限（如 `gpt-6.3-astra` 默认 1,050,000 上下文 / 922,000 最大输入 / 128,000 最大输出 / 272,000 长上下文计费门槛）共同约束自动扩展与诊断告警。 |
| `expand_reasoning_budget`、`reasoning_budget_min_tokens`、`reasoning_budget_cap` | 默认关闭（`expand_reasoning_budget: false`），严格尊重客户端 `max_tokens`（仅超出模型最大输出上限时钳位）。**费用提示**：显式设为 `true` 时，仅对 `requested_max_tokens >= reasoning_budget_min_tokens`（默认 `2048`）的请求按推理档位追加余量（小辅助请求不放大），且受 `reasoning_budget_cap`（仅限制自动扩展，不压低客户端原始申请值）、模型最大输出与最终请求剩余上下文/最大输入上限约束。 |
| `system_update_max_bytes`、`system_update_max_count` | 可选的 OpenAI Responses 多轮动态 `system` 累计保护阈值（默认 `524288` 字节 / `16` 次）。当非空 `system` 反复变更导致累计追加 `developer` 覆盖体积、次数、缓存条目或上下文压力超限时，自动以当前完整可见历史与最新 `system` 开启新续接段（记录 `reset-system-bloat` / `reset-system-context-pressure`），不丢弃可见历史也不伪造加密 reasoning。 |
| `response_timeout_secs` | 可选的 OpenAI 响应头及流空闲超时秒数（范围 30–7200 秒）。默认 1200 秒（20 分钟）；`gpt-6.3-astra` 在 `xhigh` / `max` 档位下默认放宽至 1800 秒（30 分钟）。 |
| `api_key`、`api_key_env` | 指定供应商密钥或服务进程可读取的环境变量。官方 Gemini 可设 `bridge_managed_credentials: true`，使用安装器保存的密钥。 |
| `auth_scheme` | OpenAI 默认 Bearer，Anthropic 默认 `x-api-key`，Gemini 默认 `x-goog-api-key`。可为支持 Bearer 的网关设 `bearer`，OpenAI 网关也可显式设 `x-api-key`。 |
| `proxy`、`enabled` | 可选的供应商代理地址；设置 `enabled: false` 可禁用该配置。 |

```json
{
  "name": "OpenAI",
  "protocol": "openai",
  "model": "<UPSTREAM_MODEL_ID>",
  "base_url": "https://api.openai.com/v1",
  "api_key_env": "OPENAI_API_KEY"
}
```

## 客户端与迁移

- 选择 Anthropic 协议的 DeepSeek 配置（模型名以 `deepseek-` 开头或主机为 `api.deepseek.com`），或为 Anthropic 配置填写 `identity` 或启用 `identity_override` 时，`POST /v1/messages` 和 `POST /v1/messages/count_tokens` 使用配置的 `model`。请求应为不超过 64 MiB 的未压缩 JSON。图片、工具结果和消息历史原样转发。其他 Anthropic 配置默认直通。
- 在模型中心选中 Anthropic 协议的 DeepSeek 配置后，可用「DeepSeek 推理档位」选择模型默认（`default`）、关闭思考（`none`）、低（`low`）、高（`high`）或最高（`max`）。选择按配置文件名保存，下一次生成请求（含新会话）和管理器连通性测试即刻生效。配置文件顶层的 `reasoning_effort` 作为未在模型中心覆盖时的初始默认档位，不锁定界面切换；选定非默认档位时，桥接器会在 `POST /v1/messages` 中写入 `thinking` 与 `output_config.effort`（`none` 关闭思考并移除 `output_config.effort`；`default` 不覆盖客户端请求）。
- 上述路由默认在系统提示中标明当前模型，并纠正 Claude Code 自带的身份声明。Gemini 和 OpenAI 的 Messages 适配也支持显式配置身份。客户端界面仍可能显示 Claude 的模型选择。
- 选中 `gemini` 或 `gemini-interactions` 配置时，下拉框显示「Gemini 推理档位」。Neon 和 Hydrogen 支持低、中、高、极高，Carbon、Argon 和支持分档的 Flash 模型提供低、中、高。选择默认（管理接口值 `default`）会清除已保存的覆盖，恢复跟随请求的 `thinking` / `output_config.effort`；未指定时使用配置的 `default_reasoning_effort`，Gemini 4 再按模型回退（Neon/Hydrogen 为高，Carbon/Argon 为中）。桥接器沿用原有的 `gemini_thinking_level`，多个 Gemini 配置共享此选择；配置顶层的 `reasoning_effort` 可锁定该配置。Claude Code 的下一次生成会在 `generation_config.thinking_level` 中使用相应档位。
- 在模型中心选中 OpenAI 配置后，「OpenAI 推理档位」根据模型能力和传输协议动态提供选项：
  - **`gpt-6.3-astra`（Responses）**：模型默认（`default`）、低（`low`）、中（`medium`）、高（`high`）、极高（`xhigh`）、**最高（`max`）**。
  - **`gpt-6.3-astra`（Chat Completions）**：最高至 `xhigh`（官方 Chat Completions 对 `max` 可能返回 `400 unsupported_value`）。
  - **`gpt-6.2` / `gpt-5` / 通用 OpenAI 兼容模型**：`default`、`low`、`medium`、`high`、`xhigh`（不会无条件发送 `max`）。
  - **`o1` / `o3` / `o4` 系列**：`default`、`low`、`medium`、`high`。
  - **优先级**：模型中心/管理接口保存值 > 配置文件静态 `reasoning_effort` > 上游模型默认（选择 `default` 时省略参数，不发送字符串 `"default"`）。切换为不支持旧档位的模型或传输协议时，重启/重载会自动忽略不兼容旧档位。不同 OpenAI 配置文件的档位相互隔离，且与 Gemini 档位校验完全解耦。Responses 使用 `reasoning.effort`，Chat Completions 使用 `reasoning_effort`。原生 OpenAI `/v1/responses` 与 `/v1/chat/completions` 透传请求始终保留调用方自带的推理参数。
- **模型身份与客户端身份**：开启 `identity_override` 或配置 `identity` 时，桥接器在系统提示中区分「Claude Code 是客户端，实际提供回答的上游模型是当前路由模型」，仅精确重写系统提示及历史 `role: system` 行首已知的客户端身份声明（含带或不带 `Claude` 前缀的 `You are powered by the model named Opus 5.5.`、`The exact model ID is claude-…` 以及制表符/换行分隔边界），不会修改用户消息、历史 assistant 回复、引用文本、代码片段、工具参数/输出或业务指令。
- **Structured Outputs（结构化输出）**：支持将 Anthropic `output_config.format`（或旧字段 `output_format`，`type: "json_schema"`）无损映射为 Responses `text.format` 与 Chat Completions `response_format`，并保留在 `/v1/responses/input_tokens` 计数载荷中。桥接器按 OpenAI `strict: true` 契约校验 Schema（不擅自修改或删除用户字段）；对不兼容 Schema 或不支持结构化输出的旧模型（如 `gpt-3.5-turbo`、`o1-mini`），直接返回 `400 invalid_request_error`，绝不静默退化为普通文本。
- **参数兼容性与截断语义**：
  - `gpt-6.3-astra`、`gpt-6.2`、`gpt-5`、`o1`/`o3`/`o4` 等推理模型不接受自定义 `temperature` / `top_p`，适配器在校验类型后自动省略并写入诊断标记 `x-claude-bridge-omitted-params`（非推理模型如 `gpt-4o` 及第三方兼容模型照常透传）。
  - `thinking.type: "adaptive"` 与 `"disabled"` 均兼容（`gpt-6.3-astra` 官方不支持 `effort: "none"`，因此不会发送 `none`）；Claude 专有 `thinking.budget_tokens`、`top_k`、Anthropic `container` 以及 Responses 的 `stop_sequences` 返回明确 `400 invalid_request_error`。
  - **严格工具完整性、拒答安全与容量分层**：上游明确提供的 `"{}"` 在正常完成时允许作为空对象参数；对参数缺失、显式 `null`（包括终态覆盖历史参数的 `null`）、空字符串、纯空白、非法 JSON 或非 object JSON，以及不同工具间重复或冲突的调用 ID、`response.completed` 撤换或移除已缓存工具，一律整批拒绝并返回明确协议错误且不进入续接缓存。当上游因 `max_output_tokens` / `length`、`content_filter` 或显式协议拒答（`refusal`，无论是否混带工具调用）终止时，Responses/Chat 的 JSON 与 SSE 四条路径统一保留已生成的有效文本和拒答内容（`response.incomplete` 合并一致的新增文本后缀）、**整批丢弃本轮全部未下发工具调用**、统一返回确定性 `stop_reason`（`refusal` 优先于 `max_tokens`），并禁止已丢弃工具进入续接缓存。容量保护明确区分**逻辑层**（单工具参数 8 MiB、单请求累计工具参数 16 MiB、最多 256 个缓冲工具块）、**传输编码层**（上游 SSE 单行 24 MiB、上游 SSE 单事件 24 MiB、非流式上游响应体 24 MiB，确保合法 8 MiB 工具参数含常规 JSON 转义与协议包装可完整通过）与**下游分片层**（`input_json_delta` 每片目标 16 KiB，计入外层 JSON 转义并严守 UTF-8 字符边界），并在长时间缓冲期间发送标准 Anthropic SSE `ping` 事件（与上游空闲超时及探测绝对截止时间独立）。
  - **暂未在 Messages 适配器中启用**：`gpt-6.3-astra` 的实验性 **Persistent Reasoning**（`reasoning.experimental.persistent.deadline: "24h"`，需配合 hosted `{"type": "clock"}` 工具且与固定 `reasoning.effort` 互斥）虽然支持无状态 HTTP（`store: false` + `include: ["reasoning.encrypted_content"]`）与 WebSocket 模式，并可选配合 `background: true` 执行长达 24 小时的异步任务（注意 `background: true` 即使使用 `store: false` 仍会在上游临时加密存储响应状态），但与同步 `/v1/messages` 循环在超时、取消传播与费用护栏方面边界不同，默认不启用，也不得将普通 `high`/`xhigh`/`max` 自动转为持久推理；如需使用，可通过原生 `/v1/responses` 透传（支持 `POST /v1/responses`、`GET /v1/responses/{id}`、`POST /v1/responses/{id}/cancel`、`DELETE /v1/responses/{id}` 及 WebSocket `/v1/responses`）由 OpenAI SDK 直接调用。
- OpenAI 客户端使用本地 `/v1` 基地址；Anthropic 和 Google Gen AI 客户端使用本地根地址。SDK 的 API key 填本地令牌。Gemini 同时接受 `x-goog-api-key` 和查询参数 `key`。
- Claude Code 使用 Gemini 时，保持本地根地址并选择支持 Google Interactions 的 Gemini 配置。`/v1/messages` 使用 profile 的模型、凭据和代理访问 Google，支持图片、工具往返和 SSE。`/v1/messages/count_tokens` 调用 Google countTokens，响应头 `x-claude-bridge-token-count` 标识原生计数或估算回退。
- Claude Code 使用 OpenAI 时，保持本地根地址并选择 OpenAI（`openai` / `openai-chat` 或 `openai-responses`）配置。`/v1/messages` 按该配置解析的 `creation_path` 选择单一上游端点（Chat Completions 或 Responses，失败不跨端点重发），使用 profile 的模型、endpoint、凭据和代理，支持系统提示、多轮文本、图片、并行工具调用、工具结果和 SSE；OpenAI 原生 SDK 仍可直接访问 `/v1/responses`、`/v1/chat/completions`、`skills`、`chatkit` 等原生资源。`/v1/messages/count_tokens` 对 Responses 配置调用 `/v1/responses/input_tokens`，成功时返回 `x-claude-bridge-token-count: openai-native`。Responses 原生计数失败或超时，以及仅支持 Chat 的配置，都会返回估算值和 `x-claude-bridge-token-count: estimated-fallback`。
- Claude Code 默认的 `thinking.type: adaptive` 可直接用于 OpenAI 配置，无需设置 `MAX_THINKING_TOKENS=0`。桥接器采用模型中心选定的 OpenAI 推理档位或上游模型默认；Responses 的加密推理状态由桥接器保存，不伪造 Claude 签名思考块。Claude 专有的显式 `budget_tokens` 暂不支持。
- 同一 OpenAI 配置可以访问 Chat、Responses、Skills、ChatKit、Fine-Tuning 和文件等原生资源，具体资源由供应商实现。Gemini 的 `generateContent`、Interactions 和文件等使用同一 Google 原生上游。Anthropic 的版本、Beta 头、Skills 和 token 计数请求直接送往供应商。
- 可使用 OpenAI Responses、OpenAI Realtime 或 Gemini Live 的原生 WebSocket 路径；活动配置与已建立的连接绑定：
  - `/v1/responses`：已验证服务器端请求头鉴权（`Authorization: Bearer <本地令牌>`，如官方 OpenAI JS SDK `ResponsesWS`）。
  - `/v1/realtime`：已验证服务器端请求头鉴权（如 `OpenAIRealtimeWS`）和原生 `WebSocket` 子协议鉴权（如 `OpenAIRealtimeWebSocket` 通过 `Sec-WebSocket-Protocol` 携带 `openai-insecure-api-key.<本地令牌>`；官方 OpenAI JS SDK 连接本机明文环回时需通过 `buildRealtimeURL` 显式指定 `ws://127.0.0.1:18787/v1/realtime?...`）。子协议鉴权仅限 `/v1/realtime` WebSocket 升级；桥接器校验后剥离 `openai-insecure-api-key.*`，保留 `realtime`、`openai-organization.*`、`openai-project.*` 等普通协商值，并改用上游请求头注入供应商凭据，本地令牌不会送达上游或写入日志。
  - Gemini Live `/ws/...`：已验证通过请求头或查询参数携带本地令牌的 WebSocket 握手与双向帧中继。
- 模型列表、文件、后台任务、会话和工具调用状态由上游持有。原有本地 `*.openai.json` 不会导入上游。旧 LS/Codex 配置和指回本机桥接地址的旧 Gemini 配置不参与选择。现有外部 Anthropic 格式的 `settings - *.json` 可继续读取。
- 图片识别由所选上游模型直接完成。旧的 vision proxy 和模型别名 `bridge-router` 已停用。

## Claude Messages → OpenAI Responses 的推理延续

- `openai-responses` 适配器使用 `store:false`，在桥接进程内保存完整 Responses 输出，下一轮按原顺序回放，包括加密 reasoning、assistant phase 和原始工具参数。JSON 与 SSE 都在成功完成后保存；失败、中断或缺少完整输出的响应不进入缓存。不会把加密 reasoning 当作文本发送给 Claude 客户端。
- 会话标识来自 Claude Code 的 `metadata.user_id` 中的会话部分（JSON 的 `session_id` 或旧格式 `_session_…`），或客户端显式提供的 `x-claude-bridge-session-id` 请求头。其他 Messages 客户端必须为每个独立会话提供稳定且不同的该请求头。普通用户 ID、相同文本和工具调用 ID 都不能代替会话标识；缺少标识时仍可调用，但不复用隐藏推理状态。
- 缓存同时绑定供应商配置、上游地址、模型、凭据及用户信息，并校验可见历史前缀。历史修改、压缩、模型或凭据切换、缓存失效时，从可见历史重建上下文，不把不兼容 reasoning 接入新请求。缓存仅保存在内存，最多 128 条、序列化数据总计 64 MiB、单条 8 MiB，条目有效期 2 小时；服务重启后需重新建立推理状态。
- 稳定 `system` 放在首条 developer 消息；后续非空指令更新追加新的 developer 消息。**业务指令与身份提示解耦**：桥接器在注入运行时身份说明之前先记录客户端原始业务 `system`，因此即使开启了 `identity_override`，客户端移除或清空原始业务 `system` 仍准确触发 `reset-system-removed` 而不是误回放旧 reasoning；切换身份覆盖或修改 Structured Outputs `output_config.format` 分别触发 `reset-identity-changed` 与 `reset-output-format`。Claude Code 在 `messages` 中发送的 `role: system` 文本按原位置映射为 developer 消息（Chat 端保留 system 角色），assistant 文本与工具调用、user 文本与工具结果均保留原始交错顺序。仅已确认支持的 GPT-6.2 / GPT-6.3-Astra 模型通过 `configuration_update` 追加显式推理强度变更、通过 `additional_tools` 追加新工具，未知 GPT-6 变体与旧模型不盲目发送增量更新项。
- 生成响应头 `x-claude-bridge-reasoning` 表示策略（`fresh`、`replayed`、`no-session`、`history-miss`、`ambiguous-history` 或 `reset-*`），`x-claude-bridge-replayed-reasoning-items` 给出本次放入上游请求的 reasoning item 数量（仅表示已发送，不保证上游实际采纳），`x-claude-bridge-effective-effort` 与 `x-claude-bridge-model` 给出实际生效档位与模型。token 计数使用与生成相同的回放输入、工具与 `text.format`。
- 原生 `/v1/responses` 请求继续透传，历史和状态由原生客户端管理。

## 本机管理、诊断与测试

- `GET /health` 仅用于无鉴权健康检查（只返回最小状态与 `routing_ready`，不包含敏感诊断）。
- 需本机令牌的管理接口：`GET /admin/status`、`GET /admin/profiles`、`POST /admin/active-profile`、`POST /admin/reload-profiles`（严格校验失败时保留当前有效路由，并在脱敏错误响应中返回损坏文件、原因、当前生效配置与修复建议）、`POST /admin/profiles/reasoning-effort`、`POST /admin/profiles/identity-override`（支持三态 `inherit`/`force_on`/`force_off` 及旧版 `enabled: true|false|null`）、`POST /admin/profiles/test`（基础连通性探测，返回 `response_model` 与 `model_match` 及分阶段耗时）、`POST /admin/profiles/deep-test`（**深度兼容测试**，需用户显式传 `confirm_billable: true` 且带单实例并发锁防止重复付费探测；每项检查生成独立随机 challenge 严格精确匹配，工具续接仅在 `tool_result` 内传递 challenge；严格依据上游原始报告模型标识区分 `exact`/`snapshot_or_alias`/`unreported`/`unexpected_substitution`；采用统一绝对截止时间控制单项与整体生命周期，明确区分 `passed`/`degraded`/`failed`/`timeout`/`skipped`/`unverified`，不修改活动模型也不污染生产缓存）、`GET /admin/openai/diagnostics` 和 `POST /admin/shutdown`。在 Windows 环境下，配置文件名匹配优先完全匹配，失败后允许唯一的大小写不敏感匹配并规范化为实际文件名，存在歧义、来源冲突、禁用或损坏时继续拒绝自动切换。
- **OpenAI 轻量诊断（`/admin/openai/diagnostics` 与模型中心「运行诊断」）**：进程内保留最近 64 条请求的脱敏统计（模型、生效档位、`input_tokens`、`output_tokens`、`cached_tokens`、`reasoning_tokens`（注：`reasoning_tokens` 已包含在 `output_tokens` 内，不重复叠加）、总耗时/首事件耗时/首文本耗时、预算决策详情、续接命中率及动态 `system` 更新次数/字节数/长上下文预警、token 计数来源、截断/预算耗尽/错误分类）。严禁记录 API Key、Authorization、提示词、用户代码、工具参数/输出、加密 reasoning 原文或完整用户标识。
