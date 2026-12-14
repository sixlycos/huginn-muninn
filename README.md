# Huginn & Muninn

[简体中文](./README.zh-CN.md)

**More commands. One turn!**\
**Less waiting. Fewer tokens.**

The local `muninn` CLI lets coding agents like Codex batch up to 16 commands in one tool call, in parallel by default.

What changed? Get status, unstaged changes, staged changes, and the latest commit in one call.

```sh
muninn run -- git status -sb ::: git diff --stat ::: git diff --cached --stat ::: git log -1 --oneline
```

| 4 Git queries | Sequential | One call |
| --- | ---: | ---: |
| Elapsed time | 134.8 ms | **72.4 ms** (46% less) |
| Output tokens | 5,837 | **369** (93.7% fewer) |

Windows x64 median of 11 warm runs on four other fixed Git queries. Command output only, not a billing claim. `--limit 256` can omit the middle. [Benchmarks](./docs/BENCHMARKS.md#release-benchmarks) · [Raw data](./docs/benchmarks/windows-v4.json)

## Ask your agent to batch your commands

Paste this into your coding agent with nothing installed.

```text
https://github.com/sixlycos/huginn-muninn

Follow the Batch preview guide in AGENTS.md there.
Inspect this project read-only and draft a ready-to-review command to
show what changed in my repo in one muninn run call.
Explain what it runs, or say so if nothing independent fits.
Do not install anything, write files, or run the proposed command.
```

## How Huginn & Muninn work

`muninn` is a native Rust CLI with two parts. **Huginn** powers `muninn run`, an explicit batch runner for non-interactive commands. Separate independent commands with `:::` for up to 16 per batch across 4 workers by default, with results returned in input order and no hook required. Hooks do not automatically combine separate agent tool calls, so the agent supplies the batch.

For checks like tests, linters, or builds, `--focus` is a separate diagnostic mode that trims passing logs and keeps failure output. Never use it for data reads. In a separate 11-run sample of 250 passing Rust tests, `--focus` cut command output from 2,139 to 11 tokens (99.5% fewer) while runtime moved from 112.9 ms to 124.1 ms (+11.2 ms).

<p>
  <picture>
    <source media="(max-width: 600px)" srcset="./assets/replay-compact.svg" />
    <img src="./assets/replay.svg" alt="Two verified E0308 fixes in repo A give repo B one global hint x.to_owned()" />
  </picture>
</p>

**Muninn** remembers verified commands and compiler fixes locally. After two verified `E0308` (`&str -> String`) fixes in repo **A**, compatible repo **B** gets one short clue (`x.to_owned()`). Different types stay silent.

- **Multi-step flows and local recall.** Gate dependent steps with `--flow --focus` and `:then:`. It stops on failure or recognized zero-test runs while keeping diagnostics, though unknown output formats may not be recognized. Use `muninn recall --auto` for verified commands and fixes, `muninn status --short` for session handoffs, and `muninn brief` for module callers. [CLI](./docs/CLI.md)
- **Opt-in Codex workflow.** Enable `muninn init --codex-workflow`, review `/hooks`, and open a new Codex session if needed. Run `muninn receipt` anytime for the last recorded Codex task receipt. [Setup](./docs/ADE_SETUP.md#openai-codex)
- **After-edit Rust/Cargo tests.** Automatic after-edit runs apply only to explicitly approved Rust/Cargo tests in a trusted worktree. `muninn auto list` is read-only. Run one trial with `muninn auto try SOURCE` (such as `crates/muninn-cli/src/memory.rs`), approve that file for this worktree with `muninn auto enable SOURCE`, and inspect runs with `muninn auto receipt`. In one [Codex run on this repo](./docs/BENCHMARKS.md#codex-after-edit-example), `memory.rs` and `learning.rs` co-changed in 8 of 11 commits, and after approving that Cargo test, 2 rapid edits merged into 1 background run and passed all 25 tests. [After-edit limits](./docs/CLI.md#after-edit-tests)

## Try, install, and preview

Try the simulated demo in a trusted Rust checkout (add `--html target/replay.html` for an offline page). On Windows without Rust, download `muninn-windows-x86_64.zip` from the [latest release](https://github.com/sixlycos/huginn-muninn/releases/latest), verify `SHA256SUMS.txt`, unzip, and open `OPEN-ME.html`.

```sh
cargo run -q --locked -- demo
```

For Windows, macOS, or Linux binaries, grab the matching file from the [latest release](https://github.com/sixlycos/huginn-muninn/releases/latest), verify `SHA256SUMS.txt`, rename a standalone binary to `muninn` (or `muninn.exe`), and put it on `PATH`. Or install from a trusted checkout with Cargo.

```sh
cargo install --locked --path crates/muninn-cli --bin muninn
```

Once `muninn` is on `PATH`, run plain `muninn init` at any Git root for a read-only preview of recent Git co-changes, GitHub Actions, and manifests. It writes zero files and runs zero project code.

## Permissions and controls

- **No resident daemon or model calls.** Approved after-edit tests can start a short-lived background worker, with no always-on daemon, MCP server, account, or model calls. Enabled hooks can still pass short local hints to your active AI.
- **User privileges and narrow triggers.** Commands, tests, and build scripts run with your current user privileges and no sandbox, so review every suggested command first. `muninn auto try SOURCE` grants no ongoing permission. Only successful local patches through an active edit hook trigger approved tests, while ordinary editor saves stay ignored.
- **Learning scope and trigger pause.** `MUNINN_LEARN=project` limits automatic learning to the current repo, `MUNINN_LEARN=off` turns off automatic learning and recall, and `MUNINN_AUTO=off` pauses only new after-edit triggers.
- **Separate revoke and uninstall.** Revoke one file with `muninn auto revoke SOURCE`, and remove hooks separately with `muninn uninstall --codex-workflow`.
- **Local storage and undo.** Data stays on disk with no source code or paths in shared clues. `--codex-workflow` saves no undo snapshots, while full hooks (`--claude`, `--codex`, `--antigravity`) add overwrite guards and explicit `muninn undo`. [Security](./SECURITY.md)

---

[CLI](./docs/CLI.md) · [Setup](./docs/ADE_SETUP.md) · [Benchmarks](./docs/BENCHMARKS.md#release-benchmarks) · [Security](./SECURITY.md) · [Agent skill](./skills/muninn/SKILL.md) · [Agents](./AGENTS.md) · [Architecture](./ARCHITECTURE.md) · [Contributing](./CONTRIBUTING.md) · [MIT](./LICENSE)
