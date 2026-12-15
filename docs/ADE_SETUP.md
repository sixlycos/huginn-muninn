# Harness & Orca Setup Guide (`muninn` v0.5.0)

`muninn` runs in a terminal on its own. Install it once, then choose whether to connect Codex, Claude Code, Antigravity or Orca. At the root of a Git repository, `muninn init` previews [related files and a suggested check](./CLI.md#first-check) without writing files or running the check.

Already using 4.x? [Pause automatic tests before switching versions](#upgrading-from-4x).

---

## 1. Install the `muninn` Binary

### From source

For a new installation with stable Rust and Git, run the following in a terminal. Cargo normally installs the executable in `~/.cargo/bin`. Add that directory to your PATH if your shell can't find `muninn`.

```bash
git clone https://github.com/sixlycos/huginn-muninn.git
cd huginn-muninn
cargo install --locked --path crates/muninn-cli --bin muninn
muninn --version
muninn doctor
muninn demo
```

To build without installing, use `cargo build --release --locked`. The executables in `target/release` include the legacy `cm` alias. It prints a migration notice on stderr. `muninn doctor` reports old rules at `~/.cm/rules.toml` or `.cm/rules.toml`. It leaves those files in place.

### Prebuilt downloads

Look for **v0.5.0** on [Releases](https://github.com/sixlycos/huginn-muninn/releases). If only 4.x is listed, use the source instructions above for this version. Download the file for your system and `SHA256SUMS.txt` from the same release. Compare the hash printed by the command below with the entry for that filename. Stop if they differ.

| Platform | Check the download |
| --- | --- |
| macOS, Apple silicon | `shasum -a 256 muninn-macos-arm64` |
| macOS, Intel | `shasum -a 256 muninn-macos-x86_64` |
| Linux, x86-64 | `sha256sum muninn-linux-x86_64` |
| Windows, x64 (PowerShell) | `Get-FileHash .\muninn-windows-x86_64.zip -Algorithm SHA256` |

On macOS or Linux, rename the verified file to `muninn`, run `chmod +x muninn` and try `./muninn --version` before putting it on PATH. For the standalone Windows executable, use the same PowerShell check with the `.exe` filename and rename it to `muninn.exe`.

On Windows, extract the ZIP and open `OPEN-ME.html`. The replay runs offline and needs no installation. Try `.\muninn.exe demo` and `.\muninn.exe guide` in PowerShell. In a checkout, `cargo run --quiet --locked --bin muninn -- demo` works without installation.

### Upgrading from 4.x

0.5.0 resets version numbering. A numeric version comparison can still prefer 4.0.0. Choose the exact build and check `muninn --version` after installation. Keep a copy of the previous binary or use the [4.0.0 release](https://github.com/sixlycos/huginn-muninn/releases/tag/v4.0.0).

1. Pause edits and new automatic triggers in each host with `MUNINN_AUTO=off`. Existing workers keep their environment. Wait for queued and running tests to finish and workers to exit before replacing the executable used by hooks.
2. Replace the binary at its existing path, then check `muninn --version`, `muninn doctor` and `muninn auto status` in each worktree. Leave personal helpers and hooks in place.
3. Use `muninn auto list` to review candidates. In a trusted worktree, `muninn auto try SOURCE` runs once. A passing trial can be followed by `muninn auto enable SOURCE` only with explicit approval. Resume triggers only for approved work. Manual tests remain available.
4. To roll back, pause and drain again. Restore the saved binary, check its version and inspect its old grants before resuming. Old automatic grants and old failure text can become visible again. Neither version synchronizes new records back to the other.

New failure records and automatic approvals use [separate local stores](../SECURITY.md). Legacy files stay in place. Handwritten facts, project rules and independently verified repair facts remain usable. Unfinished checks are not carried across the switch.

### Use with any local coding agent

Ask the agent to run `muninn guide` once when it needs the CLI. It prints this [portable skill](../skills/muninn/SKILL.md). Hosts that accept project skills can use that file directly. The guide needs no server, installer or project config. Consult [the command reference](./CLI.md) for flags and [the runner protocol](../playbooks/code-mode.md) for integration details.

---

## 2. Agent Hook Integrations

Run checks at the Git root. `muninn run` sees its own exit codes. A native Codex shell event without an exit code only provides local usage evidence. Ordinary terminals outside the runner and hooks stay invisible. Updating a binary keeps the existing selection of handlers. The Codex project workflow requires a separate opt-in.

Use `muninn recall --auto` to inspect learned facts or `muninn recall --html new-report.html` for a private offline snapshot. The file may include source paths. Set `MUNINN_LEARN=project` for repository-only learning or `MUNINN_LEARN=off` to disable automatic learning and retrieval in the CLI or IDE process. See [local data and sharing](../SECURITY.md).

When enabled, `muninn hook` runs synchronously on demand and exits immediately:
- **PreToolUse**: Stores a pure-Rust loose Git blob of the target file, classifies external drift since the last AI write, **denies once** with a content anchor if unmerged human/external edits are present so the agent re-reads before overwriting, warns once when a sibling Orca worktree has uncommitted edits to the same file, and checks strictly local destructive commands (never `git push`, `ssh`, or remote deploys).
- **PostToolUse / PostToolUseFailure**: Updates the per-worktree write ledger (`<git-dir>/muninn/writes.json`), checks AST rules, declarative `.muninn/contracts.toml` obligations, shared worktree counterfactual antibodies, and import-proven cross-file caller signature breaks via the incremental `postcard` index cache, verifies external lines were not silently overwritten, tracks shell command failures & repeated wall-hits (only on harnesses that emit deterministic exit codes), and adds one-line co-change reminders.
- **SessionStart / UserPromptSubmit / PreInvocation** send the workspace handoff once per session. A prompt can also receive one matching active fact if it fits the remaining 600-character budget. Manual topic keys need at least two characters. Learned hints match a task, source file or compiler code and occupy at most 120 characters. Without signals or a match, the hook adds no context.

`muninn init` skips duplicate registrations and refuses malformed or conflicting settings. Uninstall removes managed hook entries. If the remaining settings match the backup, it restores the original bytes. Otherwise it preserves subsequent edits and keeps the backup.

### Claude Code
```bash
muninn init --claude       # Backs up ~/.claude/settings.json to settings.json.muninn.bak first
muninn uninstall --claude  # Cleanly removes hook entries / restores backup
```
Reference config: [`adapters/harnesses/claude-code/settings.example.json`](../adapters/harnesses/claude-code/settings.example.json)

### OpenAI Codex

#### Project checks and receipts

Use an installed binary in a stable location. In the Git root, preview the suggestions and register only this worktree.

```sh
muninn init
muninn init --codex-workflow
```

Review the project handlers in Codex `/hooks` before enabling them. Check that the absolute path points to your own executable. The installer leaves Codex trust decisions, global settings and test grants alone. Keep `.codex/hooks.json` and its backup private if they contain local paths. If you have full recording handlers enabled for this worktree, turn off overlapping handlers before using the project workflow.

| Event | What the project handler does |
| --- | --- |
| `PreToolUse` · `^Bash$` | Checks local safety first. For a single supported test, check, lint, typecheck or format check matching the project, it returns a replacement command using Huginn. Codex runs it once with the original arguments. Successful output stays hidden. One [verification gap](CLI.md#what-the-assertion-checks) can still surface when a related assertion misses a changed field or input. Failure and inconclusive results retain diagnostics. A current failed or paused auto test can add one short hint per session |
| `PostToolUse` · `^apply_patch$` | After a successful local patch, checks for missed partners, regressions or locale differences and queues only changed, approved Cargo tests. No undo snapshots, file history or caller scan |
| `Stop` | Sends a [turn receipt](./CLI.md#codex-turn-receipt) to the host as `systemMessage`. Pending checks stay pending in this snapshot. Use `muninn receipt` when the client hides hook messages |

A successful local edit can return one nonblocking [review hint](./CLI.md#previewing-checks-and-reviewing-locale-changes) as additional context. It never changes a file, approves a test or blocks completion. Declared pairs take precedence over inferred differences. The workflow keeps bounded hashes of previously delivered topics and events in private receipt state. Shell scripts do not emit patch events. If the next steps include a standalone `git diff --check` or `git diff --check HEAD`, the Bash pre-hook can flag a regression or remaining locale mismatch without changing the command.

The project workflow wraps checks from the main agent. A pre-hook can point out the scope of an unwrapped check without granting permission or changing its arguments. The command filter checks the [literal list](../crates/muninn-cli/src/memory/recipe.rs) and named [Cargo test targets](../crates/muninn-cli/src/memory/target.rs). Builds, extra flags outside these lists, shell pipelines, redirections, environment assignments, command chains and explicit `muninn run` calls pass through unchanged. The runner uses the executable on PATH with closed stdin. Use plain executable names at the Git root. Shell functions, aliases and interactive scripts need an explicit command outside this workflow.

For automatic tests, run `muninn auto list`. Review the evidence, run `muninn auto try SOURCE`, then use `muninn auto enable SOURCE` only after a passing trial in a trusted worktree. The hook never performs a trial or grants permission. `muninn auto revoke SOURCE` removes the grant. `MUNINN_AUTO=off` suspends new triggers. `MUNINN_CODEX=off` also suspends automatic command wrapping and turn messages, leaving shell safety checks in place.

```sh
muninn receipt
muninn auto status
muninn uninstall --codex-workflow
```

Tested with Codex CLI/app-server 0.177.4 on Windows PowerShell. The host must support [Codex hooks](https://developers.openai.com/codex/hooks/), `updatedInput`, turn identifiers and a successful patch response. App-server exposes the message in `hook/completed`. Rendering depends on the client. The CLI receipt requires a writable private Muninn home.

#### Full user-level recording

Choose this separately for undo, caller checks and handoffs. Full recording writes Git objects for eligible edits. The project workflow above does not require it.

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

The binary includes Tree-sitter support for TypeScript, TSX, JavaScript, Python, Go, Rust, Astro frontmatter (`---`) and the executable `<script>` sections of Vue, Svelte and Astro files. Muninn also recognizes languages such as C++, Java and Swift in repository overviews and pattern rules. You can place prebuilt grammars for additional languages in `~/.muninn/grammars`.

```bash
muninn lang list           # Show 7 built-in AST languages + extended languages
muninn lang detected       # Show languages found in the current repo
muninn lang add java       # Prepare ~/.muninn/grammars/ for a local prebuilt tree-sitter-java library
```

`muninn` never downloads grammars over the network during hook execution.
