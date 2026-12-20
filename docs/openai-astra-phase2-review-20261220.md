# OpenAI GPT-6.3-Astra 深度适配第二轮修复、增强与完整验证报告

- **报告日期**：2026-12-20
- **项目目录**：`H:\Projects\apps-d\codex-gemini-bridge`
- **基线提交**：`7f4dc2b`（`feat(openai): deep GPT-6.3-Astra adaptation, failover protection, and diagnostics`）
- **状态**：已完成第二轮代码修复、增强、回归测试、Rust Release 编译、Delphi 11 临时目录编译验证、独立端口本地 Mock 冒烟与本地 Git 提交（未执行 `git push`，未调用任何真实付费上游，未修改正在运行的 `ClaudeCodeBridge` 服务及 `ClaudeBridgeManager.exe`）。

---

## 1. 修改前基线提交与工作区状态

- **修改前 `HEAD`**：`7f4dc2b`（`feat(openai): deep GPT-6.3-Astra adaptation, failover protection, and diagnostics`）
- **修改前工作区未跟踪文件**（均保持原样、未删除也未混入提交）：
  - `?? docs/openai-astra-review-concerns-20261220.md`
  - `?? service/deployments/gemini-audit-20261211-3191cd7e/`
- **工具链环境说明**：
  - 本机 `rustup` 版本 `1.29.4` 对 `rust-toolchain.toml` 中 `stable-x86_64-pc-windows-msvc` 报错 `target tuple in channel name`；本机已安装默认工具链 `1.97.1-x86_64-pc-windows-msvc`，本轮全部验证通过显式 `RUSTUP_TOOLCHAIN=1.97.1-x86_64-pc-windows-msvc` 执行，未改动 `rust-toolchain.toml`。
  - 本机 Delphi 11 工具链（Embarcadero Studio 23.0 / DCC32 36.0）可用，验证编译全部输出至 `%TEMP%` 临时目录并在验证后清理，未覆盖仓库根目录 `ClaudeBridgeManager.exe`。

---

## 2. 修改前实际测试基线

在修改任何代码前，执行 `cargo test` 实测基线：

- **结果**：`57 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out`（耗时 `0.10s`）
- 与基线报告一致，确认起点无失败用例。

---

## 3. P0 / P1 / P2 各项目处理结果总览

