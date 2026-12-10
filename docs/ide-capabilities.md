# AgyStudio IDE capability evidence

This is the M0/M1 vertical slice, not completion of M0 or M1. Evidence date: 2026-11-19 (Asia/Shanghai). The existing Bridge, installed service and production configuration were not changed.

## Baseline

- Delphi Win64 compiler 36.0; Windows 10.0.26300; PowerShell 7.6.10.
- Installed AGY reports 1.5.11. WebView2 installation includes 157.0.4341.60.
- Independent output: `gui/delphi12/AgyStudio/Win64/IdeBaseline`.
- Baseline EXE SHA256: `4EC4DE0A763829D93C6909642686FE0C65E2A49DD00CC082F0E8E8ABBD02C848`.
- Existing actual-WebView2 smoke passed. Evidence: `C:\Users\bobwu\AppData\Local\AgyStudioReview\5f9aebeb-ca82-49d2-8f1c-0dafc094e018`.
- Before-edit source snapshot: `E:\Users\bobwu\AppData\Local\Temp\AgyStudio-source-before-20261118-204042` (compiler outputs excluded).

## Implemented slice

| Capability | Evidence / boundary |
|---|---|
| Explicit task state | `core/AgyProtocol.pas`, `core/AgySession.pas`; only `end_turn` maps to succeeded. This means backend turn ended, not tests passed or changes accepted. |
| Local transactional state | `core/AgyStore.pas`, Delphi-bundled FireDAC static SQLite; no new downloaded DLL. Project-specific DB under `%LOCALAPPDATA%\AgyStudio\tasks`. |
| Stream persistence | Raw ACP and display events have monotonically increasing SQLite sequence IDs. Up to 128 incoming lines are processed per UI tick and committed as a batch; terminal state flushes the transaction. UI does not claim an uncommitted stream is saved. |
| Draft recovery | Drafts keyed by session within project DB; successful task creation and clearing its draft occur in one transaction. Task prompt remains in DB. No prompt is automatically reissued. |
| Restart recovery | Nonterminal persisted tasks become `unknown`. Approval controls/tokens are never replayed. A process-local project mutex prevents a second writer from recovering a live owner's task. Canonical Windows path resolves junction aliases before hashing. |
| History | Latest 5,000 display events replay locally. When AGY supplies loaded history, a reset projection prevents duplicate local/backend text; original local and raw events remain in DB. No backend history is suppressed merely because local events exist. |
| Failures | Unconfirmed tool cards freeze as cancelled/unknown without fabricating exit codes; late turn text/tool events are retained raw but not projected after terminal. Backend disconnect/nonzero exit cannot become success. Unknown/empty stop reason is unknown; refusal fails; token/request limits are interrupted. |
| Repeated output | Current v1 AGY adapter appends each content event and replaces explicit rawOutput fields as snapshots. It never guesses by substring equality. The fixture proves this adapter convention, not every AGY release's wire semantics. Raw ACP is retained for diagnosis. |
| Unsupported forms | Non-enumerated arrays and unsupported field types disable accept and retain decline. Native validation rejects unsupported arrays too. |

## Verification commands

Run from repository root using PowerShell 7:

```powershell
./gui/delphi12/AgyStudio/tests/run-core-tests.ps1
./gui/delphi12/AgyStudio/build.ps1 -OutputDirectory Win64/IdeM1
./gui/delphi12/AgyStudio/tests/webview_smoke.ps1 -Exe ./gui/delphi12/AgyStudio/Win64/IdeM1/AgyStudio.exe -M1
```

GUI tests use a fake ACP process and isolated LocalAppData. They do not invoke a real model. Original GUI scenarios continue to pass, including models, approvals, required form fields, cancellation, same-process session/new, rollback, and stale-session isolation.

Final slice EXE SHA256: `A34C5CFC733B5F847F92C53375E2302D28031B5F672B1E6918B825D6668F7329`. Final actual-WebView2 `-M1` suite passed; evidence directory `C:/Users/bobwu/AppData/Local/AgyStudioReview/d957000a-d139-476b-b981-6d3a7cd916b3`, including `before-restart.png`, `recovered.png`, and `agent-exit.png`. Read-only `tests/verify_recovery.py` also passed against that database, confirming refusal/limit/unknown states, crash recovery, and raw ACP retention. Core suite passed with evidence `E:/Users/bobwu/AppData/Local/Temp/AgyCore-{DE3DA9E2-4CF3-49C4-8E0A-9163B39806F0}`.

