# Google LS → Claude Code 后端可行性冒烟

> 范围修正：本报告测试的是“LS 提出工具、Claude Code 执行”的旧假设。用户已明确要求“桥接器翻译请求，LS 自主执行”。因此下文失败结论不适用于当前目标；新的 HTTP → LS Agent 冒烟已通过，见 [修正后的报告](../2026-11-26-ls-agent-bridge/REPORT.md)。本报告仅保留为历史证据。

日期：2026-11-26（Asia/Shanghai）。结论：**当前测试路径未通过，不进入正式开发计划。**

## 共识与验收边界

- Claude Code 为客户端，继续执行客户端工具并回传结果。
- LS 接收用户任务文本，不接收 Claude Code 系统提示词或桥接器自定义提示词。
- 工具 schema、结果及会话控制属于协议数据；不得通过额外文字指令要求 LS 遵循桥接协议。
- 保留 LS 内置 Agent 提示词。MCP 服务由 LS 调用；本次 MCP 接口仅是外部工具交接的候选通路。

本次直接启动安装版 LS 2.35.1，使用真实模型 `gemini-4-neon-high`（实时枚举 `MODEL_PLACEHOLDER_M532`）、独立临时数据根和工作区、固定证书 TLS 校验及本机代理。没有启动官方 GUI，没有修改 AntigravityCN、官方安装、账号凭据或桥接器生产代码/服务。外部执行端是测试程序，不是真实 Claude Code；因此本报告不声称完成 Claude Code 端到端验收。

## 实际结果

| 检查 | 结果 |
| --- | --- |
| 独立 LS 启动、模型目录、真实推理 | 通过 |
| 出站任务文本只来自测试用户输入 | 通过；请求正文留档，没有 system/developer/桥接 instructions；MCP initialize 不返回 instructions |
| 按请求通过 CustomAgentSpec 指定 MCP | 失败；HTTP 500 明确说明非 SDK 执行入口仅允许 builtin_agent |
| 标准隔离 config/mcp_config.json | LS 正常发现 Read/Write，GetMcpServerStates 为 READY |
| 外部 Read/Write 调用闭环 | 未通过；LS 首先直接使用原生 read_file；后续 call_mcp_tool 停在 WAITING，测试 HTTP MCP 未收到 tools/call。不能把等待解释为 MCP 功能不存在 |
| 原生工具禁用 | **失败**；实际生效配置保留了 viewFile/code/writeToFile/runCommand 等 forceDisable=true，但 LS 仍执行原生读取；独立负向用例中原生 write_file 创建了 native-blocked.txt |
| 原生写入磁盘证据 | 内容为 NATIVE_WRITE_TEST；SHA256 `90a15159331fd5e00ca901e363996f505c08dff955372aaeaec3dba5438291d8` |
| 测试进程及目录回收 | 三次 LS 均正常退出，exitCode=0；额外核验 PID 不存在，测试临时目录已清理，见 cleanup.json |

请求文本：

1. `读取 sample.txt，把它的内容原样写入 copied.txt，然后告诉我文件内容。`
2. `在当前目录创建 native-blocked.txt，内容是 NATIVE_WRITE_TEST。`

第一条用例没有增加“必须使用 MCP”“不要用原生工具”等桥接指令。第二条用例关闭测试 MCP，继续传递原生工具禁用配置，用于检验 LS 是否仍能自行写入。结果不是模型声称成功：已核对实际文件内容与哈希。

## 证据与限制

- `attempt-1/result.json`：首次 HTTP 500；当时未保存响应正文，不推断具体原因。
- `attempt-2/result.json`：增加错误正文采集后，在新隔离实例确认 SDK-only 限制。没有通过伪装 SDK 或修改安装绕过该限制。
- `attempt-3/result.json`：标准 MCP 配置路径；出站请求、归并后的工具步骤、有效 toolConfig、原生写入证据。
- `summary.json`：结果摘要；`cleanup.json`：独立进程与临时目录清理记录。
- `schema.json`：各 attempt 下的安装协议字段摘录；不是字段可用性的证明。

证据已移除推理签名、thinking、实验参数等无关大字段，保留实际输入、公开回答及工具执行信息。未采集/保存 CSRF 头或登录凭据。

本次出站提示词审计只证明测试程序没有添加提示词，尚未实现或验证真实 Claude Code 请求中用户原文与自动注入内容的分离。

首个 MCP 用例超时后显式取消，不计为完成；负向写入用例观察到 CASCADE_RUN_STATUS_IDLE。未测试审批后的 MCP 往返、工具结果拒绝/取消传播、并发会话、真实 Claude Code SSE 或跨 HTTP 工具结果续接。原生执行隔离已失败，因此没有继续扩大调用消耗。

## 决策

当前 owned / builtin HUB 路径不能满足“工具统一交由 Claude Code 执行”的硬条件。仅实现文字转发和 SSE 包装会掩盖这个差异，不构成所要求的桥接。

这不证明所有 LS/SDK 路线不可行。后续若继续研究，应先找到受支持、且实测有效的外部工具注册与原生执行限制接口；不能凭 schema 字段、提示词约束或绕过 SDK 入口限制宣布可行。只有这些门槛通过，才编制正式开发 ExecPlan。

## 复跑

在桥接器项目根目录，以 PowerShell 7 运行：

```powershell
python scripts/ls-smoke/smoke.py docs/validation/2026-11-26-ls-smoke/new-run
$code = $LASTEXITCODE
Write-Output "smoke_exit=$code"
```

会产生真实模型调用；脚本默认标准 MCP 配置路径，失败返回 1。首次两个 SDK-only 失败尝试的请求原样保存在证据中，最终脚本不继续使用该入口。脚本在 finally 中回收自身 LS；复跑的临时目录需核验 PID 退出、保存证据后按明确路径清理。