| 编号 | 项目 | 处理状态 | 关键结果摘要 |
| --- | --- | --- | --- |
| P0-1 | 修复空参数被伪造为 `{}` | 已完成并验证 | 严格区分显式 `"{}"` 与缺失、`null`、非字符串、`""`、纯空白、非法 JSON、非对象 JSON；禁止伪造 `{}`。 |
| P0-2 | 统一非正常终止整批丢弃工具 | 已完成并验证 | Responses/Chat 的 JSON 与 SSE 四条路径遇到 `max_output_tokens`/`length`/`content_filter` 一律整批丢弃全部工具调用（即使单条参数合法），保留文本/拒答并一致映射 `stop_reason` 与诊断计数。 |
| P0-3 | 完善 Responses/Chat SSE 最终状态合并 | 已完成并验证 | 引入 `ToolLifecycleState` 状态机与 `reconcile_tool_item`/`reconcile_message_item`，修复 `in_progress`→`completed` 覆盖、始终合并 `response.completed.output`、校验 ID/名称/参数一致性、防重复与冲突静默覆盖；Chat SSE 同步校验索引/名称/ID/重复及 `finish_reason` 后异常块。 |
| P0-4 | 明确采用方案 A（终止整批校验） | 已完成并验证 | 坚持整批校验原子性，不按单个 `output_item.done` 提前下发副作用工具。 |
| P0-5 | 工具参数 16 KiB 分片与峰值内存控制 | 已完成并验证 | 新增共享 `PendingToolEmitter` + `next_tool_arg_chunk_end`（计入外层 JSON 转义增长并严守 UTF-8 字符边界），SSE 驱动按单事件懒发射并在 `content_block_stop` 时立即释放参数缓冲，零中间大副本。 |
| P0-6 | 单工具 8 MiB / 请求累计 16 MiB / 块数 256 限制 | 已完成并验证 | 使用 `checked_add` 防止整数溢出，增量与最终合并统一计费且不重复计费，超限立即终止并清空缓冲，报错绝不回显参数或源码。 |
| P0-7 | SSE 长时间缓冲期间标准 Anthropic `ping` 心跳 | 已完成但尚未真实上游验证 | 保留 Axum `KeepAlive::default()`，新增每 15 秒发送 `event: ping` / `{"type":"ping"}`；独立维护 `idle_deadline`（仅真实上游字节重置），心跳绝不掩盖上游空闲超时；断连即时释放资源。 |
| P0-8 | 推理预算默认关闭 | 已完成并验证 | 保持 `expand_reasoning_budget: false`，默认严格遵循客户端 `max_tokens`（仅执行模型硬上限钳位）。 |
| P0-9 | 小请求保护门槛 `>= 2048` 与预算诊断 | 已完成并验证 | 新增 `reasoning_budget_min_tokens`（默认 `2048`，向后兼容），`< 2048` 跳过扩展；明确 `reasoning_budget_cap` 不压低客户端原申请值；诊断区分原始/最终预算及跳过/钳位/取消/耗尽原因。 |
| P0-10 | 修复续接最终 wire 预算计算与 `max_input_tokens` 生效 | 已完成并验证 | 消除 `let _ = max_input;` 死代码；新增 `estimate_wire_input_tokens`（不把 `encrypted_content` 密文长度或图片 base64 误当真实文本 token），并在 `ResponsesReplay::prepare_with_client_system` 最终 wire 组装后重算预算与长上下文预警。 |
| P0-11 | 修复 `token_count` 假通过 | 已完成并验证 | 深度探测区分 `passed`/`degraded`/`failed`/`skipped`/`unverified`；Responses 降级为 `estimated-fallback` 明确标 `degraded` 并记录原因；Chat 无原生计数端点标 `skipped` 且不误报整体故障。 |
| P0-12 | 加强深度测试 8 项真实性校验 | 已完成但尚未真实上游验证 | 拆分为 8 项独立检查，SSE 走真实事件状态机解析，校验期望内容/终止状态/Schema/工具名与参数/第二轮确认/模型匹配，并将无 reasoning item 的续接标为 `unverified`。 |
| P0-13 | 控制深度测试耗时、费用与并发防重入 | 已完成并验证 | 基础 7 项采用低档位（`low`/`default`）且强制关闭 `expand_reasoning_budget`，第 8 项单独验证当前档位并按档位分配合理预算；服务端与 GUI 统一超时上限（150s/240s vs GUI 260s）；新增 `deep_probe_in_flight` 防重入（HTTP 409）；更新 GUI 确认弹窗。 |
| P1-动态 system | 动态 `system` 监控与累计膨胀保护 | 已完成但尚未真实上游验证 | 新增 `system_update_count`/`system_update_bytes`/`replay_input_estimated_tokens`/`replay_entry_bytes`/`long_context_warning`/`replay_reset_reason` 监控；支持 `system_update_max_bytes`（默认 512 KiB）与 `system_update_max_count`（默认 16）及缓存/上下文压力触发新段（`reset-system-bloat`/`reset-system-context-pressure`），无重置死循环、不伪造 reasoning、不记敏感原文。 |
| P1-Structured Outputs | 严格 Schema 契约对照官方文档审计 | 已完成并验证 | 保持严格 400 不改写；修复 `allOf` 漏拦、补齐 `properties`/`required` 去重与未知键、数组缺 `items`、`prefixItems`、本地 `$ref` 目标校验与禁 sibling、空无类型 schema 拒绝；保持与普通非严格函数工具隔离。 |
| P1-Windows 配置与 GUI | 大小写容错、严格重载详情、三态身份覆盖、保守匹配 | 已完成并验证 | Windows 先完全匹配后允许唯一大小写不敏感匹配并规范化保存，歧义/损坏仍拒切；重载 400 返回脱敏结构化文件/原因/当前路由/修复建议；三态身份覆盖（继承/强开/强关）兼容旧 `bridge-state.json`；补修 `messages_route.rs` 跳过 Markdown 代码块（```` ``` ```` / `~~~`）防止误改示例代码。 |
| P2-Persistent Reasoning | 架构边界、文档修正与原生透传核实 | 暂缓实现（`/v1/messages`） / 已完成并验证（原生透传与文档） | 不在 `/v1/messages` 中实现；修正 `PROVIDER_CONFIG.md` 对 `background: true` 非无条件必需及临时存储的准确描述；Mock 验证原生 `/v1/responses` 创建/查询/流续接/取消/删除全路径透传。 |

---

## 4. 确认存在的 Bug 及根本原因

1. **空/缺失/null 工具参数被静默伪造为 `{}`**（`src/openai_messages/common.rs:498`, `responses.rs:599`, `chat.rs:530`）
   - **根因**：`parse_tool_arguments_object()` 对 `trimmed.is_empty()` 直接返回 `Ok(json!({}))`，且 JSON/SSE 调用处普遍用 `.unwrap_or("")` 吞掉缺失或 `null` 字段，导致工具参数未输出即截断或上游协议异常时伪造空对象工具调用。
2. **非正常终止时仍可能下发可执行 `tool_use`**（`responses.rs:636, 1408`, `chat.rs:554, 884`）
   - **根因**：旧逻辑仅在检测到某条工具参数解析失败（`saw_truncated_tool` / `any_invalid`）时才丢弃工具。如果并行批次中前几条恰好合法 JSON 而整个响应因 `max_output_tokens`/`length`/`content_filter` 中断，仍会返回 `stop_reason: "max_tokens"` 或 `"refusal"` 并夹带可执行 `tool_use`；同时 Responses JSON 对 `content_filter` 的不完整参数返回了 502 错误而非正常截断丢弃。
3. **Responses SSE 最终状态合并缺陷**（`responses.rs:1079-1087, 1115, 1311-1356`）
   - **根因**：
     - `output_item.added` 置 `item_incomplete = true` 后，若 `output_item.done` 省略 `status` 则无法清零，且状态布尔旗标混杂；
     - `response.completed` 仅在 `self.text_blocks.is_empty() && self.tool_blocks.is_empty()` 时才读取 `response.output`，一旦之前收到任意文本或工具事件，终止事件中补充的权威完整工具/文本会被直接忽略；
     - 同一 `output_index` 的重复事件未校验 `name`/`id`/`call_id` 冲突；`output_item.done` 的消息文本不匹配被静默吞掉。
4. **SSE 大参数单帧与内存峰值/无请求级累计上限**（`common.rs:4`, `responses.rs:1460`, `chat.rs:941`, `mod.rs:961`）
   - **根因**：校验后的参数作为单条 `input_json_delta` 一次性序列化并全量缓存在 `Vec<Event>`/`VecDeque<Event>` 中；仅限制单工具 8 MiB，未限制多工具累计内存与空工具块数量；长缓冲期未发标准 Anthropic `ping`。
5. **`resolve_output_budget` 未生效 `max_input_tokens`、未对最终续接 wire 重算且缺少小请求门槛**（`capabilities.rs:662-708`, `responses.rs:116`, `continuation.rs:285`）
   - **根因**：代码中存在 `let _ = max_input;` 未使用；预算仅在原始 Anthropic 请求阶段按粗略字节数计算，未计入续接回放的历史消息、动态 developer 更新与工具目录；开启 `expand_reasoning_budget` 后 64–1024 token 的小辅助请求也会被放大数万 token；此外 `continue_wire` 在返回 `Err("reset-tools-unsupported")` 前已经原地修改了 `wire`。
6. **深度兼容测试假通过与高档位耗时费用放大**（`mod.rs:1233-1469`）
   - **根因**：`token_count` 只校验 HTTP 200 且 `> 0`，将 `estimated-fallback` 误报为 `passed`；`messages_sse` 用 `r2_body.contains("event: message_start")` 易被伪造字符串绕过；普通续接成功即使 `replayed_reasoning_items == 0` 也混同通过；全部检查机械沿用用户 `max`/`xhigh` 档位且用 64 token 预算易触发推理耗尽；缺少服务端并发防重入。
7. **Structured Outputs 严格校验遗漏官方禁止关键字 `allOf` 及若干边界**（`capabilities.rs:401-518`）
   - **根因**：`validate_openai_strict_schema()` 原实现把 `allOf` 当作支持的组合器递归放行，与 OpenAI 官方 Structured Outputs 文档明确不支持 `allOf` 冲突；同时缺少对 `required` 重复项/未声明键、对象缺失 `properties`、数组缺失 `items`、`prefixItems`、本地 `$ref` 目标存在性与禁止 sibling keywords、空无类型 schema 的校验。
8. **身份声明纠偏未跳过 Markdown 代码块**（`messages_route.rs:86`）
   - **根因**：`correct_client_declarations` 逐行检查行首，未跟踪 ```` ``` ```` / `~~~` 围栏代码块状态，若系统提示中包含带模型声明示例的代码块会误改代码块内容。