The initial VCL build timed out before a workspace window appeared; inspecting its actual dialog showed WebView2 error `80004004`. Adding `FireDAC.VCLUI.Wait` made the same smoke scenarios pass. Missing GUI wait-provider registration is a plausible cause, but the underlying constructor exception was not captured, so it is not claimed as proven. Storage initialization now precedes asynchronous WebView creation to avoid masking future initialization failures.

## M1 slice historical boundaries (subsequent evidence below supersedes individual coverage claims)

- Independent Host / named-pipe API, background continuation after window close, command-id deduplication and request-tracker extraction remain unfinished. The window still owns the AGY Job and closes it before releasing its project lock. Pure state and SQLite modules are preparatory boundaries, not a complete Host.
- Real AGY worktree execution, cancellation versus file writes, full history behavior, exact tool content contracts and backend approval enforcement remain unverified. No real-model request was sent to the production repository.
- Monaco resource/worker prototype, editor IME/diff tests and M0 architecture risk experiments are not part of this slice.
- The database has schema version 1. Future versions are refused without migration. No automatic repair/deletion of corrupt DBs; open/write errors surface. There is no retention or output-blob limit yet. History projection is capped at 5,000 events; database growth and large single events remain risks.
- Disk-full, database corruption, power-loss, 8-hour soak and 100-cycle process cleanup are not yet acceptance-tested. SQLite tests prove committed persistence, rollback, mutex refusal and idempotent recovery, not those broader failure modes.
- Approvals remain memory-only actionable objects; raw requests/resolutions are retained as event evidence. Persistent approval lifecycle/expiry tables, task/turn/tool indices and migrations remain later M1 work.

- Draft input currently commits synchronously per input event. Typing latency percentiles and debounce/flush acknowledgement remain unmeasured. Display events are batched; this is not a claim that all persistence is asynchronous.


## M2 main-application integration slice (2026-11-19)

The main AgyStudio application now mounts the reviewed workspace modules beside the existing chat. This section records a subsequent slice; the M1 baseline and its remaining architectural limits above remain historical evidence.

- `Win64/IdeWorkbench` contains a three-column light workbench, Monaco tabs/diff, project tree/search, explicit UTF-8 versus CP936/GBK selection, file/selection context preview/removal, width handles and editor font preference. Physical IME, high-DPI drag/zoom and selection-specific main-app automation remain unverified.
- `AgyWorkspaceWorker` serializes bounded queued file requests off the UI thread. Native requests are reconstructed from a whitelist, duplicate/reserved keys are rejected, and native root plus generation is authoritative. Malformed work cannot kill the worker. Mutation timeouts never cause automatic retries.
- File save carries the original byte version; external edits are rejected. Mixed newlines are read-only in Monaco, its accessibility DOM and the native save adapter. Compound VFP files are refused. Project switch/close uses an explicit DOM discard panel; in-flight file work prevents switching/closing until its result arrives.
- Context is actual text, not a path-only reference. Full snapshot metadata/text is recorded as `context_snapshot` events, while the submitted prompt contains version/dirty labels and text. Both frontend and native send reject over 20 items or 256K characters without truncation. The bridge allows up to 8 MiB of JSON to accommodate valid 2 MiB files plus escaping; the bridge rejects over-limit requests before transport.
- The exact `https://agy-studio.local/index.html` source is trusted once. Virtual-host mapping contains only packaged static application files, not a project. CSP uses self scripts/workers and denies external/frame/object/form access; resources are origin-filtered. `build-assets.ps1` packages production files, never `dist/probe`. Both PowerShell and actual `.dproj`/MSBuild builds produced the required assets.
- `AgyPipe` now limits inherited process handles with `STARTUPINFOEX` and a stdin/stdout/stderr whitelist. UTF-8 BOMs were added to the new Pascal units containing Chinese; a compiler codepoint assertion and SQLite codepoint assertion avoid a same-garbled-literal false positive.

Validation:

