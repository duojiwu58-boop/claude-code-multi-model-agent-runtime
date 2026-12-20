# OpenAI GPT-6.3-Astra 第三轮独立审核问题修复与最终验收报告

- **报告日期**：2026-12-20
- **项目目录**：`H:\Projects\apps-d\codex-gemini-bridge`
- **基线提交**：`0a9162c`（`docs(openai): clarify Persistent Reasoning boundary and add Phase 2 Astra review report`）
- **当前状态**：已完成第三轮独立审核复现的全部 10 项失败场景、P1-5 整体绝对截止时间控制与 4 项相邻风险的复现、修复、永久回归测试建设、Rust Debug/Clippy/Release 编译、Delphi 11 临时目录编译验证、17 场景独立 Release 二进制 Mock 端到端冒烟验证与本地 Git 提交（未执行 `git push`，未调用任何真实付费上游，未停止/替换正式运行中的 `ClaudeCodeBridge` 服务及 `ClaudeBridgeManager.exe`）。

---

## 1. 修改前 Git 提交与工作区状态

- **修改前 `HEAD`**：`0a9162c`（`docs(openai): clarify Persistent Reasoning boundary and add Phase 2 Astra review report`）
- **上一轮关键提交**：
  - `c2a154a`：Rust 核心适配、安全、预算和诊断增强
  - `f245d40`：Delphi 管理器三态身份覆盖及深度测试增强
  - `0a9162c`：第二轮审核报告及文档更新
- **修改前工作区未跟踪内容（全程原样保留，未删除、未混入提交）**：
  - `?? docs/openai-astra-review-concerns-20261220.md`
  - `?? service/deployments/gemini-audit-20261211-3191cd7e/`
- **工具链环境**：
  - 按当前进程设置 `$env:RUSTUP_TOOLCHAIN = '1.97.1-x86_64-pc-windows-msvc'`，未修改全局默认 Rust 工具链及 `rust-toolchain.toml`。
  - Delphi 11（Embarcadero Studio 23.0 / DCC32 36.0）全部输出至 `%TEMP%` 临时目录并在验证后清理。

---

## 2. 原有测试基线实际运行结果

在修改任何源码前，运行 `cargo test --locked --offline` 验证第二轮基线：

- **结果**：`test result: ok. 69 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.42s`
- 原有 69 项测试 100% 通过，与独立审核基线一致。

---

## 3. 10 项独立审核失败用例（及 P1-5 慢速响应体）的修复前复现结果

在正式仓库 `src/openai_messages/phase3_tests.rs` 中先按独立审核复现条件建立永久回归测试（提交 `b9ecdd9`），未改任何生产代码直接运行，**全部 10 项独立审核用例与 P1-5 慢速响应体用例 100% 复现失败**：

| 序号 | 测试名称 | 修复前实际复现现象 |
| --- | --- | --- |
| 1 | `independent_final_replaces_tool_with_message` | `response.completed` 返回纯 `message("No changes.")` 替换 index 0 的 `write` 工具，但未报错并仍下发旧工具 |
| 2 | `independent_final_null` | `response.completed` 对同一 `write` 工具返回 `arguments: null`，但旧缓存参数仍被放行下发 |
| 3 | `independent_mixed_refusal` | Responses JSON/SSE 与 Chat JSON/SSE 在拒答与工具并存时仍输出 `tool_use`（Responses JSON `tool_call_count=1`；Responses SSE 甚至返回 `stop_reason=tool_use`） |
| 4 | `independent_chat_duplicate_id` | Chat SSE 不同索引 `0`/`1` 使用重复 `id: "same"` 未报错，重复 ID 整批下发 |
| 5 | `independent_truncated_text` | `response.output_text.delta("Hello")` 后 `response.incomplete` 返回 `"Hello there"`，实际仅输出 `"Hello"`，丢失后缀 `" there"` |
| 6 | `independent_decoder_boundary` | 8 MiB（`8_388_608` B）合法工具参数放入 `response.completed` 原始 SSE 经 16 KiB 分块送入 `SseFrameDecoder::push_bytes`，报 `Upstream SSE line exceeds 8388608 bytes` |
| 7 | `audit_probe_negative_replies` | Mock 返回 `NOT READY`、`NOT_STREAM_OK`、`I never received pong.`、`unrelated`，深度测试仍返回 `status: "ok", passed: 8, failed: 0` |
| 8 | `audit_probe_unreported_model` | Mock 所有响应省略 `model` 字段，深度测试将适配器补齐的模型误判为 `model_match: "exact", passed: 8, unverified: 0` |
| 9 | `audit_broken_provider_vs_legacy` | 原生 `providers/settings - work.json` 为损坏 `{`，历史 `settings/settings - work.json` (`other`) 接管并成为活动配置 `active=settings - work.json` |
| 10 | `audit_disabled_provider_vs_legacy` | 原生 `providers/settings - work.json` 设 `enabled: false`，历史 `settings/Settings - Work.json` (`other`) 通过大小写匹配接管活动配置 |
| 11 | `phase3_slow_continuous_body_respects_total_timeout`（P1-5 复现） | 90ms 超时下上游每 25ms 持续滴发 16 字节 JSON 响应体，因 idle timeout 不断重置，耗时 `360.555ms` 仍返回 HTTP `200 OK` 而非超时 |

---

## 4. 每项失败的根本原因