9. **Windows 配置文件名大小写不兼容与运行时身份覆盖压制体验问题**（`provider.rs:398`, `admin.rs:183,271,360`, `BridgeManagerMain.pas`）
   - **根因**：所有路径均严格按区分大小写 `==` 比较 `file_name`；GUI 仅有二态复选框，点击后在 `bridge-state.json` 写入显式布尔覆盖导致长期压制 JSON 文件原配置；重载失败报错未结构化展示损坏文件/当前路由/修复建议，且未做密钥脱敏防御。
10. **文档中对 Persistent Reasoning 的 `background: true` 描述失准**（`PROVIDER_CONFIG.md:51`）
    - **根因**：原描述将 `background: true` 写作与 `deadline: "24h"` 和 `clock` 同等无条件必需参数，未准确区分其支持无状态 HTTP/WebSocket 及 `background: true` 伴随上游临时存储的官方事实。

---

## 5. 实际修改的文件与关键函数

| 文件 | 关键函数 / 结构体 | 主要变更 |
| --- | --- | --- |
| `src/openai_messages/common.rs` | `parse_tool_arguments_object`, `parse_tool_arguments_value`, `check_tool_argument_size_budget`, `append_bounded_tool_arguments`, `next_tool_arg_chunk_end`, `PendingToolEmitter`, `estimate_wire_input_tokens`, `anthropic_ping_event`, `RequestBuildMeta` | 禁止伪造 `{}`；16 KiB UTF-8/转义感知分片与零拷贝借用序列化懒发射器；8 MiB/16 MiB/256 块上限；不把密文/图片 base64 当文本的最终 wire token 估算。 |
| `src/openai_messages/responses.rs` | `build_responses_request_with_meta`, `translate_responses_response_detailed`, `ToolLifecycleState`, `OpenResponsesToolBlock::merge_final_args`, `ResponsesStreamTranslator::process_frame_lazy`, `reconcile_tool_item`, `reconcile_message_item`, `resolve_tool_output_index`, `close_all_open_blocks`, `emit_terminal_stop` | 全路径 P0-1/P0-2/P0-3/P0-5/P0-6 实现；终止事件权威合并与冲突拒绝；懒分片入队。 |
| `src/openai_messages/chat.rs` | `build_chat_request_with_meta`, `map_chat_stop_reason`, `translate_chat_response_detailed`, `ChatStreamTranslator::process_frame_lazy`, `finalize_lazy` | 最终 wire 预算评估；P0-1/P0-2 严格策略；ID/名称/索引/`finish_reason` 冲突检查；共享 `PendingToolEmitter` 懒分片。 |
| `src/openai_messages/capabilities.rs` | `OpenAiModelCapabilities`, `OpenAiProfileOptions`, `parse_openai_options`, `validate_openai_strict_schema`, `resolve_output_budget` | 增加 `long_context_threshold: Some(272_000)`、`reasoning_budget_min_tokens`（2048）、`system_update_max_bytes`/`count`；修复 `max_input_tokens` 约束与小请求跳过；对照官方文档全面修订严格 Schema 校验。 |
| `src/openai_messages/continuation.rs` | `ResponsesContinuation`, `ResponsesReplay::prepare_with_client_system`, `continue_wire`, `remember` | `candidate_wire` 防止 reset 污染原 wire；续接完成后对最终 wire 重算预算；动态 `system` 监控与 `reset-system-bloat`/`reset-system-context-pressure` 累计保护。 |
| `src/openai_messages/diagnostics.rs` | `OpenAiDiagnosticRecord`, `OpenAiDiagnosticsStore::snapshot_json` | 新增 `budget` 对象及 `system_update_count`/`system_update_bytes`/`replay_input_estimated_tokens`/`replay_entry_bytes`/`long_context_warning`/`replay_reset_reason`（全脱敏）。 |
| `src/openai_messages/mod.rs` | `compute_diagnostic_flags`, `handle_count_tokens_detailed`, `handle_create_message_with_timeout`, `OpenAiSseDriver`, `build_anthropic_sse_stream_from_bytes`, `parse_and_validate_anthropic_sse_probe`, `run_deep_compatibility_probe` | SSE 独立 `idle_deadline` + 15s `ping` 心跳 + 懒发射驱动；5 状态 8 项深度兼容探测（低档位基线 + 独立验证当前档位 + 隔离缓存/诊断）。 |
| `src/core.rs`, `src/runtime.rs` | `AppState::deep_probe_in_flight` | 进程级深度探测防重入锁集合。 |
| `src/provider.rs` | `sanitize_profile_error_message`, `ProfileNameMatch`, `match_by_file_name_with_policy`, `find_profile_by_name`, `find_profile_mut_by_name`, `lookup_state_map_entry_with_policy`, `remove_state_map_case_variants`, `restore_profile_settings_with_policy`, `load_profiles_detailed` | Windows 精确优先 + 唯一大小写不敏感匹配与规范名恢复；歧义/损坏拒切；全链路配置错误脱敏。 |
| `src/admin.rs` | `provider_profile_json`, `admin_set_active_profile`, `admin_reload_profiles`, `admin_set_identity_override`, `set_profile_effort`, `admin_profile_test`, `admin_profile_deep_test`, `DeepProbeGuard` | 统一使用 `find_profile_by_name`；三态身份覆盖 API 与元数据；重载 400 结构化错误；深度测试 409 防重入 RAII 守卫。 |
| `src/messages_route.rs` | `correct_client_declarations` | 跟踪 Markdown 围栏代码块（```` ``` ```` / `~~~`），避免改写代码块内示例声明。 |
| `gui/delphi11/ClaudeBridgeManager/BridgeManagerMain.pas` | `BuildUi`, `UpdateEffortControl`, `IdentityOverrideSelected`, `UpdateIdentityOverrideAsync`, `DeepTestClick`, `DeepTestProfileAsync`, `FormatReloadError`, `FetchDiagnosticsAsync` | 三态身份覆盖下拉框及生效值/来源展示；深度测试确认弹窗与 5 状态结果渲染（超时 260s）；结构化重载错误提示与启动跳过坏文件告警；诊断行新增预算与 system 更新摘要（UTF-8 BOM + CRLF 完整保留）。 |
| `PROVIDER_CONFIG.md` | 配置字段表、参数兼容性、管理接口与诊断说明 | 修正 Persistent Reasoning 官方契约描述，补充本轮新配置项与行为说明。 |
| `src/openai_messages/phase2_tests.rs`（新增）及 `astra_tests.rs`/`continuation_tests.rs`/`tests.rs` | 12 个综合 Phase 2 回归测试模块 | 覆盖 A–F 全部要求场景。 |

---

## 6. 工具调用完整性保障机制

1. **参数解析严格化（`parse_tool_arguments_object` / `parse_tool_arguments_value`）**：
   - 仅当上游显式提供合法 JSON 对象字符串（含显式 `"{}"`）时才视为合法参数。
   - 缺失 `arguments`、`null`、非字符串、`""`、纯空白、截断 JSON、非对象 JSON（数组/字符串/数字/布尔/`null`）在正常完成路径一律返回明确协议错误（HTTP 502 / SSE `error`），绝不伪造 `{}`。
2. **四路径统一整批丢弃（Responses JSON / Responses SSE / Chat JSON / Chat SSE）**：
   - 遇到 `max_output_tokens` / `length`（映射 `stop_reason: "max_tokens"`）或 `content_filter`（映射 `stop_reason: "refusal"`）时，保留已产生文本与拒答，**整批丢弃本轮全部未下发工具调用**（即使部分或全部已合法），设置 `tool_call_count = 0`、`saw_truncated_tool = true`，并禁止进入续接缓存。
   - 遇到 `failed`、`cancelled`、传输中断、异常 EOF 时，明确报错并清空缓冲，严禁伪装成正常完成。
3. **Responses SSE 生命周期状态机（`ToolLifecycleState`）**：
   - 跟踪 `InProgress` / `Incomplete` / `Completed`、`explicit_in_progress`、`args_present`、`args_was_null`、`args_finalized`。
   - `output_item.done` 与 `response.completed.output` 始终与已接收事件合并对账：覆盖中间 `in_progress` 状态、补全仅在终止事件中出现的完整工具与文本、按 `output_index` / `item_id` / `call_id` 去重防漏、对 ID/名称/参数矛盾立即报错。
   - 仅在 `response.completed` 且全批工具逐一通过状态与 JSON 对象校验后，才统一下发。

---

## 7. SSE 分片策略、内存限制与心跳机制

- **方案选型**：坚持**方案 A**（终止事件全批校验通过后统一下发），确保并行 `Write`/`Edit`/`Bash` 工具批次的原子性。
- **分片策略（`next_tool_arg_chunk_end`）**：
  - 目标分片大小：`TOOL_ARGS_SSE_CHUNK_TARGET_BYTES = 16 KiB`（`16_384` 字节）。
  - 按 `char_indices()` 步进，严格保持 UTF-8 字符边界（中文、emoji 绝不断裂）；同时按 `json_escaped_char_len` 累加外层 JSON 转义体积（`"`/`\`/`\n`/`\r`/`\t` 计 2 字节，控制字符计 6 字节），确保单帧序列化体积可控。
  - 小参数（转义后 `<= 16 KiB`）保持单条 `input_json_delta` 不强行拆分；所有分片拼接后与原始参数逐字节完全一致，无二次转义。
  - 使用借用 `&str` 的零拷贝序列化结构 `ContentBlockDeltaPayload<'a>`，避免为每片构造额外 `Value::String` 副本。