```powershell
./gui/delphi12/AgyStudio/tests/run-core-tests.ps1
./gui/delphi12/AgyStudio/tests/run-workspace-worker-tests.ps1
./gui/delphi12/AgyStudio/build.ps1 -OutputDirectory Win64/IdeWorkbench
./gui/delphi12/AgyStudio/tests/webview_smoke.ps1 -Exe ./gui/delphi12/AgyStudio/Win64/IdeWorkbench/AgyStudio.exe -M1 -Workbench
```

All passed. Actual main-WebView2 evidence: `C:/Users/bobwu/AppData/Local/AgyStudioReview/acb9114b-2008-4d4e-bf35-923052400bc9`; screenshots include `workbench.png`, `recovered.png` and `agent-exit.png`. The suite covers project search, real file context reaching fake ACP, Monaco edits/save, CP936 preservation, mixed-newline readonly, external conflict, dirty-close cancellation, compound-file refusal, and all M1 checks. CP936 editing uses actual focused keyboard input after UIA activation; this is not evidence of physical Chinese IME composition. A separate read-only SQLite check confirmed the exact file context plus version/dirty/text. Worker malformed-request survival passed, and core UTF-8/SQLite Chinese checks passed.

Implementation test EXE SHA256: `04BE41D982EDEC5C412DBE2CE9C5EA010650A4C6410F9D5E0E9BCBBBC4580CC1`. `.dproj` output is independently at `Win64/IdeDprojReview`; the first attempt lacked the BDS process environment and could not find cgrc, then succeeded with the proper Delphi environment. No installed application/service was changed.

M3 task worktree/review/accept/revert controls and M4 verification panel are not integrated in this slice. Real AGY workspace experiments are separate evidence and are not inferred from fake ACP. The subsequent M3 slice adds the same context count/character bounds at addition time. File watching, cancellation of in-flight file IO, model virtualization and background Host remain incomplete.


## M3 main-application integration slice (2026-11-19)

`Win64/IdeChanges` adds committed-HEAD task creation with explicit dirty-exclusion confirmation, source/task switching, structured changes, explicit UTF-8/CP936 diff, acceptance bound to the reviewed task bytes, and recoverable per-file undo. It is a single-task, tracked regular-text modification slice, not complete M3.

The native host chooses sibling `.agystudio-tasks/<source-key-prefix>/<full-GUID>/{worktree,state}` paths on the source volume, outside both trees. It persists the descriptor before Git side effects and reloads it after restart. A too-deep task path is rejected before creation; the first integration test exposed a Windows temporary-journal path limit, corrected by shorter controlled names plus a conservative path-length guard. Incomplete creation intent is retained for inspection; there is no automatic destructive cleanup or automatic retry.

The adapter uses backend `ReviewFile` so rendered task text and SHA256 derive from the same bytes. A one-use preview token binds source/task/path and versions; native accept requires the expected task hash and the backend checks its exact `AfterB` before any journal write. AGY and file-worker operations exclude new accept/revert/create/open/return work, and pending workspace operations disable new prompts. Source changes after review, task changes after review, dirty source baselines and unsupported formats remain explicit conflicts; bytes are not normalized to force acceptance. The diff baseline is the committed Git blob, not a promise that checkout newline conversions are identical.

Transaction status is reconstructed from the validated journal and current file bytes. An applied transaction can be reverted only when the source still matches the applied version. New/deleted/renamed/binary/compound files show unsupported reasons with acceptance disabled. Hunk acceptance, generic merge and transactional task-directory cleanup remain unfinished.

Actual main-app tests passed:

```powershell
./gui/delphi12/AgyStudio/build.ps1 -OutputDirectory Win64/IdeChanges
./gui/delphi12/AgyStudio/tests/webview_smoke.ps1 -Exe ./gui/delphi12/AgyStudio/Win64/IdeChanges/AgyStudio.exe -Workbench -M3
./gui/delphi12/AgyStudio/tests/webview_smoke.ps1 -Exe ./gui/delphi12/AgyStudio/Win64/IdeChanges/AgyStudio.exe -M1 -Workbench
```