1. **P0-1（终态撤换工具仍下发）**：`response.completed` 仅对 `response.output` 做单向合并，未对已缓存的 `tool_blocks` 做反向存在性与类型一致性校验；此外 `find_existing_tool_index` 在目标 `output_index` 不存在时会跨索引搜索 `item_id`/`call_id`，既掩盖跨索引冲突又允许重复工具被静默合并。
2. **P0-2（终态 `arguments: null` 仍执行旧参数）**：`reconcile_tool_item` 与 `response.function_call_arguments.done`（及 Chat SSE）仅在 `!block.args_present` 时才设置 `args_was_null = true`，导致终态显式 `null` 被此前已有合法参数静默覆盖。
3. **P0-3（拒答与工具混合安全问题）**：四条路径仅对 `max_output_tokens`/`length`/`content_filter` 丢弃工具，未对显式协议拒答 `saw_refusal` 整批禁止下发工具；Responses SSE 甚至按 `has_tool_use` 优先于 `saw_refusal` 设置 `stop_reason = "tool_use"`；Responses 续接缓存 `remember()` 也未核对 `response.output` 与客户端实际下发 `tool_use` 是否一致。
4. **P0-4（工具调用 ID 重复与跨索引冲突）**：Chat JSON、Chat SSE、Responses JSON、Responses SSE 均缺少批次级最终 `tool_use.id`（及 Responses `item.id`/`call_id` 跨字段回退碰撞）唯一性校验；`resolve_tool_output_index` 在显式 `output_index` 不存在时还允许回退到其他索引的 `item_id`。
5. **P0-5（损坏/禁用原生配置被历史配置接管）**：`load_profiles_detailed` 解析原生目录时，损坏文件仅进 `failures`、禁用（`enabled: false`）与跳过文件直接返回 `Ok(None)` 丢弃，原生文件名不再占用身份；随后的历史 `settings - *.json` 扫描仅检查已成功加载的 `profiles` 列表，导致历史配置同名或大小写容错接管；且 `restore_profile_settings_with_policy` 对 `(Exact(profile), _)` 忽略同名 `failed_profiles`，状态文件也未保存 `active_profile_source` 导致原原生文件删除后历史同名文件仍可接管。
6. **P1-1（深度测试错误回答假通过）**：`run_deep_compatibility_probe` 使用固定静态提示词与宽松子串 `contains("READY")`、`contains("STREAM_OK")`、`contains("pong")` 以及 `!r8_trimmed.is_empty()`，否定句与无关文本均被误判通过，且工具第 2 轮把答案直接写进了普通用户文本。
7. **P1-2（上游未报告模型被标为 `exact`）**：JSON 检查读取的是适配器补齐后的 `message["model"]`（客户端显示模型），SSE 检查在诊断无模型时回退到桥接器自己生成的 `message_start.message.model`；同时 `classify_model_match` 的宽松前缀规则会把 `gpt-4o-mini`、`gpt-5-nano`、`gpt-6.3-astra-mini` 误判为 `snapshot_or_alias`。
8. **P1-3（截断终态丢失文本后缀）**：`response.incomplete` 仅在 `self.text_blocks.is_empty()` 时调用 `reconcile_message_item`，且用 `let _ = ...` 静默吞掉了潜在冲突/已关闭块错误。
9. **P1-4（真实 SSE 解码器与 8 MiB 工具参数上限不协调）**：`MAX_UPSTREAM_SSE_BUFFER_BYTES` 与 `MAX_STREAMED_TOOL_ARGUMENT_BYTES` 同为 8 MiB，未预留 `data: `、外层 JSON 包装与转义开销，导致合法 8 MiB 参数无法通过 `SseFrameDecoder`。
10. **P1-5（深度测试整体超时不严格）**：各阶段分别调用相对超时，响应体读取与 SSE 驱动使用可被上游数据不断重置的 `idle_timeout`，慢速连续字节流或持续 SSE 心跳可绕过声明的整体时间上限。
11. **相邻风险 1–3**：`seen_sequence_numbers` 仅存 `u64` 序号不校内容且达 65,536 上限后失效；`OpenAiSseDriver` 在 `translator.finished()` 后立即记成功诊断，客户端在 `PendingToolEmitter` 发完 `message_stop` 前断连被误记成功；深度测试多项检查共用一个 `isolated_diag` 并取 `.back()`，某项早期失败时会误读上一项的诊断记录。

---

## 5. 实际修复方法

1. **统一终态决策与拒答安全（`common.rs`、`responses.rs`、`chat.rs`、`continuation.rs`）**：
   - 新增共享 `TerminalOutcome` / `TerminalDecision` / `resolve_terminal_decision`，四条路径统一优先级：`ContentFilter` → `refusal`；`saw_refusal`（即使同时 `MaxTokens`）→ `stop_reason = "refusal"`（并保留 `truncation_reason = Some("max_output_tokens")`）且 `drop_all_tools = true`；`MaxTokens` → `max_tokens` 且 `drop_all_tools = true`；其余仅当无拒答且有工具时返回 `tool_use`。
   - Responses JSON 预先扫描 `output` 确定 `saw_refusal`，确保工具在拒答前后、多工具、含非法工具时行为完全顺序无关且确定。
   - `ResponsesReplay::remember` 与 `observe_stream` 强制校验 `response.output` 中的 `function_call` 列表与实际下发给客户端的 `tool_use` 列表 1-to-1 一致，已丢弃工具或缺失上游 ID 的合成回退 ID 一律返回 `"unreplayable"`，严禁进入续接缓存。
2. **权威终态双向对账与 `arguments: null` 修复（`responses.rs`、`chat.rs`）**：
   - 明确区分 `response.completed` 中 `/response/output` 的 5 种形态：`None`（省略，按已校验流式事件恢复）、`Null`（拒绝）、非数组类型（拒绝）、空数组 `[]`（仅在全部流式索引均经 `output_item.done` 连续完整 `0..N` 完成时保持对既有网关 `completed_empty` 兼容，否则拒绝）、非空数组（执行完整双向核对：元素类型冲突、已缓存工具消失/被替换、状态/名称/ID/参数矛盾一律拒绝整批工具且不缓存）。
   - `response.function_call_arguments.done` 与 `reconcile_tool_item(is_final=true)` 收到显式 `arguments: null` 时无条件置 `args_was_null = true` 与 `args_finalized = true`，拒绝旧参数掩盖终态 `null`；反向也拒绝 `null` 终态后又被非空终态覆盖。Chat SSE 同步支持首帧占位 `null` 后跟合法字符串增量，同时拒绝合法参数之后出现尾部 `null`。
3. **四路径调用 ID 唯一性保障（`responses.rs`、`chat.rs`）**：
   - 移除 `find_existing_tool_index` 跨索引静默合并，改为严格按 `output_index` 匹配并实时拦截跨索引重复 `item.id` / `call_id`；`resolve_tool_output_index` 禁止在显式提供 `output_index` 时跨索引回退到其他 `item_id`。
   - 四条路径在整批下发前均校验最终映射到 Anthropic `tool_use.id` 的唯一性（涵盖 `call_id` 与 `item.id` 跨字段回退碰撞），冲突即整批拒绝并清空缓冲。
4. **截断终态文本后缀合并（`responses.rs`）**：
   - `response.incomplete` 移除 `if self.text_blocks.is_empty()` 限制，始终对全部 `message` 项调用 `reconcile_message_item` 并传播错误（`?`），合并一致后缀、跳过重复、处理多块/UTF-8/中文/emoji/refusal，拒绝向已关闭块发 delta 或接受缩短/冲突文本，且继续无条件丢弃所有工具。
