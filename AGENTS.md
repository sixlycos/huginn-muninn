# Huginn & Muninn for coding agents

One native Rust CLI. Read [the short skill](./skills/muninn/SKILL.md) or run `muninn guide`. Use the checkout's binary when testing changes. An installed `muninn` or legacy `cm` may be older.

## Batch preview

When someone asks for a batch preview, use only permitted reads of **their project**. Pick one question the batch can answer, such as what changed since the last commit or where a symbol is used. Do not install tools, change files or hooks, upload data or run the proposed commands.

Suggest one copyable `muninn run --limit 256 -- … ::: …` with independent, non-interactive reads. Use real paths and available tools. Explain what each command contributes and what a shortened result might omit. Keep dependent steps separate. Reserve `--focus` for diagnostics, as it can hide successful data reads. If there is no useful pair, say so. Stop at the proposal. Each command needs its own authorization before execution.

## Try this checkout

```sh
cargo run --quiet --locked --bin muninn -- demo
```

This measures two local commands and replays simulated hook events in temporary Git projects. Expect a current command, an archived version and, with sharing enabled, cross-project rechecks. For an offline replay, append `--html target/replay.html` with an unused filename. No installation or IDE settings change is needed.

## Everyday use

- Use the project's own checks when the change and test are clear. For unfamiliar dependencies, `muninn slice <symbol_or_path>` shows implementation, types, callers and tests. Use `muninn verify` to select and run affected checks or `muninn verify --fast` to preview without executing them. Review locale hints and test gaps. Honor required tests and project contracts. Keep `muninn contract check` for checking obligations independently.
- In the target Git root, `muninn status --short` shows handoff details when present. `muninn brief [paths...]` provides a lightweight sub-project export map.
- For independent, permitted reads use `muninn run --limit 256 -- git status -sb ::: git diff --stat`. For checks use `--focus`. Add `--flow` to gate later groups with `:then:`. Authorize each program individually. Follow the [runner protocol](./playbooks/code-mode.md).
- Supported checks learn automatically. Never run commands just to teach. Verify suggestions in the current checkout. Reserve `remember` for explicit decisions and `--global` for notes intended for all local projects.
- See the [CLI reference](./docs/CLI.md) for evidence, archiving, rules, checkpoints and undo. Project reports may contain paths. Keep them private.

## Setup only on request

Build with `cargo build --release --locked`. The executables live in `target/release`. Use `muninn doctor` to check an installation. Always preview with `muninn init` first. It writes no files.

Enable only the requested target with `muninn init --claude`, `muninn init --codex-workflow` (project checks and receipts), `muninn init --codex` (full user-level recording), `muninn init --antigravity` or `muninn init --project-rules`. See [setup, backups and removal](./docs/ADE_SETUP.md). Remove one integration with the matching uninstall flag. Reserve `muninn uninstall --all` for an explicit request to remove all managed hooks.

## Verify changes to this repo

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

Keep hook and learning tests in temporary homes. See [contributing](./CONTRIBUTING.md).
