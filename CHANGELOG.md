# Changelog

## [0.5.0] – version reset after 4.0.0

- Foreground diagnostics can show the left and right operands of a Rust equality failure together. Only short decimal integers and booleans qualify. Ambiguous pairs are omitted. No extra lookup or retry is scheduled.
- Plain Git previews label complete rows out of total rows. JSON adds optional `visible_lines` and `total_lines`. Check `truncated` if either count is unavailable.
- Shell failure records store structured signals. The legacy status fields now contain a fixed category label and an empty stderr list. Background failures use fixed categories. Old records are left intact. Confirmed repairs and manual notes remain available.
- **Upgrade action required.** Pause new triggers, let workers finish, then switch binaries. Re-run each desired trial and explicitly enable it per worktree. [Upgrade and rollback](./docs/ADE_SETUP.md#upgrading-from-4x). This release supersedes the former 4.1 alias removal schedule.
- The packaging workflow verifies four native binaries and the Windows archive. Publication and selection of the default release are separate steps.

## [4.0.0] - 2026-12-14

- The executable is now `muninn`. Source builds still include the transitional `cm` alias in 4.0. Update scripts before 4.1. The standalone release downloads use the new name.
- Huginn runs up to 16 independent commands in one `muninn run` call. Separate them with `:::`. Four workers run by default. Results keep their original order and `--limit` bounds each output preview.
- `muninn init` previews related files, tests and CI checks from existing Git history and manifests. The preview runs no project code and writes no files.
- `muninn auto list` shows the evidence for a related Cargo test. Run it once with `auto try`, approve it with `auto enable` and stop it with `auto revoke`. Approvals are local to one worktree.
- `muninn auto receipt` reports recorded Cargo runs, merged edits, reused passes and pending checks. Fast edits to the same test share a 500 ms quiet period.
- `muninn init --codex-workflow` registers three project hooks for focused checks, approved tests after local patches and a turn receipt. Read the latest recorded turn with `muninn receipt [--json]`.
- Codex recording hooks filter private, ignored, linked and nonlocal targets before taking snapshots. Denials now use the nested permission fields accepted by Codex.
- `muninn run --focus` distills long logs into diagnostics and test counts. `--flow` chains parallel groups and reports skipped steps. In combination, the flags also stop on recognized empty tests or failures masked by a zero exit.
- Rust and TypeScript checks can learn a verified edit from a single diagnostic, source change and passing retry. Repeated type-specific fixes become reusable in compatible local projects. A pending direct check can appear in the next worktree handoff for up to one hour.
- `muninn guide` prints the portable agent skill. `demo --html` and `recall --html` create offline replays for examples and local project evidence. Windows ZIPs include `OPEN-ME.html`.
- IDE hooks and `muninn run` now learn repeated verification commands automatically. Hooks also link compiler recoveries and frequently paired tests. Inspect with `recall --auto`. Set `MUNINN_LEARN=project` to prevent automatic cross-project reuse or `off` to disable learning and retrieval.
- Added `muninn run` for bounded parallel execution with ordered results, JSON and per-command output budgets.
- Added named project and shared facts with `remember`, `recall` and `archive`. Prompt hooks can deliver one relevant active fact within the existing handoff budget.
- Added `muninn demo` and `status --short`. Status and session startup now batch Git object reads.
- Hook setup rejects invalid or conflicting configuration. Uninstall preserves settings changed after installation.

## [3.1.1] - 2026-12-11

Bug-fix release addressing verified hook protocol, cross-tool handoff, caller-break detection, auto-checkpoint safety, and telemetry accuracy issues.

> **Upgrade notes**: Antigravity hooks now actually run (previously no-op); each AI edit adds about 0.3–0.9 s on a 5k-file repo on Windows; large untracked files (>1 MB) are no longer snapshotted by hook auto-checkpoints.

### Fixed
- **Hook auto-checkpoint large untracked file guard (`cm-protocol`, `cm-timeline`, `cm-cli`)**:
  - Hook-triggered pre-edit snapshots (`create_auto_checkpoint`) now skip untracked files larger than 1 MB (staging tracked changes via `git add -u` and filtered untracked files via `git add --pathspec-from-file=- --pathspec-file-nul`) so unignored local dumps, archives, or secrets are not written into `.git/objects` / `refs/cm/checkpoints`. Tracked files (regardless of size) and explicit `cm checkpoint` remain unchanged.
  - Skipped paths are recorded in `.git/cm/timeline.json` (`skipped_large_untracked`), preserved untouched on disk during `cm undo` / `cm redo`, and surfaced in `cm undo` output.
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