5. **原生配置优先与来源隔离（`core.rs`、`provider.rs`、`runtime.rs`、`admin.rs`）**：
   - 新增 `ProfileSource`（`Native`/`Legacy`）、`NativeSkipReason`（`Disabled`/`RetiredOrLoopback`）、`SkippedNativeProfile` 与 `ProfileLoadReport`。
   - `load_profiles_report_with_policy` 在解析前即收集全部原生配置文件名占用集合（Windows 大小写不敏感，非 Windows 区分大小写）；历史目录扫描先检查占用集合，凡被原生文件占用（无论原生有效、损坏、禁用、缺字段或跳过）一律跳过。
   - `restore_profile_settings_full_with_policy` 统一处理 `profiles`、`failed_profiles`、`skipped_native` 与持久化 `active_profile_source`（仅保存 `"native"`/`"legacy"`，零敏感凭证，完全兼容旧 `bridge-state.json`）：损坏/禁用原生配置永不让位于历史配置，原生配置被删除后若存在同名历史配置报 `active_profile_source_conflict`，启动与重载逻辑 100% 一致；`/health` 增加安全静态字段 `routing_issue_code`，`/admin/status` 与 `/admin/profiles` 返回 `disabled_profiles` 与 `source`。
6. **深度测试真实性、模型标识隔离与绝对截止时间（`mod.rs`、`common.rs`、`admin.rs`）**：
   - 每项深度检查生成独立随机 challenge（`READY_<HEX>`、`STREAM_OK_<HEX>`、`PING_<HEX>`、`TOOL_OK_<HEX>`、`EFFORT_OK_<HEX>`），由 `matches_exact_probe_challenge` 执行 trim 与有限外层标点归一化后的完整精确匹配；工具续接仅在 `tool_result` 内传递 challenge，用户提示不再泄题。
   - 每项检查使用独立 `OpenAiDiagnosticsStore`，原始上游报告模型严格取自当次诊断 `response_model`，与 `client_visible_model` 彻底解耦；未报告时标 `model_match: "unreported"`、`model_verification_status: "unverified"`，单项保留 `functional_ok: true` 并置状态为 `unverified`，总体报告准确返回 `status: "unverified"`（含 Chat 路径）。
   - 收紧 `classify_model_match`，仅认可命名空间前缀与日期/修订号/版本标签（`-YYYY-MM-DD`、`-YYYYMMDD`、`-latest`、`-vN` 等）为 `snapshot_or_alias`，将 `gpt-4o-mini`、`gpt-5-nano`、`gpt-6.3-astra-mini` 等不同档位模型严格判为 `unexpected_substitution`。
   - 引入 `DeepProbeTimeouts` 与 `tokio::time::timeout_at` 绝对截止时间，贯穿 `handle_create_message_with_deadline`、`read_response_bytes_limited_with_deadline`、`handle_count_tokens_with_deadline` 及 `OpenAiSseDriver::hard_deadline_sleep`；新增 `ProbeCheckStatus::Timeout`，总上限耗尽后不发起新上游请求并将未执行项标 `skipped`（`skipped_due_to_timeout: true`）。
7. **SSE 容量分层与峰值内存优化（`common.rs`、`mod.rs`）**：
   - 将上游传输编码层上限调整为独立明确的 24 MiB（`MAX_UPSTREAM_SSE_LINE_BYTES`、`MAX_UPSTREAM_SSE_EVENT_BYTES`、`MAX_UPSTREAM_RESPONSE_BYTES`），与工具逻辑上限（单工具 8 MiB / 请求累计 16 MiB / 256 块）与下游分片（16 KiB）解耦；`SseFrameDecoder` 单行帧零拷贝 move 避免 8–16 MiB 重复分配，异常时立即 `clear()` 释放内存。
8. **相邻风险修复（`common.rs`、`responses.rs`、`mod.rs`、`BridgeManagerMain.pas`）**：
   - `sequence_number` 改为保存规范化 JSON SHA-256 摘要的有界 FIFO 映射（65,536 条），同序号同内容幂等、同序号不同内容立即报错。
   - `OpenAiSseDriver` 仅在最后事件实际向客户端产出后置 `downstream_completed = true` 并记成功诊断，客户端提前断连准确记录 `cancelled`。
   - Delphi GUI 新增 `timeout`（超时）状态渲染、基础/深度探测模型标识（配置/上游报告/未报告/快照或别名/模型不匹配）展示，以及按 `active_profile_disabled`/`active_profile_source_conflict`/`active_profile_load_failed` 等细分路由告警文案，完整保留 UTF-8 BOM + CRLF 与三态身份覆盖。

---

## 6. 修改文件及关键函数

| 文件 | 关键函数 / 结构体 | 主要变更 |
| --- | --- | --- |
| `src/openai_messages/common.rs` | `TerminalOutcome`, `TerminalDecision`, `resolve_terminal_decision`, `canonical_json_sha256`, `ReadResponseError`, `read_response_bytes_limited_with_deadline`, `SseFrameDecoder` | 统一终态决策；规范化 JSON 摘要；24 MiB 传输层上限与单行帧零拷贝、错误清缓冲；绝对截止时间响应体读取。 |
| `src/openai_messages/responses.rs` | `translate_responses_response_detailed`, `OpenResponsesToolBlock::merge_final_args`, `ResponsesStreamTranslator::process_frame_lazy`, `reconcile_tool_item`, `resolve_tool_output_index`, `close_all_open_blocks` | P0-1 双向权威对账与 5 种 `output` 区分；P0-2 终态 `null` 拒绝；P0-3 拒答禁工具；P0-4 四重 ID 唯一性；P1-3 截断文本合并；`sequence_number` 摘要校验。 |
| `src/openai_messages/chat.rs` | `chat_terminal_outcome`, `translate_chat_response_detailed`, `ChatStreamTranslator::process_frame_lazy`, `finalize_lazy` | 接入统一终态决策与拒答禁工具；跨索引与批次终态 ID 唯一性校验；Chat SSE 尾部 `arguments: null` 拦截；`response_model` 去空白。 |
| `src/openai_messages/continuation.rs` | `ResponsesReplay::remember`, `ResponsesReplay::observe_stream` | 强制 `response.output` `function_call` 与客户端实际下发 `tool_use` 1-to-1 一致，拒绝缓存拒答丢弃工具或缺失上游 ID 工具。 |
| `src/openai_messages/mod.rs` | `handle_count_tokens_with_deadline`, `handle_create_message_with_deadline`, `OpenAiSseDriver`, `DeepProbeTimeouts`, `generate_probe_challenge`, `matches_exact_probe_challenge`, `run_deep_compatibility_probe_with_timeouts` | 绝对截止时间贯穿发送/头/体/SSE；`downstream_completed` 修复早断连诊断；动态 challenge 精确校验；单项独立诊断；原始上游模型标识与 `Timeout`/`Skipped` 报告。 |
| `src/core.rs` | `ProfileSource`, `NativeSkipReason`, `SkippedNativeProfile`, `ProviderProfile`, `ProfileLoadFailure`, `ProviderRoutingState` | 引入配置来源与禁用/跳过原生配置状态记录。 |
| `src/provider.rs` | `ParsedProfile`, `ProfileLoadReport`, `parse_profile_detailed`, `load_profiles_report_with_policy`, `restore_profile_settings_full_with_policy` | 解析前建立原生文件名占用集合阻断历史配置接管；恢复流程校验失败/禁用/来源冲突且兼容旧状态文件。 |
| `src/runtime.rs` | `run_bridge` | 启动改用 `load_profiles_report` + `restore_profile_settings_full` 并保存 `skipped_native_profiles`。 |
| `src/admin.rs` | `is_model_snapshot_or_version_suffix`, `classify_model_match`, `health`, `admin_status`, `admin_profiles`, `persist_selection`, `admin_reload_profiles` | 收紧 `classify_model_match` 防降级模型误判；持久化 `active_profile_source`（无凭证）；`/health` 暴露静态 `routing_issue_code`；重载与启动完全一致。 |
| `gui/delphi11/ClaudeBridgeManager/BridgeManagerMain.pas` | `DeepCheckStatusCaption`, `ModelMatchCaption`, `ApplyStatusSnapshot`, `TestProfileAsync`, `DeepTestProfileAsync` | 支持 `timeout`、模型未报告/快照/不匹配与禁用/来源冲突/损坏路由告警展示（UTF-8 BOM + CRLF）。 |
| `PROVIDER_CONFIG.md` | 安全保护、参数兼容性与管理接口章节 | 同步文档中的原生优先级、`active_profile_source`、拒答安全、24 MiB/8 MiB/16 MiB 容量分层与深度测试规则。 |
| `src/openai_messages/phase3_tests.rs`（新增）及 `astra_tests.rs` / `phase2_tests.rs` | 20 项 Phase 3 永久回归测试 + 既有 Mock 动态 challenge 提取 | 永久保留全部 10 项独立审核场景及 10 项扩展端到端/边界/相邻风险回归测试。 |

