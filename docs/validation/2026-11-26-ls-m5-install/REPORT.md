# M5 installed acceptance — 2026-11-26

Status correction: installed service/Host checks passed, but native Claude panel
compatibility was not covered. User reported output_config rejection; follow-up
repair and native-panel greeting/file verification passed; see
`../2026-11-26-ls-native-panel-fix/REPORT.md` for the corrected scope.

Delivered: Model Center LS model/reasoning selectors based on native catalog IDs;
forced Turbo; reference AutoApproval/Pacer enabled in Host; model preferences
persisted in bridge-state.json/ls_models and restored on reload/restart. No
system/developer/tool instructions are inserted into LS user text.

Verification:
- 410 tests passed; 7 existing opt-in tests ignored. Strict workspace Clippy passed.
- Delphi Release build: zero errors/warnings. Rust Release built; linker import-library messages only.
- Latest real Release HTTP: two turns, same Cascade, native file copy, exact user
  text, Turbo wire field, no local approval marker leaked, valid catalog selection,
  stale selection rejection, reload persistence and old-session conflict.
- Installed virtual-account service: native file task passed after final binary update.
- Installed GUI: reasoning High → Low persisted, survived service restart; model
  selector changed to gemini-flash-worker-agy. Returned to Gemini 4 Neon High.
  UIA SelectionItem did not trigger Delphi OnChange; verified actual keyboard
  events through standard native combo HWNDs and read back backend/state results.
- Owned Host runs as mini002\bobwu, task Interactive/Limited/Running; port 18791.
- Replaced files match Release/GUI source hashes (final-hashes.json).
- Real rollback rehearsal restored old binary/config and healthy original route,
  followed by successful installation. Six old ACP profiles archived with user approval.
- Acceptance process trees exited and temporary output roots were cleaned.

Reference algorithm: supported permission/runCommand/filePermission only, once per
trajectory/step, live-state revalidation, nonblocking 320–2800 ms class/content/
activity-dependent pacing. It does not answer questions or retry unknown outcomes.
Core deterministic tests cover pacing, stale cancellation and duplicate attempts.
Turbo may execute tools without an approval card; this run does not claim a live
Turbo permission card was forced or separately observed.

Resolved installation findings:
1. Legacy agy-host.py already owns port 18789; new Host uses 18791.
2. Old ACP protocol profiles prevented service startup. Initial failure restored
   old files and health. User approved archival; other provider files retained.
3. Provider directory is read-only to the service. GUI settings now use existing
   writable bridge state; provider-directory permissions were not broadened.
4. GUI refresh now leaves open dropdowns intact.

Backup/legacy profile archive: `C:\Users\bobwu\AppData\Local\ClaudeCodeBridge\backups\ls-m5-20261125-172218`.
Current workspace: `H:\Projects\apps-d\codex-gemini-bridge`.
Current model: `gemini-4-neon-high`; fixed Turbo and automatic approval enabled.

Existing scope limits remain: explicit input entry for proven user-only Claude
requests; ordinary Claude panel automatic text provenance is not solved here.
No official IDE/AntigravityCN/AgyStudio GUI is required by the installed Host.
