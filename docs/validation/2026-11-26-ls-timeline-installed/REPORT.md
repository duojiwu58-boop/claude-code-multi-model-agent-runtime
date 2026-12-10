# LS timeline 安装验收（2026-11-26）

已更新 `C:\Program Files\ClaudeCodeBridge` 的桥接器、LS Host 与启动脚本。借用 AntigravityCN 的 presentation 投影，将 LS 暴露的思考转换为 Claude thinking/thinking_delta；工具状态、目标、命令、输出及错误转换为文本进度，最后输出回答。SSE 与 JSON 使用相同的有序内容块；assistant thinking 可随下一轮请求回传。

## 实测证据

- `ls-timeline-tests.log`：415 项通过，7 项既有忽略；严格 Clippy 和 Release 构建日志同目录。
- `../2026-11-26-ls-timeline/result.json`、`first.sse`：真实隔离 SSE/JSON 两轮，非空思考增量、工具进度、顺序块、携带 assistant thinking 的历史续聊通过；文件内容/哈希及同一 Cascade 核验通过，进程正常退出。
- `native-panel.json`：安装版通过原生 VS Code Claude 面板执行等待 4 秒、PowerShell 写文件、文件工具读回；面板最终回答包含唯一标记。`file-result.json` 确认磁盘内容及 SHA-256，不以模型自述代替核验。
- `native-panel.png`、`panel-uia.json`：当前真实面板显示 `Thought for 0s` 折叠项、run_command/read_file 进度和最终回答。UIA 展开动作因控件不支持 Invoke/Toggle 而未派发，没有改用坐标点击；不声称已经验证展开后的思考正文。非空思考内容由真实 SSE 验证。
- `deployment.json`：安装文件与构建哈希一致，服务 Running，Host 健康，实际进程属于 bobwu，计划任务仍为 Limited。当前模型 gemini-4-neon-high，Turbo，自动审批开启。

## 启动故障与恢复

本次更新首次启动计划任务失败：已有令牌的 Set-Acl 请求 SeSecurityPrivilege，普通用户任务不具备该权限。已改成新建 FileSecurity、仅写 DACL 的 SetAccessControl，保留用户/SYSTEM 完全控制及服务读取权限。更新器等待期间被明确停止；随后安装修正脚本，成功启动普通用户计划任务并通过安装版验收。本次没有完成自动回滚，不将其写成回滚成功。旧二进制备份位置见 deployment.json；被恢复的干净会话见 resumed.json，恢复不重发用户任务。

## 输出边界

工具是可见文本状态，不是 Claude 原生工具卡，也不会要求客户端重复执行。思考签名为空，不伪造 Anthropic 签名。只转发 LS 暴露的思考字段。原生 Claude user 块中自动文本的来源识别限制仍然存在；本轮没有扩大此前关于“仅用户原文”的验收结论。