---

## 7. 工具生命周期与最终权威状态一致性说明

- **流式缓冲原则保留**：所有 `function_call` / `tool_calls` 继续仅在终止事件全批校验通过后才通过 `PendingToolEmitter` 按 16 KiB 懒分片下发。
- **`response.completed` 中 `/response/output` 明确区分 5 种情况**：
  1. **字段缺失（`None`）**：允许按已完整校验的流式事件恢复；续接缓存仅在 `done_items` 完整连续 `0..N` 且与实际下发工具一致时入库。
  2. **显式 `null`**：视为明确协议错误，拒绝整批工具且不缓存。
  3. **错误类型（非数组）**：视为明确协议错误，拒绝整批工具且不缓存。
  4. **显式空数组 `[]`**：若无任何流式项则为正常空响应；若此前存在流式工具或内容，**仅当**全部 `seen_output_indices` 均收到 `response.output_item.done`、索引连续 `0..N` 且所有工具状态为 `Completed` 时按既有网关占位兼容规则处理（保持既有测试 `stream_records_complete_items_only_after_successful_terminal_event` 的 `completed_empty` 行为与续接一致性）；若存在任何未 `done` 或未确认工具则直接报协议错误拒绝。
  5. **非空权威数组**：执行严格双向核对——检查每个元素 `type`、检查已缓存工具索引是否全部保留且未被 `message`/`reasoning`/其他类型替换、检查反向无工具消失、检查 `id`/`call_id`/`name`/`arguments`/`status` 一致性并合并新增合法并行工具；任一冲突均拒绝整批工具并跳过续接缓存。
- **下发与续接一致性**：`ResponsesStreamTranslator` 记录实际入队下发的 `emitted_tools: Vec<(id, name)>`，`ResponsesReplay::observe_stream` 与 `remember` 均校验缓存对象与实际下发工具集合 1-to-1 相等。

---

## 8. 拒答与工具调用的统一处理规则

四条路径（Responses JSON、Responses SSE、Chat JSON、Chat SSE）共用 `resolve_terminal_decision(outcome, saw_refusal, has_tool_use)`：

| 上游终止形态 | `saw_refusal` | 动作 | `stop_reason` | `truncation_reason` | 续接缓存 |
| --- | --- | --- | --- | --- | --- |
| `content_filter` | 任意 | 保留文本/拒答，**整批丢弃工具** | `"refusal"` | `Some("content_filter")` | 不入库（incomplete） |
| `max_output_tokens` / `length` | `true` | 保留文本/拒答，**整批丢弃工具** | `"refusal"` | `Some("max_output_tokens")` | 不入库（incomplete） |
| `max_output_tokens` / `length` | `false` | 保留文本，**整批丢弃工具** | `"max_tokens"` | `Some("max_output_tokens")` | 不入库（incomplete） |
| 正常完成 | `true` | 保留普通文本与拒答文本，**整批丢弃工具**（无论拒答在工具前/后、单/多工具或混有非法工具） | `"refusal"` | `None` | 含被丢弃工具时返回 `unreplayable` 不入库 |
| 正常完成 | `false` | 全批校验后下发工具（或纯文本） | `"tool_use"` / `"end_turn"` | `None` | 一致时正常入库 |

普通文本中出现 `"refusal"` 单词不会触发 `saw_refusal`（仅识别协议级 `type: "refusal"`、`response.refusal.*` 与 Chat `refusal` 字段）。

---

## 9. 调用 ID 唯一性保障

- **Chat JSON & Chat SSE**：同一 `index` 的连续增量允许重复或省略 `id`，但变更 `id` 立即报错；不同 `index` 出现相同 `id` 立即报错；`finalize_lazy` 下发前再做一次整批最终 `tool_use.id` 唯一性检查；同名不同 ID 的并行工具正常放行。
- **Responses JSON & Responses SSE**：独立追踪 `item.id`、`call_id` 与最终映射 Anthropic `tool_use.id`（`call_id.or(item_id)`）三组集合：
  - 单工具允许自身 `id == call_id`；
  - 跨索引重复 `item.id`、重复 `call_id`、`call_id` 与另一工具 `item.id` 回退碰撞一律整批拒绝；
  - `function_call_arguments.delta`/`.done` 显式携带 `output_index` 时禁止跨索引引用其他工具的 `item_id`。
- **缺失上游 ID 的安全回退**：上游未提供任何 ID 时仅在无冲突前提下生成唯一 `toolu_<uuid>`，且 `ResponsesReplay::remember` 拒绝将此类合成 ID 写入续接缓存（避免下轮 `function_call_output` 无法匹配上游原始项）。所有报错文本均不含工具参数或用户敏感内容。

---

## 10. 原生配置与历史配置的优先级规则

