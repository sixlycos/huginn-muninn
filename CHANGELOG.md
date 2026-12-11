# Changelog

All notable changes to Huginn & Muninn (`cm`) are documented in this file.

## [3.1.1] - 2026-12-11

Bug-fix release addressing verified hook protocol, cross-tool handoff, caller-break detection, and telemetry accuracy issues.

### Fixed
- **Unified hook payload normalization & Antigravity `toolCall` support (`cm-protocol`, `cm-rules`, `cm-cli`)**:
  - Added `cm_protocol::NormalizedEvent` and single entrypoint `normalize(harness, explicit_event, payload)` consumed by both `cm-cli` (`hook.rs`) and `cm-rules` (`local_safety.rs`), eliminating divergent payload parsing.
  - Fixed Antigravity (`antigravity`) hook payloads (`toolCall.{id, name, args}`, `conversationId`, `workspacePaths`, `error`) so `write_file` / `edit_file` edits now create pre-edit checkpoints, record write-ledger entries, and run post-edit checks.
- **Per-session handoff delivery & per-repo Antigravity feedback (`cm-cli`)**:
  - Moved handoff delivery tracking from global `~/.cm/state/last_handoff_hash.txt` to repo-scoped `<git-dir>/cm/delivered.json` keyed by `session_id` (capped at 64 entries, atomic write), so delivering a handoff to one AI tool/session no longer suppresses delivery to another tool/session or repository.
  - Moved Antigravity pending feedback from global `~/.cm/state/agy_feedback.txt` to repo-scoped `<git-dir>/cm/agy_feedback.txt` (with a hashed fallback outside Git repos).
- **Removed/renamed export caller-break detection (`cm-polyglot`, `cm-cli`)**:
  - `PreToolUse` now saves pre-edit file contents under `<git-dir>/cm/pre/<hash>`, and `PostToolUse` passes `old_source` to `PolyglotGraph::update_file_and_check_callers` so removed or renamed exports are detected across TypeScript, Python, Go, and Rust.
  - Fixed Go single-line `import "pkg/path"` regex misparsing `import` as the package alias, and added namespace-qualified (`pkg.Foo()` / `ns.foo()`) removed-export checks.
- **`SessionStart` wire format (`cm-protocol`, `cm-cli`)**:
  - Claude Code and Codex hooks now echo the actual event name (`"SessionStart"` vs `"UserPromptSubmit"`) in `hookSpecificOutput.hookEventName`.
  - Antigravity `SessionStart` omits `terminationBehavior` (emitting `{}` when empty or `{"injectSteps":[...]}` when non-empty) per strict protojson rules, while keeping `PreInvocation` unchanged.
- **Codex `apply_patch` multi-file path extraction (`cm-cli`)**:
  - Parsed `*** Update File:`, `*** Add File:`, `*** Move to:`, and `*** Delete File:` headers from Codex `apply_patch` payloads so all modified files are snapshotted, recorded, and checked for caller breaks and TOML rule violations.
- **Removed fabricated panel metrics (`cm-cli`, `adapters/orca-plugin`)**:
  - Removed hardcoded `daemon_online`, `retired_prompt_cards`, `saved_prompt_tokens`, and `total_spinal_hits` from `build_panel_snapshot_json`.
  - Updated the Orca plugin (`protocol.ts`, `panel.tsx`, `panel.test.tsx`) to treat those fields as optional and omit missing metrics cleanly.
- **LSP server version & honest latency documentation (`cm-lsp`, `README.md`, `README.zh-CN.md`, `AGENTS.md`, `docs/ADE_SETUP.md`, `ARCHITECTURE.md`)**:
  - Replaced hardcoded LSP version `"3.1.0"` with `env!("CARGO_PKG_VERSION")`.
  - Removed unverified `<5 ms` / `<10 ms` undo and hook latency claims and added real measured Windows 11 release timings.

### Added
- [`docs/HOOK_FACTS.md`](./docs/HOOK_FACTS.md): Verified hook protocol reference covering Claude Code, OpenAI Codex, Google Antigravity (including live local capture), Cursor, Windsurf (Wayback archive + Cascade docs), and Devin compatibility.

## [3.1.0] - 2026-04-02

Initial pure-Rust single-binary release (`cm`), replacing the archived v2.x Python codebase (`v2.x-python-legacy`).