M3 evidence: `C:/Users/bobwu/AppData/Local/AgyStudioReview/dc78a2c5-b093-4d46-94fa-59a634bb3970`, with `task-diff.png`, `task-accepted.png`, `task-reverted-after-restart.png`, `task-source-conflict.png`. It verifies dirty exclusion, CP936 diff, unsupported addition refusal, task review-version rejection, byte-exact acceptance in the controlled fixture, restart journal recovery, byte-exact revert, source review-version rejection and return to source. M1/M2 regression evidence: `C:/Users/bobwu/AppData/Local/AgyStudioReview/73ff98af-3ffd-485a-8ba4-e00bd9335a47`.

Slice EXE SHA256: `33B5CEC6BF37B7E187DD419D6899520ABF2660AFAFBE5394C31721449A54B507`. No task was created in the production repository. All GUI write tests use disposable fixture repositories. The test's byte-equality assertions apply to this fixture, not to unrelated real-AGY checkout/newline experiments.

The pipe overflow fix now checks each segment before allocation or newline emission. Main-agent independent transport evidence reports 735 assertions / 0 failures across 100 loops, all processes exited: `Temp/agy-pipe-tests-8cc3a6d232534f96b7b1d260f8e57e99`. This is transport coverage, not 100 GUI launches or an eight-hour soak. Context addition now rejects over-limit items before retaining them, preserving the previous selection.


## M4 main-application verification slice (2026-11-19)

The main application now routes a native-whitelisted, generation-bound verification protocol to a dedicated service worker. Command previews require a one-use native approval token. Root/session/AGY mutation changes are blocked during verification; cancellation and polls remain available. Pending request IDs cannot be overwritten. Results and configuration/evidence paths are persisted as verification events. Snapshot captures root/generation under its context lock. Malformed workspace-worker requests cannot kill its queue; the regression suite includes malformed JSON/object/action/generation followed by valid IO.

The panel refuses preview/run when **any** editor model is dirty, exposes actual executable/argv/cwd/input hashes, output and compiler status, and navigates recognized diagnostics to the original project file. VFP ERR is explicitly CP936 and only the native original PRG path can become a diagnostic target; unrecognized lines stay text. Main GUI evidence includes Delphi success/failure, stale input, actual Monaco cursor line, Chinese VFP success/failure, compile-only target non-execution, long DPR cancellation, and dirty A while B is selected. Current profiles use fixed local Delphi 23.0 and VFP9 paths; there is no automatic compiler discovery. Delphi dependencies beyond the listed DPR are not version-monitored. VFP PJX/include and compound forms remain unsupported.

The first standalone service recompile after adding diagnostics failed because its test DPR omitted AgyDiagnostics; the explicit unit mapping was corrected and the parent independently reran the complete service suite successfully (`Temp/AgyVerificationServiceTests-f5772a7b-1ba5-4a0c-8249-273015d49141`). This was a test-entry compile regression, not a successful pre-fix suite.

Tool cards now use the reviewed bounded tool-output reducer: text increments preserve repetitions; explicit raw streams replace snapshots; diff newText replaces by path and is labelled as an AGY report, never user acceptance or proof of disk bytes. Unknown structure remains in expandable details. Oversized snapshots cannot be applied from truncated text; per-event reducer exceptions are contained. Durable raw ACP remains the diagnostic source. UI projection does not invent a raw event reference when none is supplied.

Transport evidence separately covers 735 assertions and 100 lifecycle loops with process exit and stable warmed handle counts; it is not 100 GUI launches or an 8-hour soak. Independent Host/background continuation, schema migrations, retention, full filesystem watch/dependency tracking, and unsupported change kinds remain unfinished.


M4 final main-GUI evidence: `%LOCALAPPDATA%/AgyStudioReview/59f2a12b-efcd-4d96-96d6-e1d5c2f3645f`; `-M4` also invokes `tests/verify_compilation.py` against the still-open main app SQLite database and actual VFP files. Diagnostics now retain each file's established encoding, never change the default selector, and bind hints to the displayed run configuration. The mixed UTF-8 Chinese / CP936 Chinese external-refresh regression passed. Earlier added UIA tests exposed a stale editor handle/null race; the test now waits for the requested model content before focusing. Layout inspection found focus-scrolling outside the central grid; bounded grid height/clip fixed it and the final screenshot shows the actual source and cursor.