1. **解析前全量占用**：扫描 `providers_dir` 中所有原生配置文件（不含 `.example.json`），在读取/解析 JSON 之前即建立原生文件名占用集合。
2. **原生无条件优先**：无论原生配置文件最终处于有效、JSON 损坏、`enabled: false`、缺必填字段、不支持协议、退休协议还是环回跳过状态，历史 `settings_dir` 中的同名 `settings - *.json` 均被直接跳过，不进入 `profiles` 也不污染 `failures`。
3. **跨平台匹配策略**：
   - Windows（`cfg!(windows)`）：优先精确匹配，其次唯一大小写不敏感匹配；原生占用集合与恢复逻辑均按大小写不敏感拦截历史同名变体（如 `settings - work.json` 阻断 `Settings - Work.json`）。
   - 非 Windows：保持区分大小写匹配语义（已通过 `load_profiles_report_with_policy` / `restore_profile_settings_full_with_policy` 参数化支持）。

---

## 11. 配置禁用、损坏、删除及来源冲突处理

| 场景 | 启动行为 | 重载行为（`/admin/reload-profiles`） | `/v1/messages` | `/health` 与 `/admin/status` |
| --- | --- | --- | --- | --- |
| 活动原生配置损坏 JSON | 跳过进 `failed_profiles`，拒切历史/其他配置 | 严格返回 400（保留原有效路由） | 503（无活动路由时） | `routing_ready: false`, `active_profile_load_failed` |
| 活动原生配置设 `enabled: false` | 记入 `skipped_native_profiles`，阻断历史接管，拒切 | 允许重载成功，但活动路由进入不可路由态，拒切 | 503 | `routing_ready: false`, `active_profile_disabled` |
| 活动原生配置删除且存在同名历史配置（已持久化 `active_profile_source: "native"`） | 检测到来源冲突，拒切历史配置 | 检测到来源冲突，拒切历史配置 | 503 | `routing_ready: false`, `active_profile_source_conflict` |
| 旧版 `bridge-state.json` 无 `active_profile_source` | 若有原生文件由原生占用；仅存在历史文件时向后兼容恢复 | 与启动一致 | 正常路由或按冲突拒切 | 正常展示 |
| 用户显式 `POST /admin/active-profile` 选择有效配置 | — | 立即恢复路由，持久化 `active_profile` 与 `active_profile_source`（不含任何 API Key） | 200 | `routing_ready: true` |

---

## 12. 深度测试 Challenge 真实性校验

- 每轮深度探测为各检查生成独立随机 challenge（`Uuid::new_v4` 前 8 位大写十六进制）：
  - `messages_json`：`READY_<8HEX>`
  - `messages_sse`：`STREAM_OK_<8HEX>`
  - `tool_call`：`PING_<8HEX>`（验证 `echo_probe` 工具名、非空 ID 与 `{"value": "<PING_8HEX>"}` 参数精确匹配）
  - `tool_continuation`：`TOOL_OK_<8HEX>`（**仅放在 `tool_result.content` 中**，普通用户文本仅要求原样返回收到的工具结果，绝不泄题）
  - `selected_reasoning_effort`：`EFFORT_OK_<8HEX>`
- 校验函数 `matches_exact_probe_challenge` 仅允许首尾空白、一对最外层引号/反引号及单个末尾句点归一化后的大小写不敏感完整相等，严格拒绝 `NOT READY`、`ALREADY`、`NOT_STREAM_OK`、`STREAM_OK_BUT_FAILED`、`I never received pong.`、`unrelated`、空白、旧探测 challenge 与其他检查项 challenge。

---

## 13. 上游原始模型标识与客户端显示模型的区别

- **普通消息适配兼容保留**：普通 `/v1/messages` 响应仍保留 `message["model"] = response_model.unwrap_or(configured_model)` 供 Claude Code 兼容显示；`response_model` 字段统一做 `.trim()` 过滤空/纯空白值。
- **深度测试与基础测试严格区分**：
  - 深度测试每个检查拥有独立 `OpenAiDiagnosticsStore`，`upstream_reported_model` 与 `response_model` **仅**来自当次检查原始上游返回记录，绝不回退到 `client_visible_model` 或桥接器自建的 SSE `message_start.message.model`。
  - 报告同时输出 `configured_model`、`upstream_reported_model`、`client_visible_model`、`model_match`（`exact`/`snapshot_or_alias`/`unreported`/`unexpected_substitution`）、`model_verification_status`（`reported_match`/`reported_snapshot_or_alias`/`unverified`/`mismatch`）以及明确免责说明 `model_verification_note`（说明匹配仅代表上游返回标识一致，不能证明真实后端模型身份）。
  - 缺报模型时单项保留 `functional_ok: true` 并置 `unverified`，汇总 `summary.unverified > 0`、总体 `status: "unverified"`（Responses 与 Chat 均一致）。

---

## 14. SSE 各层容量与内存限制

| 层级 | 常量 | 上限 | 语义说明 |
| --- | --- | --- | --- |
| 下游入站请求体 | `MAX_MESSAGES_REQUEST_BYTES` | `64 MiB` | Claude Messages 入站 JSON 上限 |
| 工具逻辑单参数上限 | `MAX_STREAMED_TOOL_ARGUMENT_BYTES` | `8 MiB` | 单个工具解析后/累积逻辑 JSON 字符串上限 |
| 工具逻辑单请求累计上限 | `MAX_TOTAL_TOOL_ARGUMENT_BYTES` | `16 MiB` | 单次请求全部工具逻辑参数之和上限（`checked_add` 防溢出） |
| 缓冲工具块数量上限 | `MAX_BUFFERED_TOOL_BLOCKS` | `256` | 防止海量空工具块内存放大 |
| 上游 SSE 单行编码上限 | `MAX_UPSTREAM_SSE_LINE_BYTES` | `24 MiB` | 传输层单行保护，留足 8 MiB 参数常规 JSON 转义与协议包装空间 |
| 上游 SSE 单事件编码上限 | `MAX_UPSTREAM_SSE_EVENT_BYTES` | `24 MiB` | 传输层单事件 `data:` 累计保护 |
| 非流式上游响应体上限 | `MAX_UPSTREAM_RESPONSE_BYTES` | `24 MiB` | 与 SSE 事件层对称的响应体上限 |
| 下游 SSE 分片目标 | `TOOL_ARGS_SSE_CHUNK_TARGET_BYTES` | `16 KiB` | `input_json_delta` 计入外层 JSON 转义并严守 UTF-8 字符边界 |

- **内存优化与释放**：`SseFrameDecoder::flush` 对常见单行 SSE 帧改为零拷贝 `pop()`；解码器与翻译器在超限或任意错误路径立即 `clear()` + `shrink_to_fit()` 释放缓冲；`PendingToolEmitter` 维持单事件懒发射并在 `content_block_stop` 时即时 `drop` 参数字符串。
- **极端组合说明**：若单个响应同时包含接近 16 MiB 极高转义比（如全控制字符 `\u0000` 6× 膨胀）或超大不透明 reasoning 负载导致单条 SSE 事件或 JSON 响应体超过 `24 MiB`，将触发明确的传输层 24 MiB 保护报错，不采用无限缓冲。

---

