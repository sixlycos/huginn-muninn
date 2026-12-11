<div align="center">

<img src="./assets/logo.png" alt="Huginn & Muninn Logo" width="96" height="96" />

# Huginn & Muninn (`cm` v3.1)

**Instant polyglot code checks, `<5 ms` undo/redo, STDIO LSP diagnostics, and zero-dependency UI verification for any AI coding environment.**

**Single Pure-Rust Binary (`cm`)** · **`0` Python / `0` Playwright / `0` MCP / `0` Ghost Daemons** · **10 Built-in AST Languages** · **`0%` Same-Name Import False Positives**

[![CI](https://github.com/sixlycos/huginn-muninn/actions/workflows/ci.yml/badge.svg)](https://github.com/sixlycos/huginn-muninn/actions/workflows/ci.yml)
[![Pure Rust](https://img.shields.io/badge/Core-100%25%20Pure%20Rust-0F172A?style=flat-square&logo=rust)](./Cargo.toml)
[![Platforms](https://img.shields.io/badge/OS-Windows%2011%20%7C%20macOS%20%7C%20Linux-2563EB?style=flat-square)](./ARCHITECTURE.md)
[![License: MIT](https://img.shields.io/badge/License-MIT-059669?style=flat-square)](./LICENSE)

[English](./README.md) · [简体中文](./README.zh-CN.md) · [Why `cm`?](#what-cm-does-in-plain-english) · [Works With Every ADE](#works-with-every-ai-coding-environment) · [Quick Start](#quick-start) · [Commands](#command-reference) · [ADE Setup Guide](./docs/ADE_SETUP.md)

<br />

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="./assets/benchmarks-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="./assets/benchmarks-light.svg" />
  <img alt="cm v3.1 Engineering Benchmarks" src="./assets/benchmarks-light.svg" width="860" />
</picture>

</div>

---

## What `cm` Does in Plain English

Whether you code in **Cursor**, **Windsurf**, **VS Code**, **Zed**, **Neovim**, **Claude Code**, **OpenAI Codex**, **Google Antigravity**, **Aider**, or **OpenCode**, AI edits tend to break things in four predictable ways: changing a function signature without updating its callers across files, repeating project-specific anti-patterns, tangling up uncommitted edits when an experiment goes wrong, and hanging for 90 seconds on broken local dev servers.

`cm` fixes all four as **one standalone native executable** — with zero Python scripts, zero Playwright downloads, zero resident MCP servers eating your context window, and zero background daemons:

1. **Polyglot Monorepo Auto-Sensing & `0%` False-Positive Caller Checks**
   - Automatically discovers every sub-project across a monorepo (`package.json`, `tsconfig.json`, `Cargo.toml`, `pyproject.toml`, `go.mod`, `pom.xml`, `build.gradle`, `*.csproj`, `CMakeLists.txt`).
   - Built-in Tree-sitter AST parsing for **10 languages** out of the box (`TypeScript`, `TSX`, `JavaScript`, `Vue/Svelte/Astro <script>` with exact line numbers, `Python`, `Rust`, `Go`, `Java`, `C`, `C++`, `C#`) plus auto-detection for **30+ extended languages**.
   - **Zero same-name false positives**: caller signature mismatch warnings fire *only* when an explicit `import` / `use` / `#include` (including `tsconfig.json` `@/*` path aliases and Python relative imports) resolves to the modified file.
2. **Instant `<5 ms` Undo & Redo (`cm undo` / `cm redo`)**
   - Uses an isolated Git shadow index (`.git/cm/temp.index`) and `refs/cm/checkpoints/<seq>` to snapshot your working tree in `<5 ms` without copying folders or polluting `git log`.
   - Running `cm undo` automatically saves your live uncommitted handwritten code onto the `redo` stack first (`cm redo` restores 100% of your work byte-for-byte).
3. **Readable TOML Code Rules + Candidate Approval (No Auto-Pollution)**
   - Write team rules in `.cm/rules.toml` (or personal rules in `~/.cm/rules.toml`, leaving zero trace in third-party repos) using intuitive `$VAR` / `$$$` code patterns. AST comment masking guarantees code comments never trigger false alarms.
   - When you manually fix AI-written code twice in the same way, `cm` stages a candidate in `~/.cm/candidates.toml` — nothing becomes active until you explicitly run `cm rules approve <id>`.
4. **Zero-Dependency Dev Server & Native CDP Visual Checks (`cm server` / `cm ui`)**
   - Reuses running local dev servers, fast-fails in `<1 s` on `404`/`500` errors instead of hanging, and kills child process trees cleanly on exit.
   - `cm ui /pricing --after` connects directly to your existing local Chrome/Edge via raw CDP WebSocket (`0` Python, `0` Playwright) to capture mobile (`390×844`) + desktop (`1440×900`) screenshots, detect horizontal overflow / console errors, and generate a `<512 KB` side-by-side HTML diff.

---

## Respecting Developer Sovereignty (What `cm` Refuses to Do)

- **Never touches `git push`, `ssh`, or remote deploys**: Pushing and deploying are your business. `cm` never wraps or blocks remote commands.
- **Never edits global configs behind your back**: Running `cm init` with no flags is **100% read-only** (`0` files modified). Opting into a hook or editor config requires explicit flags (`--claude`, `--codex`, `--antigravity`, `--zed-lsp`, `--git-hook`) and automatically backs up your original config to `.cm.bak`.
- **100% offline at runtime & zero ghost daemons**: `cm hook` finishes in `<5 ms` and exits; `cm lsp` exits the instant your editor closes.

---

## Works With Every AI Coding Environment

| Environment | Integration Protocol | Setup Command / Docs |
|---|---|---|
| **Cursor / Windsurf / VS Code** | `cm lsp` (STDIO Language Server) | [`adapters/vscode-cm-lsp`](./adapters/vscode-cm-lsp) + `cm init --vscode-lsp` |
| **Zed** | `cm lsp` (Native STDIO LSP) | `cm init --zed-lsp` |
| **Neovim (`0.10+`)** | `cm lsp` (`vim.lsp.start`) | 8-line snippet in [`docs/ADE_SETUP.md`](./docs/ADE_SETUP.md) |
| **Claude Code** | `<5 ms` Pre/Post Edit Hook | `cm init --claude` (`cm uninstall --claude` to revert) |
| **OpenAI Codex** | `<5 ms` Pre/Post Edit Hook | `cm init --codex` (`cm uninstall --codex` to revert) |
| **Google Antigravity** | `<5 ms` Pre/Post Edit Hook | `cm init --antigravity` (`cm uninstall --antigravity` to revert) |
| **Aider / OpenCode / Terminal** | CLI + Git Timeline + Branch Handoff | `cm brief`, `cm check --fast`, `cm undo`, `cm handoff` |

Full copy-paste configuration and 1-command uninstall steps: **[`docs/ADE_SETUP.md`](./docs/ADE_SETUP.md)**.

---

## Quick Start

```bash
git clone https://github.com/sixlycos/huginn-muninn.git
cd huginn-muninn

# 1. Build the single native executable (Windows / macOS / Linux — 0 Python needed)
cargo build --release

# 2. Copy `target/release/cm` (`target\release\cm.exe` on Windows) into your PATH (e.g. ~/.local/bin/)
cm doctor

# 3. Preview auto-sensed sub-projects & detected editors in any repo (100% read-only, 0 files touched!)
cm init
```

---

## Command Reference

| Command | Purpose |
|---|---|
| `cm init` | **Read-only preview** of monorepo sub-projects, languages, and detected ADEs (`0` files modified) |
| `cm init [--claude\|--codex\|--antigravity\|--zed-lsp\|--git-hook\|--project-rules]` | Explicitly enable an integration (backs up existing files to `.cm.bak`) |
| `cm uninstall [--all\|--claude\|...]` | Restore `.cm.bak` backups and remove opt-in hooks cleanly |
| `cm lsp` | Start host-bound STDIO Language Server for real-time editor squiggles |
| `cm brief [paths...]` | Sub-project map, exported functions, **import-proven** callers, and active branch handoff |
| `cm check [files...] [--fast]` | Run TOML rules, 0%-false-positive caller checks, and touched sub-project checks |
| `cm undo [steps\|cp-id]` / `cm redo` | `<5 ms` zero-copy working-tree revert & full handwritten code restore (`git log` untouched) |
| `cm sandbox <start\|list\|diff\|apply\|abort>` | Disposable Git worktree copy sharing `node_modules` / `.venv` / `target` |
| `cm server [/route] [--seo] [--ui]` | Reuse or launch local dev server (`404`/`500` fast-fail + clean process-tree teardown) |
| `cm ui <url_or_route> [--before\|--after]` | Mobile + desktop screenshots & `<512 KB` HTML diff via local Chrome/Edge raw CDP |
| `cm ship [-m "msg"] [--dry-run]` | Verify touched files, save `.cm/reports/*.json`, and create a local commit (never pushes) |
| `cm handoff ["note"\|--show\|--clear]` | `<20`-line cross-ADE note in `.git/cm/handoff.md` (untracked by Git, auto-clears on branch switch) |
| `cm rules <list\|candidates\|approve\|dismiss\|stats>` | Manage `~/.cm/rules.toml` & `.cm/rules.toml` and approve learned rule candidates |
| `cm audit-privacy [--staged]` | Scan repository for hardcoded personal paths, machine hostnames, and live API secrets |

---

## Legacy Python Edition

Looking for the v2.x Python memory & hook scripts? They remain permanently archived under tag [`v2.x-python-legacy`](https://github.com/sixlycos/huginn-muninn/tree/v2.x-python-legacy).
