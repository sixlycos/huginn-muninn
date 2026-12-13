# Harness & Orca Setup Guide (`muninn` v4.0)

`muninn` is a single native Rust executable (`0` Python, `0` Node daemon, `0` resident MCP) focused on **Claude Code**, **OpenAI Codex**, **Google Antigravity (AGY CLI)**, and **Orca**. Every integration below is **100% opt-in**, offline at runtime, and reversible in one command.

> **Read-only preview first.** Running `muninn init` with no flags modifies **0 files**. It looks for [related files and a first check](./CLI.md#first-check), then lists your project layout and available integrations. No suggested check runs during setup.
> **Legacy `cm` alias**: `cm` remains available as a transitional alias in v4.0 (printing `cm is renamed to muninn; this alias will be removed in v4.1` on stderr). Legacy `~/.cm/rules.toml` and `.cm/rules.toml` are still read without auto-migration (`muninn doctor` prints a migration hint when found).

---

## 1. Install the `muninn` Binary

```bash
git clone https://github.com/sixlycos/huginn-muninn.git
cd huginn-muninn
cargo build --release --locked

# Copy `target/release/muninn` (or `target\release\muninn.exe` on Windows) onto your PATH,
# e.g. `~/.local/bin/` or `C:\Users\<you>\.local\bin\`, then verify:
muninn doctor
```

The release workflow builds `muninn-linux-x86_64`, `muninn-macos-arm64`, `muninn-macos-x86_64`, `muninn-windows-x86_64.exe` and a Windows ZIP. Choose a [release](https://github.com/sixlycos/huginn-muninn/releases) with the features you need. Verify its checksum against `SHA256SUMS.txt`. Rename a standalone binary to `muninn` or `muninn.exe` before placing it on PATH.

On Windows, extract the ZIP and open `OPEN-ME.html`. The replay runs offline and needs no installation. Try `.\muninn.exe demo` and `.\muninn.exe guide` in PowerShell. In a checkout, `cargo run --quiet --locked --bin muninn -- demo` works without installation.

### Use with any local coding agent

Ask the agent to run `muninn guide` once when it needs the CLI. It prints this [portable skill](../skills/muninn/SKILL.md). Hosts that accept project skills can use that file directly. The guide needs no server, installer or project config. Consult [the command reference](./CLI.md) for flags and [the runner protocol](../playbooks/code-mode.md) for integration details.

---

## 2. Agent Hook Integrations

Existing hooks pick up the new features when their binary is updated. If a hook points to an absolute path, use that path. No new handler is required. Run checks at the Git root. `muninn run` sees its own exit codes. A native Codex shell event without an exit code only provides local usage evidence. Ordinary terminals outside the runner and hooks stay invisible.

Use `muninn recall --auto` to inspect learned facts or `muninn recall --html new-report.html` for a private offline snapshot. The file may include source paths. Set `MUNINN_LEARN=project` for repository-only learning or `MUNINN_LEARN=off` to disable automatic learning and retrieval in the CLI or IDE process. See [local data and sharing](../SECURITY.md).

When enabled, `muninn hook` runs synchronously on demand and exits immediately:
- **PreToolUse**: Stores a pure-Rust loose Git blob of the target file, classifies external drift since the last AI write, **denies once** with a content anchor if unmerged human/external edits are present so the agent re-reads before overwriting, warns once when a sibling Orca worktree has uncommitted edits to the same file, and checks strictly local destructive commands (never `git push`, `ssh`, or remote deploys).
- **PostToolUse / PostToolUseFailure**: Updates the per-worktree write ledger (`<git-dir>/muninn/writes.json`), checks AST rules + import-proven cross-file caller signature breaks via the incremental `postcard` index cache, verifies external lines were not silently overwritten, tracks shell command failures & repeated wall-hits (only on harnesses that emit deterministic exit codes), and adds one-line co-change reminders.
- **SessionStart / UserPromptSubmit / PreInvocation** send the workspace handoff once per session. A prompt can also receive one matching active fact if it fits the remaining 600-character budget. Manual topic keys need at least two characters. Learned hints match a task, source file or compiler code and occupy at most 120 characters. Without signals or a match, the hook adds no context.

`muninn init` skips duplicate registrations and refuses malformed or conflicting settings. Uninstall removes managed hook entries. If the remaining settings match the backup, it restores the original bytes. Otherwise it preserves subsequent edits and keeps the backup.

### Claude Code
```bash
muninn init --claude       # Backs up ~/.claude/settings.json to settings.json.muninn.bak first
muninn uninstall --claude  # Cleanly removes hook entries / restores backup
```
Reference config: [`adapters/harnesses/claude-code/settings.example.json`](../adapters/harnesses/claude-code/settings.example.json)

### OpenAI Codex
```bash
muninn init --codex        # Backs up ~/.codex/hooks.json to hooks.json.muninn.bak first
muninn uninstall --codex   # Cleanly removes hook entries / restores backup
```
Reference config: [`adapters/harnesses/codex/hooks.example.json`](../adapters/harnesses/codex/hooks.example.json)

### Google Antigravity (AGY CLI)
```bash
muninn init --antigravity       # Writes named top-level group "muninn" in ~/.gemini/config/hooks.json
muninn uninstall --antigravity  # Removes "muninn" (and legacy v3.1 "hooks" cm entries); never touches "orca-status"
```
Reference config: [`adapters/harnesses/antigravity/hooks.example.json`](../adapters/harnesses/antigravity/hooks.example.json)

> **Coexistence with Orca**: `~/.gemini/config/hooks.json` merges named top-level groups sequentially. `muninn init --antigravity` writes under `"muninn"`, leaves `"orca-status"` untouched byte-for-byte, and skips installation if another group (such as a custom `"poteto-guard"` group) already invokes `muninn`/`cm hook antigravity`.

---

## 3. Orca Read-Only Panel & Multi-Worktree Reminders

- **Read-only panel**: [`adapters/orca-plugin`](../adapters/orca-plugin) calls `muninn status --json --path <worktree>` (falling back to `cm`, see [`docs/STATUS_SCHEMA.md`](./STATUS_SCHEMA.md)) using minimal capabilities (`workspace:read`, `storage:own`, `notifications:show`).
- **Sibling worktree awareness**: Because Git worktrees share one common git directory, `PreToolUse` reads `<common-git-dir>/worktrees/*/muninn/writes.json` directly in Rust (no `git` spawn) and emits a one-line warning if another active worktree has uncommitted edits to the same file within the last 24 hours.

---

## 4. Grammar Plugin Directory (`~/.muninn/grammars`)

`muninn` ships **7 built-in Tree-sitter AST languages** (`TypeScript`, `TSX`, `JavaScript`, `Vue/Svelte/Astro <script>`, `Python`, `Go`, `Rust`). Additional languages — including `C`, `C++`, `Java`, `C#`, `Kotlin`, `Swift`, `Ruby`, `PHP`, `Zig`, etc. — are auto-detected for repository overview and `.muninn/rules.toml` pattern rules, and can use prebuilt grammars placed in `~/.muninn/grammars`:

```bash
muninn lang list           # Show 7 built-in AST languages + extended languages
muninn lang detected       # Show languages found in the current repo
muninn lang add java       # Prepare ~/.muninn/grammars/ for a local prebuilt tree-sitter-java library
```

`muninn` never downloads grammars over the network during hook execution.
