# Huginn & Muninn

**Your coding agent fixed this in another repo. Now it remembers how.**

Huginn runs checks in parallel and distills noisy logs. Muninn learns which fixes worked. One local Rust CLI.

[简体中文](./README.zh-CN.md) · [Agent skill](./skills/muninn/SKILL.md) · [250 tests → 11&nbsp;tokens](./docs/BENCHMARKS.md)

<p>
  <picture>
    <source media="(max-width: 600px)" srcset="./assets/replay-compact.svg" />
    <img src="./assets/replay.svg" alt="Two verified repairs in repo A give repo B one hint for E0308, global history x.to_owned()" />
  </picture>
</p>

The same fix passed twice in **A**, in separate sessions. In **B**, `&str → String` gets one line of history. Change the target to `i32` and the hint disappears, even with the same `E0308` code.

## Try it

```sh
cargo run -q --locked -- demo
```

Run from this checkout with Rust installed. No hooks required. You’ll see two real commands run together, then simulated IDE events show how one temporary repo learns from another. For an interactive replay, append `--html target/replay.html` and open the new file.

**Windows portable ZIP** · Extract it and open `OPEN-ME.html`. No server, account or API key. Check [releases](https://github.com/sixlycos/huginn-muninn/releases) for a build with these features, or [build from source](./docs/ADE_SETUP.md).

## Give it to your agent

To use the CLI in other projects, install from this checkout and check that your shell finds the new build.

```sh
cargo install --locked --path crates/muninn-cli --bin muninn
```

Paste this into any coding agent that can run local commands.

> Run `muninn guide` once. Use it for the checks this task needs. Show me failures and anything left unverified. Leave IDE settings alone.

The binary carries the same [agent skill](./skills/muninn/SKILL.md) as the repo, just 155 tokens with `o200k_base`. No daemon, MCP server or model call. For automatic IDE events, preview with `muninn init` and choose a [Claude Code, Codex or Antigravity hook](./docs/ADE_SETUP.md) explicitly.

## One call, three checks

```sh
muninn run --flow --focus -- cargo fmt --check ::: git diff --check :then: cargo test
```

`:::` runs independent commands together. `:then:` waits for both to pass. If a check fails or reports an inconclusive result such as zero tests, the focused flow skips the next group. A summary is partial evidence. Add `--json` for ordered exits, timings and skipped indexes.

Use `--focus` for checks. For data, keep the normal head-and-tail preview.

```sh
muninn run --limit 256 -- git status -sb ::: git diff --stat
```

| Measured on Windows x64 | Direct | With Muninn |
| --- | ---: | ---: |
| Four independent Git queries, median elapsed time | 127.2 ms | **70.5 ms** |
| 250 passing Rust tests, output tokens | 2,139 | **11** |
| Same test run, median elapsed time | 105.0 ms | **115.9 ms** |

The single test command cost about 11 ms extra. The 11 output tokens include the exit header and `250 passed`. [Reproduce the measurements](./docs/BENCHMARKS.md) · [Recorded results](./docs/benchmarks/windows-x86_64.json)

## What survives a session

At a Git root, `muninn run` and enabled hooks learn from work you already do. No `remember` step. Muninn does not monitor unrelated terminals, rerun commands or apply fixes.

| When this happens | What Muninn keeps |
| --- | --- |
| Two independent runs or sessions agree on a [supported check](./crates/muninn-cli/src/memory/recipe.rs) | One command. A confirmed replacement archives its predecessor |
| A Rust or TypeScript check fails, the diagnosed file changes and the same check passes | A local recovery. A repeated, verified edit can travel with its type pair to a compatible project |
| You switch agents before retesting | One pending runner check for up to an hour on the same worktree, branch and commit |
| A source file repeatedly changes alongside a test | A local test association that retires as the evidence weakens |

Automatic hints are capped at 120 characters. Unrelated prompts get no memory text. Native Codex shell events without exit codes stay local as `observed`. Use `muninn run` when you need a verified outcome.

```sh
muninn status --short
muninn recall --auto E0308
muninn recall --auto --archived
muninn recall --html project.html
```

**Memory stays on your machine.** Compatible projects on this machine can share confirmed standard commands, error codes, common type pairs and abstract edits. Project paths and source stay out of shared learning. Choose `MUNINN_LEARN=project` for this repository only or `MUNINN_LEARN=off` to disable automatic learning and recall. Reports require a new filename and can contain paths. [Privacy and storage](./SECURITY.md)

[CLI reference](./docs/CLI.md) · [Agent setup](./AGENTS.md) · [Architecture](./ARCHITECTURE.md) · [Status JSON](./docs/STATUS_SCHEMA.md) · [Contributing](./CONTRIBUTING.md) · [MIT](./LICENSE)