## 15. 深度测试绝对截止时间机制

- **生产默认值不变**：单项基础 45s、高档位（`xhigh`/`max`）单项 90s、token 计数 20s、整体标准 150s、整体高档位 240s、GUI 等待 260s；通过 `DeepProbeTimeouts` 允许测试注入短超时毫秒级验证全部场景。
- **统一绝对截止时间（`tokio::time::Instant` + `timeout_at`）**：
  - 探测入口计算唯一 `overall_deadline = started_tokio + total_timeout`。
  - 每项检查计算 `check_deadline = (now + per_check).min(overall_deadline)`，不再按阶段重置原始预算。
  - 发送请求与响应头、错误体读取、非流式 200 响应体读取（`read_response_bytes_limited_with_deadline`）、SSE 消费（`OpenAiSseDriver::hard_deadline_sleep`）及外层 Axum 响应体收集共同受同一绝对截止时间约束。
  - 慢速连续字节流与持续 `: keep-alive` / `ping` 心跳均不会重置 `hard_deadline`。
  - 超时检查标记为 `timeout`；总上限到期后不再发起任何新上游请求，已完成检查结果保留，未执行检查标记为 `skipped`（`skipped_due_to_timeout: true`）；客户端取消时 Axum drop 自动终止在途请求并立即释放 `DeepProbeGuard`（并发 409 仍有效）。

---

## 16. 新增永久回归测试列表（`src/openai_messages/phase3_tests.rs`）

1. `independent_final_replaces_tool_with_message`（P0-1 独立审核原用例）
2. `independent_final_null`（P0-2 独立审核原用例）
3. `independent_mixed_refusal`（P0-3 独立审核原用例，覆盖四路径）
4. `independent_chat_duplicate_id`（P0-4 独立审核原用例）
5. `independent_truncated_text`（P1-3 独立审核原用例）
6. `independent_decoder_boundary`（P1-4 独立审核原用例，精确 8 MiB SSE 解码+分片+拼接）
7. `audit_probe_negative_replies`（P1-1 独立审核原用例）
8. `audit_probe_unreported_model`（P1-2 独立审核原用例）
9. `audit_broken_provider_vs_legacy`（P0-5 场景 A 独立审核原用例）
10. `audit_disabled_provider_vs_legacy`（P0-5 场景 B 独立审核原用例）
11. `phase3_slow_continuous_body_respects_total_timeout`（P1-5 慢速连续字节流绝对超时）
12. `phase3_tool_reconciliation_output_variants_and_cache_consistency`（P0-1/P0-2 扩展：reasoning 替换、工具消失、`null`/错类型/未确认空数组、`arguments.done` `null`、Chat 尾部 `null` 与占位 `null`、正常并行合并与缓存一致性）
13. `phase3_refusal_safety_all_variants_and_continuation`（P0-3 扩展：工具在拒答前/多工具/非法工具、`refusal.delta`/`done`、拒答+`max_tokens` 四路径确定性、普通文本 `"refusal"` 不误伤、续接缓存拒绝入库）
14. `phase3_tool_call_id_uniqueness_across_all_four_paths`（P0-4 扩展：四路径重复 ID、`call_id`/`item.id` 跨字段碰撞、跨索引 `item_id` 引用、同名不同 ID 合法放行、无 ID 回退不污染缓存）
15. `phase3_provider_isolation_full_routing_and_zero_fallback_requests`（P0-5 扩展：真实临时目录 + 双本地 Mock HTTP 路由验证 503、`/health`、`/admin/status`、禁用/删除原生后来源冲突、备用与历史 Mock **零请求**、管理接口显式恢复与无密钥持久化）
16. `phase3_probe_challenge_negatives_and_model_match_classification`（P1-1/P1-2 扩展：全部负向答复、收紧后 `classify_model_match` 矩阵、Chat 省略模型 `unverified` 及确认工具第 2 轮不泄题）
17. `phase3_truncated_text_edge_cases`（P1-3 扩展：多消息/多 `content_index`/中文/emoji/相同文本防重/完整工具丢弃/已关闭块拒绝/缩短与冲突文本拒绝）
18. `phase3_e2e_sse_decoder_and_tool_arg_boundaries`（P1-4 扩展：完整 Mock HTTP Server → 原始 SSE → `SseFrameDecoder` → `ResponsesStreamTranslator` → `PendingToolEmitter` → Anthropic SSE → 重新拼接 → JSON 解析，覆盖 16K/64K/256K/1M/精确 8M、超 8M、累计超 16M、引号/反斜杠/中文/emoji/13 字节跨 UTF-8 分块与 Chat 4 并行工具）
19. `phase3_deep_probe_strict_deadlines_and_cancellation`（P1-5 扩展：SSE 持续心跳超时、累计达总上限后保留已完成项+命中项 `timeout`+剩余项 `skipped` 且零新请求、客户端取消即时释放 `DeepProbeGuard`）
20. `phase3_adjacent_risks_seq_dedup_cancel_diag_and_per_check_diag`（相邻风险 1–3：`sequence_number` 冲突拒绝、`PendingToolEmitter` 未发完 `message_stop` 前客户端断连记 `cancelled`、跨检查诊断隔离不复用前项 `response_model`）

---

## 17. 修复前与修复后测试结果对比

| 阶段 | 执行命令 | 通过数 | 失败数 | 忽略数 | 说明 |
| --- | --- | --- | --- | --- | --- |
| 修改前基线（`0a9162c`） | `cargo test --locked --offline` | 69 | 0 | 0 | 原有第二轮全部测试 |
| 复现阶段（`b9ecdd9`） | `cargo test --locked --offline` | 69 | 10（+1 P1-5 共 11） | 0 | 10 项独立审核用例 + P1-5 慢速响应体 100% 复现失败 |
| 第三轮最终验证 | `cargo test --locked --offline` | **89** | **0** | **0** | 原有 69 项 + 新增 20 项永久回归测试全部通过（耗时 2.82s） |

---

## 18. Rust 编译、Clippy 及 Release 编译结果

| 检查项 | 命令 | 实际结果 |
| --- | --- | --- |
| 新增测试格式检查 | `rustfmt --edition 2021 --check src/openai_messages/phase3_tests.rs` | 通过（`exit=0`） |
| 类型检查 | `cargo check --locked --offline` | 通过（`exit=0`，0 warnings） |
| Clippy 严格检查 | `cargo clippy --locked --offline --all-targets -- -D warnings` | 通过（`exit=0`，0 warnings） |
| 全量单元测试与 Mock HTTP 测试 | `cargo test --locked --offline` | 通过（`exit=0`，**89 passed; 0 failed; 0 ignored**） |
| Release 编译 | `cargo build --locked --offline --release` | 通过（`exit=0`，耗时 12.14s，产出 `target/x86_64-pc-windows-msvc/release/claude-bridge.exe`） |
| 空白/冲突检查 | `git diff --check` | 通过（`exit=0`） |

