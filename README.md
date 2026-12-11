<div align="center">

<img src="./assets/logo.png" alt="Huginn & Muninn Logo" width="96" height="96" />

# Huginn & Muninn v3

**Instant code checks, disposable sandboxes, and auto-learned rules for AI coding agents — in one fast native binary with zero MCP overhead.**

**`0` resident MCP servers** · **`5.3 ms` hook (`7.5 MB` RAM)** · **`1 ms` AST & caller check** · **`0` false-positive local pipe popups** · **`0` idle cron tokens**

[![CI](https://github.com/sixlycos/huginn-muninn/actions/workflows/ci.yml/badge.svg)](https://github.com/sixlycos/huginn-muninn/actions/workflows/ci.yml)
[![Rust + Python](https://img.shields.io/badge/Core-Rust%20v3%20%2B%20Python%20Fallback-0F172A?style=flat-square&logo=rust)](./Cargo.toml)
[![Platforms](https://img.shields.io/badge/OS-Windows%2011%20%7C%20macOS%20%7C%20Linux-2563EB?style=flat-square)](./ARCHITECTURE.md)
[![License: MIT](https://img.shields.io/badge/License-MIT-059669?style=flat-square)](./LICENSE)

[English](./README.md) · [简体中文](./README.zh-CN.md) · [What v3 Changes](#what-v3-fixes-in-plain-english) · [Install](#quick-install-claude-code--codex--antigravity--orca) · [Commands](#everyday-commands) · [AGENTS.md](./AGENTS.md)

<br />

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="./assets/benchmarks-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="./assets/benchmarks-light.svg" />
  <img alt="Huginn and Muninn Measured Benchmarks" src="./assets/benchmarks-light.svg" width="860" />
</picture>

</div>

---

## What v3 Fixes (in Plain English)

AI coding sessions usually slow down for four reasons: **constant permission popups on harmless commands**, **broken imports/callers discovered too late**, **memory plugins that bloat prompts over time**, and **hung dev servers**. Huginn & Muninn v3 fixes them without Docker, vector DBs, or resident MCP servers:

1. **Checks every edit immediately (`1 ms` AST + Caller Check)**
   - Right after the agent edits a `.ts`, `.tsx`, `.py`, or `.rs` file, a lightweight background helper (`7.5 MB` RAM, auto-sleeps when idle) parses the syntax tree with `tree-sitter`.
   - If the edit breaks syntax, violates a project rule (comments are ignored — zero comment false positives), or changes an exported function's parameters while other files still call the old signature, the agent gets an exact line-number warning right away. When everything is clean, output is **`0` bytes**.
2. **Learns code rules from your manual fixes — and shrinks prompts over time**
   - No need to ask an LLM to "write a memory card" via MCP, and no chatty daily summarizer bots.
   - When you manually edit or revert lines an AI just wrote, v3 quietly records the before/after diff (`0` tokens). Fix the same mistake twice, and `rvn rules sync` turns it into a `<0.5 ms` AST code check — then **stops injecting the old prose note into your prompt**. The longer you work on a project, the *fewer* prompt tokens your rules consume.
3. **Stops nagging on local scripts; only asks on real high-risk actions**
   - Local pipelines (`Get-ChildItem | python`, `cat data.json | node`) run with **`0` popups**.
   - Need to try a risky refactor? `cm sandbox start` creates an isolated Git worktree copy in milliseconds (`node_modules` / `.venv` linked instantly with zero reinstall). Break anything inside and `cm sandbox abort` throws it away cleanly.
   - Confirmation only triggers when crossing outside your local workspace: `git push`, `gh pr merge`, live cloud/DNS deploys without `--dry-run`, remote `curl ... | sh`, or writing a live API/private key into source code.
4. **One-line `cm` tools for context, dev servers, UI checks, and clean commits**
   - `cm brief src/billing`: Lists tech stack, exported symbols, which files call them, and recent git changes in `<500` tokens — replacing 10 turns of blind grep/read.
   - `cm server` & `cm ui /pricing --after`: Reuses running dev servers, aborts fast on `404`/`500` (`0.35s`), kills orphan process trees on exit, and generates `<512 KB` mobile + desktop HTML visual diffs.
   - `cm ship -m "feat: ..."`: Runs code rules + project checks, saves a JSON delivery report (`.raven/reports/*.json`), and commits only touched files.

---

## Measured Numbers (Windows 11 + Cross-Platform CI)

| What we measured | Typical MCP + Python Hook Setup | Huginn & Muninn v3 | Practical Difference |
|---|---|---|---|
| **Resident MCP overhead** | 1+ background servers + 7 tool schemas every turn | **`0` MCP servers / `0` tool schemas** | Frees context window & startup time |
| **Hook latency (`PreToolUse` p50)** | `~110 ms` per tool call (Python cold start on Windows) | **`5.3 ms` native binary** (`10.5 ms` via PS pipe) | **10x–20x faster**, imperceptible |
| **Background helper RAM** | `65 MB – 200 MB+` (Node/Python/Vector DB) | **`7.5 MB` RSS** (auto-sleeps after idle) | Runs anywhere unnoticed |
| **Instant edit check (`tree-sitter`)** | Waits until `Stop` hook or manual `tsc`/`pytest` | **`1 ms` engine / `69 ms` end-to-end** | Catches broken callers on the spot |
| **Local pipe false-positive popups** | `37%` of all hook interruptions (`\| python` / `eval`) | **`0%`** (only blocks remote `curl/irm \| sh`) | Uninterrupted flow |
| **Rule token cost over 6 months** | Grows linearly as `MEMORY.md` / cards pile up | **Drops** as repeated notes become `0`-token code checks | Saves `~900+` tokens per session |

---

## Quick Install (Claude Code · Codex · Antigravity · Orca)

### Option A · Native Rust v3 Single Binary *(Recommended — fastest `<6 ms` hooks & instant AST checks)*

Requires Rust (`cargo`) and Python `>= 3.10` (for optional browser/server helpers `cm ui` / `cm server`):

```bash
git clone https://github.com/sixlycos/huginn-muninn.git
cd huginn-muninn

# 1. Build the single native binary (`rvn` / `cm`)
cargo build --release

# 2. Install base shims/playbooks & wire hooks (auto-backs up existing configs)
python3 -X utf8 scripts/install.py --component both --apply --verify --json
```

*(On Windows PowerShell, copy `target\release\rvn.exe` to `~/.local/bin/rvn.exe` and `~/.local/bin/cm.exe` for `<6 ms` direct native execution.)*

### Option B · Pure-Python Zero-Build Mode *(For machines without Rust/Cargo)*

Uses Python `>= 3.10` standard library only (`0` pip packages):

```bash
python3 -X utf8 scripts/install.py --component both --apply --verify --json
# Or install only the `cm` CLI without hooks:
python3 -X utf8 scripts/install.py --component huginn --apply --verify --json
```

### Clean Rollback / Uninstall

Every modified harness config is backed up before first edit:

```bash
rvn rollback --tag pre-raven-v3
# Or via the modular installer:
python3 -X utf8 scripts/install.py --uninstall --component both --json
```

---

## Everyday Commands

| Command | What it does |
|---|---|
| `cm brief [paths...]` | Quick summary of tech stack, exported functions, downstream callers, and recent git edits |
| `cm sandbox start [name]` | Create an isolated copy of the repo (dependencies linked instantly) to test risky changes |
| `cm sandbox diff <id>` / `apply <id>` / `abort <id>` | Inspect changes in the sandbox, copy them back to your main workspace, or discard cleanly |
| `cm check [files...] [--typecheck]` | Run fast AST code rules + incremental unit/type checks |
| `cm ui /route [--before\|--after]` | Capture mobile (`390x844`) + desktop (`1440x900`) screenshots into a `<512 KB` HTML diff |
| `cm server [/route] [--ui /route --after]` | Reuse or launch dev server, fail fast on `404`/`500`, and kill full process tree on exit |
| `cm ship [-m "commit msg"] [--dry-run]` | Run checks, save a JSON delivery report in `.raven/reports/`, and commit touched files |
| `rvn rules list \| sync \| stats` | View active AST code rules, turn repeated manual fixes into rules, and check token savings |
| `rvn notes find <query>` / `rvn notes add <proj> <title> <body>` | Search or save high-level project decisions from the terminal (`0` MCP needed) |

---

## Security Boundaries & Opt-Outs

- **Not a VM or container**: Huginn & Muninn prevents accidental destructive commands, secret commits, and unverified edits, and isolates draft experiments in Git worktrees — it does **not** sandbox untrusted malware binaries. Run untrusted third-party code in a container or VM.
- **100% local data**: Rules, notes, and SQLite indexes live on your disk (`~/.huginn-muninn/` or `~/.ai-hq/memory/`). Personal path/domain rules stay in local gitignored `policy.json`. Zero telemetry leaves your machine.

Further reading: **[AGENTS.md](./AGENTS.md)** · **[Architecture](./ARCHITECTURE.md)** · **[Security](./SECURITY.md)** · **[Contributing](./CONTRIBUTING.md)** · **[MIT License](./LICENSE)**
