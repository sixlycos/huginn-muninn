# Huginn & Muninn

[English](./README.md) | [简体中文](./README.zh-CN.md) | [Architecture](./ARCHITECTURE.md) | [Security](./SECURITY.md)

**A deterministic execution core, local memory engine, and cryptographic verification gate for AI coding agents — running natively on macOS, Windows, and Linux with zero third-party Python dependencies.**

Most AI agent setups rely on Markdown rules hoping the model remembers to run tests, respect security boundaries, or recall past mistakes. **Huginn & Muninn** moves those trust boundaries from prompts down into code:

- **Huginn (`cm`)** — Cognitive router & zero-config execution CLI (`check`, `ui`, `server`, `batch`, `http`, `unslop`, `report`). Runs real incremental tests or static checks and signs an **HMAC-SHA256 verification receipt** into a protected vault.
- **Muninn** — Local persistent memory (SQLite FTS5 v5 + 7-tool STDIO MCP server) paired with a **`<15ms` deterministic PreToolUse / PostToolUse guard**. Tracks real disk `SHA-256` hashes of every edited file, invalidates verification the instant code changes, and blocks `git commit` if any staged file lacks a matching signed receipt.

```text
           AI Coding Agent (Antigravity / Claude Code / Codex)
              |                                           |
     [Tool Calls & Hooks]                         [MCP Memory Tools]
              v                                           v
  +-------------------------+                 +-----------------------+
  |   Muninn Guard (<15ms)  |                 |  Muninn Vault (FTS5)  |
  | - Cross-shell AST check |                 | - MEMORY.md (<=200L)  |
  | - 3-tier Bot sandboxes  |                 | - Flat cards & logs   |
  | - Module L1/L2 pitfalls |                 | - modules/*.md rules  |
  | - SHA-256 commit gate   |                 | - policy.json (local) |
  +------------+------------+                 +-----------+-----------+
               ^                                          ^
               | Verifies HMAC-SHA256 + disk SHA-256      |
        +------+------------------------------------------+------+
        |          ~/.cache/muninn-receipts/ (.key 0600)         |
        +--------------------------^-----------------------------+
                                   | Signs verified receipt
                      +------------+------------+
                      |     Huginn (`cm`)       |
                      | check | ui | server     |
                      | batch | http | unslop   |
                      +-------------------------+
```

---

## Core vs. Optional Adapters

The repository separates portable core primitives from optional desktop tooling so any developer can adopt the core in 2 minutes:

| Layer | Path | Requirements | What You Get |
|---|---|---|---|
| **Huginn Core** | `packages/huginn/` | Python 3.10+ (stdlib only) | `cm` CLI (`check`, `ui`, `server`, `batch`, `http`, `unslop`, `report`, `selftest`) + 8 micro-playbooks |
| **Muninn Core** | `packages/muninn/` | Python 3.10+ (stdlib + built-in SQLite FTS5) | Memory vault, 7-tool STDIO MCP server, `<15ms` PreToolUse/PostToolUse/Stop hooks, weekly friction audit |
| **Harness Snippets** | `adapters/harnesses/` | Antigravity, Claude Code, or Codex | Ready-to-merge Hook & MCP configs |
| **Orca Plugin** *(Optional)* | `adapters/orca-plugin/` | Orca Desktop `>=1.4.259` | Zero-token sidebar panel (`local.muninn-panel`) to resolve pending decisions, dismiss tasks, pause projects, or open Orca Chat (`--surface chat`) |

---

## Why Not Just System Prompts?

| Failure Mode | Prompt-Only Rules | Huginn & Muninn |
|---|---|---|
| Agent edits one more line after tests pass, then commits | Relies on honor system | `PostToolUse` computes disk `SHA-256`, strips the file from `verified_hashes`, and `PreToolUse(git commit)` blocks until re-verified |
| Test runner executes `0 tests` and exits `0` | Model reports "tests passed" | Detects `Ran 0 tests` / `0 passed` / zero diff and refuses to issue a green receipt |
| Destructive command hidden inside `bash -c`, `python -c`, or `$(...)` | Missed by naive substring match | Recursive AST unpacker (max depth 3, fail-closed on unclosed quotes or deep nesting) + dynamic `cd`/`Set-Location` path tracking |
| Same bug happens three times across sessions | Buried in chat history | Module pitfall cards auto-inject L1 red-light rules on read and trigger a one-time `blind_edit_guard` if modified unread |
| Background automations burn tokens when idle | Cron wakes an LLM every run | `--precheck` exits `1` silently (0 tokens) when no project has unread logs or audit triggers |

