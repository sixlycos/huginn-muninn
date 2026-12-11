# AGENTS.md — Non-Interactive Guide for AI Coding Agents

When a developer asks **Claude Code**, **OpenAI Codex**, **Google Antigravity (AGY CLI)**, or **Orca** to set up, inspect, use, or remove **Huginn & Muninn (`cm`)**, follow these exact commands.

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
   Prints auto-sensed monorepo sub-projects, built-in & extended languages, and detected harnesses (`Claude Code`, `Codex`, `Antigravity`).
2. **Enable ONLY what the user explicitly asked for**:
   ```bash
   cm init --project-rules   # Starter `.cm/rules.toml` in repo
   cm init --claude          # `~/.claude/settings.json` (creates `.cm.bak` backup; skips if already installed)
   cm init --codex           # `~/.codex/hooks.json` (creates `.cm.bak` backup; skips if already installed)
   cm init --antigravity     # `~/.gemini/config/hooks.json` named `"muninn"` group (preserves `orca-status`; skips if already installed)
   ```
   See [`docs/ADE_SETUP.md`](./docs/ADE_SETUP.md) for harness configuration details, Orca panel integration, and `~/.cm/grammars`.

## 3. Everyday Commands

```bash
cm brief [paths...]              # Polyglot sub-projects, exports, import-proven callers & pinned note
cm status [--json] [--path <wt>] # Read-only worktree signals (external edits, failures, denials, sibling worktrees)
cm check [files...] [--fast]     # TOML code rules + import-proven caller signature checks + sub-project checks
cm undo [steps|cp-id]            # Per-file blob / shadow-Git revert (saves live uncommitted edits onto `cm redo` stack)
cm redo                          # Restore working tree state saved before `cm undo`
cm checkpoint [label]            # Explicit shadow-Git working-tree checkpoint
cm timeline                      # List recorded checkpoints and redo stack (`git log` untouched)
cm pin "<one-liner>"             # Pin <=120-char branch note at top of new-session blackbox (`--show` / `--clear`)
cm rules list | stats            # Inspect active global (`~/.cm/rules.toml`) and project (`.cm/rules.toml`) rules
cm lang list | detected | add    # Inspect 7 built-in AST languages or prepare `~/.cm/grammars` plugin dir
```

## 4. Clean One-Command Uninstall

```bash
cm uninstall --all
```
