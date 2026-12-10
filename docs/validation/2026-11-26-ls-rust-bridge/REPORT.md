# Rust LS backend development acceptance

Date: 2026-11-26, Asia/Shanghai. Development scope M1–M4 delivered. Installed
Windows service and logon-task deployment were not performed (M5 requires a
separate deployment instruction).

The tested path is the actual Rust `claude-bridge.exe` → authenticated Rust
`claude-ls-host.exe` → owned official LS 2.35.1, model `gemini-4-neon-high`.
It is not the earlier Python inference adapter. Python only drives HTTP requests,
the real Claude Code CLI and isolated MCP fixtures.

## Results

| Check | Evidence and result |
| --- | --- |
| Exact user input | [Initial Rust evidence](result.json), `outbound.jsonl`: two sends match user texts exactly; forbidden system/tool markers absent |
| Release artifact independence | [Release test](../2026-11-26-ls-rust-release/result.json): copied EXEs ran from a temporary package directory; real file copy, SSE/JSON and same-Cascade continuation passed |
| Native stream / transcript | Native Connect state merges; offline replay/rewrite/stale-idle tests; two real turns use one Cascade without replaying old input |
| Native usage | Real SSE final usage has `ls_usage_status: native`; input/output/cache totals come from distinct current-turn `metadata.modelUsage` entries. Unit fixture verifies thinking is not double-counted. Unknowns are explicitly marked placeholders |
| Approve / reject / duplicate | [Lifecycle evidence](../2026-11-26-ls-rust-final/result.json): file absent before approval, present afterward; rejection leaves no file; duplicate approval rejected |
| Cancellation / concurrent isolation | Same lifecycle evidence: background count 1 before cancel, 0 afterward, fresh idle/Canceled state; no delayed file after 38 seconds for a 35-second command; other session completes |
| Crash / recovery | Same lifecycle evidence: forced Host exit, restarted engine with new PID, ordinary continuation rejected until explicit resume; resume sends no message and subsequent turn recalls original content |
| HTTP disconnect / deadline | [Disconnect evidence](../2026-11-26-ls-rust-disconnect/result.json): both stop their own tasks, no late files, no normal `message_stop` on timeout; processes exit normally |
| Actual Claude Code | [Client/MCP evidence](../2026-11-26-ls-rust-client-mcp-utf8/result.json): installed CLI 2.1.251 completes file copy and a second turn through the explicit-input entry, one client inference turn each; output and disk marker match |
| Native MCP execution | Same evidence: LS calls configured `bridge_probe_value`; server receives native conversation metadata; returned random value reaches HTTP response. No client tool callback is generated |
| Model Center | LS route label, Host status/version and selected model integration compiled; Delphi build has 0 warnings / 0 errors. Installed GUI/service were not replaced |
| Offline tests | `cargo test --locked --offline --workspace --quiet`: 409 passed, 7 explicitly ignored, 0 failed. Five LS bridge tests rechecked after input-validation tightening |
| Static checks | Workspace `cargo clippy --locked --offline --workspace --all-targets --all-features -- -D warnings` passed; new Rust files formatted; Git whitespace check passed |

The lifecycle evidence's overall `passed:false` is retained honestly: its M3
checks completed, then an early CLI-output capture assertion failed. The CLI
entry was fixed and independently passed in `ls-rust-client-mcp-utf8`. These are
separate verified runs, not a claim that the earlier entire run passed.

## Findings and limits

The real Claude request [structural probe](../2026-11-26-ls-claude-provenance/structure.json)
contains an automatically added user text block and a trailing system message.
Ordinary Claude messages are therefore not declared user-only. The supported
entry `scripts/invoke-ls-claude.py` takes an explicit UTF-8 prompt file, dispatches
at most one matched task and maintains accepted history. It preserves the user's
input instead of stripping reminder strings. Native panel integration remains
outside this delivery; this is a real console CLI integration.

LS REQUEST_REVIEW does not gate every workspace file edit. The approval test
therefore uses a terminal write requiring a native permission decision; the
Host never automatically approves it. The first cancellation fixture incorrectly
waited for a RUN_COMMAND completion shape, which caused cancellation after the
write. The corrected fixture requires a live background task and a nonexistent
output before canceling. Both the failed evidence and corrected evidence remain.

Windows Python stdout initially encoded Chinese as GBK while the parent expected
UTF-8. The entry now explicitly emits UTF-8 and captures the child CLI's output.
No task was silently resent to repair those test failures: each acceptance run
uses a fresh isolated root/session.

The backend is text-only. Unsupported generation controls are rejected;
`max_tokens` is explicitly diagnosed as unenforced. Session capacity is 256;
request bodies are limited to 2 MiB. Unknown usage is not claimed to be real zero.
MCP settings belong to the isolated engine root, not another application's data.
Reference-source provenance and redistribution status are in `crates/README.md`.

## Artifacts and cleanup

[Package manifest](../2026-11-26-ls-rust-release/package.json) records SHA-256 and
sizes for the release bridge, Host, Computer Host, Model Center and support files.
Release binaries remain in `target/x86_64-pc-windows-msvc/release`; the built
Model Center is `ClaudeBridgeManager.exe` at repository root.

Every acceptance root was checked against its recorded ownership and temporary
path prefix before cleanup. Output hashes were rechecked and recorded PIDs were
absent. Each run has `cleanup.json`; temporary package staging was removed after
its real HTTP acceptance. The existing `ClaudeCodeBridge` service remains running
and was never stopped or replaced by this work.
