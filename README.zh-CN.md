# Windows 原生模型协议桥接器

[English](README.md)

桥接器默认监听 `127.0.0.1:18787`。在模型管理器中选定供应商，然后使用相同协议的客户端。客户端填写本地桥接令牌，供应商密钥保存在 profile 中。原生请求默认沿用客户端模型。DeepSeek 的 Anthropic Messages 请求使用管理器选定的模型，图片直接交给该模型识别。模型路由与身份设置见[供应商配置](PROVIDER_CONFIG.md)。

| 客户端 | 本地基地址 | 常用入口 |
| --- | --- | --- |
| Google Gen AI | `http://127.0.0.1:18787` | `/v1beta/models/{model}:generateContent`、`:streamGenerateContent`、`:countTokens`、`/v1beta/interactions` |
| OpenAI | `http://127.0.0.1:18787/v1` | `/responses`、`/chat/completions`、`/files` |
| Anthropic / Claude | `http://127.0.0.1:18787` | `/v1/messages`、`/v1/messages/count_tokens` |

活动 profile 决定上游。读取文件、续接会话和取消任务时，请选回创建资源的供应商。Claude Code 可以选择 Anthropic、支持 Google Interactions 的 Gemini，或 OpenAI（Responses / Chat Completions）配置。选择 Gemini 或 OpenAI 时，桥接器将 `/v1/messages` 的系统提示、图片、文本、工具往返和 SSE 适配到所选配置对应的上游协议与模型，并返回 Claude Messages 格式；OpenAI 与 Google 原生客户端仍可直接调用各自原生入口。旧版的 Codex App Server、Antigravity LS 和桥接器本地 MCP 已移除。

Claude Code 默认的自适应思考可直接用于 OpenAI Chat 和 Responses 配置，无需设置 `MAX_THINKING_TOKENS=0`。桥接器基于模型能力自动管理推理档位（`gpt-6.3-astra` Responses 支持 `default`/`low`/`medium`/`high`/`xhigh`/`max`，Chat 上限为 `xhigh`）、Structured Outputs（`output_config.format` 映射为 `text.format` / `response_format`）、推理模型采样参数过滤以及 JSON/SSE 一致的截断保护；Responses 在会话缓存中保留加密推理状态，不伪造 Claude 签名思考块。若原活动供应商配置失效或状态文件损坏，桥接器拒绝静默切换到其他供应商并返回 HTTP 503，等待用户显式重新选择。需鉴权的 `/admin/openai/diagnostics` 与用户确认触发的 `/admin/profiles/deep-test` 提供脱敏运行诊断和全链路兼容测试。Claude 专有的显式思考 token 预算暂不支持。

## 构建与运行

在 Windows 上执行 `cargo test --locked` 和 `cargo build --locked --release`。把供应商配置放入 `%USERPROFILE%\.claude\bridge-providers`，然后设置至少 32 个字符的 `GEMINI_BRIDGE_LOCAL_TOKEN`，或通过 `GEMINI_BRIDGE_LOCAL_TOKEN_FILE` 指定令牌文件。控制台程序位于 `target\x86_64-pc-windows-msvc\release\claude-bridge.exe`。Windows 服务和控制台使用相同路由。

[供应商配置与迁移](PROVIDER_CONFIG.md) · [配置示例](examples/providers) · [安装说明](packaging/windows-x64/使用说明.txt) · [GPL-3.0 许可](LICENSE)
