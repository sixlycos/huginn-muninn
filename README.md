# Huginn & Muninn

[简体中文](./README.zh-CN.md) · [Install](./docs/ADE_SETUP.md) · [CLI reference](./docs/CLI.md) · [Benchmarks](./docs/BENCHMARKS.md#version-050)

`muninn` is a local CLI for coding agents like Codex and Claude Code. It picks failing tests out of long build logs. If you've fixed the same compiler error before, it can show the edit that passed your checks last time.

Suppose you ask Codex to fix a failing discount test. Run the suite through `muninn` and the agent can go straight to the assertion. Here's the entire response from our sample project.

```bash
muninn run --focus -- cargo test
```

> `[1] exit=101 summary`<br>
> `FAIL check_discount src/lib.rs:3:5  left: 5, right: 7`

The test compared 5 with 7. Open `src/lib.rs` at line 3 to see which value it expected. The summary keeps the order of the operands and only shows [small integers or booleans](./docs/CLI.md#understanding-assertions).

When the suite passes, you get the exit code and the count.

<picture>
  <source media="(max-width: 600px)" srcset="./assets/focus-compact.svg" />
  <img src="./assets/focus.svg" width="100%" alt="In one Apple M4 test run, 2,134 output tokens became 11. The agent saw exit=0 and 250 passed." />
</picture>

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

## Run Git commands together

To see which files changed and by how much, join two independent commands with `:::`. They run in parallel and return in order. Leave off `--focus` when you need the contents of a successful command.

```bash
muninn run -- git status -sb ::: git diff --stat
```

When reading `git grep` results, look for headings like `truncated 2/69 lines`. Git returned 69 lines and only two complete lines fit in the preview. If you're looking for a function and don't see it, search for its name before concluding it's gone.

## What gets lost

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
