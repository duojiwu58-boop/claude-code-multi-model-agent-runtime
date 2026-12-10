# 原生供应商配置

在 `%USERPROFILE%\.claude\bridge-providers` 下为每个供应商创建一个 JSON 文件。可使用 `CLAUDE_BRIDGE_PROVIDERS_DIR` 指定其他目录。扩展名为 `.example.json` 的文件属于示例，启用时改为普通 `.json`。管理器支持重载、选择与测试；测试会向所选文件对应的上游发送一个真实的小请求。

| 字段 | 用途 |
| --- | --- |
| `protocol` | `gemini`、`openai` 或 `anthropic`。已有 `gemini-interactions`、`openai-chat`、`openai-responses`、`responses`、`messages` 等同协议别名可继续使用。省略时按 OpenAI 处理。 |
| `base_url` | Gemini 可填 `https://generativelanguage.googleapis.com/v1beta`，入站路径决定实际 API 版本。OpenAI 填 SDK 的基地址，如 `https://api.openai.com/v1`。Anthropic 可填 `https://api.anthropic.com`。可保留供应商路径前缀。 |
| `endpoint` | 可选，为该配置指定完整的主创建端点。Chat、Responses、Messages、Interactions 的子资源可沿用覆盖路径，其他资源按 `base_url` 定位。 |
| `model`、`name` | `model` 用于管理器显示和连通性测试，`name` 可选。实际 API 请求使用客户端提交的模型。 |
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

- 选中 Gemini Interactions 配置时，下拉框显示「Gemini 推理档位」。Neon 和 Hydrogen 支持低、中、高、极高，Carbon、Argon 和支持分档的 Flash 模型提供低、中、高。桥接器沿用原有的 `gemini_thinking_level`，多个 Gemini 配置共享此选择；配置顶层的 `reasoning_effort` 可锁定该配置。Claude Code 的下一次生成会在 `generation_config.thinking_level` 中使用相应档位。
- 在模型中心选中 OpenAI 配置后，可用「OpenAI 推理档位」选择模型默认、低、中、高或极高。选择会按配置文件名保存，下一次 Claude Code 生成请求和管理器连通性测试使用该档位。Responses 使用 `reasoning.effort`，Chat Completions 使用 `reasoning_effort`。选择模型默认时由上游决定。原生 OpenAI 客户端仍可在每个请求中自行指定档位。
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
- 采样、推理强度、system、工具定义和输出格式放在客户端原生请求中。旧的 vision proxy、身份覆盖、模型别名 `bridge-router` 和跨协议能力设置已退出推理链路。

## Claude Messages → OpenAI Responses 的推理延续

- `openai-responses` 适配器使用 `store:false`，在桥接进程内保存完整 Responses 输出，下一轮按原顺序回放，包括加密 reasoning、assistant phase 和原始工具参数。JSON 与 SSE 都在成功完成后保存；失败、中断或缺少完整输出的响应不进入缓存。不会把加密 reasoning 当作文本发送给 Claude 客户端。
- 会话标识来自 Claude Code 的 `metadata.user_id` 中的会话部分（JSON 的 `session_id` 或旧格式 `_session_…`），或客户端显式提供的 `x-claude-bridge-session-id` 请求头。其他 Messages 客户端必须为每个独立会话提供稳定且不同的该请求头。普通用户 ID、相同文本和工具调用 ID 都不能代替会话标识；缺少标识时仍可调用，但不复用隐藏推理状态。
- 缓存同时绑定供应商配置、上游地址、模型、凭据及用户信息，并校验可见历史前缀。历史修改、压缩、模型或凭据切换、缓存失效时，从可见历史重建上下文，不把不兼容 reasoning 接入新请求。缓存仅保存在内存，最多 128 条、序列化数据总计 64 MiB、单条 8 MiB，条目有效期 2 小时；服务重启后需重新建立推理状态。
- 稳定 `system` 放在首条 developer 消息；后续非空指令更新追加新的 developer 消息。Claude Code 2.1.341 在 `messages` 中发送的 `role: system` 文本按原位置映射为 developer 消息（Chat 端保留 system 角色）。已识别的 GPT-6 系列会通过 `configuration_update` 追加显式推理强度变更，通过 `additional_tools` 追加新工具；禁用工具使用 `tool_choice` 限制可调用集合，保留原定义与顺序。恢复“模型默认”、移除 system、替换同名工具定义，以及旧模型不支持的配置变更，会明确开始新上下文段，保留可见历史但不带旧 reasoning。
- 生成响应头 `x-claude-bridge-reasoning` 表示本次输入采用的策略：`fresh`、`replayed`、`no-session`、`history-miss`、`ambiguous-history`，或 `reset-*`。`x-claude-bridge-replayed-reasoning-items` 给出本次实际回放的 reasoning item 数量；简单请求可能没有产生 reasoning，因此仅看到 `replayed` 不代表有推理项。服务日志只记录响应 ID 与数量，不记录加密内容。这些诊断不保证模型实际使用了 reasoning。token 计数使用与生成相同的回放输入和工具配置。
- 原生 `/v1/responses` 请求继续透传，历史和状态由原生客户端管理。

## 本机管理

`GET /health` 用于健康检查。其余管理需本机令牌：`GET /admin/status`、`GET /admin/profiles`、`POST /admin/active-profile`、`POST /admin/reload-profiles`、`POST /admin/profiles/test` 和 `POST /admin/shutdown`。选择和测试提交 `{"file":"配置文件名.json"}`。配置切换只影响后续请求。
