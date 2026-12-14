<h1 align="center">Huginn &amp; Muninn</h1>

<p align="center"><strong>More commands. One turn!<br>Less waiting. Fewer tokens.</strong></p>

<p align="center">
  <a href="./README.zh-CN.md">简体中文</a> ·
  <a href="#try-it">Try it</a> ·
  <a href="#causal-slice-and-affected-cone-verify">Causal engine</a> ·
  <a href="./docs/ADE_SETUP.md">Install</a> ·
  <a href="./docs/CLI.md">CLI reference</a> ·
  <a href="./docs/BENCHMARKS.md#version-050">Benchmarks</a>
</p>

<picture>
  <source media="(max-width: 600px)" srcset="./assets/focus-compact.svg" />
  <img src="./assets/focus.svg" width="100%" alt="In one Apple M4 test run, 2,134 output tokens became 11. The agent saw exit=0 and 250 passed." />
</picture>

`git diff` doesn't need to wait for `git status`. With `muninn`, a coding agent can check the current branch, both staged and unstaged changes, and the latest commit in one shell call.

```bash
muninn run -- git status -sb ::: git diff --stat ::: git diff --cached --stat ::: git log -1 --oneline
```

That's **Huginn** at work. Separate independent commands with `:::` to run them in parallel. The results come back in the order you wrote them. [See how long these four queries took in Codex](./docs/BENCHMARKS.md#one-tool-call-in-codex).