Tool-diff snapshot/repeated-text M1 regression and full workbench GUI passed with evidence `3674fd34-de8d-4c2b-b6eb-2b4173cc4309` before the final per-file encoding refinement. Core tests passed at `Temp/AgyCore-{E0AFB265-F020-4A21-B58B-B04A4A94885A}`; reducer Node suite passed 13 tests. These are slice-level checks, not all roadmap milestones.

## Frozen M4 review candidate packaging

The independently accepted `Win64/IdeVerifiedReview` executable (SHA256 `872849F4D645115CD0B737F3709E605DE29BE8131750B0F0C50015A50C220038`) was packaged without rebuilding current work-in-progress code. Candidate: `E:/Users/bobwu/AppData/Local/Temp/AgyStudio-RC-20261119-060024/AgyStudio-Win64-M4-slice.zip`; archive SHA256 `6149A272D0BB996BB08449F25C040C5926A0D51E08BBAB70A93933FC76BFCCF2`. The fixed whitelist includes runtime files, static web resources, third-party notices, limitations and the verifier. No tests/probe/cache/compiler intermediates/user history/configuration are shipped. Manifest covers 23 files, excluding itself explicitly; the external ZIP hash is an integrity check, not a publisher signature.

Fresh extraction passed the verifier and basic actual-WebView2 smoke (`e41fd1ec-c0b5-4502-846f-5d42313788c9`). Independent tamper fixtures verified rejection of missing files, extra files, size changes, same-size hash changes and reparse entries. No installation or Release overwrite occurred.

Separately, the frozen M4 source snapshot was copied to the candidate evidence directory's `msbuild-source`, with local offline node_modules and the accepted WebView2 loader copied in. Framework MSBuild built its `.dproj` with isolated `Win64/IsolatedDproj` output successfully; web/index.html exists and probe is absent. Result EXE SHA256 `C707B173D1D4C732041A423B538CB25D7ED53E65272F4871341C25ADF4F809F8`. This build is not substituted into the reviewed candidate and is not a production installation claim.

Packaging builder follow-up: `packaging/Accepted-M4-Runtime.json` now pins all 21 runtime files from the independently accepted candidate (size and SHA256), not only the EXE. `New-Candidate.ps1` validates this exact fixed-M4 set before copying, and verifies staged copies again before packaging. It is not a generic new-release builder. Same-EXE/modified-chat.js negative input was rejected before creating output; all original 21 runtime entries match. Current source verifier additionally rejects a `.` path component as well as `..`; a dedicated malformed-manifest fixture was rejected. Evidence: `Temp/AgyCandidateBuilderTests-ad88501a-f68c-46c0-bed6-3ed9d086dae0`.

The previously generated ZIP has not been changed or reissued: its SHA256 remains `6149A272D0BB996BB08449F25C040C5926A0D51E08BBAB70A93933FC76BFCCF2`. Its bundled verifier is the earlier version without the additional explicit `.` component check; the fixed whitelist-generated manifest contains no such components. The runtime reference is builder-only and is not inserted into that archive.

## Single-file presence (A/D) GUI integration slice

A subsequent `Win64/IdePresenceVerify` build integrates the reviewed presence-v2 backend; the frozen M4 candidate ZIP and IdeVerifiedReview remain unchanged. The application explicitly links AgyFileTransactions. No fault-injection flag is enabled. Ordinary nonempty and empty additions/deletions have real review, accept and revert buttons. Preview distinguishes an existing empty file from a missing side; missing sides exist only in a read-only diff, never as saveable file models. Deleted source files retain recoverable transaction backups; undo addition moves that created file to a recovery backup, while undo deletion restores only into the checked absent target.

Preview tokens are one-use and bind source/task/path/generation/operation/task version plus source presence, hash, volume and file ID. Empty versions are refused. The backend repeats authoritative byte/presence checks at mutation. Source absent→empty creation is a conflict, as are task changes or a reappearing deleted task file. Refresh invalidates the visible old review/diff; dynamic review/revert buttons are disabled while the serialized operation is busy. Initial GUI testing caught an enabled undo button during automatic refresh: the request was safely refused as busy, and the UI now disables it until usable.

The adapter now probes source files through NTFS guarded-file constraints for existing M operations too. This conservatively narrows supported filesystem/attribute cases; no fallback bypasses those checks. Old tasks without complete occupancy baselines cannot accept additions and show a rebuild-task notice. Rename, directory, hunk and VFP compound/paired formats remain unsupported. User-facing preview shows operation and existence; technical blob/checkout/hash metadata is under version details. Git-blob display and checkout-byte application guards remain distinct, so newline differences can conservatively reject.

