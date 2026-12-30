<h1 align="center">Huginn &amp; Muninn</h1>

<p align="center"><strong>Zero-command silent verification. Structured local memory. Polyglot AST module graphs. Pure-Rust Merkle undo.<br>One offline Rust workspace (<code>muninn</code> + <code>h</code>, 7 crates, <code>#![forbid(unsafe_code)]</code>) for Claude Code, Codex, Antigravity, and Orca — zero daemon, zero LLM calls.</strong></p>

<p align="center">
  <a href="./README.zh-CN.md">简体中文</a> ·
  <a href="#why-two-ravens">Architecture</a> ·
  <a href="#1-silent-stop-autopilot-and-adaptive-runner-h">Silent Autopilot &amp; <code>h</code></a> ·
  <a href="#2-two-layer-local-memory-muninn-memory--muninn-cortex">Local Memory</a> ·
  <a href="#3-polyglot-ast-module-and-causal-graph">AST Module Graph</a> ·
  <a href="#4-pure-rust-merkle-undo-and-parallel-batch-runner">Merkle Undo &amp; <code>run</code></a> ·
  <a href="#install--setup">Install</a> ·
  <a href="./docs/CLI.md">CLI Reference</a>
</p>

<picture>
  <source media="(max-width: 600px)" srcset="./assets/focus-compact.svg" />
  <img src="./assets/focus.svg" width="100%" alt="In one Apple M4 test run, 2,134 output tokens became 11. The agent saw exit=0 and 250 passed." />
</picture>

Most developer tools fail in daily use for one simple reason: **when you are deep in a task, you will not remember to run extra checks or curate notes by hand.**

**Huginn &amp; Muninn** turns pre-delivery verification, structured local memory, polyglot code dependency graphs, and instant undo checkpoints into an ambient, zero-daemon local scaffold built entirely in safe Rust (`#![forbid(unsafe_code)]`, `--locked`, macOS / Windows / Linux):

1. **Silent Pre-Delivery Autopilot (`Stop` gate) &amp; Adaptive Runner (`h`)** — When Claude Code, Codex, or Antigravity edits code or locale files and prepares to end its turn, Muninn silently verifies only the affected checks in isolated process groups. Clean turns pass with zero noise; regressions are handed back to the agent before you see broken work. When you want direct terminal control, `h` (`check`, `test`, `build`, `preview`, `ship`) synthesizes stack-aware pipelines with automatic speculative rollback.
2. **Two-Layer Local Memory (`muninn memory` Vault + `muninn cortex` Genes)** —
   - **Markdown Human Memory Vault (`muninn-vault`)**: Stores human-readable `MEMORY.md` one-pagers and typed topic cards under four structural invariants (single-active-truth superseding, decided-vs-verified barrier, atomic CLI transactions with a 120-line one-pager cap, and a configurable `.config/policy.json` zero-leak firewall), backed by a segmented v16 `read_at` CSR index and O(1) 2-stat cache validation. Also backs `muninn remember` / `recall` / `archive`.
   - **Cross-Project Toolchain Genes (`muninn cortex`)**: Automatically distills `fail -> fix` recoveries into scrubbed, stack-gated `MemoryAtom` entries with secret/path stripping and an offline curation board (`muninn cortex dashboard`).
3. **Polyglot AST Module &amp; Causal Graph (`muninn slice` · `brief` · `verify` · `contract` · `impact`)** — Built-in offline Tree-sitter AST indexing across 7 languages (`TypeScript`, `TSX`, `JavaScript`, `Astro/Vue/Svelte`, `Python`, `Go`, `Rust`) resolves `tsconfig` aliases, monorepo workspaces, barrel re-exports, transitive callers, declarative `.muninn/contracts.toml` obligations, and Git co-change twins.
4. **Pure-Rust Merkle Undo Timeline &amp; Parallel Batch Runner (`muninn undo` · `checkpoint` · `run`)** — Whole-tree checkpoints and pruning restore run purely in Rust (no `git` subprocesses, bit-for-bit compatible with `git write-tree` and `git fsck`, preserving untouched file mtimes), while `muninn run` executes `:::` parallel batches and `:then:` flows with `--focus` failure extraction.

---

## Why Two Ravens

| Engine | Role | Ambient hook behavior (zero manual commands) | Direct CLI control |
| --- | --- | --- | --- |
| **Muninn**<br>*(Memory, Vault &amp; Causal Graph)* | Maintains the Markdown memory vault, cross-project toolchain genes, polyglot AST dependency graph, and Merkle undo ledger | Injects bounded `SessionStart` capsules, recalls active decisions on `PreInvocation`, enforces `.config/policy.json` + secret firewall on `PreToolUse`, and flags cross-file caller breaks on `PostToolUse` | `muninn memory` (`status`, `search`, `show`, `upsert`, `brief-set`, `todo-done`, `validate`, `migrate`, `eval`)<br>`muninn cortex` (`list`, `search`, `pin`, `drop`, `prune`, `dashboard`)<br>`muninn remember` · `recall` · `archive`<br>`muninn slice` · `brief` · `contract` · `impact` |
| **Hugin**<br>*(Adaptive Pipeline &amp; Batch Runner)* | Synthesizes stack-aware pipelines from repo fingerprints + Muninn genes and executes bounded verification &amp; parallel commands | Runs ordered pre-guards, locale key-parity checks, and affected tests at the `Stop` gate with process-group timeout isolation | `h` (`check`, `test`, `build`, `preview`, `ship`)<br>`muninn verify` · `muninn run`<br>`muninn checkpoint` · `timeline` · `undo` · `redo` |

Workspace layout: **7 safe-Rust crates** (`muninn-protocol`, `muninn-polyglot`, `muninn-rules`, `muninn-recorder`, `muninn-timeline`, `muninn-vault`, `muninn-cli`) plus a read-only [Orca status panel (`adapters/orca-plugin`)](./adapters/orca-plugin). See [`ARCHITECTURE.md`](./ARCHITECTURE.md).

---

## 1. Silent `Stop` Autopilot and Adaptive Runner (`h`)

### Ambient hook protection across Claude Code, Codex, and Antigravity

Once enabled with `muninn init`, hooks run synchronously and exit immediately (no background daemon required):

- **Session-scoped provenance**: Only files actually edited by the current primary agent session trigger `Stop` verification. Pre-existing dirty files in read-only sessions, subagents, user cancellations, and doc/image-only edits pass cleanly without false blocks.
- **Process-group isolation**: Background checks run in an isolated process group with bounded pipe draining and timeouts, preventing orphaned child workers or pipe deadlocks. Set `MUNINN_AUTOPILOT=off` or `MUNINN_LEARN=off` at any time to pause.
- **Pre-edit drift &amp; worktree safety**: `PreToolUse` snapshots target files as pure-Rust loose Git blobs, denies once if unmerged external/human edits exist since the last agent write, and warns when a sibling Git worktree holds uncommitted edits to the same file.

### Adaptive 1-letter pipeline compiler (`h`)

Run stack-aware checks across heterogeneous repositories without memorizing per-repo scripts:

```bash
h                  # Detect dirty files -> run synthesized static checks + affected tests
h check            # Synthesize typecheck / lint / clippy stages with learned flags
h test             # Run ordered pre-guards + affected test cone
h build            # Run project build with learned runtime environment flags
h preview          # Launch local preview server interactively in the foreground
h ship             # Run pre-release verification while fencing high-risk deploy/db scripts
h --dry-run        # Inspect synthesized stages and active memory genes without executing
```

If a speculative `GlobalCandidate` flag fails in a new repository, `h` automatically strips it, rolls back to the baseline stage, and records a `conflict_traits` mask so `Pinned` and `GlobalVerified` rules stay intact while incompatible flags never repeat.

---

## 2. Two-Layer Local Memory (`muninn memory` &amp; `muninn cortex`)

### A. Structured Markdown Memory Vault (`muninn-vault`)

`muninn memory` keeps human-readable Markdown files as the single source of truth — zero SQLite, zero vector DB, zero nightly LLM curator:

- **Invariant A (Single Active Truth)**: Superseding a decision atomically archives the old card so stale decisions never pollute active recall.
- **Invariant B (Decided vs. Verified Barrier)**: Cards distinguish `[decided]` from `[verified]`; verified cards require valid past/present dates and concrete evidence anchors.
- **Invariant C (Bounded One-Pager + Atomic CLI Writes)**: `MEMORY.md` stays capped at 120 lines with atomic lock-protected writes (`upsert`, `brief-set`, `todo-done`); raw direct edits to vault Markdown are blocked by `PreToolUse`.
- **Invariant D (Configurable Policy &amp; Secret Firewall)**: Built-in two-pass deobfuscation blocks live credentials (`sk_live_`, `ghp_`, `AIza`, `AKIA`, PEM private keys, credentialed DB URIs, Bearer tokens), while `<vault_root>/.config/policy.json` and `.config/muninn.json` let you declare custom forbidden domains, protected directories, restricted SSH hosts, blocked ports, retired project write-locks, banned words, and terminology aliases.

```bash
muninn memory status                                   # Active & archived card counts across projects
muninn memory search --project my-app "checkout"       # Segmented CSR recall (0% superseded leakage)
muninn memory show my-app/checkout-currency            # Inspect card + decided/verified badge
muninn memory upsert --project my-app --slug checkout-currency --kind decision \
  --summary "Keep default checkout in USD" --status decided
muninn memory brief-set --project my-app --section status --content "- Checkout stable"
muninn memory todo-done --project my-app "Verify Apple Pay"
muninn memory validate                                 # Check one-pager structure, line cap & rule links
muninn eval                                            # Run offline vault replay benchmark (.config/eval_cases.json)
```

Lightweight manual notes (`muninn remember`, `muninn recall`, `muninn archive`) write directly into the same Markdown vault:

```bash
muninn remember e0308 "Check the return signature before adding .to_owned()"
muninn recall e0308
muninn archive e0308
```

Vault root discovery order:
1. `MUNINN_MEMORY_ROOT` environment variable
2. `~/.muninn/vault.path` (single-line path, supports `~` expansion)
3. `~/.muninn/vault` (default fallback)

### B. Cross-Project Toolchain Memory (`muninn cortex`)

```bash
muninn cortex list                         # Group memories by Pinned / Verified / Candidate / Cleanup
muninn cortex search Cloudflare            # Instant recall by stack, scenario, or error signature
muninn cortex pin 7f3a                     # Lock a high-value gene permanently
muninn cortex drop 9c12                    # Delete by >=4-char hex prefix
muninn cortex prune                        # Clean quarantined or >90-day stale entries
muninn cortex dashboard cortex-hub.html    # Export an offline, CSP-locked HTML curation board
```

Set `MUNINN_LEARN=project` to confine automatic learning to `<common-git-dir>/muninn/`, or `MUNINN_LEARN=off` to disable it.

---

## 3. Polyglot AST Module and Causal Graph

Muninn builds and caches a static + Git-history code dependency graph locally in Rust (`WorkspaceFsIndex` + SIMD prefilter + incremental `postcard` cache under `<git-dir>/muninn/`):

- **7 built-in Tree-sitter AST languages**: TypeScript, TSX, JavaScript, Astro/Vue/Svelte (frontmatter + `<script>`), Python, Go (`go.work`), and Rust (`mod` / `super` / `self`).
- **Workspace resolution**: Recursive `tsconfig.json` `extends` / `references` / `paths`, npm/pnpm/Cargo monorepos, barrel `export *` hops, Next.js `/api/...` routes, plus optional Python `sys.audit` and Node `--import` runtime file tracing.
- **Declarative contracts &amp; caller checks**: `.muninn/contracts.toml` enforces twin-file and invariant obligations without shelling out; `PostToolUse` immediately flags broken downstream callers (`file:line`) when an exported symbol or parameter arity changes.

```bash
muninn brief src/                      # Sub-project topology, exports & proven callers
muninn slice discover_git_repo         # 5-layer edit-ready causal slice (~1,400-token default budget)
muninn verify                          # Run only affected checks & tests (BLAKE3 Merkle proof cache)
muninn contract check                  # Evaluate declarative .muninn/contracts.toml obligations
muninn impact --html impact.html       # Replay recent Git commits offline to measure token & test savings
```

Example `muninn slice` output on this 7-crate Rust workspace (`~1,673` tokens instead of reading 9 full files / `~70,068` tokens — **41.9x leaner**):

```text
[Causal Slice · `discover_git_repo`] ~1673 tokens (replaces reading 9 files / ~70068 tokens · 41.9x leaner)

[2/5 Focal Implementation]
  fn `discover_git_repo` (crates/muninn-recorder/src/git_store.rs:28-67)
  fn `resolve_common_git_dir` (crates/muninn-recorder/src/git_store.rs:69-80)   # coupled private helper

[3/5 Boundary Types]
  struct `GitRepoPaths` (crates/muninn-recorder/src/git_store.rs:19) { repo_top, git_dir, common_git_dir }

[4/5 Proven Call Sites · 40 sites across 9 files — diversified across callers]
  crates/muninn-cli/src/handoff.rs:10 in `current_git_branch` -> uses `discover_git_repo`
  crates/muninn-cli/src/hook.rs:142 in `extract_edited_file_paths` -> uses `discover_git_repo`

[5/5 Coupled Twins & Minimal Verifiers]
  ✓ run: `muninn verify crates/muninn-recorder/src/git_store.rs`
```

---

## 4. Pure-Rust Merkle Undo and Parallel Batch Runner

### Instant working-tree undo (`muninn-timeline`)

`muninn-timeline` records whole-tree checkpoints directly in pure Rust using Merkle trees (zero `git` subprocesses, bit-for-bit identical OIDs to `git write-tree`, passing `git fsck`, and preserving untouched file mtimes during pruning restore):

```bash
muninn checkpoint "before refactor"    # Snapshot working tree without touching git log
muninn timeline                        # List per-file & whole-tree checkpoints and redo stack
muninn undo                            # Restore previous state (live edits auto-saved to redo stack)
muninn redo                            # Re-apply undone edits
```

### Parallel commands &amp; focused logs (`muninn run`)

Run up to 16 independent commands in parallel (`:::`) with exact input ordering, gate dependent stages (`--flow` + `:then:`), and extract failing diagnostics with `--focus`:

```bash
muninn run --limit 256 -- git status -sb ::: git diff --stat ::: git diff --cached --stat ::: git log -1 --oneline
muninn run --flow --focus -- cargo fmt --all -- --check ::: cargo clippy --workspace --locked :then: cargo test
```

---

## Verified Local Benchmarks

Reproducible measurements on Apple M4 (`macOS arm64`) and Windows x64 are recorded with raw JSON and reproduction scripts in [`docs/BENCHMARKS.md`](./docs/BENCHMARKS.md#version-050):

| Workload (Apple M4, `docs/BENCHMARKS.md`) | Direct | `muninn` v0.5.0 | Result |
| --- | ---: | ---: | --- |
| 4 Git queries, repeat median wall time (4 workers) | `44.55 ms` | `19.28 ms` | **56.7% faster** |
| 4 Git queries, output tokens at 256 B preview (`o200k_base`) | `5,837` tokens | `389` tokens | **93.3% fewer tokens** |
| 250 passing Cargo tests, `--focus` summary tokens | `2,134` tokens | `11` tokens | **99.5% fewer tokens** |
| 2 real Cargo assertion failures, ordered operand recovery | `0 / 2` (v4.0.0) | `2 / 2` | Both operands + file:line preserved |

Run `muninn impact --html impact.html` on your own repository to measure offline AST slice compression and affected-test savings against your real Git history.

---

## Install &amp; Setup

Build and install `muninn`, `h`, and the deprecated transitional alias `cm` from source (requires stable Rust and Git; compiles with `#![forbid(unsafe_code)]` and `--locked`):

```bash
cargo install --locked --path crates/muninn-cli
muninn --version
muninn doctor
```

Preview detected repositories and agent clients read-only first (`0` files modified), then opt into the integrations you use (every install creates a `.muninn.bak` backup and coexists cleanly with Orca hooks):

```bash
muninn init                                         # 100% read-only workspace & harness preview
muninn init --claude --antigravity                  # Register Claude Code & Antigravity hooks
muninn init --codex                                 # Register user-level Codex hooks (or --codex-workflow per repo)
muninn demo                                         # Run offline parallel-batch demo in temporary directories
```

Optional vault setup (if you keep your Markdown memory vault outside `~/.muninn/vault`):

```bash
echo "~/path/to/your-memory-vault" > ~/.muninn/vault.path
# Optional: configure custom firewall rules in <vault>/.config/policy.json and aliases in .config/muninn.json
```

Optional zero-overhead shell recovery listener for interactive terminals:

```bash
# Append to ~/.zshrc or ~/.bashrc (set MUNINN_LEARN=off anytime to pause)
eval "$(muninn shell-init zsh)"
```

See [Architecture (`ARCHITECTURE.md`)](./ARCHITECTURE.md), [Harness &amp; Orca Setup (`docs/ADE_SETUP.md`)](./docs/ADE_SETUP.md), [CLI Reference (`docs/CLI.md`)](./docs/CLI.md), [Offline Hook Replay (`docs/REPLAY.md`)](./docs/REPLAY.md), and [Security &amp; Local Data (`SECURITY.md`)](./SECURITY.md).

[Contributing](./CONTRIBUTING.md) · [Report a security issue](./SECURITY.md#reporting-a-security-issue) · [MIT](./LICENSE)
