<h1 align="center">Huginn &amp; Muninn</h1>

<p align="center"><strong>Zero-command silent verification. Cross-project living memory. Polyglot AST module graphs.<br>One offline Rust binary (`muninn` + `h`) for Claude Code, Codex, and Antigravity — zero model calls.</strong></p>

<p align="center">
  <a href="./README.zh-CN.md">简体中文</a> ·
  <a href="#why-two-ravens">Architecture</a> ·
  <a href="#silent-autopilot-and-memory-curation">Silent Autopilot &amp; Memory Hub</a> ·
  <a href="#polyglot-code-module-and-causal-graph">Code Module Graph</a> ·
  <a href="#adaptive-pipeline-compiler-h">Adaptive `h` CLI</a> ·
  <a href="./docs/ADE_SETUP.md">Install</a> ·
  <a href="./docs/CLI.md">CLI Reference</a>
</p>

<picture>
  <source media="(max-width: 600px)" srcset="./assets/focus-compact.svg" />
  <img src="./assets/focus.svg" width="100%" alt="In one Apple M4 test run, 2,134 output tokens became 11. The agent saw exit=0 and 250 passed." />
</picture>

Most developer tools fail in daily use for one simple reason: **when you are deep in a task, you will not remember to run extra commands or curate notes by hand.**

**Huginn & Muninn** turns cross-project memory, affected-test verification, and polyglot code dependency graphs into an ambient, zero-command local scaffold:

1. **Silent Pre-Delivery Autopilot (`Stop` gate)** — When Claude Code, Codex, or Antigravity edits code or locale files and prepares to finish its turn, Muninn silently verifies only the affected checks in `< 3.5s`. Clean turns pass with zero output; regressions are caught and handed back to the agent before you ever see broken work. Read-only Q&A and doc-only edits pass in `0 ms`.
2. **Cross-Project Cortex Memory (`muninn cortex`)** — When a build or test fails and a subsequent command fixes it, Muninn automatically strips every project-private path, package name, and credential, distilling universal toolchain genes (`MemoryAtom`) that wake up automatically in compatible sibling repositories — complete with `< 100 ms` speculative rollback if a flag ever conflicts.
3. **Polyglot AST Code Module Graph (`muninn brief` · `muninn slice` · `muninn verify`)** — Built-in offline Tree-sitter AST indexing across 7 languages maps every file's exports, arity signatures, resolved import edges, transitive callers, `tsconfig` path aliases, monorepo workspaces, and Git co-change twins.
4. **Adaptive 1-Letter Pipeline Runner (`h`) & Parallel Batching (`muninn run`)** — Zero-config `h` (`check`, `test`, `build`, `preview`, `ship`) synthesizes the right commands for any repository in `< 2 ms` warm, while `muninn run` executes parallel `:::` batches and `:then:` stages with `--focus` failure extraction.

---

## Why Two Ravens

| Engine | Role | What happens without manual commands | On-demand CLI when you want direct control |
| --- | --- | --- | --- |
| **Muninn**<br>*(Memory & Causal Graph)* | Remembers pitfalls, curates cross-project instincts, and maintains the polyglot AST dependency graph | Passively learns from `fail → fix` transitions, blocks secret/path leakage, recalls repair hints on errors, and flags broken cross-file callers after edits | `muninn cortex` (`list`, `search`, `pin`, `drop`, `prune`, `dashboard`)<br>`muninn slice` · `muninn brief` · `muninn impact` |
| **Hugin**<br>*(Adaptive Pipeline & Batch Runner)* | Synthesizes stack-aware pipelines from repo fingerprints + Muninn genes, and runs bounded verification | Silently runs affected pre-guards, locale parity checks, and narrowed tests at the agent `Stop` gate with process-group timeout isolation | `h` (`check`, `test`, `build`, `preview`, `ship`)<br>`muninn verify` · `muninn run` |

---

## Silent Autopilot and Memory Curation

### 1. Zero-command execution (`Stop` gate + recovery listener)

Once registered via `muninn init`, the scaffold works invisibly across **Claude Code**, **OpenAI Codex**, and **Google Antigravity**:

