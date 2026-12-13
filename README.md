<div align="center">

<img src="./assets/logo.png" alt="Huginn & Muninn" width="88" height="88" />

# Huginn & Muninn

**One Rust binary for coding agents. Run independent commands together and recall project decisions across sessions.**

[简体中文](./README.zh-CN.md) · [Commands](#one-call-for-independent-commands) · [Memory](#keep-decisions-with-the-project) · [IDE setup](./docs/ADE_SETUP.md) · [Measurements](./playbooks/code-mode.md)

</div>

## Try it

On Windows, if you have the portable ZIP, extract it, open PowerShell in that folder and run `.\muninn.exe demo`.

From this checkout, install the CLI and run the demo. It measures two local commands, then shows how two projects answer the same question. The examples use temporary storage and clean up on exit. No repository, account, hook, or daemon is required to run the demo.

```bash
cargo install --locked --path crates/muninn-cli --bin muninn
muninn demo
```

To try the binary without installing, use `cargo build --release` and run `./target/release/muninn demo` or `.\target\release\muninn.exe demo` on Windows. These commands describe the current source tree. Check `muninn --help` if you have an older build.

```text
Temporary example    How do I test this change?
  Repo A    Memory [project #2] test: cargo test --workspace
  Repo B    Memory [global #1] test: cargo test
  archived  [project #1] test: cargo test --lib
```

## One call for independent commands

Any IDE that can launch a local process can use `muninn run`. Separate independent commands with a standalone `:::`. Each result includes its exit code, elapsed time, original byte count and output preview, in input order.

```bash
muninn run -- git status -sb ::: git log -1 --oneline
muninn run --json --limit 256 -- git ls-files ::: git diff --stat
```

- The default is four workers, with up to 16 commands per batch. Arguments go directly to each program. Stdin is closed and the caller controls timeouts. Run dependent writes separately.
- Each command shares a 2,048-byte UTF-8 budget across stdout and stderr. Long results retain the beginning and end with a `truncated` flag. Metadata and JSON escaping cost extra. Narrow the query if you need the middle of a log.
- In a [Windows measurement](./playbooks/code-mode.md) on this repository, four Git queries took a median of 122 ms in sequence and 66 ms in parallel. A 256-byte limit per command reduced the text returned from 5,837 to 369 tokens with `o200k_base`. A single short command still incurs launch overhead.

## Keep decisions with the project

Name a fact once. When a decision changes, save it under the same key to archive the old version. Saving identical text twice leaves the revision unchanged.

```bash
muninn remember test "Use cargo test --lib locally"
muninn remember test "Run cargo test --workspace before committing to include CLI integration tests"
muninn recall test
muninn recall --archived test
muninn archive test
```

| Purpose | Command | Visibility |
|---|---|---|
| Temporary handoff | `muninn pin "Check retries next"` | Current branch in this worktree, up to 120 characters |
| Project decision | `muninn remember refunds "Check the idempotency key before submitting a refund"` | Branches and worktrees of this repository |
| Shared practice | `muninn remember --global rust "Run cargo fmt --check first"` | All projects under the same local user, by explicit request |
| Search | `muninn recall [--global] [--archived] [--limit N] [--json] [words...]` | Defaults to three active results. A project key overrides its global namesake. No text on a miss |

Facts are limited to 160 characters. Only explicit saves go into long-term memory. Prompts, code and command logs are never mined for facts. Archives retain the original text. Keep credentials out of notes. See [storage and privacy](./SECURITY.md).

## Optional IDE hooks

Preview with `muninn init`. Choose `--claude`, `--codex` or `--antigravity` to install hooks. Muninn backs up existing settings and preserves subsequent changes on uninstall. The Orca panel uses read-only [status JSON](./docs/STATUS_SCHEMA.md).

- In a Git repository, a prompt that mentions a topic key of at least two characters can receive one matching fact. Project keys take priority over global keys. Hooks suppress repeat deliveries in the same session and skip archives.
- `muninn status --short` prints the handoff preview in at most 600 characters. It stays silent without a pin, external edit, unresolved failure or uncommitted AI edit.
- The pre-edit overwrite guard, cross-file caller checks, worktree warnings and undo still work. The transitional `cm` alias and legacy rule paths are covered in the [setup guide](./docs/ADE_SETUP.md).

## Command Reference

| Command | What It Does |
|---|---|
| `muninn init` | **Read-only preview** of monorepo sub-projects, languages, and detected harnesses (`0` files modified) |
| `muninn init [--claude\|--codex\|--antigravity\|--project-rules]` | Opt-in integration setup (skips if already installed; backs up to `.muninn.bak` first) |
| `muninn uninstall [--all\|--claude\|--codex\|--antigravity]` | Remove managed hooks and keep later edits. Restore original bytes when settings are unchanged |
| `muninn doctor` | Verify local Git, global home (`~/.muninn`), legacy `~/.cm` read-compat hints, and active rule counts |
| `muninn brief [paths...]` | Sub-project map, exported functions, import-proven callers, and active pinned note |
| `muninn status [--short\|--json] [--path <worktree>]` | Read-only worktree signals (blackbox preview, external edits, failures, denials, sibling worktrees) |
| `muninn check [files...] [--fast]` | Run TOML rules, import-proven cross-file caller checks, and touched sub-project checks |
| `muninn undo [steps\|cp-id]` / `muninn redo` | Per-file blob / shadow-Git revert & lossless edit restore (`git log` untouched) |
| `muninn checkpoint [label]` / `muninn timeline` | Record explicit shadow checkpoints and inspect undo/redo history |
| `muninn pin ["<one-liner>"\|--show\|--clear]` | Pin a `<=120`-character branch note at top priority in the session blackbox (`<git-dir>/muninn/pin.json`) |
| `muninn rules <list\|stats>` | Inspect `~/.muninn/rules.toml` & `.muninn/rules.toml` active rules |
| `muninn lang <list\|detected\|add <name>>` | Inspect 7 built-in AST languages, detected extended languages, or prepare `~/.muninn/grammars` |

---

## Pure-Rust Architecture & Further Reading

All 6 workspace crates enable `#![forbid(unsafe_code)]`:
- `muninn-protocol` · `muninn-recorder` · `muninn-polyglot` · `muninn-rules` · `muninn-timeline` · `muninn-cli`

Deep-dive docs: **[Architecture](./ARCHITECTURE.md)** · **[Setup Guide](./docs/ADE_SETUP.md)** · **[Hook Protocol Facts](./docs/HOOK_FACTS.md)** · **[Status JSON Schema](./docs/STATUS_SCHEMA.md)** · **[Security](./SECURITY.md)** · **[Contributing](./CONTRIBUTING.md)**

---

## Legacy v2.x Python Archive & License

The legacy v2.x Python codebase (15,000+ lines removed from `main`) is permanently archived under Git tag [`v2.x-python-legacy`](https://github.com/sixlycos/huginn-muninn/tree/v2.x-python-legacy).

Licensed under the [MIT License](./LICENSE).
