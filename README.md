<div align="center">

<img src="./assets/logo.png" alt="Huginn & Muninn Logo" width="108" height="108" />

# Huginn & Muninn

**Cryptographic verification gates, deterministic execution (`cm`), and local FTS5 memory for AI coding agents.**

Native on macOS, Windows 11, and Linux. Zero third-party Python dependencies.

[![CI](https://github.com/sixlycos/huginn-muninn/actions/workflows/ci.yml/badge.svg)](https://github.com/sixlycos/huginn-muninn/actions/workflows/ci.yml)
[![Python 3.10+](https://img.shields.io/badge/Python-3.10%2B%20(stdlib%20only)-3776AB?style=flat-square&logo=python&logoColor=white)](./pyproject.toml)
[![Platforms](https://img.shields.io/badge/OS-macOS%20%7C%20Windows%2011%20%7C%20Linux-0F172A?style=flat-square)](./ARCHITECTURE.md#4-dual-os-compatibility-matrix-platform_compatpy)
[![Guard Latency](https://img.shields.io/badge/Guard%20Latency-%3C15ms-D97706?style=flat-square)](./SECURITY.md)
[![Memory MCP](https://img.shields.io/badge/FTS5%20MCP-%3C22MB%20RSS%20%7C%20p50%20%3C5ms-1E293B?style=flat-square)](./ARCHITECTURE.md#3-muninn-memory-vault--guard)
[![License: MIT](https://img.shields.io/badge/License-MIT-16A34A?style=flat-square)](./LICENSE)

[English](./README.md) · [简体中文](./README.zh-CN.md) · [Architecture](./ARCHITECTURE.md) · [Security](./SECURITY.md) · [Contributing](./CONTRIBUTING.md) · [Design Rationale](./docs/DESIGN_RATIONALE.md)

<br />

<img src="./assets/hero.webp" alt="Huginn & Muninn Architecture Banner" width="840" />

</div>

---

## The Problem: Prompts Are Advisory, Code Is Law

Most AI coding setups put safety boundaries and engineering discipline into Markdown system prompts, hoping the model remembers to run tests, avoid destructive commands, or recall last week's bug.

**Huginn & Muninn** moves those trust boundaries from prompts down into deterministic Python code:

- **Huginn (`cm` v3.2)**: A zero-config execution CLI (`check`, `ui`, `server`, `batch`, `http`, `unslop`, `doctor`, `report`, `selftest`) plus 8 on-demand micro-playbooks. After real incremental tests or static checks pass, it signs an **HMAC-SHA256 verification receipt** into a `0700` vault. Verified by **7 self-test suites (34 assertions)**.
- **Muninn (`v7.3.0`)**: A local persistent memory engine (SQLite FTS5 v5 with `contentless_delete`, `WAL`, `zlib` previews, CJK bigrams, and bilingual synonyms; `<22MB` RSS, `p50 <5ms`, 7 STDIO MCP tools) paired with a **`<15ms` PreToolUse / PostToolUse / Stop guard**. It tracks real disk `SHA-256` hashes of edited files, invalidates green receipts the instant a single byte changes, and blocks `git commit` (including `--no-verify` and `--amend`) until verification matches the exact bytes on disk. Verified by **22 test & red-team suites (25 tests)**.

```text
          AI Coding Agent (Antigravity / Claude Code / Codex / Orca)
              |                                               |
     [Tool Calls & Hooks]                             [7 STDIO MCP Tools]
              v                                               v
  +---------------------------+                   +---------------------------+
  |   Muninn Guard (<15ms)    |                   |   Muninn Vault (FTS5 v5)  |
  | - 3-layer shell AST check |                   | - MEMORY.md (<=200 lines) |
  | - PowerShell -enc decode  |                   | - Flat cards & 14d logs   |
  | - 3-tier Bot sandboxes    |                   | - modules/*.md L1/L2 guard|
  | - SHA-256 commit gate     |                   | - local policy.json       |
  +-------------+-------------+                   +-------------+-------------+
                ^                                               ^
                | Verifies HMAC-SHA256 + disk SHA-256           |
         +------+-----------------------------------------------+------+
         |          ~/.cache/muninn-receipts/ (0700, .key 0600)        |
         +------------------------------^------------------------------+
                                        | Signs verified receipt
                           +------------+------------+
                           |     Huginn (`cm`)       |
                           | check | ui | server     |
                           | batch | http | unslop   |
                           +-------------------------+
```

---

## Why Huginn & Muninn?

| Engineering Challenge | Prompt-Only Markdown Rules | Traditional Husky / Heavy Docker RAG | Huginn & Muninn |
|---|---|---|---|
| **Silent edit after tests pass** | Relies on model honesty | Husky runs slow full-repo hooks on every commit | `PostToolUse` hashes real disk bytes (`SHA-256`); changing 1 byte voids the receipt and `PreToolUse` blocks `git commit` |
| **0-test false green** | Agent reports exit code `0` as passing | Rarely inspected | Rejects `Ran 0 tests` / `0 passed` / zero diff; falls back to static checks (`tsc`, `py_compile`, `node --check`, `go vet`) |
| **Nested shell & bypass tricks** | Missed by regex or prose rules | Not covered | Cross-shell 3-layer AST unpacker (bash/zsh/PowerShell `-enc`/cmd), blocks `--no-verify` & `--amend`, fail-closed on unclosed quotes |
| **Cross-session memory** | Lost after context compaction | Docker + vector DB + heavy RAM | Local SQLite FTS5 v5 (`<22MB` RSS, `p50 <5ms`), `modules/*.md` L1 read hints and L2 `blind_edit_guard` |
| **UI visual regressions** | Model guesses CSS layout in text | Separate Playwright CI setup | `cm ui` captures `390x844` + `1440x900` dual viewports into `<512KB` pure HTML+CSS diffs with isolated `--before` staging |
| **Idle automation token burn** | Cron wakes an LLM every cycle | N/A | `--precheck` exits `1` silently (`0` tokens) when no project has unread logs or audit triggers |

---

## 2-Minute Quick Start

### 1. Clone and see all tests pass first

```bash
git clone https://github.com/sixlycos/huginn-muninn.git
cd huginn-muninn
python3 -X utf8 scripts/run_all_tests.py
```

On Windows PowerShell:

```powershell
python -X utf8 scripts/run_all_tests.py
```

Expected output:
- **Privacy Audit**: `PASS` (`0 leaks`)
- **Muninn**: `22/22 suites passed (25 tests, 0 failures)`
- **Huginn**: `7/7 suites passed (34 assertions, 0 failures)`
- **Orca Plugin**: `validate` / `check` / `test` `4/4 passed` (auto-skipped if `orca` CLI is not installed)

### 2. Preview, install, and run diagnostics

```bash
python3 -X utf8 scripts/install.py --dry-run
python3 -X utf8 scripts/install.py
python3 -X utf8 scripts/install.py --doctor
```

The installer is non-destructive and never overwrites existing user memory or policy files:
1. Installs the `cm` shim into `~/.local/bin` (`cm` on macOS/Linux; `cm.cmd` + `cm.ps1` on Windows).
2. Bootstraps a clean local memory vault at `~/.huginn-muninn/memory` (override with `--memory-root`).
3. Renders ready-to-paste Hook & MCP configs into `~/.huginn-muninn/memory/.config/rendered-harnesses/`.
4. Enables `.githooks/pre-commit` so commits to this repo automatically run `scripts/privacy_audit.py --staged`.

### 3. Configure local projects and private redlines

Keep all machine-specific paths and private rules strictly inside your local vault (never in public Git):
- `~/.huginn-muninn/memory/.config/projects.json`: register local repo paths, aliases, and Git remotes.
- `~/.huginn-muninn/memory/.config/policy.json`: define your private `forbidden_domains`, `forbidden_ssh_hosts`, `protected_private_dirs`, and `blocked_ports`.

### 4. Daily `cm` Commands

| Command | Purpose |
|---|---|
| `cm check [files...] [--typecheck] [--unslop]` | 5-step incremental test discovery (with 0-test static fallback) and HMAC receipt signing |
| `cm ui /route [--before\|--after]` | Dual-viewport (`390x844` + `1440x900`) visual capture and `<512KB` HTML+CSS comparison page |
| `cm server [/a,/b] [--seo] [--ui /a --after]` | `<60ms` same-repo dev server reuse or managed startup with fast-fail 4xx/5xx probes |
| `cm batch --cmd 'a::cmd1' --cmd 'cmd2' --fail-fast` | Concurrent execution; kills slow sibling process trees in `<0.2s` on first failure |
| `cm http https://... [--seo]` | Fast HTTP / redirect / SEO probe with built-in security redlines |
| `cm unslop README.md --mode auto` | Bilingual anti-slop prose and em-dash density checker |
| `cm doctor` | Environment, Python, SQLite FTS5, and vault health check |
| `cm report [--precheck]` | 7-day telemetry and guard friction fusion report |
| `cm selftest` | Run all 7 Huginn self-test suites (34 assertions) |

---

## Core vs. Optional Adapters

The pure Python core is decoupled from optional desktop UI so Claude Code, Codex, and Antigravity users can adopt the full engine without installing Orca:

| Layer | Path | Requirements | What You Get |
|---|---|---|---|
| **Huginn Core** | `packages/huginn/` | Python 3.10+ (stdlib only) | `cm` v3.2 CLI + 8 micro-playbooks + zero-path telemetry + 7 self-test suites |
| **Muninn Core** | `packages/muninn/` | Python 3.10+ (built-in SQLite FTS5) | Memory vault, 7-tool STDIO MCP server, `<15ms` hooks, 3-tier sandboxes, 22 test suites |
| **Harness Configs** | `adapters/harnesses/` | Antigravity, Claude Code, or Codex | Ready-to-merge Hook and MCP configuration templates |
| **Orca Sidebar Plugin** *(Optional)* | `adapters/orca-plugin/` | Orca Desktop `>=1.4.259` | `local.muninn-panel` v7.3.0: zero-token decision console, 2-step dismiss, native `--surface chat` handoff (`4/4` tests) |

Optional Orca Desktop plugin installation:

```bash
orca plugin validate adapters/orca-plugin
orca plugin test adapters/orca-plugin
orca plugin install adapters/orca-plugin
```

---

## Cross-Platform Parity & Deep-Dive Docs

All OS primitives live in `packages/muninn/bin/platform_compat.py` and are tested in CI across `ubuntu-latest`, `macos-latest`, and `windows-latest`:
- Canonical path normalization (`canon_path`) so HMAC `cwd_tag` hashes stay identical across slash and drive-casing variants.
- Exclusive file locks (`fcntl.flock` on POSIX; 1-byte `msvcrt.locking` + sidecar `.holder.json` on Windows).
- Process-tree termination (`os.killpg` on POSIX; `CREATE_NEW_PROCESS_GROUP` + `taskkill /F /T` on Windows).
- Safe SQLite index rebuilds via `sqlite3.Connection.backup()` (never overwriting an open handle on Windows).

Further reading:
- **[Architecture Reference](./ARCHITECTURE.md)**: receipt payload schema, cross-subdir isolation, 3-tier lock hierarchy, 9 curator invariants, and the full dual-OS compatibility matrix.
- **[Security & Privacy Model](./SECURITY.md)**: `policy.json` separation, universal redlines, 3-stage secret redaction, and pre-commit privacy scanning.
- **[Contributing Guide](./CONTRIBUTING.md)**: zero-dependency rule, dual-OS testing, and regression-first PR workflow.
- **[Visual & Narrative Design Rationale](./docs/DESIGN_RATIONALE.md)**: audience framing, brand emblem design decisions, README conversion flow, and release metadata.

---

## License

[MIT](./LICENSE)
