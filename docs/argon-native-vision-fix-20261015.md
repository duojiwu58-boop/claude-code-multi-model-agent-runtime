# Argon native image input fix (2026-10-15)

## Reproduction and cause

Using the configured Google `gemini-4-argon` profile and a generated 64x64
solid-color PNG, both Interactions and GenerateContent recognized the color.
Interactions also succeeded with storage, client functions, Google Search,
URL Context, and Code Execution enabled together. Setting `background=true`
and an output budget of 65,537 reproduced HTTP 400:

`Image input modality is not enabled for models/gemini-4-argon-agent`

The public `gemini-4-argon-agent` model ID itself returned 404. The failing
name is exposed by Google's background backend, not configured by the bridge.

## Change

Argon requests containing images now cap output at 65,536, keeping native
image input on the standard Interactions path without enabling background
execution. This includes historical images and screenshots nested in tool
results. Image bytes, client tools, configured built-in tools, and streaming
are preserved. Text-only long decode retains its existing behavior. A bridge
diagnostic explains the image-specific output cap. No vision proxy is used.

## Verification

- Offline regression suite: 330 passed, 4 pre-existing opt-in tests ignored.
- Added image/URL/tool-result/history cases, storage and streaming combinations,
  and HTTP forwarding assertions for original image bytes and client tools.
- `cargo clippy --locked --offline --bin claude-bridge -- -D warnings`: passed.
- `cargo build --locked --offline --release --bin claude-bridge`: passed.
- Opt-in live regression: set `ARGON_VISION_TEST_PROFILE` to the local Google
  Argon profile, then run `cargo test --locked --offline --bin claude-bridge
  argon_image_live_native_stream_and_json -- --ignored --nocapture`.
  It sends a generated red PNG through the Messages handler with a requested
  output budget of 262,144 and checks JSON and SSE color recognition/completion.
  Result: passed for both JSON and SSE; both recognized red and completed
  normally (66.10 seconds total).

Release binary: `target/x86_64-pc-windows-msvc/release/claude-bridge.exe`

SHA256: `2B40333E39171BE28A57BD6C17238863D97C2979BE601BC999C9AD73F05B16B5`

Built from the current working tree, which already contained unrelated
uncommitted work. This task changes `src/gemini_interactions.rs`, adds
`src/gemini_image_tests.rs`, and includes that test file from `src/tests.rs`.
The installed Windows service binary was not replaced; actual VS Code clipboard
UI interaction was not exercised.

## Stored background-to-image continuation verification

Follow-up verification retained the existing product fix; no additional
production behavior change was needed.

Added `argon_image_stored_transition_and_next_turn` for cached transcript and
tool-call continuations, including screenshots nested in tool results. It
checks the original stored ID, unchanged client tool, image bytes, the 65,536
output cap after context budgeting, and the next stored ID on a third turn.
Both streaming request translation and non-streaming HTTP forwarding are
covered. Full-history recovery translation also retains the image and cap.

Added opt-in `argon_image_live_after_background_continuation`:

1. Send synthetic text containing a known label, requesting 65,537 output tokens
   to activate actual background execution; await completion and cache its ID.
2. Send a generated red PNG, asking for the old label and image color, requesting
   262,144 output tokens. Assert the translated request uses the old ID and does
   not resend the label, disables background, and caps output at 65,536.
3. Verify both JSON and SSE responses remember the label and recognize red, with
   no full-history recovery warning. SSE assertions assemble text deltas before
   comparing: a valid stream may split the label across multiple events.
4. For JSON, send a third text-only turn using the newly cached image-turn ID;
   verify the label and image color remain available.

Result: live test passed in 27.37 seconds. Offline suite: 331 passed, 0 failed,
6 opt-in live tests ignored; the new live test was run separately and passed.
The first live run exposed an overly strict test assertion on individual SSE
fragments, not a bridge failure; corrected to compare the assembled text.
Tool-screenshot transitions are covered by offline tests, not a live tool run.
This verifies background mode selection and completion with a short answer;
it does not claim to have generated an actual answer exceeding 65K tokens.

Only tests and this record changed in the follow-up. Release binary hash above
is unchanged; the installed service remains untouched.
