# AGENTS.md — Non-Interactive Guide for AI Coding Agents

When a developer asks **Cursor**, **Windsurf**, **Claude Code**, **OpenAI Codex**, **Google Antigravity**, **Zed**, **Aider**, or **OpenCode** to set up, use, or remove **Huginn & Muninn (`cm` v3.1.1)**, follow these exact commands.

## 1. Build or Verify the Single `cm` Binary (`0` Python · `0` MCP · `0` Daemon)

```bash
cargo build --release
# Install `target/release/cm` (`target\release\cm.exe` on Windows) onto PATH (e.g., `~/.local/bin/cm`)
cm doctor
```

## 2. Strictly Opt-In Initialization (`cm init`)

1. **Always preview first (`0` files modified)**:
   ```bash
   cm init
   ```
   Prints auto-sensed monorepo sub-projects, built-in & extended languages, and detected ADEs.
2. **Enable ONLY what the user explicitly asked for**:
   ```bash
   cm init --project-rules   # Starter `.cm/rules.toml` in repo
   cm init --git-hook        # Local `.git/hooks/pre-commit` secret/privacy check
   cm init --zed-lsp         # `.zed/settings.json` for `cm lsp`
   cm init --vscode-lsp      # `.vscode/settings.json` (`cm.lsp.path`)
   cm init --claude          # `~/.claude/settings.json` (creates `.cm.bak` backup)
   cm init --codex           # `~/.codex/hooks.json` (creates `.cm.bak` backup)
   cm init --antigravity     # `~/.gemini/config/hooks.json` (creates `.cm.bak` backup)
   ```
   See [`docs/ADE_SETUP.md`](./docs/ADE_SETUP.md) for Cursor, Windsurf, Neovim, Aider, and OpenCode.

## 3. Everyday Commands

```bash
cm brief [paths...]              # Polyglot sub-projects, exports, import-proven callers & branch handoff
cm check [files...] [--fast]     # TOML code rules + 0%-false-positive caller checks + sub-project checks
cm undo [steps|cp-id]            # Shadow-Git revert (saves live uncommitted edits onto `cm redo` stack; ~260-630 ms on Windows for 50-500 files)
cm redo                          # Restore working tree state saved before `cm undo`
cm sandbox start [name]          # Isolated worktree copy (shared node_modules/.venv/target)
cm server [/route] [--ui]        # Reuse/spawn dev server (404/500 fast-fail) + native CDP screenshots
cm ui /route [--before|--after]  # Dual-viewport (390x844 + 1440x900) PNG + <512 KB HTML diff via local Chrome/Edge CDP
cm ship -m "feat: ..."           # Verify, record `.cm/reports/*.json`, and create a local commit (NEVER runs `git push`)
cm handoff "note..."             # <20-line branch handoff note in `.git/cm/handoff.md` (untracked, clears on branch change)
cm rules list | candidates       # View active rules or pending candidates (nothing activates without `cm rules approve <id>`)
```

## 4. Clean One-Command Uninstall

```bash
cm uninstall --all
```