- **Session-scoped provenance**: Only files actually modified by the current primary agent session are checked at turn end. Pre-existing dirty files in read-only sessions, subagents, user cancellations, and Markdown/image edits never trigger false blocks.
- **Ordered guards & narrowed cone**: Pre-test repository guards (such as data-sync or draft-leak checks) and locale key-parity tests run in strict order, while unrelated slow test suites are pruned via the causal import graph.
- **Process-group safety**: Every background check runs in an isolated process group with concurrent pipe draining and a bounded timeout, preventing orphaned test workers or 64 KB pipe deadlocks. Set `MUNINN_AUTOPILOT=off` or `MUNINN_LEARN=off` at any time to pause.

### 2. Instant recall, audit, and curation (`muninn cortex`)

You can ask your AI assistant in plain language (*"List our Next.js / Rust memories"*, *"Pin memory #7f3a"*, *"Clean up stale memories"*) or run `muninn cortex` directly:

```bash
muninn cortex list                         # Audit all memories grouped by Pinned / Verified / Candidate / Cleanup
muninn cortex search Cloudflare            # Instant recall by stack, scenario, or error signature
muninn cortex pin 7f3a                     # Lock a high-value memory as a permanent rule (never decays or evicts)
muninn cortex drop 9c12                    # Remove a specific memory by >=4-char hex prefix
muninn cortex prune                        # Clean all quarantined or >90-day stale memories in one step
muninn cortex dashboard cortex-hub.html    # Export an offline, CSP-locked visual curation board
```

Every global memory entry passes a multi-layer zero-leakage firewall: live credentials (`sk_live_`, `AIza`, `ghp_`, `*_KEY=`, `--env-file`), URLs, package names, and repository paths are stripped or rejected before persistence. Set `MUNINN_LEARN=project` to confine automatic learning strictly to `<common-git-dir>/muninn/`.

---

## Polyglot Code Module and Causal Graph

Muninn builds and caches a full static + Git-history **code module dependency graph** (`PolyglotGraph` & `CausalWorkspaceGraph`) locally in Rust with zero external databases or cloud indexers:

- **7 built-in Tree-sitter AST languages**: TypeScript, TSX, JavaScript, Astro/Vue/Svelte (frontmatter + `<script>` blocks), Python, Go (`go.work`), and Rust (`mod` / `super` / `self`).
- **Real workspace resolution**: Resolves recursive `tsconfig.json` `extends` / `references` / `paths` aliases, pnpm/npm/Cargo monorepo packages, barrel `export *` hops, Next.js `/api/...` route edges, plus optional Python `sys.audit` and Node `--import` runtime file reads.
- **3 everyday ways to query the graph**:

```bash
# 1. Sub-project & module export / proven-caller map
muninn brief src/

# 2. 5-layer edit-ready causal slice (~1,400-token budget: focal code + helpers + boundary types + callers + verifiers)
muninn slice discover_git_repo

# 3. Replay your own Git history against the AST graph to measure context & test savings offline
muninn impact --html impact.html
```

Example `muninn slice` output on this 6-crate Rust workspace (`~1,673` tokens instead of reading 9 full files / `~70,068` tokens — **41.9x leaner**, served in `< 50 ms` warm by an on-demand micro-kernel that exits to `0 MB` after 10 minutes idle):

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

Whenever an edit removes an exported symbol or changes its parameter arity, `PostToolUse` queries the incremental `postcard` graph cache (`<git-dir>/muninn/`) and immediately surfaces downstream caller breaks (`file:line`) before tests even run.

---

## Adaptive Pipeline Compiler (`h`)

When you do want to run checks in a terminal across heterogeneous repositories without memorizing per-project `package.json` or `Cargo` flags, use `h` (or `muninn h`):

```bash
h                  # Auto-detect dirty files -> run synthesized static checks + affected tests
h check            # Synthesize typecheck / lint / clippy stages with learned flags
h test             # Run ordered pre-guards + affected test cone (with picomatch [id] escaping & auto-heal)
h build            # Run project build with learned runtime env (e.g. Next.js worker heap sizing)
h preview          # Launch local preview server interactively in the foreground
h ship             # Run pre-release verification while fencing high-risk deploy/db-push/payment scripts
h --dry-run        # Inspect synthesized DAG stages and active cross-project memory genes without executing
```

