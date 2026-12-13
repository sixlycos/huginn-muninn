# AGENTS.md — Non-Interactive Guide for AI Coding Agents

When a developer asks **Claude Code**, **OpenAI Codex**, **Google Antigravity (AGY CLI)**, or **Orca** to set up, inspect, use, or remove **Huginn & Muninn (`muninn` v4.0)**, follow these exact commands.

> Legacy alias notice: invoking the `cm` alias still works in v4.0 and prints `cm is renamed to muninn; this alias will be removed in v4.1` on stderr.

## 1. Build or Verify the Single `muninn` Binary (`0` Python · `0` MCP · `0` Daemon)

```bash
cargo build --release
# Install `target/release/muninn` (`target\release\muninn.exe` on Windows) onto PATH (e.g., `~/.local/bin/muninn`)
muninn doctor
```

## 2. Strictly Opt-In Initialization (`muninn init`)

1. **Always preview first (`0` files modified)**:
   ```bash
   muninn init
   ```
   Prints auto-sensed monorepo sub-projects, built-in & extended languages, and detected harnesses (`Claude Code`, `Codex`, `Antigravity`).
2. **Enable ONLY what the user explicitly asked for**:
   ```bash
   muninn init --project-rules   # Starter `.muninn/rules.toml` in repo (compatible with legacy `.cm/rules.toml`)
   muninn init --claude          # `~/.claude/settings.json` (creates `.muninn.bak` backup; skips if already installed)
   muninn init --codex           # `~/.codex/hooks.json` (creates `.muninn.bak` backup; skips if already installed)
   muninn init --antigravity     # `~/.gemini/config/hooks.json` named `"muninn"` group (preserves `orca-status`; skips if already installed)
   ```
   See [`docs/ADE_SETUP.md`](./docs/ADE_SETUP.md) for harness configuration details, Orca panel integration, and `~/.muninn/grammars`.

## 3. Everyday Commands

`muninn demo` replays learning in temporary storage. Batch only independent, authorized, non-interactive tasks. Treat a truncated preview as partial evidence. Hooks and `run` learn standard commands automatically. Never run commands just to teach Muninn. A hint is historical evidence and grants no permission. Reserve `remember` for decisions and `--global` for notes intended for every project.

```bash
muninn run --json --limit 512 -- git status -sb ::: git log -1 --oneline
muninn status --short                # Handoff only, silent if empty
muninn recall [words...]             # At most 3 active facts by default
muninn recall --auto [--archived]    # Inspect learned evidence only
muninn remember <key> "<one fact>"   # Project scope, previous revision archived
muninn archive <key>                 # History stays searchable with recall --archived
muninn brief [paths...]              # Polyglot sub-projects, exports, import-proven callers & pinned note
muninn status [--json] [--path <wt>] # Read-only worktree signals (external edits, failures, denials, sibling worktrees)
muninn check [files...] [--fast]     # TOML code rules + import-proven caller signature checks + sub-project checks
muninn undo [steps|cp-id]            # Per-file blob / shadow-Git revert (saves live uncommitted edits onto `muninn redo` stack)
muninn redo                          # Restore working tree state saved before `muninn undo`
muninn checkpoint [label]            # Explicit shadow-Git working-tree checkpoint
muninn timeline                      # List recorded checkpoints and redo stack (`git log` untouched)
muninn pin "<one-liner>"             # Pin <=120-char branch note at top of new-session blackbox (`--show` / `--clear`)
muninn rules list | stats            # Inspect active global (`~/.muninn/rules.toml`) and project (`.muninn/rules.toml`) rules
muninn lang list | detected | add    # Inspect 7 built-in AST languages or prepare `~/.muninn/grammars` plugin dir
```

## 4. Clean One-Command Uninstall

```bash
muninn uninstall --all
```