For tests, add `--focus` to pick the failures out of a long log. For a type mismatch, **Muninn** also checks your local history. If it finds a match, you can [see the edit that passed the last check](#how-muninn-remembers-a-fix) right below the error.

Both ship in one local CLI. Run `muninn` in your terminal or have Codex, Claude Code, or Antigravity call it. In [Orca's read-only panel](./docs/ADE_SETUP.md#3-orca-read-only-panel--multi-worktree-reminders), you can see which files changed and which checks failed.

## Try it

If you have 0.5.0 installed, run `muninn demo`. With Git and Rust, you can also try it straight from source.

```bash
git clone https://github.com/sixlycos/huginn-muninn.git
cd huginn-muninn
cargo run --quiet --locked --bin muninn -- demo
```

The demo creates two temporary projects. Watch a fix in the first project turn into a hint in the second. Your editor settings stay untouched.

Once you've [installed the binary](./docs/ADE_SETUP.md#1-install-the-muninn-binary), try this prompt in your own repo. You don't need hooks.

> Read the output of `muninn guide`. Use `muninn slice` to inspect a symbol's callers and types in one turn, or use one `muninn run` call to check the current branch, staged and unstaged changes, and the latest commit. Leave the files untouched.

Want to see what Huginn & Muninn would save on **your own repository's real history** before changing any workflow? Run one read-only replay at your Git root:

```bash
muninn impact --html impact.html
```

It replays recent non-merge commits against your local AST and import graph, creating a stand-alone offline HTML report comparing full-file reads and full-suite runs against 5-layer causal slices and affected-cone verification.

<details>
<summary>Downloads and upgrades from 4.x</summary>

Version numbers restarted after 4.0.0. This page describes **0.5.0**. Choose v0.5.0 on [Releases](https://github.com/sixlycos/huginn-muninn/releases) and check `muninn --version` after installation. If you only see 4.x, try the source demo above. Automatic test permissions need fresh approval. [Upgrade and rollback instructions](./docs/ADE_SETUP.md#upgrading-from-4x)

</details>

## Causal slice and affected-cone verify

Before editing an unfamiliar function, agents often spend five to ten turns searching and reading whole files to find definitions, input types, call sites, and tests. `muninn slice` pulls those five layers from the local AST, co-change history, and repo contracts in one call.

```bash
muninn slice discover_git_repo
```

On this six-crate repository on an Apple M4, reading the ten involved files in full costs 77,790 tokens. The 5-layer slice returned the implementation, cross-crate types, call sites, and covering test commands in **931 tokens** (`83.6x` leaner under `o200k_base`, `42.8 ms` warm median via an on-demand micro-kernel that exits to `0 MB` after ten idle minutes). Across five cross-crate symbols, slices averaged **904 tokens** versus **44,789 tokens** (`49.6x` leaner).

After an edit, `muninn verify` runs only the test targets inside the modified causal cone (including Python `sys.audit` and Node.js `--import` dynamic JSON or fixture reads) without per-file setup:

```bash
muninn verify
```

| Verification path on this checkout (Apple M4) | Median wall time | What ran |
| --- | ---: | --- |
| Full workspace suite (`cargo test --workspace --offline --locked`) | 53,039.6 ms | All 25 test targets |
| `muninn verify` on one affected integration target, uncached | 2,232.3 – 7,209.0 ms | 1 of 17 targets (`7.4x – 23.8x` faster) |
| `muninn verify` when the causal cone's BLAKE3 Merkle proof matches | **42.4 ms** | 0 subprocesses (`1,252x` faster) |

When a check fails, `muninn verify` subtracts the passing green-baseline log templates instead of slicing to 256 bytes, preserving string assertions, custom middle-of-log domain errors, and a 5-line source frame around the failure site. When editing one file repeatedly breaks a partner file's check until both change together, Muninn records a local `ForgottenTwin` antibody and lets you export confirmed, zero-shell twin contracts to `.muninn/contracts.toml` with `muninn contract export` for conflict-free team sharing.

## Choose how many commands run at once

Skip the staged diff and you have three commands left. Pass `--jobs 2` to run at most two at a time. The third starts as soon as either of the first two finishes.

```bash
muninn run --jobs 2 -- git status -sb ::: git diff --stat ::: git log -1 --oneline
```

| Goal | How to do it |
| --- | --- |
| Add another command | Separate commands with `:::`. Each batch takes 1 to 16 commands across all groups. The cap is fixed. Split larger batches into separate calls. |
| Run two at a time | `--jobs 2`. The default is 4. Choose 1 to 16. For sequential runs, use `--jobs 1`. |
| Keep 256 bytes per command | `--limit 256`. The range is 1 to 65,536 bytes. The default is 2,048 bytes, or 384 with `--focus`. |

Some commands do need to wait. For example, you might want to run the tests only if the code compiles.

```bash
muninn run --flow -- cargo check :then: cargo test
```

With `--flow`, every command before `:then:` must pass before the next group starts. If one fails, the rest of its group still finishes.

## Find the failing test

Leave `--focus` off when reading a diff. A successful command might return just an exit code in that mode. For tests and type checks, add `--focus` to pick out failing tests and error locations. Here's what we got from four small projects on a Mac.

| Project | Command | Diagnostic excerpt |
| --- | --- | --- |
| Python | `muninn run --focus -- pytest -q` | `FAIL test_total.py::test_total` |
| TypeScript | `muninn run --focus -- tsc --noEmit` | `TS2322 price.ts:1:7  number -> string` |
| Go | `muninn run --focus -- go test ./...` | `FAIL TestDiscount price_test.go:3` |
| Rust | `muninn run --focus -- cargo test` | `FAIL check_discount src/lib.rs:3:5` |

When the Rust discount test failed, the agent got exactly two lines.

> `[1] exit=101 summary`<br>
> `FAIL check_discount src/lib.rs:3:5  left: 5, right: 7`

Was 5 the expected value or was it 7? Open `src/lib.rs` at line 3 to find out. The summary keeps the operands in source order and shows only [small integers and booleans it can pair reliably](./docs/CLI.md#understanding-assertions).

## How Muninn remembers a fix

We ran this check at the root of a Rust project in Git.

```bash
muninn run --focus -- cargo check
```

Rust reported `E0308`. A function returned `&str` where it promised a `String`. We changed `"hello"` to `"hello".to_owned()` and ran the same command again. The check passed.

Here's what `muninn recall --auto E0308` showed after that first fix.

```text
[project recovery] E0308 (&str -> String) x.to_owned() | src/lib.rs | cargo check passed
```

The `x` stands for the expression we changed. Muninn kept the conversion and left out the string literal. The next time the same mismatch came up in that project, the diagnostic included `project history: x.to_owned()`.

We hit the same problem again in that repository, made the same edit, and passed the check a second time. By default, it takes two independent confirmations like these within 30 days before Muninn can suggest that edit in other compatible projects on the same machine. Here's what we saw in the second project.

```text
[1] exit=101 summary
E0308 src/lib.rs:2:5  &str -> String
global history: x.to_owned()
```

Change the expected type to `i32` and Rust still reports `E0308`, but the hint disappears. You decide whether the earlier fix fits. A hint never edits a file or reruns a command.

<picture>
  <source media="(max-width: 600px)" srcset="./assets/replay-compact.svg" />
  <img src="./assets/replay.svg" width="100%" alt="Two verified fixes in project A produce a one-line hint when the same Rust type mismatch appears in project B." />
</picture>

<details>
<summary>How does Muninn recognize the edit? What else can it remember?</summary>

When the check fails, Muninn records the location, the types, and a hash of the file that failed to compile. If the same check passes within an hour, Muninn tries removing `.to_owned()` at that location in memory. It records that edit only if the entire file without the added call hashes to its original value. Your file on disk stays untouched.

Muninn recognizes [a small set of edits in Rust and TypeScript](./crates/muninn-cli/src/memory/repair.rs). It can also learn how to run a project's tests. In a Python project with `pytest.ini`, we ran `pytest -q` through Muninn twice in separate calls. Both passed. Running `muninn recall --auto test` returned `[project passed] python.test: pytest -q`. That entry tells the agent how to run the suite. It says nothing about how to fix a failing test.

</details>

## Override a suggestion

Suppose you'd rather check the function signature before adding another `.to_owned()`. Save a project note under the error code.

```bash
muninn remember e0308 "Check the return type before adding .to_owned()"
muninn recall e0308
```

Now `muninn recall e0308` brings up your note. The note suppresses automatic edit hints for all `E0308` errors in this project. You can still inspect the underlying record with `muninn recall --auto E0308`.

Save different text under the same key and Muninn archives the old version. Run `muninn archive e0308` to retire the project note. The automatic hint can appear again unless a global note uses the same key. [More about recall](./docs/CLI.md#recall)

Set `MUNINN_LEARN=project` in the calling environment to keep automatic learning and lookup in this repository. Set `MUNINN_LEARN=off` to turn both off. Existing records stay on disk and manual notes still work.

## Can you still find the error?

All 250 tests in the opening example passed on an Apple M4. With `--focus`, the output shrank from 2,134 tokens to 11 and the suite took slightly longer to run. When a test fails, the line that tells you where to look matters more than the token count.

We put six kinds of errors at the beginning, middle, and end of a log. At 256 bytes per command, a case counted only if every detail needed to locate the failure survived.

| Test | What reached the agent |
| --- | --- |
| 18 synthetic failures, head and tail only | Enough information to locate 12 of 18 |
| Same logs with `--focus` | 17 of 18. It missed a custom error in the middle of a log. |
| Four Git queries | 19 of 265 complete lines. The function definition we wanted was missing. |

![Complete diagnoses out of 18 cases across nine byte limits. Both modes reach 18 at 8,192 bytes.](./assets/diagnostics.svg)

For Git queries, `truncated 2/69 lines` means only two of 69 lines made it through in full. If a function seems to be missing, search for it by name. This experiment measured which clues survived. It can't tell us how often an agent will fix the bug.

[Git preview sizes](./assets/git-preview.svg) · [Reproduce the benchmarks](./docs/BENCHMARKS.md#version-050)

## What stays on disk

`muninn` makes no model calls. Automatic records can include relative paths, error locations, and check commands. They exclude source text, patches, and raw logs. Automatic records shared across local projects also omit project paths.

Commands inherit your permissions. There's no built-in sandbox or timeout. Even a short summary can contain sensitive text. [Security and privacy](./SECURITY.md)

If `--focus` missed the line you needed, [show us a small example](https://github.com/sixlycos/huginn-muninn/issues/new?template=bug.yml) with made-up data. Keep real logs private.

[Contributing](./CONTRIBUTING.md) · [Suggest a use case](https://github.com/sixlycos/huginn-muninn/issues/new?template=use-case.yml) · [Report a security issue](./SECURITY.md#reporting-a-security-issue) · [MIT](./LICENSE)