If a speculative `GlobalCandidate` flag fails in a new repository, Hugin automatically rolls back to the verified baseline stage in `< 100 ms`, completes the run, and records a `conflict_traits` mask so `Pinned` and `GlobalVerified` rules remain untouched while incompatible candidates never repeat.

---

## Parallel Commands and Focused Logs (`muninn run`)

Separate independent reads with `:::` to run them concurrently and receive results in exact declaration order; gate dependent stages with `--flow` and `:then:`; add `--focus` on checks to extract failing assertions out of noisy logs:

```bash
muninn run -- git status -sb ::: git diff --stat ::: git diff --cached --stat ::: git log -1 --oneline
muninn run --flow --focus -- cargo fmt --all -- --check ::: cargo clippy --workspace --locked :then: cargo test
```

Manual project or global notes remain available whenever you want to override an automatic repair hint:

```bash
muninn remember e0308 "Check the return signature before adding .to_owned()"
muninn recall e0308
muninn archive e0308
```

---

## Verification Scorecard & Benchmarks

Run `muninn eval` (and `muninn eval --baseline`) to reproduce the 6-archetype cross-project verification benchmark in isolated sandboxes plus this workspace:

| Metric (scope & sample size) | `v0.5.0` Baseline | Refactored Hugin × Muninn |
| --- | ---: | ---: |
| **Cross-project memory recall** (`30` scenarios across Next.js/Cloudflare, ESM/Python, Rust) | 6.67% (`2/30`) | **100.0% (`30/30`)** |
| **Cross-stack false-positive rate** (`60` negative cross-stack checks) | 0.0% (`0/60`) | **0.0% (`0/60`)** |
| **Poison-pill flag self-healing** (`6` injected incompatible flags / DB lock races) | 0.0% (`0/6`) | **100.0% (`6/6`)** |
| **Private-info zero-leakage** (`50` dirty commands with keys, paths & private scripts) | 100.0% (`50/50`) | **100.0% (`50/50`)** |
| **Affected-verify speedup & bug catch** (`3` multi-module suites · `30` real injected defects) | 0% speedup | **~86.7% faster · `30/30` bugs caught** |
| **Scheduling latency** (`6` repos × `11` runs each) | — | **Warm P50 `0.42 ms` (P95 `1.63 ms`) · Cold P95 `24.8 ms`** |

Historical 12-commit offline replay benchmarks across production Next.js (`2,151` files, **28.0x** slice compression, **96.4%** redundant tests skipped), Astro (`833` files, **8.4x**), and Rust workspaces (**15.2x**, **`42.4 ms`** Merkle proof hit) remain reproducible via [`docs/BENCHMARKS.md`](./docs/BENCHMARKS.md#version-050).

---

## Install & Setup

Build and install both `muninn` and `h` locally from source (requires stable Rust and Git; compiles under `#![forbid(unsafe_code)]` with `--locked`):

```bash
cargo install --locked --path crates/muninn-cli
muninn --version
muninn doctor
```

Preview detected environments read-only first (`0` files modified), then opt into the agent integrations you use (each creates a `.muninn.bak` backup and coexists cleanly with Orca hooks):

```bash
muninn init                                         # 100% read-only workspace & harness preview
muninn init --claude --antigravity                  # Register Claude Code & Antigravity hooks (with Stop autopilot)
muninn init --codex                                 # Register user-level Codex hooks (or --codex-workflow per repo)
muninn demo                                         # Run offline two-project memory replay in temporary directories
```

Optional zero-overhead shell recovery listener for interactive terminals:

```bash
# Append to ~/.zshrc (set MUNINN_LEARN=off anytime to pause)
eval "$(muninn shell-init zsh)"
```

See [Harness & Orca Setup (`docs/ADE_SETUP.md`)](./docs/ADE_SETUP.md), [CLI Reference (`docs/CLI.md`)](./docs/CLI.md), [Offline Hook Replay (`docs/REPLAY.md`)](./docs/REPLAY.md), and [Security & Local Data (`SECURITY.md`)](./SECURITY.md).

[Contributing](./CONTRIBUTING.md) · [Report a security issue](./SECURITY.md#reporting-a-security-issue) · [MIT](./LICENSE)
