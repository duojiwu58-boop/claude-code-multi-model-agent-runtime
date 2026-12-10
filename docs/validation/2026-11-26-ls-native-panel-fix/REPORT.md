# Native Claude panel repair — 2026-11-26

The previous M5 acceptance covered direct HTTP and the explicit-input CLI entry,
not the ordinary VS Code Claude panel. Reporting that as completion of the user
workflow was inaccurate. The user reproduced a 400 on output_config.

Fixed:
- Client output_config.effort and thinking controls are overridden by the GUI's
  selected native LS model. Structured-output formats remain explicitly unsupported.
- System/developer messages appended inside messages are excluded from LS input
  and history, just like top-level system/developer fields.
- Claude metadata.user_id conversation identifiers now bind stable LS sessions.

Observed native-panel tests against the installed Windows service:
1. After only the first fix, the actual panel exposed a second 400: final user
   message required. This was fixed, not counted as a successful assistant reply.
2. Native panel greeting returned PANEL_LS_OK (native-greeting.json).
3. Native panel file task created the exact requested file and read back the
   random marker (native-file.json). Disk contents and SHA-256 were verified
   independently (file-result.json); temporary file/root cleaned afterward.
4. Installed binary matches final Release hash; service Running, LS Host ok
   (installed.json). 412 workspace tests passed, 7 existing ignored; strict Clippy passed.

Success tabs remain open in VS Code for inspection. These checks verify native
single-turn text and native file execution. Native-panel multi-turn behavior has
not been separately exercised here; stable identity/history mapping has regression
tests. User-block automatic-reminder provenance remains the existing documented
limitation; no heuristic reminder stripping was introduced or claimed.
