# Huginn & Muninn

**250 passing tests in 11 output tokens. Fix an error in repo A, get a one-line clue in repo B.**

One local Rust CLI for coding agents. No daemon, MCP server, account, or model calls. Huginn runs checks in parallel and trims noisy logs. Muninn remembers verified fixes across local Git repos with no `remember` step.

[简体中文](./README.zh-CN.md) · [Benchmarks](./docs/BENCHMARKS.md) · [Agent skill](./skills/muninn/SKILL.md) · [Setup](./docs/ADE_SETUP.md)

## Try the demo

With Rust installed locally, run this from the repo root.

```sh
cargo run -q --locked -- demo
```

<p>
  <picture>
    <source media="(max-width: 600px)" srcset="./assets/replay-compact.svg" />
    <img src="./assets/replay.svg" alt="Two verified E0308 fixes in repo A give repo B one global hint x.to_owned()" />
  </picture>
</p>

After two independent verified runs of the same fix for `E0308` (`&str → String`) in repo **A**, a compatible repo **B** matching that error code and type pair gets one hint (`x.to_owned()`). Switch the type to `i32` and Muninn stays silent.

The demo runs two real local commands side by side, then simulates IDE events in temporary repos to show cross-repo recall. Add `--html target/replay.html` for an interactive replay.

On Windows x64, download `muninn-windows-x86_64.zip` from the [latest release](https://github.com/sixlycos/huginn-muninn/releases/latest). Verify the ZIP against `SHA256SUMS.txt`, extract it and open `OPEN-ME.html` for the offline demo. The same release includes standalone binaries for macOS and Linux.

## Install and hand it to your agent

Install locally from the source repo root, then make sure Cargo's `bin` folder is on your `PATH`.

```sh
cargo install --locked --path crates/muninn-cli --bin muninn
```

If you grab a prebuilt binary from [releases](https://github.com/sixlycos/huginn-muninn/releases) instead, put `muninn` on your `PATH`. Then paste this prompt into your agent.

> Run `muninn guide` once. Use it for the checks this task needs. Show me failures and anything left unverified. Leave IDE settings alone.

Start with **`muninn init`** at your Git root. Muninn looks for tests, docs and configuration files that tend to change together in recent commits. It also checks GitHub Actions and project manifests for a first command to try. The preview writes nothing and runs no project commands. Review the suggestion before running it.

Built-in `muninn guide` matches the [agent skill](./skills/muninn/SKILL.md) (155 tokens in `o200k_base`). [Claude Code, Codex and Antigravity hooks](./docs/ADE_SETUP.md) are optional.

## Let Codex handle routine checks

Run `muninn init` at the Git root to preview the project. To opt in for this worktree, run `muninn init --codex-workflow` and review the three project handlers in Codex `/hooks`. Start a fresh Codex session if the current one hasn't picked up the hooks. Keep the generated `.codex/hooks.json` local. It contains an absolute executable path.

Huginn runs recognized checks such as `cargo test --workspace --locked` once when Codex requests them. On success the tool returns the exit status with no log. Failures and inconclusive checks keep their diagnostics. Muninn listens for successful local patches and runs only the tests you approve below. The project handlers create no undo snapshots.

At the end of a turn, Codex receives one human-readable receipt if there is work to report. Use `muninn receipt` to read the last recorded turn or `muninn uninstall --codex-workflow` to remove the integration. [Setup and limits](./docs/ADE_SETUP.md#openai-codex)

## Run a related test after edits

In a trusted Rust checkout, `muninn auto list` shows which sources and tests changed together, how often and which command would run. In this repo, `muninn auto try crates/muninn-cli/src/memory.rs` runs the `learning` suite once. A passing trial shows a separate `muninn auto enable` command for you to approve.

An existing edit hook groups rapid changes to the same test command. After 500 ms of quiet, a background worker checks the latest version. A quick undo can reuse a matching pass. Success stays quiet. Check `muninn auto status` or stop future runs with `muninn auto revoke crates/muninn-cli/src/memory.rs`. Ordinary editor saves do not trigger tests. See [permissions and limits](./docs/CLI.md#after-edit-tests).

Run `muninn auto receipt` at the end of a task to see what ran, how many changes were merged and which checks are still pending. The [receipt](./docs/CLI.md#reading-the-receipt) covers up to 32 recent batches in this worktree and stays out of hook messages.

## Parallel checks and trimmed logs

`:::` runs independent commands in parallel, and `:then:` chains the next group.

```sh
muninn run --flow --focus -- cargo fmt --check ::: git diff --check :then: cargo test
```

With `--flow`, any non-zero exit skips later groups. Add `--focus` to also catch recognized questionable outcomes like zero tests. Summaries omit details. Use `--json` for exit codes, timings, and skipped indexes.

For raw output, `--limit` returns a head-and-tail slice.

```sh
muninn run --limit 256 -- git status -sb ::: git diff --stat
```

In a Rust sample project with 250 passing tests, `muninn run --focus -- cargo test` returned two lines.

```text
[1] exit=0 summary
250 passed
```

| Windows x64 | Direct | Muninn |
| --- | ---: | ---: |
| 4 independent Git queries, median | 127.2 ms | **70.5 ms** |
| 250 Rust tests, output tokens | 2,139 | **11** |
| Same 250 tests, median | 105.0 ms | **115.9 ms** |

Token counts measure returned text only. On that sample, Muninn added about 11 ms. [Reproduce](./docs/BENCHMARKS.md) · [Raw data](./docs/benchmarks/windows-x86_64.json)

## Automatic memory

Muninn learns only from enabled hooks or `muninn run` running a [supported check](./crates/muninn-cli/src/memory/recipe.rs) at a Git root. Plain terminals and global shell history are ignored.

- **Commands** — Two independent runs or sessions save a command. Confirmed replacements archive older ones.
- **Project tests** — After two independent passes of a command like `cargo test -p muninn-cli --test learning`, use `muninn recall --auto learning` to retrieve it. Each test stays in this repo alongside the full suite. A new agent session can also find the command by source filename when a local test link exists.
- **Repairs** — When a Rust or TypeScript check fails, you edit the diagnosed file, and a rerun passes, Muninn saves a local fix. Once two independent verified fixes match, compatible repos with the same error code and type pair get a scoped edit pattern. Cross-repo learning stores no source code or paths.
- **Handoffs and test links** — When you switch agents, `muninn status --short` shows at most one pending recheck hint from `run`, kept for up to one hour on the same worktree, branch, and commit. Repeated co-commits of a source file and a test file build a local link, archived when that pattern weakens.

Muninn saves what it learns locally. Suggestions never edit files or rerun commands on their own. Hints cap at 120 characters and misses stay silent. Native Codex shell events without an exit code stay local as `observed`, so use `muninn run` for verified outcomes.

## Inspect and control

```sh
muninn status --short
muninn recall --auto E0308
muninn recall --auto --archived
muninn recall --html project.html
```

All memory stays local. Set `MUNINN_LEARN=project` to keep learning inside one repo. Set `MUNINN_LEARN=off` to stop automatic learning and recall while manual notes keep working. HTML reports require a new filename and may contain local paths. [Privacy](./SECURITY.md)

[CLI](./docs/CLI.md) · [Agents](./AGENTS.md) · [Architecture](./ARCHITECTURE.md) · [Status JSON](./docs/STATUS_SCHEMA.md) · [Contributing](./CONTRIBUTING.md) · [MIT](./LICENSE)
