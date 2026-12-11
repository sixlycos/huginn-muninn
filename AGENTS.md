# AGENTS.md — Installation & Operations Guide for AI Agents

When a user asks you (**OpenAI Codex**, **Claude Code**, **Google Antigravity**, or **Orca**) to install, verify, or uninstall **Huginn & Muninn**, follow these exact, non-interactive steps.

## 1. Choose Native v3 (Rust) or Pure-Python Fallback

- **If `cargo` is installed** *(recommended — builds the `<6 ms` native `rvn` / `cm` v3 binary with `1 ms` `tree-sitter` instant edit checks and `0` resident MCP overhead)*:
  ```bash
  cargo build --release
  ```
  Copy `target/release/rvn` (or `target\release\rvn.exe` on Windows) to `~/.local/bin/rvn` and `~/.local/bin/cm` (`.exe` on Windows).
- **Python interpreter rule** (for `scripts/install.py` and `cm ui` / `cm server` helpers):
  - **macOS / Linux**: `python3 -X utf8`
  - **Windows**: `python -X utf8` (avoids the Microsoft Store `python3` stub)
  - **Zero pip installs**: standard library only (`Python >= 3.10`).

## 2. Modular Installer (`both`, `huginn`, or `muninn`)

1. **Preview first (`--dry-run --json`)**:
   ```bash
   python3 -X utf8 scripts/install.py --component both --apply --dry-run --json
   ```
2. **Apply & verify (`--apply --verify --json`)**:
   ```bash
   python3 -X utf8 scripts/install.py --component both --apply --verify --json
   ```
   - Optional flags: `--only claude`, `--only codex`, `--only antigravity`, `--no-hooks`, `--register-repo /abs/path/to/repo`.

## 3. Everyday Plain Commands

```bash
cm brief [paths...]              # Tech stack, exported symbols, callers, and recent git edits
cm sandbox start [name]          # Disposable worktree copy (shared node_modules/.venv)
cm check [files...]              # Fast AST rules + affected unit/type checks
cm ship -m "feat: ..."           # Run checks, save .raven/reports/*.json, and commit touched files
rvn rules list | sync | stats    # Inspect or sync auto-learned AST code rules
rvn notes find <query>           # Search project notes from CLI (0 resident MCP needed)
```

## 4. Clean One-Command Rollback / Uninstall

```bash
rvn rollback --tag pre-raven-v3
# Or via the installer:
python3 -X utf8 scripts/install.py --uninstall --component both --json
```
