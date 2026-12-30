# Huginn & Muninn architecture

One safe-Rust workspace (`#![forbid(unsafe_code)]`) serves any IDE or coding agent that can launch a process. **Huginn** (`h` and `muninn run`) synthesizes adaptive pipelines and runs bounded command batches. **Muninn** (`muninn`) maintains the structured Markdown memory vault, cross-project toolchain genes, polyglot AST dependency graph, and pure-Rust Merkle undo timeline. No external database, model call, or resident daemon is required.

## Execution, memory, and workspace state

- **Runner & diagnostics**: The [runner](./crates/muninn-cli/src/runner.rs) validates the entire batch before launch, drains both pipes per child in a bounded pool, and returns results in declaration order. `--flow` adds `:then:` barriers between groups. `--focus` shares a [streaming scanner](./crates/muninn-cli/src/diagnostic.rs) with a 2,048-byte line cap and [suite summaries](./crates/muninn-cli/src/diagnostic/suites.rs) that distinguish passing exits from empty or masked-failure runs.
- **Unified Markdown memory vault (`muninn-vault`)**: Stores human-readable `MEMORY.md` one-pagers (capped at 120 lines) and typed topic cards (`decision`, `lesson`, `practice`, `reference`, `module`) under four structural invariants: single active truth via atomic `--supersede`, decided-vs-verified evidence barrier, atomic lock-protected CLI writes, and a two-pass deobfuscated secret + `.config/policy.json` firewall. A segmented v16 `read_at` CSR inverted index (`MNVLT016`) and O(1) 2-stat `DirFingerprint` keep cold hook queries fast without loading full corpora. CLI declarative commands (`remember`, `recall`, `archive`) in [`memory.rs`](./crates/muninn-cli/src/memory.rs) write directly into `muninn-vault`.
- **Cross-project toolchain genes (`muninn cortex`)**: [`cortex.rs`](./crates/muninn-cli/src/cortex.rs) and [`hugin_jit.rs`](./crates/muninn-cli/src/hugin_jit.rs) distill scrubbed `fail -> fix` recoveries into stack-gated `MemoryAtom` entries with speculative rollback if a candidate flag conflicts in a sibling repo.
- **Workspace state**: [`signals.rs`](./crates/muninn-recorder/src/signals.rs) keeps pins, shell failures, and uncommitted write ledgers per worktree using pure-Rust Git ODB reads and bounded 600-character session handoffs. The [hook adapter](./crates/muninn-cli/src/hook.rs) deduplicates recent session and hint digests per worktree and bundles the [agent skill](./skills/muninn/SKILL.md) as `muninn guide`.

## 1. Three Hard Sovereignty Boundaries

1. Hooks leave remote workflows alone. The explicit runner executes only caller-supplied programs with the caller's permissions.
2. Plain `muninn init` is 100% read-only. Hook installation requires explicit flags, validates target configs, and creates `.muninn.bak` backups. Uninstall removes managed handlers while preserving later edits.
3. Hooks and memory operate locally and synchronously. Each invocation exits when its work is done (the optional `muninn kernel` micro-cache exits to `0 MB` after 10 minutes idle).

## 2. Crate Layout (7 Workspace Crates, `#![forbid(unsafe_code)]`)

| Crate | Responsibility |
| --- | --- |
| [`crates/muninn-protocol`](./crates/muninn-protocol) | Shared types, zero-DOM hook streaming & unified event normalization for Claude Code, OpenAI Codex, and Google Antigravity, `Cortex` schema, `~/.muninn/` (+ legacy `~/.cm/` read-compat) path resolution, and cross-platform canonical paths. |
| [`crates/muninn-polyglot`](./crates/muninn-polyglot) | Monorepo sub-project auto-sensing (`WorkspaceFsIndex` + SIMD prefilter), 7 built-in static Tree-sitter AST languages (`TS`, `TSX`, `JS`, `Vue/Svelte/Astro` frontmatter & `<script>`, `Python`, `Go`, `Rust`), extended language detection, 5-layer causal slicing & affected-cone verification graph (`<git-dir>/muninn/causal.bin`), and `postcard` + `crc32fast` incremental reverse-import cache (`<git-dir>/muninn/index.bin`). |
| [`crates/muninn-rules`](./crates/muninn-rules) | Dual-layer readable TOML rules (`~/.muninn/rules.toml` + `.muninn/rules.toml`) with precompiled single-DFA matcher, declarative causal contracts (`.muninn/contracts.toml`) & shared worktree counterfactual immunity, AST comment-masked `$VAR`/`$$$` code templates, and local file/command safety checks. |
| [`crates/muninn-recorder`](./crates/muninn-recorder) | Per-worktree `<git-dir>/muninn/` state ledger, pure-Rust Git ODB loose blob snapshots, 6-step AST drift attribution, pre-edit deny-once guard, post-edit overwrite check, shell failure tracking, new-session blackbox (`<=600` chars), `MNCOHB02` binary co-change store, and sibling-worktree parallel-edit warnings. |
| [`crates/muninn-timeline`](./crates/muninn-timeline) | Pure-Rust Merkle tree working-tree checkpoints (`muninn checkpoint`, `timeline`, `undo`, `redo`) — zero `git` subprocesses, bit-for-bit compatible with `git write-tree` & `git fsck`, and pruning restore that preserves untouched file mtimes without polluting `git log`. |
| [`crates/muninn-vault`](./crates/muninn-vault) | Pure-Rust zero-daemon Markdown memory vault (`muninn memory`, `muninn eval`, and backing store for `remember`/`recall`/`archive`), 4 structural invariants, segmented v16 `read_at` CSR index, O(1) 2-stat `DirFingerprint`, zero-alloc `PreToolUse` DFA, and configurable `.config/policy.json` / `.config/muninn.json` firewall & alias loader. |
| [`crates/muninn-cli`](./crates/muninn-cli) | Ships `muninn`, `h` (adaptive pipeline runner), and transitional `cm` alias: runner, `Stop` autopilot, causal slice & BLAKE3 Merkle verifier (`slice`, `verify`, `contract`, `impact`, `kernel`), cortex hub, vault CLI routing, hook adapters, setup, and offline demo/replay. |

## 3. Orca Integration

[`adapters/orca-plugin`](./adapters/orca-plugin) is a read-only thin shell (`workspace:read`, `storage:own`, `notifications:show`) with an idle worktree fingerprint cache that invokes `muninn status --json --path <worktree>` (falling back to `cm`, schema in [`docs/STATUS_SCHEMA.md`](./docs/STATUS_SCHEMA.md)) without launching agents or modifying files.

## 4. Legacy Python Archive

The legacy v2.x Python implementation is permanently archived under Git tag [`v2.x-python-legacy`](https://github.com/sixlycos/huginn-muninn/tree/v2.x-python-legacy).