---

## 19. Delphi GUI 编译结果

- **源码编码校验**：`BridgeManagerMain.pas` 保持 **UTF-8 with BOM（`EF BB BF`）+ CRLF（`BareLF=0`）**，长度 93,626 字节，中文字符串无乱码。
- **临时目录 Release 编译**：
  - 工具链：Embarcadero Delphi for Win32 compiler version 36.0（Studio 23.0）
  - 命令：`msbuild ClaudeBridgeManager.dproj /t:Build /p:Config=Release /p:Platform=Win32 /p:DCC_ExeOutput=<TEMP> /p:DCC_DcuOutput=<TEMP>`
  - 结果：**通过（`MSBUILD_EXIT=0`，2663 lines，0 errors，0 warnings，产出 `ClaudeBridgeManager.exe` 3,347,456 字节）**
  - 清理：临时构建目录已删除并验证 `TEMP_EXISTS=False`，正式仓库 `ClaudeBridgeManager.exe` 未被覆盖。

---

## 20. 独立 Release Mock 端到端冒烟结果

使用本轮新编译的 `target\x86_64-pc-windows-msvc\release\claude-bridge.exe`，在 `%TEMP%` 独立配置目录与随机回环端口启动进程，连接独立本地 Mock HTTP 上游（含独立历史供应商陷阱 Mock 计数），**全部 17 项场景 100% 通过**：

1. `01` 正常 Responses JSON → `200`, `stop_reason=end_turn`, `NORMAL_JSON_OK`
2. `02` 正常 Responses SSE → `200`, `STREAM_NORMAL_OK`, `message_stop`
3. `03` 正常 Chat JSON → `200`, `stop_reason=end_turn`, `NORMAL_JSON_OK`
4. `04` 正常 Chat SSE → `200`, `STREAM_NORMAL_OK`, `message_stop`
5. `05` 正常并行工具调用 → `200`, 顺序输出 `call_1`, `call_2`
6. `06` 工具终态被普通文本替换 → SSE `error`，`0` 个 `tool_use`
7. `07` 最终工具参数为 `null` → SSE `error`，`0` 个 `tool_use`
8. `08` 拒答与工具混合 → JSON 与 SSE 均返回 `stop_reason=refusal`，`0` 个 `tool_use`
9. `09` Chat SSE 重复工具 ID → SSE `error`，`0` 个 `tool_use`
10. `10` 截断终态文本后缀 → 输出完整 `"Hello there"`，`stop_reason=max_tokens`
11. `11` 大参数工具（中文/引号/反斜杠/emoji）分片与重新拼接 → 拆 18 片（224,015 字节），JSON 解析与原文逐字节一致
12. `12` 深度测试诚实动态 challenge → `status=ok`, `passed=8`, `model_match=exact`
13. `13` 深度测试负向错误回答 → `status=error`, `failed=5`
14. `14` 上游省略模型名称 → `status=unverified`, `model_match=unreported`, `unverified=6`
15. `15` 原生配置损坏时拒切历史供应商 → `/health` `routing_ready=false` (`active_profile_load_failed`), `/v1/messages` `503`, **历史 Mock 命中 0 次**
16. `16` 原生配置禁用时拒切历史供应商 → `/health` `routing_ready=false` (`active_profile_disabled`), `/v1/messages` `503`, **历史 Mock 命中 0 次**
17. `17` 真实 HTTP 管理接口恢复 → `POST /admin/active-profile` 恢复 `routing_ready=true`，`POST /admin/shutdown` 优雅退出（退出码 0），最终汇总 `ALL_17_RELEASE_SMOKE_SCENARIOS_OK main_hits=33 legacy_hits=0`，临时目录清理并验证不存在。

---

## 21. 已知剩余问题与未验证场景

1. **尚未针对真实付费上游（OpenAI 官方 `gpt-6.3-astra` 或第三方中转网关）执行在线验收**：严格遵守禁止调用真实付费 API 的要求，本轮所有验证均基于本地单元测试、本地 Mock HTTP 与独立 Release Mock 冒烟，**绝不将本地 Mock 通过等同于真实 Astra 在线验证通过**。
2. **真实上游下 `matches_exact_probe_challenge` 对冗长指令遵从性需实测观察**：严格精确匹配（仅允许 trim、外层成对引号/反引号及单个末尾句点）彻底消除了假通过，但若某些非标模型/低能力兼容网关在回答中坚持附加寒暄词（如 `"Here is READY_..."`），将被诚实判为 `failed`，需在真实上游首次探测中观察确认。
3. **极端 24 MiB 传输层上限**：单条 SSE 事件或非流式 JSON 响应体超过 `24 MiB`（例如多个超大工具含高比例控制字符 6× 转义或超大不透明 reasoning 项叠加）会触发传输层保护报错，属于有界内存安全权衡。
4. **存量 Rust 历史文件全仓 `cargo fmt --check`**：按不进行无关大面积格式化原则，仅保证本轮新增 `phase3_tests.rs` 100% 通过 `rustfmt --check`，未重排历史文件。

---

## 22. 本轮 Git 提交哈希

基线：`0a9162c`（`docs(openai): clarify Persistent Reasoning boundary and add Phase 2 Astra review report`）

本轮本地提交（均仅在本地 `main`，未执行 `git push`）：
1. `b9ecdd9` — `test(openai): reproduce independent phase 3 audit failures`
2. `295f5b4` — `fix(openai): enforce authoritative tool reconciliation and refusal safety`
3. `4988c07` — `fix(provider): prevent disabled or broken native profiles from falling back to legacy providers`
4. `4409a04` — `fix(openai): harden deep probe verification, deadlines and SSE limits`
5. `a4de0a1` — `fix(gui): surface model verification, probe timeouts, and routing conflicts`
6. 本报告与 `PROVIDER_CONFIG.md` 将作为第 6 个文档提交紧随其后（详见最终回复中的完整 `git log`）。

---

## 23. 最终 Git 状态

- 已提交文件仅涵盖本轮任务涉及的 Rust 源码、Delphi 源码、回归测试与文档。
- 原有未跟踪内容 `docs/openai-astra-review-concerns-20261220.md` 与 `service/deployments/gemini-audit-20261211-3191cd7e/` 全程完整保留，未删除、未混入提交。
- 运行中正式服务、`ClaudeBridgeManager.exe`、正式用户配置目录与正式 `bridge-state.json` 均未改动。

---

## 24. 是否具备进入下一阶段真实上游验收的条件

**结论：具备进入下一轮独立复核与受控真实上游验收的条件。**

