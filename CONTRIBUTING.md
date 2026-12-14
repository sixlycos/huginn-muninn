# Contributing to Huginn & Muninn

English and 简体中文 are both welcome. You can help without a Rust toolchain.

第一次参与？可以直接[反馈问题](https://github.com/sixlycos/huginn-muninn/issues/new?template=bug.yml)或[描述使用场景](https://github.com/sixlycos/huginn-muninn/issues/new?template=use-case.yml)。用虚构数据说明运行了什么、看到了什么、还缺哪一行。请勿上传原始日志、私有路径和凭据。涉及泄露或越权执行，请先看[安全反馈说明](./SECURITY.md#reporting-a-security-issue)。

## A useful first issue

If `--focus` missed an error, search [existing issues](https://github.com/sixlycos/huginn-muninn/issues) for the tool name. If you can't find the case, [open a bug](https://github.com/sixlycos/huginn-muninn/issues/new?template=bug.yml). Include the version, platform, command and byte limit. Substitute invented names and values. Show which field a reader needs to act on the failure.

For example, a test runner might print `FAIL sample_test src/lib.rs:3:5` between two long sections of progress messages. If the preview loses the file and line, tell us where the failure appeared and the smallest limit that kept it. A few synthetic lines and a repeat count are enough.

[Propose a use case](https://github.com/sixlycos/huginn-muninn/issues/new?template=use-case.yml) if the CLI doesn't handle your workflow yet. For a suspected data leak or permission bypass, use the [security reporting instructions](./SECURITY.md#reporting-a-security-issue).

## Your first pull request

1. Fork the repository. Clone your fork and create a short-lived branch from the current `main`.
2. Run `cargo run --quiet --locked --bin muninn -- demo` in the checkout with stable Rust and Git installed. The demo uses temporary projects.
3. Make one focused change. For a bug, add a failing regression test first. For example, run `cargo test --locked -p muninn-cli --test run` while working on the [runner](./crates/muninn-cli/tests/run.rs).
4. Check the change locally. Open a pull request against `sixlycos/huginn-muninn:main`. Include the result before and after, the checks you ran and anything still untested.

提交代码时，请在自己的 Fork 里从 `main` 新建分支，一次解决一个问题。修复缺陷先加能复现的测试。提 PR 时写清前后变化、验证结果和未覆盖的平台。只改首页时，记得同步中英文并检查手机上的图片和换行。

## Local checks

For changes to the READMEs, keep English and Chinese examples in sync. Run `cargo test --locked -p muninn-cli --test entry_points --test demo` to check local links, public command names and the demo. Open the rendered pages at phone and desktop widths.

For Rust changes, run the same checks as CI from the repository root.

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo run --quiet --locked --bin muninn -- demo
```

For the read-only Orca sidebar, run `orca plugin test adapters/orca-plugin`. The CLI embeds [the agent skill](./skills/muninn/SKILL.md) at build time. Use the [benchmark fixtures](./docs/BENCHMARKS.md) to measure timing, output length and diagnostic coverage separately.

## What to protect

- Keep the runtime a single native Rust binary with `#![forbid(unsafe_code)]`. It must work offline without a resident service, Python or Node.
- Use temporary repositories and isolated homes (`MUNINN_TEST_HOME` and `tempfile::TempDir`) for tests. Never install test hooks into a real user configuration.
- Check the diff for personal names, private paths, project identifiers, secrets and raw logs. Secret scanning can miss them.
- Follow the [code of conduct](./CODE_OF_CONDUCT.md) in reviews and discussions.
