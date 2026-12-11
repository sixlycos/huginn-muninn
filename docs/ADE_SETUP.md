# Universal ADE Setup Guide (`cm` v3.1.1)

`cm` is a single native Rust executable (`0` Python, `0` Node daemon, `0` resident MCP). Every integration below is **100% opt-in**, offline at runtime, and reversible in one command.

> **Read-only preview first**: Running `cm init` with no flags modifies **0 files** on disk — it prints your auto-sensed repository layout and detected editors so you can choose only what you want.

---

## 1. Install the `cm` Binary

### Prebuilt Binary or `cargo`
```bash
# Build from source (Windows / macOS / Linux)
git clone https://github.com/sixlycos/huginn-muninn.git
cd huginn-muninn
cargo build --release

# Copy `target/release/cm` (or `target\release\cm.exe` on Windows) into a directory on your PATH,
# such as `~/.local/bin/` or `C:\Users\<you>\.local\bin\`.
cm doctor
```

---

## 2. IDE & Editor Integrations (`cm lsp`)

`cm lsp` speaks standard **LSP over STDIO**. It publishes real-time diagnostics whenever you or an AI agent saves/edits a file (catching `.cm/rules.toml` violations and **import-proven** cross-file function signature breaks) and **exits immediately** when the editor closes (`0` background ghost processes).

### Cursor / Windsurf / VS Code
1. Install or symlink the lightweight 45-line STDIO bridge in [`adapters/vscode-cm-lsp`](../adapters/vscode-cm-lsp):
   ```bash
   # Symlink or copy into your editor's extensions folder:
   # VS Code : ~/.vscode/extensions/vscode-cm-lsp
   # Cursor  : ~/.cursor/extensions/vscode-cm-lsp
   # Windsurf: ~/.windsurf/extensions/vscode-cm-lsp
   ```
2. Optional workspace setting (`.vscode/settings.json`, or run `cm init --vscode-lsp`):
   ```json
   {
     "cm.lsp.path": "cm"
   }
   ```
3. **Uninstall**: Delete the `vscode-cm-lsp` folder from your extensions directory.

### Zed
Run `cm init --zed-lsp` inside your project, or add to `.zed/settings.json`:
```json
{
  "lsp": {
    "cm-lsp": {
      "binary": {
        "path": "cm",
        "arguments": ["lsp"]
      }
    }
  }
}
```

### Neovim (`0.10+` / `0.11+` built-in LSP)
Add to your `init.lua` (no plugin required):
```lua
vim.api.nvim_create_autocmd("FileType", {
  pattern = { "typescript", "typescriptreact", "javascript", "vue", "svelte", "python", "rust", "go", "java", "c", "cpp", "cs" },
  callback = function(args)
    vim.lsp.start({
      name = "cm-lsp",
      cmd = { "cm", "lsp" },
      root_dir = vim.fs.root(args.buf, { ".git", "package.json", "Cargo.toml", "pyproject.toml", "go.mod" }),
    })
  end,
})
```

---

## 3. CLI AI Agent Hooks (Pre/Post Edit Checks + Automatic Undo Checkpoints)

When enabled, `cm hook`:
- Snapshots a Git shadow-index checkpoint before AI edits so `cm undo` / `cm redo` works cleanly without touching `git log` (measured median ~261 ms for 50 files / ~487 ms for 500 files on Windows 11; moving to per-file blobs in v4).
- Runs AST rule & import-proven caller checks right after AI edits a file (measured median ~149 ms on Windows 11 incl. process startup; `0` tokens emitted when clean).
- Blocks destructive local accidents (`rm -rf /`, `git reset --hard`, writing raw live API keys into tracked files) while **never** intercepting `git push`, `ssh`, or remote deploy workflows.

### Claude Code
```bash
cm init --claude       # Backs up ~/.claude/settings.json to settings.json.cm.bak first
# Uninstall anytime:
cm uninstall --claude
```

### OpenAI Codex
```bash
cm init --codex        # Backs up ~/.codex/hooks.json to hooks.json.cm.bak first
# Uninstall anytime:
cm uninstall --codex
```

### Google Antigravity
```bash
cm init --antigravity  # Backs up ~/.gemini/config/hooks.json to hooks.json.cm.bak first
# Uninstall anytime:
cm uninstall --antigravity
```

---

## 4. Terminal Agents (Aider / OpenCode / Any Shell Workflow)

No config file changes needed — use `cm` directly from your shell or agent test command:

```bash
# Auto-sensed monorepo brief + exported symbols + proven callers (<400 tokens)
cm brief

# Wire into Aider's automatic lint/test loop:
aider --lint-cmd "cm check --fast"

# Leave a <20-line branch handoff note when switching between Cursor and Claude Code
# (stored in `.git/cm/handoff.md` — never dirties `git status`, auto-clears on branch switch):
cm handoff "Finished Stripe webhook signature check; next wire retry queue in services/worker"

# Instant undo if an AI edit went sideways (preserves your uncommitted handwritten code on `cm redo`!):
cm undo
cm redo
```
