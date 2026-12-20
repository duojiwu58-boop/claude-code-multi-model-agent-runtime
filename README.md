# Native model protocol bridge for Windows

[简体中文](README.zh-CN.md)

The bridge listens on `127.0.0.1:18787`. Select a provider in Claude Bridge Manager and connect a client that speaks the same protocol. Native requests normally use the client's model. DeepSeek Anthropic Messages requests use the selected profile's model for text and images. See [provider settings](PROVIDER_CONFIG.md) for routing and identity options. The service uses the selected profile's upstream URL, credential and proxy.

| Client | Local API base | Example resource |
| --- | --- | --- |
| Google Gen AI | `http://127.0.0.1:18787` | `/v1beta/models/{model}:generateContent`, `streamGenerateContent`, `/v1beta/interactions` |
| OpenAI | `http://127.0.0.1:18787/v1` | `/responses`, `/chat/completions`, `/files` |
| Anthropic / Claude | `http://127.0.0.1:18787` | `/v1/messages`, `/v1/messages/count_tokens` |

Supply the **local bridge token** to the client. Provider credentials belong in the profile. Requests and responses stream through the bridge, including native tool definitions, tool results, multimodal content, SSE and upstream errors. Resource IDs belong to the upstream that created them. Select that provider again when retrieving a file, conversation or response.

`GET /health` provides a local health check. Authenticated management covers status, profile listing, testing, switching, reload and graceful shutdown. Claude Code can use an Anthropic provider, a Gemini profile supporting Google Interactions, or an OpenAI profile (Responses or Chat Completions). With Gemini or OpenAI selected, the bridge adapts `/v1/messages` (system prompts, images, tools, tool results, and SSE) and `/v1/messages/count_tokens` to the selected profile's model and upstream endpoint, while native Google and OpenAI clients keep direct pass-through access to their native endpoints. Former Codex App Server, Antigravity LS and local MCP tools have been retired.

Claude Code's default adaptive thinking is accepted by both OpenAI adapters. Model-aware capabilities drive reasoning effort (`gpt-6.3-astra` Responses supports `default`, `low`, `medium`, `high`, `xhigh`, and `max`; Chat caps at `xhigh`), Structured Outputs (`output_config.format` mapped to `text.format` / `response_format`), sampling-parameter filtering for reasoning models, and unified JSON/SSE truncation handling; no `MAX_THINKING_TOKENS=0` workaround is required. Responses retains opaque encrypted reasoning in its session cache without fabricating Claude-signed thinking blocks. If the previously selected active provider fails to load or the state file is corrupted, the bridge refuses automatic cross-provider failover and returns HTTP 503 until the user explicitly selects a provider. Authenticated `/admin/openai/diagnostics` and opt-in `/admin/profiles/deep-test` provide privacy-safe telemetry and full-pipeline compatibility checks. Explicit Claude thinking token budgets remain unsupported.

## Running from source

Build and test on Windows with `cargo test --locked` and `cargo build --locked --release`. Set `GEMINI_BRIDGE_LOCAL_TOKEN` to a secret of at least 32 characters or specify `GEMINI_BRIDGE_LOCAL_TOKEN_FILE`. Store profiles in `%USERPROFILE%\.claude\bridge-providers`. Run `target\x86_64-pc-windows-msvc\release\claude-bridge.exe` for console mode. The Windows Service uses the same router.

[Provider setup and migration](PROVIDER_CONFIG.md) · [Configuration examples](examples/providers) · [Windows package instructions](packaging/windows-x64/使用说明.txt) · [GPL-3.0 license](LICENSE)
