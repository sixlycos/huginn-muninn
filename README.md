<div align="center">

<img src="./assets/logo.png" alt="Huginn & Muninn Logo" width="96" height="96" />

# Huginn & Muninn (`cm` v3.1.1)

**One pure-Rust binary that catches broken cross-file calls, enforces plain TOML rules, provides lossless shadow-Git undo/redo, and runs native Chrome/Edge UI checks — in any AI coding environment.**

**100% Pure Rust (`cm`)** · **`0` Python · `0` Playwright · `0` Resident MCP · `0` Ghost Daemons** · **`#![forbid(unsafe_code)]`** · **Import-Proven Caller Checks**

[![CI](https://github.com/sixlycos/huginn-muninn/actions/workflows/ci.yml/badge.svg)](https://github.com/sixlycos/huginn-muninn/actions/workflows/ci.yml)
[![Pure Rust](https://img.shields.io/badge/Core-100%25%20Pure%20Rust-0F172A?style=flat-square&logo=rust)](./Cargo.toml)
[![Safety](https://img.shields.io/badge/unsafe__code-forbidden-D97706?style=flat-square)](./ARCHITECTURE.md)
[![Platforms](https://img.shields.io/badge/OS-Windows%2011%20%7C%20macOS%20%7C%20Linux-2563EB?style=flat-square)](./ARCHITECTURE.md)
[![License: MIT](https://img.shields.io/badge/License-MIT-059669?style=flat-square)](./LICENSE)

[English](./README.md) · [简体中文](./README.zh-CN.md) · [What `cm` Fixes](#what-cm-fixes-in-plain-english) · [Three Hard Boundaries](#three-things-cm-refuses-to-do) · [Every ADE](#works-with-every-ai-coding-environment) · [Quick Start](#quick-start) · [Commands](#command-reference) · [ADE Setup](./docs/ADE_SETUP.md)

<br />

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="./assets/benchmarks-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="./assets/benchmarks-light.svg" />
  <img alt="cm v3.1 Pure-Rust Engineering Benchmarks" src="./assets/benchmarks-light.svg" width="860" />
</picture>

</div>

---

## What `cm` Fixes in Plain English

Whether you work in **Cursor**, **Windsurf**, **VS Code**, **Zed**, **Neovim**, **Claude Code**, **OpenAI Codex**, **Google Antigravity**, **Aider**, or **OpenCode**, AI edits fail in the same four ways:

1. They change a function signature and quietly break callers in other files.
2. They repeat project-specific mistakes that you already documented in Markdown.
3. They tangle uncommitted edits so rolling back risks wiping out your own handwritten code.
4. They hang for 60–90 seconds on broken local dev servers or demand a heavy Python + Playwright stack just to take a screenshot.

`cm` solves all four as **one standalone native executable** (`cm` on macOS/Linux, `cm.exe` on Windows). There are **0 Python scripts, 0 Playwright downloads, 0 resident MCP servers, and 0 background daemons**.

### 1. Polyglot Monorepo Auto-Sensing & `0%` False-Positive Caller Checks
- Scans your repository tree automatically for sub-projects (`package.json`, `tsconfig.json`, `Cargo.toml`, `pyproject.toml`, `go.mod`, `pom.xml`, `build.gradle`, `*.csproj`, `CMakeLists.txt`).
- Ships **10 built-in Tree-sitter AST parsers** (`TypeScript`, `TSX`, `JavaScript`, `Vue/Svelte/Astro <script>` with exact original line numbers, `Python`, `Rust`, `Go`, `Java`, `C`, `C++`, `C#`) plus auto-detection for **30+ extended languages**.
- **Zero same-name false positives**: cross-file argument mismatch warnings fire *only* when an explicit `import`, `use`, or `#include` (including `tsconfig.json` `@/*` path aliases and Python relative imports) resolves to the edited file. Two unrelated files both defining `validate()` will never trigger a false alarm.

### 2. Shadow-Git Undo & Byte-for-Byte Lossless Redo (`cm undo` / `cm redo`)
- Snapshots your working tree through an isolated Git shadow index (`.git/cm/temp.index`) and `refs/cm/checkpoints/<seq>` without copying folders or touching `git log`.
- Before rolling back, `cm undo` automatically pushes your current uncommitted edits onto the `redo` stack. Run `cm redo` to restore 100% of your bytes, including exact LF/CRLF line endings.
- **Measured Windows 11 wall-clock latency (`cm` v3.1.1 release, incl. process startup)**: in a 50-file repo, `PreToolUse` auto-checkpoint median **261 ms** (252–283 ms), `PostToolUse` check median **149 ms** (138–163 ms), `cm undo` median **340 ms** (318–456 ms), `cm redo` median **197 ms** (178–208 ms); in a 500-file repo, `PreToolUse` auto-checkpoint median **487 ms**, `cm undo` median **633 ms**. Because auto-checkpoints currently shell out to Git for a whole-tree shadow index, pre-edit hooks sit in the hundreds-of-milliseconds range on Windows (planned to move to pure-Rust per-file Git blobs in v4).

### 3. Plain TOML Rules + Explicit Candidate Approval
- Put personal rules in `~/.cm/rules.toml` (leaves zero files in third-party repos) and shared team rules in `.cm/rules.toml`. Write readable `$VAR` / `$$$` code templates; AST comment masking guarantees code comments never trigger false warnings.
- If you manually fix AI-generated code the same way twice, `cm` stages a candidate in `~/.cm/candidates.toml`. Nothing turns on silently — a candidate only becomes active after you run `cm rules approve <id>`.

```toml
# .cm/rules.toml — readable, comment-safe, zero regex soup
[[rules]]
id = "no-raw-sql-format"
languages = ["python"]
pattern = "cursor.execute(f$$$)"
message = "Use parameterized SQL queries instead of f-strings."
```

### 4. Fast-Fail Dev Server & Native Chrome/Edge CDP Visual Checks (`cm server` / `cm ui`)
- `cm server` reuses a running local dev server when safe, fails fast in `<1 s` on HTTP `404`/`500` instead of waiting 60–90 s, and cleans up the full child process tree on exit.
- `cm ui /pricing --after` connects directly to your existing local Chrome or Edge over raw CDP WebSocket (`0` Python, `0` Playwright) to capture mobile (`390×844`) and desktop (`1440×900`) screenshots, catch console errors / horizontal overflow, and emit a `<512 KB` side-by-side HTML diff.

---

## Three Things `cm` Refuses to Do

- **Never touches `git push`, `ssh`, or remote deploys**: Pushing code and deploying are strictly yours. `cm` never wraps, blocks, or prompts on remote commands.
- **Never modifies configs behind your back**: Running `cm init` with no flags is **100% read-only** (`0` files written). Every editor or hook integration requires an explicit flag (`--claude`, `--codex`, `--antigravity`, `--zed-lsp`, `--vscode-lsp`, `--git-hook`) and automatically saves a `.cm.bak` backup first. Run `cm uninstall` anytime to restore cleanly.
- **100% offline at runtime & `0` ghost daemons**: `cm hook` runs synchronously on demand and exits immediately. `cm lsp` stays bound to your editor's STDIO pipe and exits the instant your editor closes.

---

## Works With Every AI Coding Environment

`cm` is editor- and agent-agnostic. Use LSP diagnostics in your IDE, synchronous hooks in CLI agents, or direct commands in any terminal:

| Environment | Integration | Setup |
|---|---|---|
| **Cursor / Windsurf / VS Code** | `cm lsp` (STDIO Language Server) | 45-line bridge [`adapters/vscode-cm-lsp`](./adapters/vscode-cm-lsp) + `cm init --vscode-lsp` |
| **Zed** | `cm lsp` (Native STDIO LSP) | `cm init --zed-lsp` |
| **Neovim (`0.10+`)** | `cm lsp` (`vim.lsp.start`) | 8-line snippet in [`docs/ADE_SETUP.md`](./docs/ADE_SETUP.md) |
| **Claude Code** | Pre/Post Edit Hook | `cm init --claude` (`cm uninstall --claude` to revert) |
| **OpenAI Codex** | Pre/Post Edit Hook | `cm init --codex` (`cm uninstall --codex` to revert) |
| **Google Antigravity** | Pre/Post Edit Hook | `cm init --antigravity` (`cm uninstall --antigravity` to revert) |
| **Aider / OpenCode / Terminal** | CLI + Git Timeline + Branch Handoff | `cm brief`, `cm check --fast`, `cm undo` / `cm redo`, `cm handoff` |

Copy-paste configs and 1-command uninstall steps: **[`docs/ADE_SETUP.md`](./docs/ADE_SETUP.md)**.

---

## Quick Start

```bash
git clone https://github.com/sixlycos/huginn-muninn.git
cd huginn-muninn

# 1. Build the single native executable (macOS / Linux / Windows — no Python or Node required)
cargo build --release

# 2. Put `target/release/cm` (or `target\release\cm.exe` on Windows) on your PATH,
#    for example `/Users/you/.local/bin/` or `C:\Users\you\.local\bin\`, then verify:
cm doctor

# 3. Preview auto-sensed sub-projects & detected editors in any repo (100% read-only, 0 files changed)
cm init
```

A typical daily terminal loop:

```bash
cm brief                     # Sub-project map, exports, proven callers & branch handoff
cm check --fast              # TOML rules + 0%-FP cross-file caller signature checks
cm undo                      # Shadow-Git revert (saves uncommitted edits onto redo stack)
cm redo                      # 100% byte-for-byte restore of your edits
cm ui /pricing --after       # Mobile + desktop CDP screenshots & <512 KB HTML diff
```

---

## Command Reference

| Command | What It Does |
|---|---|
| `cm init` | **Read-only preview** of monorepo sub-projects, languages, and detected ADEs (`0` files modified) |
| `cm init [--claude\|--codex\|--antigravity\|--zed-lsp\|--vscode-lsp\|--git-hook\|--project-rules]` | Opt-in integration setup (backs up original configs to `.cm.bak` first) |
| `cm uninstall [--all\|--claude\|...]` | Restore `.cm.bak` backups and cleanly remove opt-in hooks |
| `cm lsp` | Start host-bound STDIO Language Server for real-time editor diagnostics |
| `cm brief [paths...]` | Sub-project map, exported functions, **import-proven** callers, and active branch handoff |
| `cm check [files...] [--fast]` | Run TOML rules, 0%-FP cross-file caller checks, and touched sub-project checks |
| `cm undo [steps\|cp-id]` / `cm redo` | Shadow-Git revert & lossless edit restore (`git log` untouched) |
| `cm checkpoint [label]` / `cm timeline` | Record explicit shadow checkpoints and inspect undo/redo history |
| `cm sandbox <start\|list\|diff\|apply\|abort>` | Isolated Git worktree sandbox sharing `node_modules` / `.venv` / `target` |
| `cm server [/route] [--seo] [--ui]` | Reuse or launch local dev server (`404`/`500` `<1 s` fast-fail + process-tree cleanup) |
| `cm ui <url_or_route> [--before\|--after]` | Mobile (`390×844`) + desktop (`1440×900`) screenshots & `<512 KB` HTML diff via native Chrome/Edge CDP |
| `cm http <url...> [--seo]` | Fast HTTP status, redirect, and SEO check |
| `cm ship [-m "msg"] [--dry-run] [--fast]` | Verify touched files, save `.cm/reports/*.json`, and create a local commit (never pushes) |
| `cm handoff ["note"\|--show\|--clear]` | `<20`-line cross-ADE note in `.git/cm/handoff.md` (untracked by Git, auto-clears on branch switch) |
| `cm rules <list\|candidates\|approve\|dismiss\|stats>` | Manage `~/.cm/rules.toml` & `.cm/rules.toml` and approve learned candidates |
| `cm lang <list\|detected>` / `cm notes <list\|find\|add>` | Inspect supported/detected languages and lightweight project notes |
| `cm audit-privacy [--staged]` | Scan repository for hardcoded personal paths, hostnames, and live secrets |

---

## Pure-Rust Architecture & Further Reading

All 7 workspace crates enable `#![forbid(unsafe_code)]`:

- `cm-protocol` — Shared types, cross-ADE hook wire formats, and canonical paths
- `cm-polyglot` — Monorepo auto-sensing, 10 built-in Tree-sitter ASTs, 30+ extended languages, and import-proven caller graph
- `cm-rules` — Two-layer TOML rules (`~/.cm/rules.toml` + `.cm/rules.toml`), AST comment masking, and `~/.cm/candidates.toml`
- `cm-timeline` — Shadow Git index undo/redo timeline and `cm sandbox` worktrees
- `cm-lsp` — Host-bound STDIO Language Server
- `cm-web` — Fast-fail local dev server manager and raw Chrome/Edge CDP visual diff engine
- `cm-cli` — Single-binary CLI, cross-ADE branch handoff, and `cm audit-privacy`

Deep-dive docs: **[Architecture](./ARCHITECTURE.md)** · **[ADE Setup Guide](./docs/ADE_SETUP.md)** · **[Security](./SECURITY.md)** · **[Contributing](./CONTRIBUTING.md)**

---

## Legacy v2.x Python Archive & License

The legacy v2.x Python codebase (15,000+ lines removed from `main`) is permanently archived under Git tag [`v2.x-python-legacy`](https://github.com/sixlycos/huginn-muninn/tree/v2.x-python-legacy).

Licensed under the [MIT License](./LICENSE).
