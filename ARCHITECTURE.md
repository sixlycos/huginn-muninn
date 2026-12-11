# Architecture (`cm` — Pure-Rust Workspace State Recorder)

`cm` is a single native Rust executable (`#![forbid(unsafe_code)]`) built specifically for **Claude Code**, **OpenAI Codex**, **Google Antigravity (AGY CLI)**, and **Orca** with **zero external runtime dependencies** (`0` Python, `0` Node daemon, `0` resident MCP server, `0` background daemons).

## 1. Three Hard Sovereignty Boundaries (Anti-Jobs)

1. **Hands off remote workflows**: `cm` **never** intercepts, wraps, or blocks `git push`, `ssh`, `gh`, `wrangler`, or deployment commands. Pushing and deploying belong strictly to the developer.
2. **No silent config edits**: `cm init` with no flags is 100% read-only (`0` files modified). Every hook write requires an explicit flag (`--claude`, `--codex`, `--antigravity`, `--project-rules`), skips if already installed, and saves a `.cm.bak` backup before first modification. `cm uninstall` restores backups cleanly and never touches third-party groups like `orca-status`.
3. **100% offline runtime & zero ghost processes**: `cm hook` executes synchronously on demand and exits immediately.

## 2. Crate Layout (6 Workspace Crates, `#![forbid(unsafe_code)]`)

| Crate | Responsibility |
|---|---|
| [`crates/cm-protocol`](./crates/cm-protocol) | Shared types, unified hook event normalization & capability table for Claude Code, OpenAI Codex, and Google Antigravity, plus cross-platform canonical path normalization. |
| [`crates/muninn-recorder`](./crates/muninn-recorder) | Per-worktree `<git-dir>/muninn/` state ledger, pure-Rust loose Git blob snapshots (no `git` subprocess on hook hot path), 6-step AST drift attribution (`External` vs formatting/import-reorder/Git branch switch), pre-edit deny-once guard, post-edit overwrite check, shell failure tracking & wall-hit warning, new-session blackbox (`<=600` chars), co-change reminders (`cochange.bin`), and sibling-worktree parallel-edit warnings. |
| [`crates/cm-polyglot`](./crates/cm-polyglot) | Monorepo sub-project auto-sensing (`package.json`, `tsconfig.json`, `Cargo.toml`, `pyproject.toml`, `go.mod`, etc.), 7 built-in static Tree-sitter AST languages (`TS`, `TSX`, `JS`, `Vue/Svelte/Astro <script>`, `Python`, `Go`, `Rust`), extended language detection (including `C`, `C++`, `Java`, `C#` via local `~/.cm/grammars` plugin dir), and `postcard` + `crc32fast` incremental reverse-import index cache (`<git-dir>/muninn/index.bin`) for import-proven cross-file caller checks. |
| [`crates/cm-rules`](./crates/cm-rules) | Dual-layer readable TOML rules (`~/.cm/rules.toml` + optional `.cm/rules.toml`) with `$VAR` / `$$$` code templates (AST comment-masked) and strictly local file/command safety checks. |
| [`crates/cm-timeline`](./crates/cm-timeline) | Working-tree shadow-Git checkpoints (`cm checkpoint`, `cm timeline`, and full-tree `cm undo` / `cm redo` fallback) via isolated `GIT_INDEX_FILE` + `refs/cm/checkpoints/<seq>` without touching `git log`. |
| [`crates/cm-cli`](./crates/cm-cli) | Single-binary CLI entrypoint (`init`, `uninstall`, `doctor`, `brief`, `status --json`, `check`, `undo`, `redo`, `checkpoint`, `timeline`, `pin`, `rules`, `lang`, `hook`) and UTF-8 BOM / UTF-16LE resilient hook stdin/stdout handling. |

## 3. Orca Integration

[`adapters/orca-plugin`](./adapters/orca-plugin) is a read-only thin shell (`workspace:read`, `storage:own`, `notifications:show`) that invokes `cm status --json --path <worktree>` (schema in [`docs/STATUS_SCHEMA.md`](./docs/STATUS_SCHEMA.md)) and renders real worktree state without launching agents or modifying files.

## 4. Legacy Python Archive

The legacy v2.x Python implementation is permanently archived under Git tag [`v2.x-python-legacy`](https://github.com/sixlycos/huginn-muninn/tree/v2.x-python-legacy).