- **峰值内存控制（`PendingToolEmitter` + `OpenAiSseDriver`）**：
  - 校验完成后将 `tool_blocks` 中的 `accumulated_args: String` 直接 move 进 `PendingToolEmitter`（零拷贝），并在 `OpenAiSseDriver` 中每次 `poll_next` 仅生成 **1 条** `Event`；单工具 `content_block_stop` 发出后立即 `drop(finished)` 释放其参数字符串内存。
- **缓冲上限**：
  - 单工具参数上限：`8 MiB`（`MAX_STREAMED_TOOL_ARGUMENT_BYTES`）
  - 单请求累计工具参数上限：`16 MiB`（`MAX_TOTAL_TOOL_ARGUMENT_BYTES`）
  - 单请求最大缓冲工具块数：`256`（`MAX_BUFFERED_TOOL_BLOCKS`）
  - 所有检查均使用 `checked_add` 防溢出，增量追加与 `merge_final_args` 仅对新增 `suffix` 计费（不重复计费），超限立即终止并清空缓冲，报错绝不含参数内容。
- **长缓冲心跳（P0-7）**：
  - 保留 Axum `KeepAlive::default()`，并每 15 秒在下游静默期间发送标准 Anthropic `event: ping` / `{"type":"ping"}`。
  - 上游空闲超时由独立的 `idle_deadline: Pin<Box<Sleep>>` 控制，仅收到真实上游字节时重置，心跳绝不掩盖上游卡死；客户端断开时 `OpenAiSseDriver` 立即 Drop，取消上游流、释放内存并记录 `error_category: "cancelled"`。

---

## 8. 推理预算最终计算规则

1. **默认策略**：`expand_reasoning_budget: false`，严格按客户端 `max_tokens` 发送，仅在超出模型硬输出上限（如 Astra `128,000`）时钳位并标记 `clamped_max_output_tokens`。
2. **显式开启扩展**：
   - 当 `requested_max_tokens < reasoning_budget_min_tokens`（默认 `2048`）时，跳过扩展并记录 `budget_expansion_skipped_small_request`。
   - 当 `requested_max_tokens >= reasoning_budget_min_tokens` 且存在有效推理档位时，按档位追加余量：`low +4096`、`medium +8192`、`high +16384`、`xhigh +32768`、`max +49152`。
   - `reasoning_budget_cap` 仅约束自动扩展上限（`candidate.min(cap.max(requested_max_tokens))`），绝不无故压低客户端原申请值。
   - **最终 wire 重算**：Chat 在完整请求体组装后、Responses 在 `ResponsesReplay::prepare_with_client_system` 合并续接历史/动态 `developer`/`configuration_update`/`additional_tools`/工具目录后，统一通过 `estimate_wire_input_tokens` 估算最终输入规模（对 `reasoning.encrypted_content` 仅计 64 token 结构开销 + `summary`，对 base64 图片按每图 1024 token 估算，绝不把密文或像素字节当真实文本 token）。
   - 若估算输入达到 `effective_max_input`（如 Astra `922,000`）或剩余上下文窗口 `<= requested_max_tokens`，自动取消扩展并记录 `budget_expansion_cancelled_for_context`（及 `estimated_input_exceeds_max_input`），不以不精确本地估算误拒合法请求；估算输入超过 `272,000` 时记录 `long_context_warning`。
   - 严禁自动重试预算耗尽的生成请求，也不额外发起付费计数调用。

---

## 9. 深度兼容测试结果判定与成本控制规则

- **5 种明确状态**：
  - `passed`：上游原生能力真实校验通过。
  - `degraded`：上游原生能力不可用/超时，但本地降级路径可用（如 Responses `/v1/responses/input_tokens` 返回 404/500/超时后降级为 `estimated-fallback`）。
  - `failed`：功能、协议、内容、Schema、模型不匹配、预算耗尽或超时错误。
  - `skipped`：协议或模型不适用（如 Chat Completions 的 `token_count` 与 `encrypted_reasoning_replay`，或不支持 Structured Outputs 的旧模型）。
  - `unverified`：缺少足够证据（如 Responses 普通历史续接成功但上游未返回任何 reasoning item，`replayed_reasoning_items == 0`）。
