<div align="center">

<img src="./assets/logo.png" alt="Huginn & Muninn Logo" width="96" height="96" />

# Huginn & Muninn

**Stop trusting system prompts to keep AI coding agents honest. Enforce verified commits, `1.1 ms` local FTS5 memory, and fast-fail execution in deterministic code.**

**`0` pip deps** · **`0.71 ms` guard** · **`1.11 ms` FTS5 search (`400x` faster)** · **`-98.4%` brief tokens** · **`0.35 s` broken-server stop** · **`0` idle cron tokens**

[![CI](https://github.com/sixlycos/huginn-muninn/actions/workflows/ci.yml/badge.svg)](https://github.com/sixlycos/huginn-muninn/actions/workflows/ci.yml)
[![Python 3.10+](https://img.shields.io/badge/Python-3.10%2B%20(stdlib%20only)-3776AB?style=flat-square&logo=python&logoColor=white)](./pyproject.toml)
[![Platforms](https://img.shields.io/badge/OS-macOS%20%7C%20Windows%2011%20%7C%20Linux-0F172A?style=flat-square)](./ARCHITECTURE.md#4-dual-os-compatibility-matrix-platform_compatpy)
[![Tests](https://img.shields.io/badge/Tests-29%20suites%20%7C%2063%20checks-16A34A?style=flat-square)](./scripts/run_all_tests.py)
[![License: MIT](https://img.shields.io/badge/License-MIT-059669?style=flat-square)](./LICENSE)

[English](./README.md) · [简体中文](./README.zh-CN.md) · [Benchmarks](#measured-benchmarks--token-savings) · [Agent-First Install](#modular--agent-first-install-codex--claude-code--antigravity) · [Security & Opt-Outs](#security-boundaries-opt-outs--when-not-to-use-this) · [AGENTS.md](./AGENTS.md) · [Architecture](./ARCHITECTURE.md)

<br />

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="./assets/benchmarks-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="./assets/benchmarks-light.svg" />
  <img alt="Huginn and Muninn Measured Benchmarks" src="./assets/benchmarks-light.svg" width="860" />
</picture>

<sub>Reproduce every metric locally in ~3 seconds: <code>python3 -X utf8 scripts/benchmark.py</code> (Windows: <code>python -X utf8 scripts/benchmark.py</code>)</sub>

</div>

---

## Why Prompts Fail (and How Two Ravens Fix It in Code)

**Huginn (`cm` v3.2)** is a zero-config execution CLI (`check`, `ui`, `server`, `batch`, `http`, `unslop`) that signs an **HMAC-SHA256 verification receipt** only after real tests or static checks pass. **Muninn (`v7.3.0`)** is a local SQLite FTS5 v5 memory engine (`<22 MB` RSS, 7 STDIO MCP tools) paired with a `<15 ms` hook guard for **Claude Code**, **OpenAI Codex**, **Antigravity**, and **Orca**.

- **Post-test silent edits**:
  - ❌ *Without*: Agent runs `pytest`, passes, tweaks one line in `webhook.ts`, and runs `git commit --no-verify` or `git commit -am`.
  - ✅ *With*: `PostToolUse` hashes real disk bytes (`SHA-256`). Changing 1 byte voids the receipt; `PreToolUse` blocks unverified commits, `--no-verify`, `--amend`, and unstaged `-am` edits.
- **60-90s broken dev-server hangs**:
  - ❌ *Without*: Dev server boots into a `500` compile crash or `404` route; stock agents poll blindly for 90s and leave orphan Node trees holding the port.
  - ✅ *With*: `cm server` reuses same-repo servers in `<60 ms`, aborts on repeated `404` (`0.35 s`) or `500` (`0.77 s`), and kills full process trees on exit.
- **Context bloat vs. 1.5 GB Docker RAG**:
  - ❌ *Without*: Dumping `MEMORY.md` burns `6,500+` tokens every turn; external memory plugins require Docker, vector DBs, and paid embedding keys.
  - ✅ *With*: Built-in SQLite FTS5 v5 (`contentless_delete` + `WAL` + `zlib` + CJK bigrams) indexes 120 cards in `180 KB`, cuts brief tokens by **`-98.4%`**, and searches in **`1.11 ms p50`**.
- **Shell wrappers, SSRF redirects & Windows CJK mojibake**:
  - ❌ *Without*: Regex hooks miss `powershell -enc <UTF16-B64>`, `env FOO=1 bash -c ...`, or `302` redirects to `127.0.0.1` / `169.254.169.254`; non-UTF-8 Windows tools output ``.
  - ✅ *With*: 3-layer cross-shell AST unpacker (`5.19 ms p50`), cloud IMDS + cross-origin loopback SSRF guard, and lossless UTF-8 -> GB18030/CP932/CP1252 subprocess decoding.

> **Dogfooded on Day 1**: During its own v2.0 buildout, Huginn & Muninn caught **14 real bugs and bypasses** before release (7 shell/`-enc`/`git commit -am` escapes, 3 MCP `../` path traversals, 2 POSIX/macOS port-binding CI bugs, 1 untracked-subdir miss, and 1 Markdown table false positive).

---

## Measured Benchmarks & Token Savings

Measured via [`scripts/benchmark.py`](./scripts/benchmark.py) on 120 bilingual architecture cards (`Python 3.14`, stdlib only):

| Dimension | Stock Agent / Heavy RAG Baseline | Huginn & Muninn (Measured) | Gain |
|---|---|---|---|
| **Extra runtime dependencies** | `500 MB - 2 GB+` (Docker + vector DB + pip) | **`0` pip packages** (`180 KB` SQLite FTS5 index) | **Zero install bloat** |
| **Hybrid memory search (`p50` / `p95`)** | `200 - 800 ms` remote embedding + vector RPC | **`1.11 ms` p50** / `1.19 ms` p95 (`$0` API cost) | **`180x - 700x` faster** |
| **PreToolUse guard (`p50`)** | No check, or slow LLM-as-judge hook | **`0.71 ms`** read-only / **`5.19 ms`** 3-layer AST + `-enc` | **Imperceptible (`<15 ms`)** |
| **Broken dev server stop (`404` / `500`)** | `60,000 - 90,000 ms` blind retry timeout | **`354 ms`** (`404`) / **`769 ms`** (`500`) | **`80x - 250x` faster** |
| **Project brief injection (120 cards)** | `26,168 B` (~6,540 tokens) raw index dump | **`427 B`** (~110 tokens) via `memory_get_brief` | **`-98.4%` context tokens** |
| **CLI discovery & test output** | `~2,800 B` `--help` + full green test banners | **`77 B`** `cm --help` JSON + banner stripping (`4 KB` cap) | **`-40% to -97%` output** |
| **6-hour scheduled idle curation** | `~1.8M tokens/month` waking an LLM on empty diffs | **`14.8 ms`** local hash check -> `exit 1` (**`0` tokens**) | **`100%` idle burn cut** |

---

## Modular & Agent-First Install (Codex · Claude Code · Antigravity)

Huginn and Muninn are **100% decoupled**. Install both together for the HMAC-SHA256 commit handshake, or install either raven standalone (`--component both | huginn | muninn`). Every harness config receives a `.muninn.bak` backup before first edit, and `--verify --json` performs live STDIO MCP JSON-RPC + 3-harness Hook contract self-checks.

**Option A · Paste directly into OpenAI Codex, Claude Code, or Antigravity** (auto-guided by [`AGENTS.md`](./AGENTS.md)):

```text
Clone https://github.com/sixlycos/huginn-muninn.git and follow AGENTS.md to install `--component both`
(or `huginn` / `muninn` only) using `--apply --verify --json`, then register my current repo with `muninn register`.
```

**Option B · Deterministic terminal one-liners (`python3` on macOS/Linux · `python` on Windows):**

```bash
git clone https://github.com/sixlycos/huginn-muninn.git && cd huginn-muninn

# 1. Full Dual-Raven suite (cm + muninn CLIs, FTS5 MCP, 5 Hooks, HMAC commit gate)
python3 -X utf8 scripts/install.py --component both --apply --verify --json

# 2. Or Huginn ONLY (standalone `cm` CLI + 8 playbooks; zero hooks, zero MCP, zero memory vault)
python3 -X utf8 scripts/install.py --component huginn --apply --verify --json

# 3. Or Muninn ONLY (local SQLite FTS5 memory MCP + on-demand `muninn curate` + optional guard)
python3 -X utf8 scripts/install.py --component muninn --apply --verify --json
```

- **Target specific harnesses**: add `--only claude`, `--only codex`, or `--only antigravity` (wires authentic Antigravity named-bundle `hooks.json`, Codex `config.toml` + `hooks.json`, and Claude `.claude.json` + `settings.json`). Add `--no-hooks` for MCP memory without hooks.
- **Reversible per-component uninstall**: `python3 -X utf8 scripts/install.py --uninstall --component both` (or `huginn` / `muninn`) cleanly strips only selected entries while preserving all unrelated MCP servers/hooks and your `~/.huginn-muninn/memory` vault.

---

## Daily `cm` & `muninn` CLIs (On-Demand Curation, Zero Cron Needed)

| Command / Layer | What It Does |
|---|---|
| `cm check [files...] [--typecheck] [--unslop]` | 5-step incremental & monorepo test discovery (0-test static fallback: `tsc`, `py_compile`, `node --check`, `go vet`) + HMAC receipt |
| `cm ui /route [--before\|--after]` | Dual-viewport (`390x844` + `1440x900`) visual verification into `<512 KB` pure HTML+CSS diffs with isolated `--before` staging |
| `cm server [/a,/b] [--seo] [--ui /a --after]` | `<60 ms` same-repo server reuse or managed startup with fast-fail `4xx`/`5xx` probes and clean tree teardown |
| `cm batch --cmd 'a::cmd1' --cmd 'cmd2' --fail-fast` | Concurrent batch runner; aborts sibling process trees in `<0.2 s` on first failure (`150 ms` orphan pipe cutoff) |
| `muninn register [repo_path]` | Register a local Git repo into Muninn's SQLite FTS5 vault (`git commit` auto-logs 0-token breadcrumbs into `journal.md`) |
| `muninn curate [--project <slug>] [--force] [--run]` | **On-demand memory curation** (no background cron required): issues a 30-min single-project lease & verifies all 9 curator invariants |
| `muninn status [--json]` / `muninn search <query>` | Instant vault health snapshot and terminal `1.1 ms` hybrid CJK/English FTS5 search |
| **Muninn 7 STDIO MCP Tools** | `memory_search`, `memory_get_brief`, `memory_pending_decisions`, `memory_record_card`, `memory_update_lesson`, `memory_mark_done`, `memory_impact_check` |
| **Orca Desktop Sidebar** *(Optional)* | `orca plugin install adapters/orca-plugin` (`local.muninn-panel` v7.3.0: zero-token decision console & `--surface chat` handoff) |

---

## Security Boundaries, Opt-Outs & When NOT to Use This

- **Not a kernel or VM sandbox**: Muninn Guard is an application-layer deterministic policy gate and cryptographic commit verifier. Do **not** rely on it to contain actively malicious third-party binaries; use containers or VMs for untrusted code execution.
- **100% local private policy**: Register machine-specific repos in `~/.huginn-muninn/memory/.config/projects.json` and private redlines (`forbidden_domains`, `forbidden_ssh_hosts`, `protected_private_dirs`, `blocked_ports`) in `policy.json`. Zero telemetry leaves your machine.
- **Clean escape hatches**:
  - `--no-hooks`: adopt `cm` and FTS5 MCP memory without `PreToolUse` / `Stop` enforcement.
  - `HUGINN_FALLBACK_ENCODING=none`: disable CJK/codepage fallback and enforce strict UTF-8 subprocess output.
  - `MUNINN_DISABLE_STOP_BG=1`: disable background index sync on session `Stop`.
- **When NOT to use this**: Throwaway single-file scripts that never touch `git commit`, or browser-only cloud sandboxes without local Python `>= 3.10`.

Deep-dive docs: **[Architecture](./ARCHITECTURE.md)** · **[Security & Privacy](./SECURITY.md)** · **[Contributing](./CONTRIBUTING.md)** · **[Design Rationale](./docs/DESIGN_RATIONALE.md)** · **[MIT License](./LICENSE)**
