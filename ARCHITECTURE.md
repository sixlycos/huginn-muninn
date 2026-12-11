# Architecture (`muninn` v4.0 — Pure-Rust Workspace State Recorder)

`muninn` is a single native Rust executable (`#![forbid(unsafe_code)]`) built specifically for **Claude Code**, **OpenAI Codex**, **Google Antigravity (AGY CLI)**, and **Orca** with **zero external runtime dependencies** (`0` Python, `0` Node daemon, `0` resident MCP server, `0` background daemons). A transitional `cm` alias binary is also built in v4.0 and prints `cm is renamed to muninn; this alias will be removed in v4.1` to stderr.

## 1. Three Hard Sovereignty Boundaries (Anti-Jobs)

1. **Hands off remote workflows**: `muninn` **never** intercepts, wraps, or blocks `git push`, `ssh`, `gh`, `wrangler`, or deployment commands. Pushing and deploying belong strictly to the developer.
2. **No silent config edits**: `muninn init` with no flags is 100% read-only (`0` files modified). Every hook write requires an explicit flag (`--claude`, `--codex`, `--antigravity`, `--project-rules`), skips if already installed, and saves a `.muninn.bak` backup before first modification. `muninn uninstall` restores `.muninn.bak` / legacy `.cm.bak` backups cleanly, strips both `muninn hook` and legacy `cm hook` entries when no backup is present, and never touches third-party groups like `orca-status`.
3. **100% offline runtime & zero ghost processes**: `muninn hook` executes synchronously on demand and exits immediately.

## 2. Crate Layout (6 Workspace Crates, `#![forbid(unsafe_code)]`)

| Crate | Responsibility |
|---|---|
| [`crates/muninn-protocol`](./crates/muninn-protocol) | Shared types, unified hook event normalization & capability table for Claude Code, OpenAI Codex, and Google Antigravity, `~/.muninn/` (+ legacy `~/.cm/` read-compat) path resolution, and cross-platform canonical paths. |
| [`crates/muninn-recorder`](./crates/muninn-recorder) | Per-worktree `<git-dir>/muninn/` state ledger, pure-Rust loose Git blob snapshots (no `git` subprocess on hook hot path), 6-step AST drift attribution (`External` vs formatting/import-reorder/Git branch switch), pre-edit deny-once guard, post-edit overwrite check, shell failure tracking & wall-hit warning, new-session blackbox (`<=600` chars), co-change reminders (`cochange.bin`), and sibling-worktree parallel-edit warnings. |
| [`crates/muninn-polyglot`](./crates/muninn-polyglot) | Monorepo sub-project auto-sensing (`package.json`, `tsconfig.json`, `Cargo.toml`, `pyproject.toml`, `go.mod`, etc.), 7 built-in static Tree-sitter AST languages (`TS`, `TSX`, `JS`, `Vue/Svelte/Astro <script>`, `Python`, `Go`, `Rust`), extended language detection (including `C`, `C++`, `Java`, `C#` via local `~/.muninn/grammars` plugin dir), and `postcard` + `crc32fast` incremental reverse-import index cache (`<git-dir>/muninn/index.bin`) for import-proven cross-file caller checks. |
| [`crates/muninn-rules`](./crates/muninn-rules) | Dual-layer readable TOML rules (`~/.muninn/rules.toml` + optional `.muninn/rules.toml`, with non-destructive read compatibility for legacy `~/.cm/rules.toml` & `.cm/rules.toml`), `$VAR` / `$$$` code templates (AST comment-masked), and strictly local file/command safety checks. |
| [`crates/muninn-timeline`](./crates/muninn-timeline) | Working-tree shadow-Git checkpoints (`muninn checkpoint`, `muninn timeline`, and full-tree `muninn undo` / `muninn redo` fallback) via isolated `<git-dir>/muninn/temp.index` + `refs/muninn/checkpoints/<seq>` without touching `git log`. |
| [`crates/muninn-cli`](./crates/muninn-cli) | Single-binary `muninn` entrypoint (+ transitional `cm` alias binary), `init`/`uninstall`/`doctor`/`brief`/`status --json`/`check`/`undo`/`redo`/`checkpoint`/`timeline`/`pin`/`rules`/`lang`/`hook`, and UTF-8 BOM / UTF-16LE resilient hook stdin/stdout handling. |

## 3. Orca Integration

[`adapters/orca-plugin`](./adapters/orca-plugin) is a read-only thin shell (`workspace:read`, `storage:own`, `notifications:show`) that invokes `muninn status --json --path <worktree>` (falling back to `cm`, schema in [`docs/STATUS_SCHEMA.md`](./docs/STATUS_SCHEMA.md)) and renders real worktree state without launching agents or modifying files.

## 4. Legacy Python Archive

The legacy v2.x Python implementation is permanently archived under Git tag [`v2.x-python-legacy`](https://github.com/sixlycos/huginn-muninn/tree/v2.x-python-legacy).