- **总体状态汇总**：存在 `failed > 0` 或 `passed == 0` → `error`；否则若 `degraded > 0` → `degraded`；否则若 `unverified > 0` → `unverified`；全通过（允许合理 `skipped`）→ `ok`。
- **8 项检查明细**：
  1. `messages_json`（校验 HTTP 200、`type=="message"`、`stop_reason=="end_turn"`、期望文本 `"READY"`、模型匹配）
  2. `messages_sse`（使用 `SseFrameDecoder` 逐帧解析并校验 Anthropic SSE 严格事件顺序、块闭合、`stop_reason`、期望文本 `"STREAM_OK"`、模型匹配）
  3. `token_count`（区分 `openai-native` → `passed`、Responses `estimated-fallback` → `degraded` 含 `fallback_reason`、Chat → `skipped`）
  4. `structured_outputs`（严格解析返回文本 JSON 是否匹配 `{"ok": true}` 契约）
  5. `tool_call`（校验 `stop_reason=="tool_use"`、`name=="echo_probe"`、`input=={"value":"ping"}`）
  6. `tool_continuation`（第二轮回传 `"pong"`，校验 `stop_reason=="end_turn"`、确认内容含 `"pong"`、Responses 头 `x-claude-bridge-reasoning=="replayed"`）
  7. `encrypted_reasoning_replay`（复用第 5/6 轮零额外调用；独立报告 `turn1_returned_reasoning_items` 与 `replayed_reasoning_items`，为 0 时标 `unverified`）
  8. `selected_reasoning_effort`（独立按用户实际档位和档位自适应预算 `256/512/1024/2048/4096` 验证，区分 `effort_unsupported` 与 `reasoning_exhausted_budget`）
- **耗时、费用与隔离保护**：
  - 基础 7 项使用克隆配置并降档至 `low`（不支持则 `default`），所有探测配置强制 `expand_reasoning_budget = false`。
  - 独立临时 `isolated_cache` 与 `isolated_diag`，零污染生产缓存/诊断/持久化配置。
  - 单项超时 45s（高档位第 8 项 90s），整体超时 150s（`xhigh`/`max` 240s），与 GUI `260000 ms` 对齐；`AppState::deep_probe_in_flight` 防止并发重复探测（返回 HTTP 409）。

---

## 10. 动态 `system` 膨胀保护方案

- **保留既有正确特性**：原始前缀稳定、加密 reasoning 保留、删除原始业务 `system` 触发 `reset-system-removed`、工具定义变更重置、`configuration_update` / `additional_tools` / `allowed_tools` 沿用，不做有损语义摘要或静默裁剪。
- **监控指标（全脱敏）**：在 `OpenAiDiagnosticRecord` / `/admin/openai/diagnostics` 记录 `system_update_count`、`system_update_bytes`、`replay_input_estimated_tokens`、`replay_entry_bytes`、`long_context_warning`、`replay_reset_reason`，不记录任何 system 原文、用户代码或密文。
- **累计保护策略**：
  - 仅在 `system` 内容实际变化时累加计数与体积（重复相同 `system` 零累加）。
  - 保护条件（可配置，默认保守）：
    - 累计追加字节 `> system_update_max_bytes`（默认 `512 KiB`）；或
    - 累计追加次数 `> system_update_max_count`（默认 `16` 次）；或
    - 缓存条目接近 `3/4 * REPLAY_ENTRY_BYTES`（`6 MiB`）；或
    - 变更导致回放后估算输入达到模型有效最大输入上限（触发 `reset-system-context-pressure`）。
  - 触发时记录 `reset-system-bloat` / `reset-system-context-pressure`，使用当前客户端完整可见历史 + 最新 `system` 构建全新请求段（零可见历史丢失、不伪造 encrypted reasoning）；新段完成后计数清零，后续请求在新段正常续接，避免重置死循环。

---

## 11. GUI（Delphi 11 `ClaudeBridgeManager`）修改说明

- **编码与兼容性**：已校验 `BridgeManagerMain.pas` 保持 **UTF-8 with BOM（`EF BB BF`）+ CRLF（`BareLF=0`）**，所有中文资源无乱码。
- **三态身份覆盖管理**：原二态复选框改为 `FIdentityLabel` + `FIdentityBox` 三态下拉框（`继承配置文件（默认开/关）` / `强制开启` / `强制关闭`），实时展示最终生效值与来源（配置文件 vs 运行时覆盖），选择「继承配置文件」发送 `mode: "inherit", enabled: null` 清除 `bridge-state.json` 运行时覆盖。
- **深度兼容测试确认与结果展示**：
  - 确认弹窗明确展示实际模型、当前选定档位、基础检查使用档位、预计调用次数（Responses 约 7 次 / Chat 约 6 次）、预计耗时范围与可能产生费用提示（不承诺无依据的精确金额）。
  - HTTP 超时从 `180000 ms` 调整至 `260000 ms`，与服务端 240s 上限一致；支持 HTTP 409 防重入友好提示；日志完整渲染 5 种状态（通过/降级/失败/跳过/未验证）及单项原因摘要。
- **严格重载失败与坏配置提示**：解析后端 400 结构化 JSON，在日志与弹窗清晰展示损坏文件名、具体原因、当前仍生效配置及修复建议，并在状态轮询中去重提示启动时跳过的损坏配置文件。
- **运行诊断输出增强**：展示最近请求的预算变化（`requested->effective`）、动态 `system` 更新次数/字节及长上下文预警标记。

---

## 12. OpenAI 官方文档核对结果与来源链接

本轮通过公开官方文档 Markdown 端点逐一核对（日期：2026-12-20）：

