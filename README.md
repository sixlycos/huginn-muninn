<h1 align="center">Huginn &amp; Muninn</h1>

<p align="center"><strong>More commands. One turn!<br>Less waiting. Fewer tokens.</strong></p>

<p align="center">
  <a href="./README.zh-CN.md">简体中文</a> ·
  <a href="#try-it">Try it</a> ·
  <a href="./docs/ADE_SETUP.md">Install</a> ·
  <a href="./docs/CLI.md">CLI reference</a> ·
  <a href="./docs/BENCHMARKS.md#version-050">Benchmarks</a>
</p>

<picture>
  <source media="(max-width: 600px)" srcset="./assets/focus-compact.svg" />
  <img src="./assets/focus.svg" width="100%" alt="In one Apple M4 test run, 2,134 output tokens became 11. The agent saw exit=0 and 250 passed." />
</picture>

**Huginn** runs independent commands in parallel and picks failures out of long logs. **Muninn** remembers which fixes passed your checks and suggests them when the same problem comes back.

Both ship in one local CLI, `muninn`. Run it in your terminal or have Codex, Claude Code or Antigravity call it. In [Orca](./docs/ADE_SETUP.md#3-orca-read-only-panel--multi-worktree-reminders), the read-only panel shows file changes and recent failures in your working tree.

Want to see what changed? Get the current branch, unstaged and staged changes, and the last commit in one tool call.

```bash
muninn run -- git status -sb ::: git diff --stat ::: git diff --cached --stat ::: git log -1 --oneline
```

Join up to 16 independent commands with `:::`. Four run in parallel by default. Results come back in order. [See how this batch performed in Codex](./docs/BENCHMARKS.md#one-tool-call-in-codex).

## Try it

If you have `muninn` installed, run `muninn demo`. To try it from source, you'll need Git and Rust.

```bash
git clone https://github.com/sixlycos/huginn-muninn.git
cd huginn-muninn
cargo run --quiet --locked --bin muninn -- demo
```

The demo replays a fix across two temporary projects and leaves your editor settings alone. To use it in your own repo, [install the binary](./docs/ADE_SETUP.md#1-install-the-muninn-binary) and ask your agent to read the output of `muninn guide`. Hooks are optional.

<details>
<summary>Downloads and upgrades from 4.x</summary>

Version numbers restarted after 4.0.0. This page describes **0.5.0**. Choose v0.5.0 on [Releases](https://github.com/sixlycos/huginn-muninn/releases) and check `muninn --version` after installation. If you only see 4.x, try the source demo above. Automatic test permissions need fresh approval. [Upgrade and rollback instructions](./docs/ADE_SETUP.md#upgrading-from-4x)

</details>

## Find the failure in a test log

Put `muninn run --focus --` in front of the check you already use. Here are the diagnostics we got from four small projects on a Mac.

| Project | Command | Diagnostic excerpt |
| --- | --- | --- |
| Python | `muninn run --focus -- pytest -q` | `FAIL test_total.py::test_total` |
| TypeScript | `muninn run --focus -- tsc --noEmit` | `TS2322 price.ts:1:7  number -> string` |
| Go | `muninn run --focus -- go test ./...` | `FAIL TestDiscount price_test.go:3` |
| Rust | `muninn run --focus -- cargo test` | `FAIL check_discount src/lib.rs:3:5` |

In the Rust project, the discount test failed. Here's the entire response the agent received.

> `[1] exit=101 summary`<br>
> `FAIL check_discount src/lib.rs:3:5  left: 5, right: 7`

The test compared 5 with 7. Open `src/lib.rs` at line 3 to see which value it expected. The summary keeps the order of the operands and only shows [small integers or booleans](./docs/CLI.md#understanding-assertions).

## A fix you've seen before

Rust reports `E0308` for all kinds of type mismatches. The error code alone tells you very little about which fix to try.

We reproduced the same mistake twice in one project. A function returned a `&str` where Rust expected a `String`. Both times we added `.to_owned()` and ran `cargo check` through Muninn to verify the fix.

We tried the same mismatch in a second project on the same machine. This time `muninn run --focus -- cargo check` printed an extra line.

```text
[1] exit=101 summary
E0308 src/lib.rs:2:5  &str -> String
global history: x.to_owned()
```

Change the expected type to `i32` and Rust still reports `E0308`, but the hint disappears. Muninn leaves the edit to you.

<picture>
  <source media="(max-width: 600px)" srcset="./assets/replay-compact.svg" />
  <img src="./assets/replay.svg" width="100%" alt="Two verified fixes in project A produce a one-line hint when the same Rust type mismatch appears in project B." />
</picture>

## What gets lost

Leave off `--focus` when you need the contents of a successful command. When reading `git grep` results, look for headings like `truncated 2/69 lines`. Git returned 69 lines and only two complete lines fit in the preview. If you're looking for a function and don't see it, search for its name before concluding it's gone.

We put six kinds of errors at the beginning, middle and end of a log. With 256 bytes per command, a case counted only if every detail needed to locate the failure survived.

| Test | What reached the agent |
| --- | --- |
| 18 synthetic failures, head and tail only | Enough information to locate 12 of 18 |
| Same logs with `--focus` | 17 of 18. It missed a custom error in the middle of a log. |
| Four Git queries | 19 of 265 complete lines. The function definition we wanted was missing. |

![Complete diagnoses out of 18 cases across nine byte limits. Both modes reach 18 at 8,192 bytes.](./assets/diagnostics.svg)

In the 250-test example on Apple M4, the output shrank from 2,134 tokens to 11. The suite took slightly longer to run. These results tell us which clues survived. They can't tell us how often an agent would fix the bug.

[Git preview sizes](./assets/git-preview.svg) · [Reproduce the benchmarks](./docs/BENCHMARKS.md#version-050)

## Local data and permissions

Muninn makes no model calls and saves no raw command logs. By default, compatible projects on this machine can share verified fixes. Set `MUNINN_LEARN=project` to keep automatic learning in one repository or `MUNINN_LEARN=off` to disable automatic learning and recall.

Commands run with your permissions. There's no built-in sandbox or timeout. Even a short preview can contain sensitive text. [Security and privacy](./SECURITY.md)

If `--focus` missed the line you needed, [show us a small example](https://github.com/sixlycos/huginn-muninn/issues/new?template=bug.yml) with made-up data. Keep real logs private.

[Contributing](./CONTRIBUTING.md) · [Suggest a use case](https://github.com/sixlycos/huginn-muninn/issues/new?template=use-case.yml) · [Report a security issue](./SECURITY.md#reporting-a-security-issue) · [MIT](./LICENSE)
