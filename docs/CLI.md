# Muninn CLI

See the [portable agent skill](../skills/muninn/SKILL.md), [IDE setup](./ADE_SETUP.md), [中文调用协议](../playbooks/code-mode.md) and [local storage model](../SECURITY.md). Commands below describe this checkout. Check `muninn --help` on older binaries.

## Try it

| Command | Result |
| --- | --- |
| `muninn guide` | Print the agent skill without discovering a repo or installing anything |
| `muninn demo` | Time two local commands and replay simulated IDE events in temporary projects |
| `muninn demo --html demo.html` | Create a stand-alone, interactive example with the same learning logic |
| `muninn recall --html project.html` | Snapshot active local compiler recoveries and current and archived project command revisions |

Choose a **new** HTML filename in an existing folder. Open the file locally. The example is synthetic. A project snapshot can reveal relative paths, diagnostic locations, dates and commands. It excludes manual notes, raw logs, source bytes, file hashes and pending candidates.

## Run checks

```sh
muninn run --jobs 4 --limit 256 --json -- git status -sb ::: git diff --stat
muninn run --flow --focus -- cargo fmt --check ::: git diff --check :then: cargo test
```

- Pass each argument separately. A standalone `:::` separates independent commands. With `--flow`, a standalone `:then:` starts a group only if its predecessor passed. Commands already running in a group finish. Without `--flow`, `:then:` is an ordinary argument.
- One batch accepts 1–16 programs, with 1–16 workers and a default of 4. The CLI validates batch syntax before launch. Children inherit the caller's environment, permissions and working directory. No interactive stdin or built-in timeout. Authorize each command separately.
- `--limit` accepts 1–65,536 UTF-8 bytes per program across both output streams. Metadata and JSON escaping cost extra. Normal previews keep the head and tail within 2,048 bytes by default. Use normal mode for data.
- `--focus` uses 384 bytes by default. It can return just the exit status for a successful command, plus recognized summaries and warnings. It scans for diagnostics and failing tests before falling back to excerpts. Lines longer than 2,048 bytes skip recognition. Summaries can omit important details.
- `--json` returns `elapsed_ms` and ordered `results` with `index`, `exit`, `elapsed_ms`, original `bytes`, `truncated`, `stdout`, `stderr` and optional `inconclusive: true`. A flow adds `skipped` with one-based indexes. A summary can set `truncated` even when it fits the budget.
- The first nonzero exit in input order wins. A launch error yields 127, a missing process exit code yields 1. With **both** `--flow --focus`, a group that exits zero with recognized evidence of failure or no tests stops the flow with exit 3. The child exit stays zero. Unknown formats may supply only an exit code.

## Recall

| Command | Scope |
| --- | --- |
| `muninn recall [--auto] [--global] [--archived] [--limit N] [--json] [words...]` | Three active facts by default. All search terms must match. Limit 1–20. Use `--auto` for learned facts only, `--archived` for retired revisions only |
| `muninn remember [--global] KEY "FACT"` | Save a decision of up to 160 characters. Reusing a key with different text archives the old revision |
| `muninn archive [--global] KEY` | Retire a manual fact. An unshadowed shared fact may become visible again |
| `muninn pin ["note"\|--show\|--clear]` | Pin a branch note of up to 120 characters in this worktree |
| `muninn status [--short\|--json] [--path WORKTREE]` | Read the [worktree handoff](./STATUS_SCHEMA.md). Short mode is silent when empty |

Automatic learning uses [standard commands](../crates/muninn-cli/src/memory/recipe.rs) at a Git root. Use `MUNINN_LEARN=project` to keep learned evidence within the repository or `MUNINN_LEARN=off` to disable learning and automatic recall. Manual notes are independent and take priority. Hints are history. They never trigger edits, checks or retries.

## Project tools

| Command | Result |
| --- | --- |
| `muninn init` | Preview project topology, detected languages and compatible IDEs without writing files |
| `muninn init --claude\|--codex\|--antigravity\|--project-rules` | Explicitly enable the selected integration or starter project rules |
| `muninn uninstall --claude\|--codex\|--antigravity\|--all` | Remove managed hooks, preserving later settings |
| `muninn doctor` | Inspect local Git, the Muninn home, legacy config and rules |
| `muninn brief [paths...]` | Inspect subprojects, exports, import-bound callers and the branch pin |
| `muninn check [files...] [--fast] [--json]` | Check code rules, caller signatures and affected subprojects. Fast mode skips subproject checks |
| `muninn undo [steps\|cp-id]` and `muninn redo` | Change worktree files using saved file states or shadow checkpoints. Run only on request |
| `muninn checkpoint [label]` and `muninn timeline` | Create or list shadow checkpoints without adding commits to your branch |
| `muninn rules list\|stats` | Inspect active global and project rules |
| `muninn lang list\|detected\|add NAME` | List built-ins, report detected languages or prepare the grammar directory |

The legacy `cm` alias prints a deprecation warning. Use `muninn` for new integrations.