| 协议主题 | 官方最新事实 | 桥接器状态 | 验证级别 | 官方来源链接 |
| --- | --- | --- | --- | --- |
| `gpt-6.3-astra` 规格 | Context `1,050,000`、Max Input `922,000`、Max Output `128,000`、长上下文计费门槛 `>272,000` input tokens | 已集中维护于 `capabilities.rs` | 官方确认 + 单元/Mock 验证 | https://developers.openai.com/api/docs/models/gpt-6.3-astra |
| Responses vs Chat 推理档位 | Responses 支持 `low/medium/high/xhigh/max`；Chat Completions 支持 `low/medium/high/xhigh`（`max` 可返回 400 `unsupported_value`）；默认均为 `medium`；不支持 `none` | 已按协议区分档位列表与校验 | 官方确认 + 单元/Mock 验证（真实网关待验） | https://developers.openai.com/api/docs/guides/reasoning |
| `temperature` / `top_p` | 推理模型（含 GPT-6.3-Astra/GPT-6.2/GPT-5/o-series）不支持自定义采样参数（Responses 下甚至 `top_p=1` 也可 400） | 校验类型后自动省略并标记诊断头 | 官方确认 + 单元/Mock 验证 | https://developers.openai.com/api/docs/guides/reasoning |
| `max_output_tokens` | 包含内部 reasoning tokens、格式控制 token 与可见输出；耗尽返回 `status: "incomplete", incomplete_details.reason: "max_output_tokens"` | 默认不放大；支持 `>=2048` 门槛扩展与耗尽诊断 | 官方确认 + 单元/Mock 验证 | https://developers.openai.com/api/docs/guides/reasoning |
| `reasoning.context` | 支持 `auto`/`current_turn`/`all_turns` 控制跨轮 reasoning 复用 | 已支持配置与透传 | 官方确认 + 单元/Mock 验证（真实网关待验） | https://developers.openai.com/api/docs/guides/reasoning |
| `configuration_update` / `additional_tools` / `allowed_tools` | GPT-6.2+ / Astra 通过追加输入项与 `allowed_tools` 保持前缀不变以保护 prompt cache 与 reasoning | 已在 `continuation.rs` 实现（仅限已确认支持的 GPT-6.2/6.3-Astra） | 官方确认 + 单元/Mock 验证（真实网关待验） | https://developers.openai.com/api/docs/guides/keep-prefix-unchanged |
| `reasoning.encrypted_content` + `store: false` | 无状态续接需 `store: false` + `include: ["reasoning.encrypted_content"]` 并按原序回放全部 output items；前缀变更会触发 `input_transformations` 移除 reasoning | 已完整实现并在检测 `input_transformations` 时拒绝缓存 | 官方确认 + 单元/Mock 验证（真实上游待验） | https://developers.openai.com/api/docs/guides/reasoning |
| Structured Outputs (`strict: true`) | 根必须 `type: "object"`（禁根 `anyOf`/`$ref`）；每对象须有 `properties`、`additionalProperties: false` 与完整唯一 `required`；支持 `$defs`/`definitions`/`$ref`/递归/嵌套 `anyOf`/字符串数值数组约束；**明确不支持 `allOf`/`not`/`oneOf`/`if`/`then`/`else`/`dependentRequired`/`dependentSchemas`** | 本轮修正 `allOf` 漏拦及多项校验细节，绝不静默改写 | 官方确认 + 单元/Mock 验证 | https://developers.openai.com/api/docs/guides/structured-outputs |
| `/v1/responses/input_tokens` | 接受与 `responses.create` 相同的 `model`/`input`/`tools`/`text` 等参数（不含 `max_output_tokens`），返回 `input_tokens` | 已完整映射；降级明确标 `degraded` | 官方确认 + Mock 验证（真实网关待验） | https://developers.openai.com/api/docs/guides/token-counting |
| Persistent Reasoning & Background | `reasoning.experimental.persistent.deadline: "24h"` 与固定 `reasoning.effort` 互斥，必须含 hosted `{"type":"clock"}` 工具；支持 stateless HTTP（`store: false`）与 WebSocket；`background: true` 适用于长异步任务且即使 `store: false` 仍在上游临时加密存储；支持 `GET /v1/responses/{id}` 与 `POST /v1/responses/{id}/cancel` | `/v1/messages` 暂不启用；原生 `/v1/responses` 全路径透传已核实，文档已勘误 | 官方确认 + 本地 Mock 验证 | https://developers.openai.com/api/docs/guides/persistent-reasoning<br>https://developers.openai.com/api/docs/guides/background |

**与最新官方文档的一致性结论**：未发现官方文档与本次任务提示词存在实质冲突；发现并修正了原代码允许 `allOf` 以及原 `PROVIDER_CONFIG.md` 将 `background: true` 写为所有 Persistent Reasoning 无条件必选项的两处偏差。

---

## 13. 新增回归测试清单（`src/openai_messages/phase2_tests.rs`）

1. `phase2_a_empty_missing_null_whitespace_invalid_and_non_object_tool_arguments`：覆盖显式 `"{}"` 及缺失/`null`/`""`/纯空白/截断 JSON/数组/字符串/数字/布尔/`null` 非对象参数在 4 条路径上的严格行为。
2. `phase2_a_abnormal_termination_drops_entire_tool_batch_across_all_four_paths`：覆盖 `max_output_tokens`/`length` 与 `content_filter` 下即使全部工具参数合法也整批丢弃、仅具工具名无参数即截断、`failed`/`cancelled`/异常 EOF 显式报错。
3. `phase2_a_responses_and_chat_sse_lifecycle_merging_duplicates_and_conflicts`：覆盖 `in_progress`→`completed` 转换、`response.completed.output` 在已有文本/工具后的权威合并、重复 `done`/`completed` 幂等、增量与终值矛盾、名称/ID/`finish_reason` 冲突及 `finish_reason` 后异常增量拒绝。
4. `phase2_b_sse_large_tool_arguments_chunking_utf8_escapes_and_exact_reassembly`：覆盖小参数不拆、16 KiB-1/16 KiB/16 KiB+1、64 KiB、256 KiB、1 MiB、中文/emoji 跨边界、大量引号/反斜杠/换行外层体积受控、懒发射与拼接逐字节一致（Responses + Chat）。
5. `phase2_b_tool_argument_per_tool_8mib_and_request_16mib_and_block_count_limits`：覆盖单工具精确 8 MiB 边界且多次 finalize 不重复计费、8 MiB+1 拒绝且不泄漏源码、多工具 3×6 MiB 超 16 MiB 拒绝无泄漏、超过 256 空工具块拒绝。
6. `phase2_b_sse_ping_heartbeat_independent_of_idle_timeout_and_client_drop`：覆盖长静默工具缓冲期发送标准 `ping`（无虚假文本/半成品工具）、`ping` 不掩盖上游空闲超时、客户端断开即刻释放上游流并记录 `cancelled`。
7. `phase2_c_reasoning_budget_thresholds_efforts_caps_limits_and_post_replay`：覆盖默认关闭、64/128/256/512/1024/2047 跳过与 2048+ 全档位扩展、`cap` 不压低原预算、Astra 128k 硬上限与 `u64::MAX` 溢出保护、`max_input_tokens=922k` 取消扩展、续接后最终 wire 重算以及 200 KiB 密文不被误算为 5 万 token。
8. `phase2_d_deep_probe_status_matrix_isolation_concurrency_and_effort_control`：覆盖原生计数成功/404/超时降级、Chat `skipped` 不误报故障、不完整 SSE 与伪造字符串绕过失败、模型不匹配失败、无 reasoning item 标 `unverified`、真实加密 reasoning 标 `passed`、档位不支持与预算耗尽区分、Structured Outputs 失败、全局扩展开关不影响探测、并发 409 防重入、零缓存/诊断污染。
9. `phase2_e_dynamic_system_monitoring_bloat_protection_and_segment_rebuild`：覆盖重复 `system` 零增量、少量变更正常续接、超阈值触发 `reset-system-bloat` 重建新段（保留全部可见历史与最新 system、不伪造 reasoning）及新段后无重置循环。
10. `phase2_e_strict_schema_audit_valid_and_invalid_cases`：覆盖合法复杂嵌套/可空对象/`$defs`/`$ref`/自递归 `#`/`anyOf` 与 13 类非法严格 Schema（含 `allOf`、`prefixItems`、可空对象缺 `additionalProperties: false`、`$ref` sibling/缺失目标、重复/未声明 `required`），以及普通非严格工具不受误拦。
11. `phase2_e_windows_case_matching_strict_reload_three_state_identity_and_conservative_matching`：覆盖 Windows 唯一大小写恢复、非 Windows 严格大小写、歧义/损坏拒切、严格重载结构化 400 无密钥泄漏、三态身份覆盖切换与持久化清理、Markdown 代码块/项目符号/自定义角色/未知模型名保守保护。
12. `phase2_f_native_responses_passthrough_supports_persistent_reasoning_lifecycle`：覆盖原生 `/v1/responses`（含显式 `endpoint` 覆盖）透传创建（不注入 `reasoning.effort`）、查询/流续接参数、取消与删除。

