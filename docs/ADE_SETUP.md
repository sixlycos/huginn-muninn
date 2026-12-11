# Harness & Orca Setup Guide (`cm`)

`cm` is a single native Rust executable (`0` Python, `0` Node daemon, `0` resident MCP) focused on **Claude Code**, **OpenAI Codex**, **Google Antigravity (AGY CLI)**, and **Orca**. Every integration below is **100% opt-in**, offline at runtime, and reversible in one command.

> **Read-only preview first**: Running `cm init` with no flags modifies **0 files** on disk — it prints your auto-sensed repository layout and detected harnesses so you can opt in explicitly.

---

## 1. Install the `cm` Binary

```bash
git clone https://github.com/sixlycos/huginn-muninn.git
cd huginn-muninn
cargo build --release

# Copy `target/release/cm` (or `target\release\cm.exe` on Windows) onto your PATH,
# e.g. `~/.local/bin/` or `C:\Users\<you>\.local\bin\`, then verify:
cm doctor
```

---

## 2. Agent Hook Integrations

When enabled, `cm hook` runs synchronously on demand and exits immediately:
- **PreToolUse**: Stores a pure-Rust loose Git blob of the target file, classifies external drift since the last AI write, **denies once** with a content anchor if unmerged human/external edits are present so the agent re-reads before overwriting, warns once when a sibling Orca worktree has uncommitted edits to the same file, and checks strictly local destructive commands (never `git push`, `ssh`, or remote deploys).
- **PostToolUse / PostToolUseFailure**: Updates the per-worktree write ledger (`<git-dir>/muninn/writes.json`), checks AST rules + import-proven cross-file caller signature breaks via the incremental `postcard` index cache, verifies external lines were not silently overwritten, tracks shell command failures & repeated wall-hits (only on harnesses that emit deterministic exit codes), and adds one-line co-change reminders.
- **SessionStart / UserPromptSubmit / PreInvocation**: Injects a compact `<=600`-character workspace blackbox once per new session (pinned note, external edit hunks, open failures, recent uncommitted AI edits) — emitting `{}` on a clean branch.

Duplicate installation protection: `cm init` scans existing hook entries first and skips writing if `cm` / `muninn` is already registered.

### Claude Code
```bash
cm init --claude       # Backs up ~/.claude/settings.json to settings.json.cm.bak first
cm uninstall --claude  # Cleanly removes hook entries / restores backup
```
Reference config: [`adapters/harnesses/claude-code/settings.example.json`](../adapters/harnesses/claude-code/settings.example.json)

### OpenAI Codex
```bash
cm init --codex        # Backs up ~/.codex/hooks.json to hooks.json.cm.bak first
cm uninstall --codex   # Cleanly removes hook entries / restores backup
```
Reference config: [`adapters/harnesses/codex/hooks.example.json`](../adapters/harnesses/codex/hooks.example.json)

### Google Antigravity (AGY CLI)
```bash
cm init --antigravity       # Writes named top-level group "muninn" in ~/.gemini/config/hooks.json
cm uninstall --antigravity  # Removes "muninn" (and legacy v3.1 "hooks" cm entries); never touches "orca-status"
```
Reference config: [`adapters/harnesses/antigravity/hooks.example.json`](../adapters/harnesses/antigravity/hooks.example.json)

> **Coexistence with Orca**: `~/.gemini/config/hooks.json` merges named top-level groups sequentially. `cm init --antigravity` writes under `"muninn"`, leaves `"orca-status"` untouched byte-for-byte, and skips installation if another group (such as a custom `"poteto-guard"` group) already invokes `cm hook antigravity`.

---

## 3. Orca Read-Only Panel & Multi-Worktree Reminders

- **Read-only panel**: [`adapters/orca-plugin`](../adapters/orca-plugin) calls `cm status --json --path <worktree>` (see [`docs/STATUS_SCHEMA.md`](./STATUS_SCHEMA.md)) using minimal capabilities (`workspace:read`, `storage:own`, `notifications:show`).
- **Sibling worktree awareness**: Because Git worktrees share one common git directory, `PreToolUse` reads `<common-git-dir>/worktrees/*/muninn/writes.json` directly in Rust (no `git` spawn) and emits a one-line warning if another active worktree has uncommitted edits to the same file within the last 24 hours.

---

## 4. Grammar Plugin Directory (`~/.cm/grammars`)

`cm` ships **7 built-in Tree-sitter AST languages** (`TypeScript`, `TSX`, `JavaScript`, `Vue/Svelte/Astro <script>`, `Python`, `Go`, `Rust`). Additional languages — including `C`, `C++`, `Java`, `C#`, `Kotlin`, `Swift`, `Ruby`, `PHP`, `Zig`, etc. — are auto-detected for repository overview and `.cm/rules.toml` pattern rules, and can use prebuilt grammars placed in `~/.cm/grammars`:

```bash
cm lang list           # Show 7 built-in AST languages + extended languages
cm lang detected       # Show languages found in the current repo
cm lang add java       # Prepare ~/.cm/grammars/ for a local prebuilt tree-sitter-java library
```

`cm` never downloads grammars over the network during hook execution.
