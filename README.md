<h1 align="center">Huginn &amp; Muninn</h1>

<p align="center"><strong>Edit-ready code slices. Parallel commands. Affected-cone verification.<br>One local Rust binary for Claude Code, Codex, and Antigravity — zero model calls.</strong></p>

<p align="center">
  <a href="./README.zh-CN.md">简体中文</a> ·
  <a href="#try-it">Try it</a> ·
  <a href="#causal-slice-and-affected-cone-verify">Causal engine</a> ·
  <a href="#real-world-repository-benchmarks">Real-world numbers</a> ·
  <a href="./docs/ADE_SETUP.md">Install</a> ·
  <a href="./docs/CLI.md">CLI reference</a> ·
  <a href="./docs/BENCHMARKS.md#version-050">Reproduce</a>
</p>

<picture>
  <source media="(max-width: 600px)" srcset="./assets/focus-compact.svg" />
  <img src="./assets/focus.svg" width="100%" alt="In one Apple M4 test run, 2,134 output tokens became 11. The agent saw exit=0 and 250 passed." />
</picture>

When you already know the edit and its test, use the project's own command. Use Muninn when the scope is uncertain, tests are hard to select, or related files are easy to miss. These tools run locally.

- **Trace an unfamiliar change (`muninn slice`)** — Inspect code, types, callers, co-changes and checks within a default budget of about 1,400 tokens. Follow up where evidence is missing.
- **Check affected work (`muninn verify`)** — Run affected tests and type checks or reuse valid proofs. Use `muninn verify --fast` for a preview without running tests. Both modes can flag new differences between locale files for review. With a supported edit hook enabled, Muninn can point out lost navigation or form fields, an expectation that still uses a removed value, or a boundary change with a related test. [These optional reminders](./docs/CLI.md#previewing-checks-and-reviewing-locale-changes) also cover declared partners and locale differences.
- **Batch commands and remember fixes (`muninn run` & `muninn recall`)** — Run independent reads in parallel with `:::`, pick failing assertions out of noisy logs with `--focus`, and surface compiler fixes already verified on your machine.

`git diff` doesn't need to wait for `git status`. In one shell call, an agent checks the current branch, staged and unstaged changes, and the latest commit:

```bash
muninn run -- git status -sb ::: git diff --stat ::: git diff --cached --stat ::: git log -1 --oneline
```

That's **Huginn** at work. Separate independent commands with `:::` to run them in parallel; results come back in the exact order you wrote them. [See how long these four queries took in Codex](./docs/BENCHMARKS.md#one-tool-call-in-codex).

For tests and typechecks, add `--focus` to extract failing cases out of a long log. When a type mismatch repeats, **Muninn** checks local verification history and prints [the edit that passed the last check](#how-muninn-remembers-a-fix) right below the error. In [Orca's read-only panel](./docs/ADE_SETUP.md#3-orca-read-only-panel--multi-worktree-reminders), you can inspect changed files and failed checks across active worktrees.

## Try it

Want to measure what Huginn & Muninn saves on **your own repository's commit history** before changing any workflow or installing hooks? Run one read-only replay at your Git root:

```bash
muninn impact --html impact.html
```

It replays recent non-merge commit diff hunks against your local AST and import graph, generating a standalone offline HTML report that compares full-file reads and full-suite runs against 5-layer causal slices and affected-cone verification (static-asset and doc-only commits are separated automatically so they never inflate the ratio).

If you don't have `0.5.0` installed yet, you can run the interactive two-project memory demo straight from source with Git and Rust:

```bash
git clone https://github.com/sixlycos/huginn-muninn.git
cd huginn-muninn
cargo run --quiet --locked --bin muninn -- demo
```

The demo creates two temporary projects so you can watch a verified fix in the first project turn into a one-line hint in the second. Your editor settings stay untouched.

To measure when the project hook intervenes, run `cargo run --quiet --locked --bin muninn -- replay examples/replay.json`. These six labelled examples run offline without a model. [Compare two builds on the same events](./docs/REPLAY.md) to see added, lost or changed hints and how often quiet controls stayed quiet.

Once you've [installed the `muninn` binary](./docs/ADE_SETUP.md#1-install-the-muninn-binary), try this read-only prompt in any repo — no hooks required:

> Read the output of `muninn guide`. Use `muninn slice` to inspect a symbol's implementation, types, callers, and covering tests in one turn, or use one `muninn run` call to check the current branch, staged and unstaged changes, and the latest commit. Leave the files untouched.

<details>
<summary>Downloads and upgrades from 4.x</summary>

Version numbers restarted after 4.0.0. This page describes **0.5.0**. Choose v0.5.0 on [Releases](https://github.com/sixlycos/huginn-muninn/releases) and check `muninn --version` after installation. If you only see 4.x, try the source demo above. Automatic test permissions need fresh approval. [Upgrade and rollback instructions](./docs/ADE_SETUP.md#upgrading-from-4x)

</details>

## Causal slice and affected-cone verify

To inspect an unfamiliar module, pass a symbol, `Owner::method`, `path:start-end`, a file path or no argument for uncommitted hunks. The slice combines syntax, Git history and repository contracts.

```bash
muninn slice discover_git_repo
```

Here is the condensed output from this six-crate repository (`~1,673` tokens instead of reading 9 full files / `~70,068` tokens — `41.9x` leaner, served in `<50 ms` warm by an on-demand per-repo micro-kernel that exits to `0 MB` after ten idle minutes):

```text
[Causal Slice · `discover_git_repo`] ~1673 tokens (replaces reading 9 files / ~70068 tokens · 41.9x leaner)

[2/5 Focal Implementation]
  fn `discover_git_repo` (crates/muninn-recorder/src/git_store.rs:28-67)
  fn `resolve_common_git_dir` (crates/muninn-recorder/src/git_store.rs:69-80)   # coupled local helper
  • Also in file: fn read_head_and_branch [L83-L102], fn compute_blob_oid [L142-L154], ...

[3/5 Boundary Types]
  struct `GitRepoPaths` (crates/muninn-recorder/src/git_store.rs:19) { repo_top, git_dir, common_git_dir }

[4/5 Proven Call Sites · 40 sites across 9 files (21 prod in 8 files, 19 test in 4 files) — showing 8]
  • By export: discover_git_repo (19 prod, 19 test), git_store (2 prod, 0 test)
  crates/muninn-cli/src/handoff.rs:10 in `current_git_branch` -> uses `discover_git_repo`
  crates/muninn-cli/src/hook.rs:142 in `extract_edited_file_paths` -> uses `discover_git_repo`
  ...

[5/5 Coupled Twins & Minimal Verifiers]
  ✓ run: `muninn verify crates/muninn-recorder/src/git_store.rs`
  ✓ run: `cargo test -p muninn-cli duplicate_hook_payloads_are_idempotent_across_writes_and_undo`
```

Notice what didn't require a second turn: private same-file helpers called by the target function are pulled automatically, production call sites are diversified across files and re-export hops instead of letting one noisy caller fill the budget, and Layer 5 stays under 80 tokens instead of dumping hundreds of test filenames.

After an edit, `muninn verify` executes only the test and typecheck targets inside the modified causal cone:

```bash
muninn verify
```

Partial test runs are only useful if they don't hide breakage. `muninn verify` closes common false-green gaps out of the box:

- **Polyglot static + runtime dependency cone** — Built-in Tree-sitter resolution across TypeScript, TSX, JavaScript, Astro/Vue/Svelte (frontmatter and `<script>` blocks), Python, Go (`go.work`), and Rust (`super`/`self`), including recursive `tsconfig` `extends`/`references`/`paths`, monorepo workspace packages, barrel re-exports, Next.js `fetch('/api/...')` route edges, plus runtime Python `sys.audit` and worker-thread-safe Node.js `--import` dynamic file tracing.
- **Fail-closed contract and deleted-export guards** — Diffs removed exports against `HEAD` so orphaned callers are caught immediately, blocks on violated `[[twins]]` rules or malformed `.muninn/contracts.toml` files, and shares BLAKE3 Merkle proofs safely across sibling Git worktrees.
- **Green-baseline failure subtraction** — When a check fails, `muninn verify` subtracts passing baseline log templates rather than slicing blindly to 256 bytes, preserving string assertions, middle-of-log domain errors, and a 5-line source frame around the failure site.

| Earlier verification benchmark (Apple M4) | Median wall time | What ran |
| --- | ---: | --- |
| Full workspace suite (`cargo test --workspace --offline --locked`) | 53,039.6 ms | All 25 test targets |
| `muninn verify` on one affected integration target, uncached | 2,232.3 – 7,209.0 ms | 1 of 17 targets (`7.4x – 23.8x` faster) |
| `muninn verify` when the causal cone's BLAKE3 Merkle proof matches | **42.4 ms** | 0 subprocesses (`1,252x` faster) |

**Check what ran.** A missing test link is advisory. A named test without a valid result returns `incomplete` (exit 4). A failing check takes priority (exit 1). Type checks and cached results are shown separately. Follow the project's own suite setup for any gaps. See [verification evidence](docs/CLI.md#reading-verification-evidence).

**Check both ends of a format change.** When a writer and reader in one file previously agreed, a [round trip hint](docs/CLI.md#local-relationship-checks) can flag swapped fields or mismatched delimiters. The check runs locally without executing project code.

**See what the assertion checks.** A test can pass by comparing an unchanged field. For supported Python, JavaScript and TypeScript changes, Muninn can point from the changed line to the assertion and identify a missing comparison or a case supplied by the test itself. [Read the evidence](docs/CLI.md#what-the-assertion-checks). This uses existing checks and adds no test runs.

**Discover a changed assumption.** Muninn can flag an uncovered cutoff, a record missing a common field, a lost template placeholder or a partial text update. [See how it compares revisions](docs/CLI.md#discovering-changed-assumptions) and [score a defect alongside its repair](docs/REPLAY.md#score-a-defect-and-its-repair).

**Follow a field across files.** Muninn can connect a returned value to a downstream comparison through named wrappers, field renames and simple conditional mappings. The optional Node diagnostic records which fields were actually read and where values changed along the way. [Static links and observed reads](docs/CLI.md#following-a-field-across-files).

**Challenge a passing test.** When a patch replaces a nonempty check with one that accepts empty results, the edit hook can point to the assertion. In a trusted checkout, [`muninn verify path/to/file.test.js --mutate`](docs/CLI.md#challenging-a-passing-test) prioritizes those weak spots and can flag two functions tested separately. Only this explicit request runs up to two extra copies of the Node test.

**Review before sharing.** Related copy and co-edits appear as suggestions. Independent checks can strengthen or weaken a reminder. `muninn contract export` now reviews candidates without changing shared rules. Only use `muninn contract twin ... --shared` after the project owner approves that specific pair.

## Historical repository benchmarks

These figures predate the changes to test discovery, verification evidence and slice ranking. Replay ratios and estimated slice sizes do not measure total agent token use or task time.

Synthetic fixtures rarely look like production monorepos. Below are offline measurements from three real repositories on Apple Silicon (`muninn` 0.5.0, replaying the latest 12 non-merge commits per repo at the default `1,400`-token slice budget, `~4` UTF-8 bytes per token). Pure static-asset and doc-only commits are excluded from both ratios, and context reduction counts only files actually represented in each slice:

| Repository profile (indexed scope) | Code commits in 12-commit window | Context reduction (represented files → slice) | Redundant test targets skipped | Verification & edit-readiness notes |
| --- | --- | ---: | ---: | --- |
| **Production Next.js + TypeScript web app**<br>`2,151` files · `15,751` symbols · `508` test files | 9 / 12<br>(3 static excluded) | **28.0x**<br>(`226,055 → 8,082` tokens) | **96.4%**<br>(`166 / 4,572` woken) | Single-module verify (`9 / 508` targets + TS check): **`11.5 s` cold → `2.4 s` warm** Merkle cache hit |
| **Production Astro + TypeScript content site**<br>`833` files · `3,565` symbols · `262` twin rules | 5 / 12<br>(7 asset commits excluded) | **8.4x**<br>(`25,459 → 3,013` tokens) | **80.0%**<br>(`3 / 15` runs) | Parses `.astro` frontmatter & scripts while marking pure asset commits `Static` |
| **This repository (6-crate Rust workspace)**<br>`73` files · `1,230` symbols · `52` twin rules | 7 / 12<br>(5 doc commits excluded) | **15.2x**<br>(`119,624 → 7,861` tokens) | **38.9%**<br>(`77 / 126` targets) | Cross-crate edits wake covering integration suites; warm proof hit in **`42.4 ms`** |

**Zero-tool blindfolded agent edit check (`3/3` first-try patches passed).** On an isolated clone of the 2,151-file Next.js + TypeScript codebase above, three fresh agent sessions had every file-read and search tool disabled and received only a single `muninn slice` output (`1,400`-token budget) for three real tasks: preserving URL `#hash` fragments across a redirect helper, refactoring a cookie helper's security flags (where Layer 4 call sites exposed a browser `document.cookie` reader in another component that would have broken without backward-compatible options), and updating a shared configuration across 25 files and four locales. All three agents produced exact drop-in patches with zero extra reads, passing all `15/15` unit tests in `805 ms`.

## Choose how many commands run at once

Skip the staged diff from the opening example and you have three commands left. Pass `--jobs 2` to run at most two at a time. The third starts as soon as either of the first two finishes.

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

Leave `--focus` off when reading a diff — a successful command might return just an exit code in that mode. For tests and type checks, add `--focus` to pick out failing tests and error locations. Here's what we got from four small projects on a Mac.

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
| Same logs with `--focus` | 17 of 18. It missed an unrecognized custom error in the middle of a log (which `muninn verify` recovers by diffing against a saved green baseline). |
| Four Git queries | 19 of 265 complete lines. The function definition we wanted was missing. |

![Complete diagnoses out of 18 cases across nine byte limits. Both modes reach 18 at 8,192 bytes.](./assets/diagnostics.svg)

For Git queries, `truncated 2/69 lines` means only two of 69 lines made it through in full. If a function seems to be missing, slice it directly with `muninn slice` or search by name. This experiment measured which clues survived under strict byte caps; it does not predict how often a model will fix an arbitrary bug.

[Git preview sizes](./assets/git-preview.svg) · [Reproduce the benchmarks](./docs/BENCHMARKS.md#version-050)

## Local checks for lost relationships

On supported edits and delivery checks, Muninn compares the previous and current file. It can flag a link reduced to plain text, a missing fragment target, a newly visible escape or two prices for the same item that used to agree. It gives the current agent a short local hint. The hooks never request another model or grant permission to run a command.

Muninn can also flag a removed JavaScript or TypeScript declaration that still has readers, a new dangling reference between static configuration lists, or a removed link to an unchanged page with the same filename in a neighboring directory. It uses local syntax and Git evidence. It never starts a project linter on save.

For simple integer predicates it can show one input that changes the result. For local state changes it can suggest checking an early return that now follows a state write.

`muninn verify --json` separates test links from execution evidence. A changed test alone cannot prove a pass. Repeated repairs can raise a hint’s priority without creating a rule. [See examples, privacy and limits](docs/CLI.md#local-relationship-checks).

## What stays on disk

The workspace compiles under `#![forbid(unsafe_code)]` and makes zero model or telemetry calls. Causal indexes and shared Merkle proof caches live under `<common-git-dir>/muninn/`. Automatic records can include relative paths, error locations, and check commands; they exclude source text, patches, and raw logs. Automatic records shared across local projects omit project paths.

Commands inherit your permissions. Plain `muninn run` has no built-in sandbox or timeout. Even a short summary can contain sensitive text. [Security and privacy](./SECURITY.md)

If `--focus` missed the line you needed, [show us a small example](https://github.com/sixlycos/huginn-muninn/issues/new?template=bug.yml) with made-up data. Keep real logs private.

[Contributing](./CONTRIBUTING.md) · [Suggest a use case](https://github.com/sixlycos/huginn-muninn/issues/new?template=use-case.yml) · [Report a security issue](./SECURITY.md#reporting-a-security-issue) · [MIT](./LICENSE)