Actual WebView2 `-Workbench -Presence` passed at `%LOCALAPPDATA%/AgyStudioReview/3839c11b-82c6-46de-aad4-a9b8f5af01a0`: nonempty/empty A and D preview/accept/revert, changed task addition, deleted task reappearance, external creation of an empty source target, PJX refusal, and the existing CP936 M/restart/revert/conflict regression. Direct adapter assertions cover generation crossover, one-use token, empty version, changed task and valid fresh-generation acceptance. Test repos disable hooks/signing locally; no global Git configuration changed.

## Independently accepted Presence candidate

A separate package now pins the independently accepted `Win64/IdePresenceReview` runtime (EXE SHA256 `DE9619025B708D349763F5F4EC49AE5EBE2ED92FBCC31177CE423E1C8E3C55D3`). `packaging/New-PresenceCandidate.ps1` uses `Accepted-Presence-Runtime.json` to validate all 21 runtime files before/after copying; it cannot package arbitrary current source output. The M4 builder, M4 reference and old ZIP remain unchanged. No catalog WIP sources/tests are included.

Candidate: `E:/Users/bobwu/AppData/Local/Temp/AgyStudio-Presence-RC-20261119-062501/AgyStudio-Win64-Presence-slice.zip`; SHA256 `2251B8F1EAE5CF8E8AB4B6B9561F7850D7FDE7D01553D2ABE19A3DB711B93B5D`. The 23-file manifest covers runtime, verifier and Presence-specific limitations; manifest itself is explicitly excluded and the external archive hash covers it. Limits include no catalog/archive GUI, no semantic LSP, and guarded single-file A/D scope (not rename/directory/hunk/compound VFP). No install or publication occurred.

Fresh extraction passed complete size/hash/missing/extra/reparse-aware verification and a basic actual-WebView2 smoke with isolated LocalAppData (`38fc11ce-c400-43b0-baf3-ae6a05d36244`). Same-EXE/same-size modified web/chat.js was rejected before output creation. The source runtime's prior independent functional matrix passed Presence/M3 `6cb7342b-feae-4f61-bb3d-1df8b2ebc835`, M4 `7aae7423-1ad5-44c5-bff0-9f08e12f24dc`, and M1/workbench `2a2b50be-51e6-47eb-bb3f-247729fea770`; packaging does not extend those claims.


## Task lifecycle main-application integration (implementation freeze, 2026-11-19)

The current source integrates the reviewed native catalog, source/task leases, typed Store borrowing, read-only history, native worker context, and legacy bridge. Window transitions resolve registered identity before acquiring source then task locks; a fresh fixed-generation worker must report its root and read-only mode before any Store/AGY startup. Lifecycle transitions keep editing/submission guarded until that handshake. Failures keep explicit diagnostic/reconnect paths; requests with uncertain effects are not replayed. A local catalog connection is closed before starting the worker to avoid overlap with its final WAL-sidecar cleanup. The observed earlier startup failure was `Unsafe database or sidecar handle`; a delete-pending sidecar/link-count race was inferred, not directly measured.

The GUI supports paged tasks, distinct active/recent/current indicators, create, archive, read-only open, and explicit activation. Archive preserves the task worktree, state and history. Its files/history are read-only and AGY/verification/Git change scanning are denied natively. Recorded transaction pages are evidence, not recovery; archived diff remains explicitly unsupported. Read-only history rejects any WAL/SHM/journal sidecar and never repairs originals. Activation rechecks actual transaction bytes/backups/identity through read-only inspection; subsequent accept/revert retain their existing version protections. These checks are point-in-time observations.

Old INI is byte-preserved; the new catalog and `workspace-v2.ini` replace single-slot writes. Direct old-worktree startup first resolves its source identity. Import diagnostics retain bad/skipped records. Reconciliation is explicit, checks existing manifest/Git/transactions, never reruns Git creation, preserves an existing base, and leaves the task archived until explicit activation. Historical BOM-less INI uses the Windows ANSI code page (CP936 on this machine), not guessed UTF-8.