- 第三轮独立审核复现的 10 项失败用例及静态审计发现的 P1-5 整体绝对截止时间问题、3 项后端相邻风险与 GUI 状态一致性问题均已复现、根因定位、修复并沉淀为 20 项永久回归测试（总计 89 项 Rust 测试全部通过、`clippy -D warnings` 零告警、Release 编译与 Delphi 11 临时目录编译零报错、17 场景独立 Release Mock 冒烟全通）。
- 建议按流程由独立复核者复验本轮代码与测试后，再按授权安排正式服务备份、部署与真实 `gpt-6.3-astra` 上游在线验收。

---

## 验收表

| 编号 | 独立审核问题 | 修复前复现 | 修复后结果 | 永久测试名称 | 代码位置 | 剩余风险 |
| --- | --- | --- | --- | --- | --- | --- |
| P0-1 | 最终 `response.completed` 撤换工具后旧工具仍下发 | 已复现（`write` 仍被下发） | 已复现并修复；已通过单元测试、完整 Mock HTTP 与 Release 端到端验证；尚未进行真实上游验证 | `independent_final_replaces_tool_with_message`, `phase3_tool_reconciliation_output_variants_and_cache_consistency` | `src/openai_messages/responses.rs`, `src/openai_messages/continuation.rs` | 仅对全部索引已 `output_item.done` 的网关占位 `output: []` 保持既有兼容 |
| P0-2 | 最终 `arguments: null` 时仍执行旧缓存参数 | 已复现（旧参数仍下发） | 已复现并修复；已通过单元测试、完整 Mock HTTP 与 Release 端到端验证；尚未进行真实上游验证 | `independent_final_null`, `phase3_tool_reconciliation_output_variants_and_cache_consistency` | `src/openai_messages/responses.rs`, `src/openai_messages/chat.rs` | 极少数非标代理若在合法增量后固定发尾部 `arguments: null` 将按协议错误拦截 |
| P0-3 | 拒答与工具调用同时存在时仍下发工具 | 已复现（JSON 含 `tool_use`，SSE 返回 `stop_reason=tool_use`） | 已复现并修复；已通过四路径单元测试与 Release 端到端验证；尚未进行真实上游验证 | `independent_mixed_refusal`, `phase3_refusal_safety_all_variants_and_continuation` | `src/openai_messages/common.rs`, `responses.rs`, `chat.rs`, `continuation.rs` | 无已知本地风险 |
| P0-4 | 工具调用 ID 重复与跨索引冲突 | 已复现（Chat SSE 下发重复 `same`） | 已复现并修复；已通过四路径单元测试与 Release 端到端验证；尚未进行真实上游验证 | `independent_chat_duplicate_id`, `phase3_tool_call_id_uniqueness_across_all_four_paths` | `src/openai_messages/chat.rs`, `src/openai_messages/responses.rs`, `continuation.rs` | 缺失上游 ID 时合成 `toolu_*` 不进入续接缓存以防下轮失配 |
| P0-5 | 原生配置损坏或禁用被历史供应商静默接管 | 已复现（场景 A 损坏与场景 B 禁用均被 `other` 接管） | 已复现并修复；已通过真实临时目录单元测试、Mock 零请求路由与 Release 端到端验证；尚未进行真实上游验证 | `audit_broken_provider_vs_legacy`, `audit_disabled_provider_vs_legacy`, `phase3_provider_isolation_full_routing_and_zero_fallback_requests` | `src/core.rs`, `src/provider.rs`, `src/runtime.rs`, `src/admin.rs`, `BridgeManagerMain.pas` | 旧版无 `active_profile_source` 状态文件仅在原生文件不存在时按原行为兼容历史配置 |
| P1-1 | 深度测试否定/无关回答假通过 | 已复现（返回 `ok`, `passed=8`） | 已复现并修复；已通过本地 Mock HTTP 与 Release 端到端验证；尚未进行真实上游验证 | `audit_probe_negative_replies`, `phase3_probe_challenge_negatives_and_model_match_classification` | `src/openai_messages/mod.rs` | 真实模型若不遵从“仅返回 challenge”附加多余解释会被严格判失败 |
| P1-2 | 上游未报告模型时误判 `exact` 且前缀判断过宽 | 已复现（省略 `model` 返回 `model_match=exact, unverified=0`） | 已复现并修复；已通过本地 Mock HTTP、Release 端到端与 Delphi GUI 编译验证；尚未进行真实上游验证 | `audit_probe_unreported_model`, `phase3_probe_challenge_negatives_and_model_match_classification` | `src/openai_messages/mod.rs`, `responses.rs`, `chat.rs`, `src/admin.rs`, `BridgeManagerMain.pas` | 模型标识一致仅反映返回字段，不构成后端真实身份密码学证明 |
| P1-3 | 截断终态 `response.incomplete` 丢失文本后缀 | 已复现（返回 `"Hello"` 丢 `" there"`） | 已复现并修复；已通过单元测试与 Release 端到端验证；尚未进行真实上游验证 | `independent_truncated_text`, `phase3_truncated_text_edge_cases` | `src/openai_messages/responses.rs` | 无已知本地风险 |
| P1-4 | 真实 SSE 解码器 8 MiB 行上限阻断合法 8 MiB 工具参数 | 已复现（报 `Upstream SSE line exceeds 8388608 bytes`） | 已复现并修复；已通过完整 Mock HTTP → SSE → 解码 → 分片 → 重拼与 Release 端到端验证；尚未进行真实上游验证 | `independent_decoder_boundary`, `phase3_e2e_sse_decoder_and_tool_arg_boundaries` | `src/openai_messages/common.rs` | 极端高转义/超大 reasoning 组合导致单事件超过 24 MiB 时受传输上限拦截 |
| P1-5 | 深度测试整体超时上限不严格（慢速流/心跳绕过） | 已复现（90ms 超时下 360ms 慢速流返回 200） | 已复现并修复；已通过本地短超时 Mock HTTP 测试（含慢速流、SSE 心跳、总上限跳过、客户端取消释放锁）；尚未进行真实上游验证 | `phase3_slow_continuous_body_respects_total_timeout`, `phase3_deep_probe_strict_deadlines_and_cancellation` | `src/openai_messages/common.rs`, `src/openai_messages/mod.rs`, `BridgeManagerMain.pas` | 真实高推理档位（`xhigh`/`max`）实际耗时分布待真实上游观察 |
| 相邻 1–4 | 序号去重冲突、早断连诊断、跨检查诊断串用、GUI 状态对齐 | 已通过代码审计与针对性测试确认 | 已修复并验证；已通过单元测试与 Delphi 11 临时目录编译验证；尚未进行真实上游验证 | `phase3_adjacent_risks_seq_dedup_cancel_diag_and_per_check_diag` | `src/openai_messages/common.rs`, `responses.rs`, `mod.rs`, `BridgeManagerMain.pas` | GUI 运行期视觉展示待部署后人工核验 |