---

## 14. 编译结果与测试实际通过数量

| 检查项 | 命令 | 实际结果 |
| --- | --- | --- |
| Rust 类型检查 | `cargo check`（`1.97.1-x86_64-pc-windows-msvc`） | 通过（`exit=0`，0 warnings） |
| Rust Clippy | `cargo clippy --all-targets -- -D warnings` | 通过（`exit=0`，0 warnings） |
| Rust 全量测试 | `cargo test` | **69 passed; 0 failed; 0 ignored**（基线 57 + 新增 12；Gemini/DeepSeek/Anthropic/原生转发/Windows 服务相关回归全部通过） |
| Rust 格式化检查 | `rustfmt --edition 2021 --check src/openai_messages/phase2_tests.rs` / `cargo fmt --check` | 新增文件 `phase2_tests.rs` 100% 通过；存量历史文件存在基线格式差异（按原则未做大规模无关格式化） |
| Rust Release 编译 | `cargo build --release` | 通过（`exit=0`，产出 `target/x86_64-pc-windows-msvc/release/claude-bridge.exe`） |
| Delphi 11 Release 编译 | `msbuild ClaudeBridgeManager.dproj /p:Config=Release /p:Platform=Win32 /p:DCC_ExeOutput=<TEMP>` | 通过（`exit=0`，Embarcadero DCC32 36.0，2571 行，0 errors，0 warnings；临时目录已清理，未覆盖正式 `ClaudeBridgeManager.exe`） |
| 独立端口 Release 冒烟 | 临时端口 + 独立配置目录 + 本地 Mock Server 启动 Release `claude-bridge.exe` | 通过（`ISOLATED_SMOKE_OK chunks=6 bytes=46015 deep_status=degraded`，优雅停机退出码 0，临时目录已清理，运行中服务 PID 17728 未受影响） |

---

## 15. 未解决的问题及具体原因

1. **真实 `gpt-6.3-astra` 上游及第三方中转网关在线联调尚未执行**：严格遵守本次禁止调用真实付费模型 API 与禁止修改运行中服务的约束，全部网络测试均在本地 Mock HTTP Server 完成。
2. **历史 Rust 存量文件的 `cargo fmt --check` 差异未全局重排**：为遵守“避免大规模无关格式化、不扩大 diff 污染”原则，仅对新增文件执行了 `rustfmt --edition 2021`，既有历史文件的格式风格未做全仓重排。
3. **`rust-toolchain.toml` 渠道名未修改**：本机 `rustup 1.29.4` 拒绝 `stable-x86_64-pc-windows-msvc` 写法，属环境/仓库既有配置，本轮未做范围外改动，通过 `RUSTUP_TOOLCHAIN=1.97.1-x86_64-pc-windows-msvc` 正常完成全部编译与验证。

---

## 16. 尚需真实上游验证的能力

以下能力已按 OpenAI 官方最新文档实现并通过本地 Mock 验证，部署后需在授权情况下使用真实上游验证：

1. 真实官方/兼容网关对 `gpt-6.3-astra` 的 `reasoning.effort: "max"`（Responses）、`reasoning_effort: "xhigh"`（Chat）及 `reasoning.context` 的支持度。
2. 真实上游在 `store: false` + `include: ["reasoning.encrypted_content"]` 下实际返回 `reasoning` item、跨轮回放与 `input_transformations` 行为，以及 `configuration_update` / `additional_tools` / `allowed_tools` 在目标中转网关上的兼容性。
3. 真实上游 `/v1/responses/input_tokens` 是否可用（或触发 `degraded` 降级）。
4. Claude Code 真实客户端消费每 15 秒 `event: ping` 心跳及多片 16 KiB `input_json_delta` 在 30–90 秒大文件编辑中的实际 UI 与超时表现。
5. Claude Code 真实长会话中 `system` 变更频率及默认 `512 KiB / 16 次` 膨胀保护阈值在实际工作负载中的最优调优值。
6. 真实原生 OpenAI SDK 通过 `/v1/responses` 透传执行 Persistent Reasoning（含 WebSocket `response.steer` 及 `background: true` 轮询/取消）的端到端行为。

---

## 17. 本地 Git 提交哈希与最终 Git 状态

- **修改前基线**：`7f4dc2b`（`feat(openai): deep GPT-6.3-Astra adaptation, failover protection, and diagnostics`）
- **本轮本地提交**（均仅在本地 `main`，未执行 `git push`）：
  1. `c2a154a`（`c2a154a356763e2673477ee3eb69fcc225bea297`）— `fix(openai): harden Astra tool safety, SSE chunking, budget control, probe accuracy, and config recovery`
  2. `f245d40`（`f245d406a65c3874381ac673e2a7bc86d50d2813`）— `feat(gui): add three-state identity override, detailed reload errors, and 5-state deep probe UI`
  3. 本报告及 `PROVIDER_CONFIG.md` 将作为第 3 个文档提交紧随其后（详见最终汇报中的 `git log -n 5` 输出）。
- **未改动保留项**：`docs/openai-astra-review-concerns-20261220.md` 与 `service/deployments/gemini-audit-20261211-3191cd7e/` 保持原样未纳入提交；`ClaudeBridgeManager.exe` 及用户正式配置目录未改动。

---