Implementation-agent real WebView2 test, fixed main-review EXE SHA256 `E9B651D2A29352730BE72463167215437EDCBC9B25FF29441B4463669B18A572`:

- Command: `tests/webview_smoke.ps1 -Exe Win64/IdeLifecycleFinalReview/AgyStudio.exe -Workbench -Lifecycle`, exit 0.
- Evidence: `C:/Users/bobwu/AppData/Local/AgyStudioReview/8b40ea15-9767-46ff-918c-f35e48f931d6`; legacy migration evidence is its `legacy-migration` child.
- Includes original Workbench/M3 assertions, T1 archive and exact task/state/history inventory preservation, native Git denial, source/task second-window exclusion, source HEAD advancement, T2 new baseline, dirty archive cancellation, close not overwriting an existing guard, explicit activation, active/recent/current separation, six-task pagination and guarded paging, failed Git-create intent retained/archived without retry, new task after recovery, locked legacy INI initialization with zero AGY launches, explicit reconnect, and CP936 old-mapping reconcile/activate.
- Native worker 139 assertions also passed independently: parent evidence `Temp/AgyNativeWorkerTests-6e4c443a-84b0-4334-970e-c34260ae92c2`. Includes failed initialization metadata access, two same-source inspections, and CatalogOnly+active task remaining read-only.

The parent independently passed the same final executable with `-Workbench -Lifecycle`: evidence `f06efa17-f7b9-4404-93fa-8174a769800f` and its `legacy-migration` child. Same-runtime independent M1/Workbench passed at `9c8941d1-1c3e-4250-8fed-0af3f10a9156`, and M4 at `7494133c-92cb-4183-b615-6aaff1f68fd1`; final same-runtime Presence/Workbench passed at `0f36b466-c990-4016-be55-4ae22214dadc` (complete log and exit 0). Missing-source diagnostics already recorded are not automatically upgraded if the directory returns; explicit repair remains unimplemented. Old candidate ZIPs and accepted runtime references remain unchanged. This slice does not establish LSP semantics, ConPTY, background Host survival, task directory garbage collection, long-duration soak stability, or real-model task-lifecycle experiments.

Lifecycle compatibility boundary: source/task exclusion is verified between new-version windows. Older per-project-key releases may not coordinate when opening a different task root. Old/new versions must not write the same source concurrently; retaining old packages for rollback does not imply parallel-write compatibility.


Lifecycle portable candidate (no rebuild/install/publish): `E:/Users/bobwu/AppData/Local/Temp/AgyStudio-Lifecycle-RC-20261119-final/AgyStudio-Win64-Lifecycle-slice.zip`, SHA256 `97A96A1DFE3B2AC0FE8F52FE3F01EEEA52ACB8394DE8C5C745F704ABF7C73DB7`. The separate Lifecycle builder validates the fixed 22 runtime files before/after copy, verifies all 24 manifest files, and rechecks all 25 compressed entries including the manifest. Fresh independent extraction passed the unchanged verifier before and after a basic GUI startup/normal close with isolated LocalAppData and fake ACP. Startup evidence: `LocalAppData/AgyStudioReview/51475417-3f02-4584-b6f8-ca1d1b6d76c6`. The same-EXE/tampered-chat.js negative builder test was rejected before packaging. These packaging checks do not substitute for the independent final-runtime functional suites above. Old M4/Presence packages, builders and accepted references were not changed.


## Project-agent orchestration slice (2026-11-19)

The project task panel accepts a goal, acceptance criteria, a native verification recipe and a visible 1–5 round budget. A stable project-run ID spans ACP rounds; durable snapshots/intents precede execution. ACP `end_turn` schedules native verification rather than completing the project. Real failures can feed the next bounded repair round; successful verification waits for explicit user acceptance, which rechecks the complete tracked input fingerprint. Acceptance does not merge or accept worktree files into the source project.

