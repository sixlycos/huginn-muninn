<h1 align="center">Huginn &amp; Muninn</h1>

<p align="center"><strong>Find the failing line. Remember the fix next time.</strong></p>

<p align="center">
  <a href="./README.zh-CN.md">简体中文</a> ·
  <a href="#quick-start">Quick start</a> ·
  <a href="#what-survives-a-shorter-log">Log quality</a> ·
  <a href="#mac-benchmarks">Mac</a>
</p>

<picture>
  <source media="(max-width: 600px)" srcset="./assets/focus-compact.svg" />
  <img src="./assets/focus.svg" width="100%" alt="On Apple M4, muninn run --focus -- cargo test returned [1] exit=0 summary and 250 passed. Output went from 2,134 to 11 tokens." />
</picture>

**Huginn** runs independent commands in parallel and finds errors in long logs. **Muninn** remembers checks that passed and fixes worth trying again. Both are part of `muninn`, a local Rust CLI for coding agents.

On our [Mac test run](#mac-benchmarks), the pass count and exit code took 11 tokens. When we deliberately broke a Rust assertion, the same mode returned the failing test and its location.

```text
[1] exit=101 summary
FAIL check_discount src/lib.rs:3:5
```

The two-line report leaves out the expected and actual values. Use it to find the failing assertion. Read the full failure when you need to understand the mismatch.

## Quick start

[Download a release](https://github.com/sixlycos/huginn-muninn/releases/latest) for macOS, Linux or Windows. Verify the file against `SHA256SUMS.txt`, rename the executable to `muninn` (`muninn.exe` on Windows) and put it on your `PATH`. The Windows ZIP also includes an offline replay in `OPEN-ME.html`.

```sh
muninn demo
```

The demo times two commands and replays simulated editor events in temporary Git projects. No account, model call, resident service or IDE setup required. In your own Git root, run `muninn init` for a read-only preview of related files and suggested checks. It writes nothing and runs no project code.

<details>
<summary>Try from source or install with Cargo</summary>

With Rust and Git installed, run the demo in a trusted checkout.

```sh
git clone https://github.com/sixlycos/huginn-muninn.git
cd huginn-muninn
cargo run -q --locked -- demo
```

To keep the CLI on your machine, run `cargo install --locked --path crates/muninn-cli --bin muninn`. For an interactive offline replay, run `muninn demo --html replay.html` with a new filename.

</details>

<details>
<summary>Ask your agent for a preview before installing anything</summary>

```text
Read the Batch preview section of AGENTS.md at
https://github.com/sixlycos/huginn-muninn
Inspect my project read-only. Draft one muninn run command to show
what changed here. Explain each query and what the preview might omit.
If no independent queries fit, say so. Do not install anything,
write files, or run the proposed batch.
```

</details>

## What survives a shorter log?

We placed six kinds of failure at the start, middle and end of a log. A case counted only if **every field needed to locate that failure** survived. A Rust type error, for example, needed the error code, file, line, column and both types in the right order.

<p align="center">
  <img src="./assets/diagnostics.svg" width="800" alt="At 256 bytes per command, focus kept all required fields in 17 of 18 synthetic failures. A plain preview kept them in 12. Both reached 18 at 8,192 bytes." />
</p>

At **256 bytes per command**, a plain preview kept **12/18** cases intact. `--focus` kept **17/18**. Both missed a custom error buried in the middle. These are controlled log replays. They measure which clues stay visible. An agent still has to diagnose and fix the bug. [Cases, scoring and reproduction](./docs/BENCHMARKS.md#diagnostic-coverage)

**Use plain mode for data.** In four real Git queries at the same limit, just **19 of 265 lines** survived intact. One omitted line defined `keep_blobs_alive`. A missing match in a preview is inconclusive. Narrow the query or raise the limit before drawing a conclusion.

## What changed in this checkout?

Ask for the branch, both sides of the staging area and the latest commit in **one tool call**.

```sh
muninn run -- git status -sb ::: git diff --stat ::: git diff --cached --stat ::: git log -1 --oneline
```

Separate independent commands with `:::`. Huginn accepts up to 16 non-interactive commands per batch, uses up to four workers by default and returns results in input order. The agent has to request the batch explicitly. For a short guide it can read on demand, use `muninn guide`.

How much does one call help if the agent already runs commands in parallel? We timed the command above in Codex.

| Codex checkout | 4 sequential calls | 4 parallel calls | 1 batch |
| --- | ---: | ---: | ---: |
| Fresh clone | 1,595 ms | 472 ms | **435 ms** |
| With 3 project hooks | 2,901 ms | 1,127 ms | **969 ms** |

All three methods took one turn. Compared with four parallel calls, the batch took **7.9%** and **14.0%** less time respectively. Each cell is the median of five scripted turns on Windows x64, including host overhead and excluding cloud inference and network time. [Method and individual runs](./docs/BENCHMARKS.md#one-tool-call-in-codex)

### Run tests only after the checks pass

```sh
muninn run --flow --focus -- cargo fmt --check ::: git diff --check :then: cargo test
```

Formatting and diff checks run together. `:then:` starts the tests only if both checks pass. With `--flow --focus`, a recognized empty test suite can also block the next group even when the process exits zero. Unknown formats may slip through. [Exit codes and skipped steps](./docs/CLI.md#run-checks)

## Have I fixed this before?

In the demo, Rust expects a `String` and receives `&str`. In project A, adding `.to_owned()` to the flagged expression fixes the error twice, with an independent `cargo check` after each edit.

<picture>
  <source media="(max-width: 600px)" srcset="./assets/replay-compact.svg" />
  <img src="./assets/replay.svg" width="100%" alt="Two verified corrections in A lead to one history hint in B for E0308 with the same type mismatch." />
</picture>

When a compatible project B hits the same error **and type pair**, Muninn can add one line to the diagnostic. Change the expected type to `i32` and that suggestion disappears. The hint is a lead to verify in B. It never applies the edit.

| To find… | Run |
| --- | --- |
| Previous fixes for a compiler error | `muninn recall --auto E0308` |
| Unfinished work in this checkout | `muninn status --short` |
| Callers of a module in this repo | `muninn brief crates/muninn-cli/src/memory.rs` |

## Mac benchmarks

On an Apple M4, parallel Git queries saved time. For an already fast test suite, the benefit was a smaller result.

| Workload | Direct | With Huginn |
| --- | ---: | ---: |
| Four fixed Git queries, elapsed | 55.1 ms | **23.0 ms** |
| Git output, tokens | 5,837 | **369** |
| 250 passing Rust tests, elapsed | **39.5 ms** | 44.5 ms |
| Test output, tokens | 2,134 | **11** |

Medians of 11 warm runs per method on macOS 26.5.2, including process startup. Git compared sequential execution with four workers and `--limit 256` on [four longer queries](./docs/BENCHMARKS.md#parallel-execution). Tests compared `cargo test` with `--focus`. Token counts include command output and headers only. They do not predict your bill. [Ranges and reproduction](./docs/BENCHMARKS.md#apple-silicon) · [Raw measurements](./docs/benchmarks/macos-arm64.json)

### How much Git output fits?

<p align="center">
  <img src="./assets/git-preview.svg" width="780" alt="Four Git queries. Full output was 5,837 tokens. At 256 bytes per command the preview was 369 tokens, at 2,048 it was 2,513, and at 8,192 it was 5,893 including headers." />
</p>

`--limit` sets a byte budget **per command**. Start small for an overview. A preview keeps the beginning and end, so a match in the middle can vanish. For an exact answer, narrow the query or raise the limit. At 8,192 bytes all four results fit and the headers pushed the total slightly above direct Git. [Line counts at all eight limits](./docs/BENCHMARKS.md#git-output-coverage)

## What stays local?

Muninn learns supported commands from `muninn run` and enabled hooks. By default, compatible projects on this machine can share confirmed commands and repair hints. Shared automatic records omit source code, paths and raw logs. Hooks can pass a matching hint to the active agent and its model.

- **Limit learning.** Set `MUNINN_LEARN=project` for one repository or `MUNINN_LEARN=off` to disable automatic learning and recall.
- **Review every command.** Each program runs with your privileges, without a sandbox or built-in timeout. Summaries can omit details and expose sensitive output.
- **Choose hooks separately.** The [Codex project workflow](./docs/ADE_SETUP.md#openai-codex) adds checks and `muninn receipt`. Full recording adds overwrite checks and undo snapshots. Avoid overlapping handlers. [Claude Code, Codex, Antigravity and Orca setup](./docs/ADE_SETUP.md)

<details>
<summary>Run a Cargo test after an approved file edit</summary>

To opt in to the Codex project workflow, run `muninn init --codex-workflow` and review the handlers in `/hooks`. Avoid adding them to a worktree with overlapping full recording hooks.

In a trusted worktree with an active edit hook, use `muninn auto list` to review candidates. Replace `SOURCE` with a listed path. A passing `muninn auto try SOURCE` is a one-time trial. Only `muninn auto enable SOURCE` approves future runs for that pair. Ordinary editor saves do not trigger them.

In [one Codex example](./docs/BENCHMARKS.md#codex-after-edit-example), two quick patches shared one background run and all 25 tests passed. Use `muninn auto receipt` to see what actually ran, `MUNINN_AUTO=off` to pause new triggers and `muninn auto revoke SOURCE` to remove the grant. Removing hooks with `muninn uninstall --codex-workflow` is a separate step. [After-edit tests](./docs/CLI.md#after-edit-tests)

</details>

<p align="center">
  <a href="#quick-start"><img src="./assets/hero.webp" width="270" alt="The two ravens, Huginn and Muninn. Back to quick start." /></a>
</p>

[CLI reference](./docs/CLI.md) · [Security](./SECURITY.md) · [Benchmarks](./docs/BENCHMARKS.md) · [Agent skill](./skills/muninn/SKILL.md) · [Agent guide](./AGENTS.md) · [Architecture](./ARCHITECTURE.md) · [Contributing](./CONTRIBUTING.md) · [MIT](./LICENSE)