## 18. 后续正式部署、备份、冒烟测试与回滚建议

1. **部署前备份**：
   - 将当前运行中的 `C:\Program Files\ClaudeCodeBridge\claude-bridge.exe`、仓库根目录 `ClaudeBridgeManager.exe` 以及 `%USERPROFILE%\.claude\bridge-providers\` 与 `bridge-state.json` 完整备份至 `service/deployments/astra-phase2-backup-YYYYMMDD/`。
2. **正式构建与替换**：
   - 使用 `gui\delphi11\ClaudeBridgeManager\build-gui.cmd` 编译最新 `ClaudeBridgeManager.exe`（先关闭正在运行的旧管理器窗口）。
   - 停止 `ClaudeCodeBridge` 服务，将 `target\x86_64-pc-windows-msvc\release\claude-bridge.exe` 替换至 `C:\Program Files\ClaudeCodeBridge\claude-bridge.exe`，重新启动服务。
3. **部署后冒烟与授权探测**：
   - 检查 `GET /health`（`routing_ready: true`）与 `GET /admin/status`（确认活动配置与三态身份覆盖正常）。
   - 在模型中心先执行一次基础「测试选中模型」校验模型匹配与鉴权，再按需在确认弹窗同意后执行一次「深度兼容测试」，重点观察 `token_count`（`passed` 还是 `degraded`）、`encrypted_reasoning_replay`（`replayed_reasoning_items` 实际数量）与 `selected_reasoning_effort`。
   - 用 Claude Code 执行一次真实大文件 `Write`/`Edit` 工具调用与多轮工具续接，观察 `/admin/openai/diagnostics` 中 `budget`、`continuation` 与 `system_update_count`。
4. **快速回滚**：
   - 若遇到网关不兼容或异常，停止 `ClaudeCodeBridge` 服务，将备份目录中的旧版 `claude-bridge.exe` 与 `ClaudeBridgeManager.exe` 还原并重启服务；因 `bridge-state.json` 完全保持向前/向后兼容，无需手工迁移状态文件。

---

## 19. 验收表

| 项目 | 状态 | 代码位置 | 测试证据 | 剩余风险 |
| --- | --- | --- | --- | --- |
| P0-1 禁止空/缺失/null 工具参数伪造 `{}` | 已完成并验证 | `src/openai_messages/common.rs`, `responses.rs`, `chat.rs` | `phase2_a_empty_missing_null_whitespace_invalid_and_non_object_tool_arguments`（4 路径 × 12 用例） | 极少数非标中转若对无参工具只发 `""` 而非 `"{}"` 会按协议错误拦截 |
| P0-2 非正常终止整批丢弃工具（4 路径一致） | 已完成并验证 | `src/openai_messages/responses.rs`, `chat.rs` | `phase2_a_abnormal_termination_drops_entire_tool_batch_across_all_four_paths` | 无已知本地风险 |
| P0-3 Responses/Chat SSE 终态合并与状态机 | 已完成并验证 | `src/openai_messages/responses.rs`, `chat.rs` | `phase2_a_responses_and_chat_sse_lifecycle_merging_duplicates_and_conflicts` | 需真实网关观察非标 SSE 事件顺序 |
| P0-4/5/6 方案 A + 16 KiB 分片 + 8/16 MiB 缓冲上限 + 懒发射 | 已完成并验证 | `src/openai_messages/common.rs`, `responses.rs`, `chat.rs`, `mod.rs` | `phase2_b_sse_large_tool_arguments_chunking_utf8_escapes_and_exact_reassembly`, `phase2_b_tool_argument_per_tool_8mib_and_request_16mib_and_block_count_limits`, Release 独立冒烟（46 KB 拆 6 片） | 需真实 Claude Code 观察超大编辑的交互流畅度 |
| P0-7 SSE 15s `ping` 心跳与独立超时 | 已完成但尚未真实上游验证 | `src/openai_messages/common.rs`, `mod.rs` | `phase2_b_sse_ping_heartbeat_independent_of_idle_timeout_and_client_drop` | 需实测确认客户端与本地代理对 `event: ping` 的长静默保活效果 |
| P0-8/9/10 预算默认关闭、`>=2048` 门槛、最终 wire 重算与 `max_input_tokens` | 已完成并验证 | `src/openai_messages/capabilities.rs`, `common.rs`, `responses.rs`, `chat.rs`, `continuation.rs`, `diagnostics.rs` | `phase2_c_reasoning_budget_thresholds_efforts_caps_limits_and_post_replay` | 本地估算非上游权威计数，极端多模态/特殊 tokenizer 场景以实际响应 usage 为准 |
| P0-11/12/13 深度测试 5 状态、8 项真实验证、低档位基线与防重入 | 已完成但尚未真实上游验证 | `src/openai_messages/mod.rs`, `src/admin.rs`, `src/core.rs`, `BridgeManagerMain.pas` | `phase2_d_deep_probe_status_matrix_isolation_concurrency_and_effort_control`, `p2_diagnostics_privacy_and_deep_compatibility_probe_isolation`, Release 独立冒烟 | 尚未对真实 Astra 上游发起实网探测 |
| P1 动态 `system` 监控与累计膨胀保护 | 已完成但尚未真实上游验证 | `src/openai_messages/continuation.rs`, `capabilities.rs`, `diagnostics.rs` | `phase2_e_dynamic_system_monitoring_bloat_protection_and_segment_rebuild` | 默认阈值（512 KiB / 16 次）需结合真实长会话统计微调 |
| P1 Structured Outputs 严格 Schema 审计 | 已完成并验证 | `src/openai_messages/capabilities.rs` | `phase2_e_strict_schema_audit_valid_and_invalid_cases`, `p1_structured_outputs_mapping_validation_continuation_and_model_gating` | 若外部插件发出 Anthropic 非严格 Schema 将按决策直接 400 |
| P1 Windows 大小写容错、严格重载详情、三态身份覆盖、保守匹配与代码块保护 | 已完成并验证 | `src/provider.rs`, `src/admin.rs`, `src/messages_route.rs`, `BridgeManagerMain.pas` | `phase2_e_windows_case_matching_strict_reload_three_state_identity_and_conservative_matching`, Delphi 11 编译验证, Release 独立冒烟 | 若 Claude Code 未来彻底更换提示词句式仍依赖 `<bridge_runtime_identity>` 兜底 |
| P2 Persistent Reasoning 边界与原生透传 | 暂缓实现（`/v1/messages`） / 已完成并验证（原生透传与文档） | `src/native_forward.rs`, `PROVIDER_CONFIG.md` | `phase2_f_native_responses_passthrough_supports_persistent_reasoning_lifecycle` | 真实长时异步任务与 WebSocket steering 需后续实网验证 |
