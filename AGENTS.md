# AGENTS.md — Deterministic Installation & Operations Guide for AI Agents

When a human asks you (**OpenAI Codex**, **Claude Code**, **Google Antigravity**, or **Orca**) to install, verify, or uninstall **Huginn & Muninn**, follow these exact, non-interactive commands.

## 1. Python Interpreter Rule (macOS / Linux vs. Windows)

- **macOS / Linux**: use `python3 -X utf8`
- **Windows (PowerShell / CMD)**: use `python -X utf8` (avoids the Microsoft Store `python3` stub)
- **Zero pip installs**: do **not** create a `venv` or run `pip install`. Both ravens use Python `>= 3.10` standard library only.

## 2. Modular One-Command Install (Pick `both`, `huginn`, or `muninn`)

Huginn and Muninn are decoupled. Install both together (default) or either raven standalone:

| User Intent | `--component` Flag | What Gets Installed |
|---|---|---|
| **Full Dual-Raven System** *(recommended)* | `--component both` | `cm` + `muninn` CLIs, both skills, SQLite FTS5 MCP, 5 Hooks, and HMAC-SHA256 commit verification handshake |
| **Huginn Only** *(execution CLI & playbooks)* | `--component huginn` | `cm` CLI + `huginn` skill only (zero hooks, zero MCP, zero memory vault) |
| **Muninn Only** *(local FTS5 memory & guard)* | `--component muninn` | `muninn` CLI + `muninn-curator` skill + SQLite FTS5 MCP + Hooks (add `--no-hooks` for MCP memory only) |

### Standard Agent Execution Sequence

1. **Preview first (`--dry-run --json`)**:
   ```bash
   python3 -X utf8 scripts/install.py --component both --apply --dry-run --json
   ```
2. **Apply & run built-in protocol self-verification (`--apply --verify --json`)**:
   ```bash
   python3 -X utf8 scripts/install.py --component both --apply --verify --json
   ```
   - Optional flags:
     - `--only claude` / `--only codex` / `--only antigravity` (defaults to auto-detecting all installed harnesses on this machine)
     - `--no-hooks` (installs Muninn FTS5 MCP memory without lifecycle hooks)
     - `--register-repo /abs/path/to/user/repo` (immediately registers a user project into Muninn memory)
3. **Inspect JSON result**:
   - Confirm `"ok": true` and `"verification": {"ran": true, "ok": true}`.
   - If `"bin_on_path": false`, use the exact shim paths in `"shims"` (or inform the user to add `"bin_dir"` to `PATH` and restart their harness session so new MCP/Hooks take effect).

## 3. On-Demand Memory Curation (No Cron Daemon Required)

Muninn's memory curator runs **on demand** whenever requested:

```bash
muninn register /path/to/repo          # register a local Git repo once
muninn status --json                   # inspect unread logs, pending decisions, repeat lessons
muninn curate --json                   # generate an on-demand curation brief & 30-min project lease
muninn curate --project <slug> --force # force an immediate curation brief even with 0 new logs
```

## 4. Clean One-Command Rollback

Every touched harness config (`~/.gemini/config/{mcp_config,hooks}.json`, `~/.claude/{settings.json}`, `~/.claude.json`, `~/.codex/{config.toml,hooks.json}`) receives a one-time `.muninn.bak` backup before first edit. To uninstall cleanly while preserving unrelated user MCP servers/hooks and the user's `memory/` vault:

```bash
python3 -X utf8 scripts/install.py --uninstall --component both --json
```
