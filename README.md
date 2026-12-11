<div align="center">

<img src="./assets/logo.png" alt="Huginn & Muninn Logo" width="96" height="96" />

# Huginn & Muninn (`cm`)

**A pure-Rust workspace state recorder, anti-overwrite guard, and import-proven cross-file checker for Claude Code, OpenAI Codex, Google Antigravity (AGY CLI), and Orca.**

**100% Pure Rust (`cm`)** · **`8.52 MiB` stripped Windows release binary** · **`0` Python · `0` Resident MCP · `0` Background Daemons** · **`#![forbid(unsafe_code)]`**

[![CI](https://github.com/sixlycos/huginn-muninn/actions/workflows/ci.yml/badge.svg)](https://github.com/sixlycos/huginn-muninn/actions/workflows/ci.yml)
[![Pure Rust](https://img.shields.io/badge/Core-100%25%20Pure%20Rust-0F172A?style=flat-square&logo=rust)](./Cargo.toml)
[![Safety](https://img.shields.io/badge/unsafe__code-forbidden-D97706?style=flat-square)](./ARCHITECTURE.md)
[![Platforms](https://img.shields.io/badge/OS-Windows%2011%20%7C%20macOS%20%7C%20Linux-2563EB?style=flat-square)](./ARCHITECTURE.md)
[![License: MIT](https://img.shields.io/badge/License-MIT-059669?style=flat-square)](./LICENSE)

[English](./README.md) · [简体中文](./README.zh-CN.md) · [What It Solves](#what-it-solves) · [Measured Benchmarks](#measured-benchmarks-windows-11) · [Three Hard Boundaries](#three-things-cm-refuses-to-do) · [Quick Start](#quick-start) · [Commands](#command-reference) · [Setup Guide](./docs/ADE_SETUP.md)

</div>

---

## What It Solves

When you switch between **Claude Code**, **OpenAI Codex**, **Google Antigravity (AGY CLI)**, and parallel **Orca** worktrees on the same repository, four real failures happen repeatedly:

1. **Silent overwrites**: You hand-edit a few lines, then an agent writes the same file from stale context and wipes out your edits.
2. **Cold-start blindness across sessions & tools**: A new session in Codex or Claude doesn't know what external edits you just made, which test command already failed twice, or which files another agent touched without committing.
3. **Broken cross-file callers**: An agent changes an exported function signature and leaves callers in other files broken.
4. **Parallel worktree collisions & risky rollbacks**: Two Orca worktrees edit the same file simultaneously, or rolling back an AI edit risks losing uncommitted handwritten code.

`cm` addresses all four in **one standalone native executable** (`8.52 MiB` stripped on Windows x86_64; `0` Python, `0` resident MCP, `0` background daemons, `100%` offline at runtime).

### 1. External Edit Attribution & Pre-Edit Deny-Once Guard
- Records every AI file edit in a per-worktree ledger (`<git-dir>/muninn/writes.json`) using pure-Rust loose Git blobs (no `git` subprocess spawned on the hook hot path).
- Before an agent edits a file, classifies on-disk drift into 6 buckets — ignoring formatting-only diffs, import-only reorders, CRLF normalization, and Git branch/pull updates so only real external edits trigger protection.
- When real external edits exist, **denies once** with exact line ranges and content anchors so the agent re-reads the file and preserves your changes instead of overwriting them (live E2E verified on Antigravity `agy -p`; Claude Code and Codex live model E2E verification is queued prior to v4.0 release).

### 2. New-Session Blackbox (`<=600` chars) & Shell Failure Tracking
- On the first event of a new session (`SessionStart` / `UserPromptSubmit` / `PreInvocation`), injects a compact `<=600`-character summary ordered by priority: pinned branch note (`cm pin`) → external edit hunks → unrecovered failing commands → recent uncommitted AI edits. On a clean branch, outputs `{}` (0 extra noise).
- Records deterministic shell command failures (with secret scrubbing and wall-hit warnings when the same failure repeats), and clears them automatically once the command passes or referenced files change.

### 3. Polyglot Import-Proven Caller Checks & Plain TOML Rules
- Ships **7 built-in Tree-sitter AST parsers**: `TypeScript`, `TSX`, `JavaScript`, `Vue/Svelte/Astro (<script> with exact line numbers)`, `Python`, `Go`, and `Rust`.
- Additional languages (`C`, `C++`, `Java`, `C#`, `Kotlin`, `Swift`, `Ruby`, `PHP`, `Zig`, etc.) are auto-detected for repo briefs and `.cm/rules.toml` rules, with a local grammar plugin directory (`~/.cm/grammars` via `cm lang add <name>`).
- Maintains a `postcard` + `crc32fast` incremental reverse-import index (`<git-dir>/muninn/index.bin`) so cross-file signature checks only flag callers with a resolved import binding and scale past 20,000 files without silently truncating callers.
- Supports personal (`~/.cm/rules.toml`) and shared team (`.cm/rules.toml`) rules with `$VAR` / `$$$` templates and AST comment masking.

### 4. Orca Read-Only Status & Sibling-Worktree Parallel-Edit Warnings
- `cm status --json [--path <worktree>]` exposes real worktree signals (schema in [`docs/STATUS_SCHEMA.md`](./docs/STATUS_SCHEMA.md)) for the read-only [`adapters/orca-plugin`](./adapters/orca-plugin) sidebar.
- In multi-worktree repos, `PreToolUse` reads sibling worktrees' `<common-git-dir>/worktrees/*/muninn/writes.json` directly in Rust and emits a one-line merge-conflict reminder (never denies) if another worktree has uncommitted edits to the same file.
- `cm undo` / `cm redo` reverts AI edits using per-file blobs or shadow-Git checkpoints while pushing live uncommitted edits onto the `redo` stack (`git log` untouched).

---

## Measured Benchmarks (Windows 11)

All measurements below are wall-clock timings (including process startup) from stripped Windows 11 x86_64 release builds (`target\release\cm.exe`):

| Metric | Measured Result | Conditions |
|---|---|---|
| Stripped release binary size | **`8.52 MiB`** (`8,932,352` bytes; `.text` `3.2 MiB`) | Post-pruning release build (down from `22.42 MiB` / `23,508,480` bytes) |
| `PreToolUse` / `PostToolUse` (body-only edit) | **`17–25 ms`** / **`21–40 ms`** | 5,000-file repository |
| `PostToolUse` (exported signature change, full reverse-import check) | **p50 `74.4 ms`**, **p95 `85.1 ms`**, max `98.9 ms` | 20,000-file repository with 5,000 callers (all 5,000 counted; `postcard` incremental index) |

---

## Three Things `cm` Refuses to Do

- **Never touches `git push`, `ssh`, `gh`, `wrangler`, or remote deploys**: Pushing and deploying are strictly yours.
- **Never modifies configs behind your back**: Running `cm init` with no flags is **100% read-only** (`0` files written). Every harness integration requires an explicit flag (`--claude`, `--codex`, `--antigravity`, `--project-rules`), skips if already installed, and saves a `.cm.bak` backup before first write. `cm uninstall` restores cleanly and never touches sibling hook groups like `orca-status`.
- **100% offline at runtime & `0` background daemons**: `cm hook` runs synchronously on demand and exits immediately.

---

## Supported Environments

| Environment | Integration | Setup |
|---|---|---|
| **Claude Code** | Sync Hooks (`SessionStart`, `UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `PostToolUseFailure`, `Stop`) | `cm init --claude` (`cm uninstall --claude`) |
| **OpenAI Codex** | Sync Hooks (`SessionStart`, `UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `Stop`) | `cm init --codex` (`cm uninstall --codex`) |
| **Google Antigravity (AGY CLI)** | Named `"muninn"` Hook Group (coexists with `orca-status`) | `cm init --antigravity` (`cm uninstall --antigravity`) |
| **Orca** | Read-Only Sidebar Panel (`cm status --json`) + Sibling-Worktree Edit Warnings | [`adapters/orca-plugin`](./adapters/orca-plugin) |

Detailed config examples and coexistence notes: **[`docs/ADE_SETUP.md`](./docs/ADE_SETUP.md)** and **[`docs/HOOK_FACTS.md`](./docs/HOOK_FACTS.md)**.

---

## Quick Start

```bash
git clone https://github.com/sixlycos/huginn-muninn.git
cd huginn-muninn

# 1. Build the single native executable (macOS / Linux / Windows — no Python or Node required)
cargo build --release

# 2. Put `target/release/cm` (or `target\release\cm.exe` on Windows) on your PATH, then verify:
cm doctor

# 3. Preview auto-sensed sub-projects & detected harnesses (100% read-only, 0 files changed)
cm init
```

Daily terminal commands:

```bash
cm brief                     # Sub-project map, exports, proven callers & pinned note
cm status                    # Real worktree state (external edits, open failures, denials, sibling worktrees)
cm check --fast              # TOML rules + import-proven cross-file caller signature checks
cm pin "Finish webhook retry before touching billing"  # Pin <=120-char note at top of session blackbox
cm undo                      # Revert AI edit (saves live uncommitted edits onto redo stack)
cm redo                      # Byte-for-byte restore of saved edits
```

---

## Command Reference

| Command | What It Does |
|---|---|
| `cm init` | **Read-only preview** of monorepo sub-projects, languages, and detected harnesses (`0` files modified) |
| `cm init [--claude\|--codex\|--antigravity\|--project-rules]` | Opt-in integration setup (skips if already installed; backs up to `.cm.bak` first) |
| `cm uninstall [--all\|--claude\|--codex\|--antigravity]` | Restore `.cm.bak` backups and remove `cm` hook entries cleanly |
| `cm doctor` | Verify local Git, global home, and active rule counts |
| `cm brief [paths...]` | Sub-project map, exported functions, import-proven callers, and active pinned note |
| `cm status [--json] [--path <worktree>]` | Read-only worktree signals (blackbox preview, external edits, failures, denials, sibling worktrees) |
| `cm check [files...] [--fast]` | Run TOML rules, import-proven cross-file caller checks, and touched sub-project checks |
| `cm undo [steps\|cp-id]` / `cm redo` | Per-file blob / shadow-Git revert & lossless edit restore (`git log` untouched) |
| `cm checkpoint [label]` / `cm timeline` | Record explicit shadow checkpoints and inspect undo/redo history |
| `cm pin ["<one-liner>"\|--show\|--clear]` | Pin a `<=120`-character branch note at top priority in the session blackbox (`<git-dir>/muninn/pin.json`) |
| `cm rules <list\|stats>` | Inspect `~/.cm/rules.toml` & `.cm/rules.toml` active rules |
| `cm lang <list\|detected\|add <name>>` | Inspect 7 built-in AST languages, detected extended languages, or prepare `~/.cm/grammars` |

---

## Pure-Rust Architecture & Further Reading

All 6 workspace crates enable `#![forbid(unsafe_code)]`:
- `cm-protocol` · `muninn-recorder` · `cm-polyglot` · `cm-rules` · `cm-timeline` · `cm-cli`

Deep-dive docs: **[Architecture](./ARCHITECTURE.md)** · **[Setup Guide](./docs/ADE_SETUP.md)** · **[Hook Protocol Facts](./docs/HOOK_FACTS.md)** · **[Status JSON Schema](./docs/STATUS_SCHEMA.md)** · **[Security](./SECURITY.md)** · **[Contributing](./CONTRIBUTING.md)**

---

## Legacy v2.x Python Archive & License

The legacy v2.x Python codebase (15,000+ lines removed from `main`) is permanently archived under Git tag [`v2.x-python-legacy`](https://github.com/sixlycos/huginn-muninn/tree/v2.x-python-legacy).

Licensed under the [MIT License](./LICENSE).