---

## Quick Start (macOS / Windows / Linux)

### 1. Clone and verify on your machine

```bash
git clone https://github.com/<your-handle>/huginn-muninn.git
cd huginn-muninn
python3 -X utf8 scripts/run_all_tests.py
```

On Windows PowerShell:

```powershell
python -X utf8 scripts/run_all_tests.py
```

Expected output:
- **Privacy Audit**: `PASS` (0 leaks)
- **Muninn**: `22/22 suites passed`
- **Huginn**: `7/7 suites passed (32 assertions)`
- **Orca Plugin**: `validate` / `check` / `test` `4/4 passed` (auto-skipped if Orca CLI is not installed)

### 2. Preview and run the non-destructive installer

```bash
python3 -X utf8 scripts/install.py --dry-run
python3 -X utf8 scripts/install.py
```

What `install.py` does (never overwrites existing user memory or policy files):
1. Installs the `cm` CLI shim into `~/.local/bin` (`cm` on macOS/Linux; `cm.cmd` & `cm.ps1` on Windows).
2. Initializes a starter private memory vault at `~/.huginn-muninn/memory` (customize with `--memory-root`).
3. Renders ready-to-paste Hook & MCP configs into `~/.huginn-muninn/memory/.config/rendered-harnesses/`.
4. Enables `.githooks/pre-commit` so future commits to this repo automatically run `scripts/privacy_audit.py --staged`.

### 3. Configure your local projects & personal policy

Edit these two files **inside your private memory vault** (never commit personal data to the public repo):
- `~/.huginn-muninn/memory/.config/projects.json` — Register local repo paths, aliases, and Git remotes.
- `~/.huginn-muninn/memory/.config/policy.json` — Add your private `forbidden_domains`, `forbidden_ssh_hosts`, `protected_private_dirs`, and `blocked_ports`.

### 4. Daily `cm` Commands

```bash
cm check [files...] [--typecheck] [--unslop]   # Incremental tests + 0-test static fallback -> signs receipt
cm ui /route [--before|--after]                # Dual-viewport (390x844 + 1440x900) visual capture & diff HTML
cm server [/a,/b] [--seo] [--ui /a --after]    # Reuse same-repo dev server or manage lifecycle with fast-fail probes
cm batch --cmd 'a::cmd1' --cmd 'cmd2' --fail-fast
cm unslop README.md --mode auto                # Detect AI prose cliches & excessive em-dashes
cm report [--precheck]                         # 7-day telemetry + guard friction fusion audit
cm selftest                                    # Run all 7 Huginn self-test suites
```

---

## Optional: Orca Desktop Sidebar Plugin

If you use [Orca](https://orca.so) Desktop (`>=1.4.259`), install the optional Muninn panel:

```bash
orca plugin validate adapters/orca-plugin
orca plugin test adapters/orca-plugin
orca plugin install adapters/orca-plugin
```

Features:
- **Zero-token decision console**: Record decisions atomically into `decision-*.md` + remove from `MEMORY.md` + append `journal.md` under a single exclusive file lock.
- **Two-step armed dismiss**: Dismiss completed items locally without waking an LLM curator.
- **Native Orca Chat handoff**: Clicking "Discuss with AI" or "Upgrade Repeat Lesson" opens Orca's native Chat surface (`orca agent launch --surface chat --focus`) in the matched project workspace.

---

## Cross-Platform Engineering Details

Running identically on macOS, Windows 11 (PowerShell 5.1 + Node 22), and Linux requires handling platform pitfalls explicitly in `packages/muninn/bin/platform_compat.py`:

- **Canonical paths**: `canon_path()` normalizes slashes and Windows drive casing so HMAC `cwd_tag` and prefix checks never drift.
- **File locks**: `fcntl.flock` on POSIX; 1-byte mandatory `msvcrt.locking` on Windows with holder PID stored in sidecar `.holder.json`.
- **Process trees**: `start_new_session` + `os.killpg` on POSIX; `CREATE_NEW_PROCESS_GROUP` + `taskkill /F /T` on Windows.
- **Dev server discovery**: Shared `~/.cache/huginn-servers/` registry plus `lsof`/`ps` on POSIX and `netstat`/`Get-CimInstance` on Windows (always excluding debug ports `9222/9223/9229/9230`).
- **SQLite concurrency**: Read-only MCP connection pool paired with `sqlite3.Connection.backup()` full rebuilds (never `os.replace` over an open SQLite handle on Windows).

---

## License

[MIT](./LICENSE)
