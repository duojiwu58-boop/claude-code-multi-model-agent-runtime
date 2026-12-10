# Codex 路径修复与正式服务验收

2026-10-02 已部署正式服务 `ClaudeCodeBridge`（127.0.0.1:18787）。活动模型 `gpt-6.1-sol`，用户 Host 使用 `codex-cli 0.159.2`，共享 Host 未重启。独立测试端口 18790 已关闭；本次生成的 8 个 Responses 资源已删除或确认不存在，原始结果保存在本目录。

## 已修复

| 原问题 | 当前结果 |
| --- | --- |
| 原生工具回传图片不可见 | 同线程注入带来源说明的媒体，保留图片/相邻文本顺序；单图、两轮双图、下一用户轮和下一工具轮均通过 |
| `/v1/responses` 错走 Gemini | 按活动 profile 路由 Codex；JSON、真实 SSE、图像、function 工具、JSON Schema、公开推理摘要通过 |
| `/v1/chat/completions` 返回 501 | 实现普通响应、真实 chunk 流、工具参数/结果往返、stop 和可选 usage chunk |
| 响应/对话资源 404 | 实现 Responses 查询/删除/input_items/previous_response_id，以及 Conversations CRUD、items、分页与并发保护 |
| 参数语义不清楚 | 原生转发 service_tier 和 reasoning summary；兼容模式报告差异，strict 模式生成前拒绝不可保证参数 |
| 输出长度/停止串不可用 | 新增可见文本 Unicode 字符上限、跨 chunk stop 匹配；主动截断后 usage=null，避免把未知消耗当成零 |
| 纯文本文档拒绝 | 支持 text 文档及 inline text 文件，标明不可信数据来源 |
| 错误输入/状态写入边界 | 校验对象、字段和重复 ID；标准 JSON 错误；原子、有界资源存储，写失败不破坏旧记录 |

## 验证

- 离线全量：桥接器 302 通过、4 个登录测试默认忽略；辅助 Computer Host 4 通过，共 306 个离线测试通过。最终小范围修订后 Codex/API 43 项再通过。
- Clippy（all-targets、warnings as errors）、全源码 rustfmt 检查、Release 构建通过。
- 独立实例：35 项真实 API 检查、9 项 Messages 回归通过。
- 正式实例：**50/50 项验收通过**，其中 API 37、Messages 9、两种 API 的流式工具往返 4。数量包含预期的 400/404/501 能力和错误路径检查，并非声称这些能力全部可用。
- 另测损坏 JSON：HTTP 400、标准 `application/json` error。
- 正式多图五个请求保持线程 `01a0fb4b-c80f-76c1-a2b4-4d4016a7387b`，续接模式为 native_tool_appended / native_user_turn；无图片流程历史重建。
- 原生外部 API 转发经过本地 mock 测试，包括鉴权边界、资源方法/路径、compact 和 input_tokens；未使用外部 API 凭据做真实托管功能验收。

证据：[API 37 项](production-api.json)、[Messages 9 项](production-messages.json)、[流式工具 4 项](production-stream-tools.json)、[最终状态](status-after-acceptance.json)、[测试资源清理](test-resource-cleanup.json)。

## 当前 Codex Host 无法提供的能力

以下边界仍存在，不能说已在 Codex 路径实现：PDF/二进制文件、音频、托管 Web Search/MCP/容器、精确 preflight token 计数、可导出的加密 compaction、精确 max_tokens/采样/strict-tool 保证。服务对不支持内容或接口明确返回 400/501；兼容参数通过响应头说明，strict 模式拒绝。字符上限不是 token 或费用上限。

需要这些能力时，可显式选择已配置且支持相应功能的原生 `openai-responses` 或 `openai` profile；桥接器已实现原 JSON 和资源转发。Codex 登录本身不等于原生 API 凭据/额度，不会自动切换模型或引入替代执行器。

Responses 默认持久化输入输出到状态文件旁 `*.openai.json`。上限为 128 responses、64 conversations、32 MiB，保存至删除；无额外应用层加密。`store=false` 关闭响应保存，但指定 conversation 时仍更新该对话。详见[协议与存储说明](../../../docs/CODEX_PROTOCOL.md#openai-http-入口)。

## 部署与回滚

- 正式 PID：25580。
- 新 SHA256：`6C44C7A5B8E7AFC32E0097FB5CB1FB48FA7C9FFDB60D9C52534C5AE5933ABA95`。
- 原 SHA256：`331942FA087F309274C43D42948B2B12860113C6CDCD49241B091C5D432EA11D`。
- 备份：本目录 `claude-bridge.previous.exe`；部署脚本在启动校验失败时自动恢复备份。
- [部署清单](deployment.json)、[部署脚本](deploy.ps1)。本次启动及后续验收成功，未执行回滚。

官方依据为 [OpenAI App Server](https://developers.openai.com/codex/app-server)、[Responses 迁移说明](https://developers.openai.com/api/docs/guides/migrate-to-responses)，并核对本机 0.159.2 导出的实验接口 schema 和官方 Responses/Conversations/compact/input_tokens OpenAPI 定义。协议字段存在与账户/模型实际支持分开验证。
