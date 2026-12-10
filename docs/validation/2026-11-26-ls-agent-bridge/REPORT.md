# HTTP 请求翻译到 LS 自主 Agent：冒烟通过

日期：2026-11-26（Asia/Shanghai）。测试退出码 0，`result.json.passed=true`。

## 正确目标

客户端请求 → 桥接器翻译 → LS 接收用户任务、自主使用工具 → 桥接器返回结果。LS 的原生工具和已配置 MCP 均由 LS 调度。当前阶段不依赖 Claude Code 实际运行，也不要求把工具交给 Claude Code。

不转发客户端 system/developer 提示词，不添加桥接器身份、工具使用指令、历史摘要或其他提示词；LS 自带的 Agent 指令不受此过滤影响。

## 本次实现与验证

测试脚本 `scripts/ls-smoke/agent_bridge.py` 启动独立端口的、带随机 Bearer 鉴权的 HTTP 冒烟适配器，提供 `POST /v1/messages`。它将 HTTP 消息中的用户文本精确转换为 `SendUserCascadeMessage.items`，通过正常 builtin HUB Agent 运行安装版 LS 2.35.1。没有创建 MCP 转发服务，没有禁用 LS 工具，没有修改 AntigravityCN、官方安装或已安装桥接服务。

第一轮 HTTP 请求包含：

- `system` 中的随机禁传标记。
- 客户端 `tools` 描述中的另一随机禁传标记。
- 用户原文：`读取 sample.txt，把它的内容原样写入 copied.txt，然后告诉我文件内容。`
- 明确会话 ID，`stream=true`。

LS 通过原生 `read_file` 与 `write_file` 完成任务。测试程序只预先创建输入文件；输出文件由 LS 写入。独立磁盘检查确认内容逐字相同，并保存 SHA256。HTTP SSE 收到 message_start、text block/delta、end_turn 和 message_stop。

第二轮使用同一个 HTTP 会话，携带第一轮历史，`stream=false`，用户原文为 `刚才文件里的内容是什么？直接回答内容。`。适配器校验历史前缀，只向原 Cascade 发送新用户消息。LS 正确返回第一轮随机内容；随机内容没有出现在第二轮出站文本中。响应为 HTTP JSON message。

共 9 项检查通过：HTTP SSE、HTTP JSON、原生文件复制、同 Cascade 两轮、第二轮记忆、system 标记未出站、客户端工具描述标记未出站、items 只有用户原文、无桥接指令字段。

## 证据

- `result.json`：实际出站 RPC 正文、两轮工具名称/参数及公开回答、测试断言、文件哈希、LS 退出码。
- `first.sse`：实际 HTTP SSE 响应。
- `cleanup.json`：PID 不存在、文件哈希复核、临时目录清理。
- 模型：实时目录 `gemini-4-neon-high`，本次映射 `MODEL_PLACEHOLDER_M532`。
- 引擎：自有 PID 19536，正常退出，exitCode=0。

证据不包含 CSRF/Bearer token、账号凭据、隐藏推理或签名。

## 范围与后续开发

通过的是**隔离 HTTP 冒烟适配器 + 真实 LS 的技术路径**，不是生产 Rust 桥接器已经接入；没有真实 Claude Code 端到端测试。生产代码、服务、模型中心和安装包均未修改。

冒烟使用轨迹轮询向 HTTP 输出文本 SSE，尚未验证生产 Connect 状态流、完整状态归并/分页、长任务心跳、断线取消和审批交互。usage 在原型中明确为 null，不能当作最终 Anthropic 契约或实际零消耗。测试只验证到一种文本输入，未实现媒体和旧会话导入。

隔离工作区使用明确的 TURBO 测试权限；这不是生产默认权限方案。系统提示词过滤验证使用可控 HTTP fixture，尚不能证明识别了真实 Claude Code user 消息内部所有自动提醒。

旧报告失败的“禁止 LS 执行原生工具”不再是当前目标，不能据此否定本次可行性。正式开发计划见 `.planning/ls-agent-bridge-20261126/execplan.md`。

## 复跑

在桥接器根目录，用 PowerShell 7：

```powershell
python scripts/ls-smoke/agent_bridge.py docs/validation/2026-11-26-ls-agent-bridge-rerun
$code = $LASTEXITCODE
Write-Output "agent_bridge_smoke_exit=$code"
```

会产生两轮真实模型调用。预期最后 `passed=true`、`processExited=true`、`exitCode=0`，脚本退出码 0。每次创建独立临时目录；保存文件证据、核验本次 PID 退出后，按报告中的确切路径清理临时目录。不要覆盖原始验收证据。
