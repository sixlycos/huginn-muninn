# Huginn & Muninn architecture

One Rust executable serves any IDE that can launch a process. Huginn runs explicit command batches. Muninn learns repeatable project practices from the results and from optional IDE hooks. Manual notes capture decisions that tools cannot infer. No model or resident process is required.

## Execution and recall

- The [runner](./crates/muninn-cli/src/runner.rs) validates the whole batch before launch. A bounded pool drains both pipes per process and returns results in input order. `--flow` adds barriers between groups. `--focus` and recognized checks share a [streaming scanner](./crates/muninn-cli/src/diagnostic.rs) with a 2,048-byte line cap. [Suite summaries](./crates/muninn-cli/src/diagnostic/suites.rs) distinguish a successful exit from a known empty or failing run.
- [Memory](./crates/muninn-cli/src/memory.rs) resolves project storage from the common Git directory and shared storage from the user's Muninn home. Prompt matching reads the first 4,096 characters. Manual keys take priority. A matching recovery can hash its named file to report drift without scanning the repository.
- [Learning](./crates/muninn-cli/src/memory/learned.rs) combines runner outcomes, hook events and Git co-changes. [Recipe recognition](./crates/muninn-cli/src/memory/recipe.rs) checks commands against a fixed list and checks the destination manifest again at recall. Native Codex shell observations stay local.
- [Recovery](./crates/muninn-cli/src/memory/repair.rs) binds a failed check to the worktree, branch, HEAD, command and, for shell hooks, session. A changed file followed by a passing retry can establish a local association. To name an edit, removing one known insertion at the diagnosed expression must reproduce the original file hash. Only repeated evidence can share a standard type pair and operation. No source text travels with it.
- [Automatic storage](./crates/muninn-cli/src/memory/book.rs) bounds each file to 256 KiB, with 64 candidates, 64 active facts and 64 historical facts. Up to 16 recent failures are eligible for recovery for one hour. A new command needs two independent observations within 30 days. Repeats refresh commands at most monthly, while fresh recoveries update the site without duplicating the fact. Stale facts move out of active recall after 90 days. Writers take a non-blocking lock and atomically publish changes. A busy or malformed file skips learning for that event.
- [Replay](./crates/muninn-cli/src/memory/replay.rs) emits an offline HTML file from explicit fields. The terminal and HTML demos use the same temporary hook events. `recall --html` reads current project recoveries and command revisions. The [agent skill](./skills/muninn/SKILL.md) ships in the binary as `muninn guide`.
- [Storage](./crates/muninn-cli/src/memory/store.rs) keeps a 256 KiB active catalog per scope. A writer locks that scope, re-reads the catalog, saves the outgoing revision and atomically replaces the catalog. Readers ignore archive copies of still-active revisions. Replays of identical text are no-ops. A full catalog rejects new data until the user archives an entry. Only explicit history searches read old revisions.
- [Workspace state](./crates/muninn-recorder/src/signals.rs) has a different lifetime. Pins, failed commands and uncommitted writes stay per worktree. Both the session handoff and read-only status reuse one lazy `git cat-file --batch` process per scan, falling back for paths containing line breaks or protocol errors. Only the session path prunes committed entries. A prompt hint must fit alongside higher-priority signals within 600 characters. The [adapter](./crates/muninn-cli/src/hook.rs) remembers up to 64 recent session and hint digests per worktree.

## 1. Three Hard Sovereignty Boundaries (Anti-Jobs)

1. Hooks leave remote workflows alone. The explicit runner executes the programs supplied by the caller with the caller's permissions.
2. Plain `muninn init` only previews. Hook installation requires explicit flags, validates the target configuration and backs up existing settings. Uninstall removes managed handlers and preserves later edits.
3. Hooks and memory operate locally. Each invocation exits when its work is done. Programs started by a user can have their own network and filesystem effects.

## 2. Crate Layout (6 Workspace Crates, `#![forbid(unsafe_code)]`)

| Crate | Responsibility |
|---|---|
| [`crates/muninn-protocol`](./crates/muninn-protocol) | Shared types, unified hook event normalization & capability table for Claude Code, OpenAI Codex, and Google Antigravity, `~/.muninn/` (+ legacy `~/.cm/` read-compat) path resolution, and cross-platform canonical paths. |
| [`crates/muninn-recorder`](./crates/muninn-recorder) | Per-worktree `<git-dir>/muninn/` state ledger, pure-Rust loose Git blob snapshots (no `git` subprocess on hook hot path), 6-step AST drift attribution (`External` vs formatting/import-reorder/Git branch switch), pre-edit deny-once guard, post-edit overwrite check, shell failure tracking & wall-hit warning, new-session blackbox (`<=600` chars), co-change reminders (`cochange.bin`), and sibling-worktree parallel-edit warnings. |
| [`crates/muninn-polyglot`](./crates/muninn-polyglot) | Monorepo sub-project auto-sensing (`package.json`, `tsconfig.json`, `Cargo.toml`, `pyproject.toml`, `go.mod`, etc.), 7 built-in static Tree-sitter AST languages (`TS`, `TSX`, `JS`, `Vue/Svelte/Astro` frontmatter & `<script>`, `Python`, `Go`, `Rust`), extended language detection (including `C`, `C++`, `Java`, `C#` via local `~/.muninn/grammars` plugin dir), 5-layer causal slicing & affected-cone verification graph (`<git-dir>/muninn/causal.bin`), and `postcard` + `crc32fast` incremental reverse-import index cache (`<git-dir>/muninn/index.bin`). |
| [`crates/muninn-rules`](./crates/muninn-rules) | Dual-layer readable TOML rules (`~/.muninn/rules.toml` + optional `.muninn/rules.toml`, with non-destructive read compatibility for legacy `~/.cm/rules.toml` & `.cm/rules.toml`), declarative causal contracts (`.muninn/contracts.toml`) & shared worktree counterfactual immunity store, `$VAR` / `$$$` code templates (AST comment-masked), and strictly local file/command safety checks. |
| [`crates/muninn-timeline`](./crates/muninn-timeline) | Working-tree shadow-Git checkpoints (`muninn checkpoint`, `muninn timeline`, and full-tree `muninn undo` / `muninn redo` fallback) via isolated `<git-dir>/muninn/temp.index` + `refs/muninn/checkpoints/<seq>` without touching `git log`. |
| [`crates/muninn-cli`](./crates/muninn-cli) | Native runner, 5-layer causal slice & Merkle-cached incremental verifier (`muninn slice`, `muninn verify`, `muninn contract`, `muninn impact`), on-demand ephemeral workspace micro-kernel (`muninn kernel`), versioned memory, command routing, hook adapters, configuration and demo. The transitional `cm` alias uses the same entry point. |

## 3. Orca Integration

[`adapters/orca-plugin`](./adapters/orca-plugin) is a read-only thin shell (`workspace:read`, `storage:own`, `notifications:show`) that invokes `muninn status --json --path <worktree>` (falling back to `cm`, schema in [`docs/STATUS_SCHEMA.md`](./docs/STATUS_SCHEMA.md)) and renders real worktree state without launching agents or modifying files.

## 4. Legacy Python Archive

The legacy v2.x Python implementation is permanently archived under Git tag [`v2.x-python-legacy`](https://github.com/sixlycos/huginn-muninn/tree/v2.x-python-legacy).