Implementation-side actual WebView2 Go tests passed on `IdeProjectRunVerify3` (`F40235316631B2E0A8D524679DEDCE396641AD9F075CBFBC92ABD8CD17C8A655`): `Temp/agy-project-run-gui-1d4ecf3f7e154becbea70e36c6e130fc` covers two real source-file edits, real `go test -json` failure, failure evidence in the next ACP prompt, repair, waiting for acceptance, stale acceptance refusal and explicit revalidation/acceptance. Matrix evidence `Temp/agy-project-run-gui-a4f1b7d3ada5473588f5ecbeace9fbdc` exited 0, including its persisted-evidence verifier (`--verify --matrix`); covers bounded failure, cancellation and crash recovery without automatic replay. These tests replace the model with an ACP fixture; filesystem changes and compiler/test processes are real. The new complete workflow has not yet been accepted with an online model.

Native Model58 and ProjectRun26 were independently reviewed and run by the parent (`Temp/AgyProjectState-main-868126b425514001bbd96f1f92df6704`). Recipe factory12 also passed independently (`Temp/AgyProjectFactory-main-519aa32ba9744b59b1cae50f119bf4df`). Rust/Delphi/VFP main-GUI integration remains under test; standalone runner evidence alone is not a main-application claim. The native factory uses this machine's BDS 23.0 and VFP 9 paths, not a general toolchain configuration UI. Build success is not evidence that business requirements or unconfigured tests pass. Editor encoding/version protections and agent prompt instructions do not enforce a sandbox over AGY's own tool writes. Old frozen candidate packages remain unchanged.


Integration regression found by the parent: the first four-language factory used a throwing generic JSON getter for absent optional arrays; Go preparation therefore stopped before any ACP prompt (`Temp/agy-project-run-gui-1d09e7f012064ff9b7f55f91de745421`). Optional arrays now distinguish absence from malformed types. The expanded 18-check factory suite exercises actual native command conversion for Go, Rust and VFP as well as Delphi; implementation evidence `Temp/AgyProjectRecipes-{05CFD4E1-1707-43C0-8BFD-B8786DAFCDF7}`. A rebuilt main GUI must pass again; the earlier 12 factory checks did not cover this integration path.


After that fix, the parent independently rebuilt `IdeProjectRunReview` and passed the complete real-Go GUI matrix: `Temp/agy-project-run-gui-49fa560cd92d4435b06a83dfe99f3a67` (exit 0). The expanded 18 factory checks also passed independently. The same Review runtime is being used for the other language GUI paths and earlier-feature regressions; those results remain pending.


The same parent-built Review executable `D4AC230B2BD66A2A8B6544BDD23CEEFD200CB8C0148E471E69493868F0256CF1` then passed the remaining main-GUI language workflows (workspace implementation agent, real WebView2): Delphi DPR `Temp/9665393b3ac542a5a0061f7e38d519c7`, Rust `Temp/cfc6f3f8186d4470b62daf9308b3a82e`, VFP PJX `Temp/bd38dca4e4dc4d7e88221c9b36ea1e4e`. Each performs a real failure, feeds actual logs to the second ACP fixture round, repairs a second file, validates successfully, waits for the user and explicitly accepts the result. VFP builds an APP without running it; its project-pair changes are retained in evidence. Delphi DPR and VFP build checks do not establish business tests. DPROJ main-GUI execution remains unverified.

Reproducible new GUI entries (temporary repositories and isolated local configuration only): `tests/project_run_gui.ps1 -Exe <absolute Review EXE> -Matrix` and `tests/project_languages_gui.ps1 -Exe <absolute Review EXE> -Language rust|delphi|vfp`. The corresponding ACP fixtures replace only model behavior, not compiler/test execution. The parent is running the older M4/Lifecycle regressions on this same runtime; no package/install/commit/publish was performed.


The final user-facing VFP preparation message was shortened to a readable build plan; the native evidence JSON was not changed. Parent-built final Review SHA256 is `99DF5E0825930DC52CA7083EDB9CEC5E0ADB52FCEA1817C43D1849A1A696773F`. Its independent complete Go matrix passed at `Temp/agy-project-run-gui-70c57f8567d2477f8d40438de6614ff8`, and its independent VFP PJX GUI repair/acceptance passed at `Temp/8ddf60ef191c4526b68ae9dfc492792b`. Rust and Delphi DPR GUI evidence above used the immediately preceding Review runtime; the last product difference is the VFP preparation display text. Old M4/Lifecycle regression scripts now use UIA ValuePattern for the two CP936 edit operations and ExpandCollapsePattern for the deliberately collapsed single-file panel; these changes do not establish keyboard/IME coverage.
