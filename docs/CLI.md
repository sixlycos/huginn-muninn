# Muninn CLI

See the [portable agent skill](../skills/muninn/SKILL.md), [IDE setup](./ADE_SETUP.md), [中文调用协议](../playbooks/code-mode.md) and [local storage model](../SECURITY.md). Commands below describe this checkout. Check `muninn --help` on older binaries.

## Causal slice, verify, contracts and impact replay

| Command | Result |
| --- | --- |
| `muninn slice [TARGET] [--budget TOKENS] [--json]` | Return a 5-layer causal slice (focal implementation, cross-file boundary types, proven call sites, coupled twins, and minimal verifiers) within the token budget (default 1400) |
| `muninn verify [FILES...] [--fast] [--no-cache] [--json]` | Run in-memory contract/caller checks and execute only affected test targets (tracing Rust crates and Python/Node dynamic file reads), reusing BLAKE3 Merkle proofs and diffing failures against green baselines |
| `muninn verify TEST --mutate [--json]` | Check one passing Node test file with up to two extra diagnostic runs in temporary copies |
| `muninn verify --log HANDLE [--lines START:END]` | Read lines from a saved local failure log without rerunning the test command |
| `muninn contract [list\|check\|twin\|invariant\|human-fix\|export]` | Inspect or evaluate declarative repo contracts (`.muninn/contracts.toml`, zero shell commands, sorted for conflict-free merges) and local suggestions |
| `muninn impact [--commits N] [--html NEW_FILE.html] [--json]` | Replay recent non-merge Git commits against the local causal graph and export an offline interactive HTML savings report |
| `muninn eval [--json]` | Run offline Markdown memory vault replay evaluation (loads `<vault>/.config/eval_cases.json` when present) |
| `muninn kernel [status\|stop] [--json]` | Inspect or stop the per-repo on-demand micro-kernel (spawns automatically, exits to 0 MB after 10 minutes idle) |

### Reading verification evidence

| Result | Exit | Meaning |
| --- | ---: | --- |
| `passed` | 0 | Selected tests passed or had valid proofs. Check `cached_hits` and `executed_runs` for process counts. |
| `no_tests`, `checks_only`, `preflight_only`, `not_applicable` | 0 | No test result is claimed. Review the project checks and the reported gaps. |
| `failed` | 1 | A check failed, an explicit path was invalid or a preflight obligation was broken. Look for incomplete items too. |
| Invalid invocation | 2 | Fix arguments or configuration. |
| `incomplete` | 4 | A named test lacks a file-specific result. This includes skipped tests and explicitly requesting a test with `--fast`. |

A directory or a changed production file requests impact analysis. A test file named directly requests evidence for that file. In JSON, `requested_tests` preserves that distinction. Read `incomplete_tests` for unfulfilled requests, `test_links` for file associations, `unmapped_files` for missing associations and `project_gaps` for unresolved project setup. `ok` reflects the exit status. Only a test result provides test evidence. `selected_verifiers` counts selected targets, which may share a process. `test_targets`, `typecheck_targets` and `other_checks` separate the kinds of results. A real failure takes priority over incomplete requests. Direct `muninn verify` children retain this distinction in batch JSON and receipts. Another program exiting 4 still counts as a failure.

Where a Node project specifies test groups, loaders and ordering, Muninn narrows only understood file selection. An opaque setup, a separate database suite or a file outside those selectors may require the original project entry point. Review its prerequisites and authorization before running it. Keep your release checks. An exit of 0 alone does not establish business coverage.

### What the assertion checks

Suppose a function returns an ID and a rank. The patch changes the rank calculation. A passing test compares the ID. Muninn can point to both lines and suggest checking the changed field. For a changed branch on an input field, a hand-built example tells us which input the test supplied. Whether the upstream code actually produces it remains a separate question.

In `verify --json`, join `questions` to `observations` by `source` and `slot` within one report. A question identifies a changed input comparison or returned field and its line. A missing observation means no matching direct assertion was recognized in the inspected tests. For each test and question, the strongest recognized comparison carries two separate kinds of evidence.

- `observes` describes syntax. `other_field` compares another result field. `other_case` supplies a different literal for the compared input field. `fixture` supplies the literal in the branch. `call_input` passes a call result whose actual value is unknown. `field_comparison` checks the changed field. None establishes execution of that line.
- `target` reports the linked test target's own `planned`, `passed`, `cached`, `group_only`, `failed` or `not_run` status. An individual pass can surface one comparison gap in the terminal. Associations are discarded if the source or test changed during the run. The check plan, proofs and exit status stay independent.

With the Codex project workflow or full Codex/Claude hooks, a successful local edit can leave a question for a later check in the same turn. The host must supply stable session and turn identifiers (a matching prompt ID also works for full Claude hooks). Muninn sends at most one verification gap per turn under ordinary use. It never schedules project checks or blocks completion.

A direct Node or pytest command can name several tests. Muninn considers the strongest comparison for each changed fact across the selected files before speaking. A planned comparison can quiet later advice while the source and test match. A simple quoted inline check can also establish intent. A nearby test found during a suite, typecheck or delivery review cannot establish that the agent selected it. For a project check wrapped by Huginn, a hint waits for a successful, conclusive command and matching source and test snapshots.

A file-specific syntax check and a delivery check on the same revision can together prompt a comparison of a single changed return field, in either order. This requires a pre-existing field and no recognized matching assertion. Repeating a syntax check alone adds no evidence. These observations record intent only. Source changes reset the pair. Ending the turn clears the pending questions.

The advisory can recognize literal paths in `git diff --check -- file`, including HEAD and staged scopes, and short chains of supported checks joined by `&&`. It can skip plain Git status and log reads inside a chain. It considers at most six checks, with no shell evaluation. An unsupported segment cancels the whole chain analysis. This recognition is independent of command authorization and rewriting. See the [timing controls](../examples/replay-timing.json) for examples.

The parser handles a subset of JavaScript, TypeScript and Python. It looks for named functions, direct field comparisons against literals, returned object or dictionary entries, named imports and simple equality assertions. Dynamic calls, aliases through other modules, complex fixtures and framework setup can hide relevant evidence. The edit path tracks up to four eligible sources per patch and eight questions per source. Parsing skips files over 96 KiB and has local time and node limits. Hook checks read at most ten eligible files, including current sources and nearby tests. The CLI can use the existing verifier's test links. No coverage instrumentation or extra project execution is involved.

### Discovering changed assumptions

A pair of numeric guards can cover a cutoff exactly once. Changing one operator can leave that input uncovered or make both conditions true. Muninn can point to the two declarations and suggest checking equality. A new difference can be intentional.

The same local comparison also looks for a record missing one previously common field, a template losing a shared named placeholder such as `{time}`, or one copy of a longer string retaining its old value while the others change together. These checks require a group of at least three comparable records or messages. They use named declarations and plain collections in supported JS, TS, Python and JSON, plus selected unique HTML elements and metadata for text comparison. Dynamic keys, ambiguous declarations and irregular shapes can hide changes. Numeric checks cover the first two simple returning guards on one identifier at the same integer cutoff.

Whole-diff delivery checks and plain commits can show a source comparison after higher-priority checks, within the existing one-gap-per-turn limit. This analysis uses tracked snapshots and reads no callers. It skips files over 96 KiB and compares up to 384 KiB of combined input per check. Ordinary reads and edit notifications do not run it.

In `verify --json`, optional `discoveries` give the source, affected line, related line and reason. Optional `change_points` list up to 32 locations of changed text, regular expressions, numeric guards or literal returns with a stable counterpart in the previous revision. These locations can help select a test even when there is no reason to interrupt the agent. Neither list grants a pass, changes the test plan or records literal values. Both are discarded for files that change during verification.

### Following a field across files

Suppose a producer returns a record with a string status. A consumer checks that status before taking a branch. If one side changes, a test checking only that the result exists may still pass. The project hook can point to both ends when changing one side breaks a previously matching comparison. A direct comparison of the composed result can quiet that reminder while the same path, including its intermediate files and test, stays unchanged. This represents check intent only.

In `verify --json`, `static_links` describes source relationships. Match `changed` and `slot` to a question's `source` and `slot`. Each entry includes the return and comparison locations, the connecting file and call line, and whether the connection comes from production code, a presence check or a direct comparison. The optional `through` array lists forwarding calls, field projections and conditional selections by file, line and kind. `same_literal` and `different_literal` compare the final string after those steps with the branch literal. `lost_match` means the previous version of the edited site yielded a match and the new one differs. This can be deliberate. No branch execution is implied. Editing any file in the path during verification discards the association.

For synchronous JavaScript, TypeScript and Python, Muninn follows explicit named imports, including aliases, in nested calls and adjacent bindings. It traces a compared field back to one returned string, then applies the old and new mappings in order. A rename can preserve the value. A string comparison with two literal alternatives can send two different inputs to the same output, which leaves the reminder quiet. Unknown conversions, spreads, unresolved calls and ambiguous bindings break the path. Each route has at most six calls including simple forwarding wrappers. The hook considers up to four routes and reads at most four extra named files within its existing file budget. It never searches for callers.

The optional Node control described below reports `mutation.field_reads` independently. An entry connects the line producing a field with a strict equality comparison in another file. `reads` counts actual reads through the same returned object passed as an argument. `same_value` counts reads equal to the emitted value under `Object.is`. `matched_literal` counts reads equal to the comparison literal under JavaScript strict equality. Counts can differ after a write. Repeated reads count separately. Copies and independently constructed objects have no shared identity. This diagnostic supports selected plain object literals and direct parameter property comparisons.

When a new object carries a transformed field, `operands` shows up to the last four observed steps in order. Each records a `source` and `output` location. `retained` counts how often the input still equalled its previously returned value at the point of use. `converted` counts how often the output differed from that input under `Object.is`. A conditional records only evaluated operands. A method call can change a value even when the following comparison succeeds. Copies, computed keys or multiple evaluated field operands can leave an earlier step unknown. An operand shows a read during evaluation and cannot establish causality or assertion coverage. Missing observations are inconclusive. This uses the existing disposable control run and adds no test execution.

### Challenging a passing test

Use `muninn verify path/to/file.test.ts --mutate --json` only when the project and test are trusted and safe to repeat. Choose one file selected by a direct `node --test` project command. The configured `--import tsx` loader and test concurrency are supported. Opaque scripts, custom setup, chained groups and multiple eligible files can leave the diagnostic skipped. Ordinary verification and hooks never enable it automatically. It cannot be combined with `--fast` or saved logs.

The selected test runs fresh in normal verification. After a passing check, a control replay observes supported synchronous JavaScript and TypeScript module functions. Selecting a mutation requires at least two different prior outputs found as later inputs, matched by exact string value (4–2048 UTF-16 units) or object identity. Equal strings alone cannot establish causality. Each replay has a 15-second ceiling or the shorter verifier timeout.

The control can also observe operands of direct Node `assert` calls in the test file. For example, `assert.ok(rows.every(isValid))` passes for an empty array. A second replay prioritizes a connection with such a check over a busier connection. It replaces nonempty array or string results with an empty value. When only some inputs have an identified weak check, a temporary selection of up to 128 input tags can narrow the change to those inputs. A recognized direct comparison on the same sample cancels its weak classification. Without specific evidence the diagnostic can still try a whole connection, favoring files under inspection and more distinct inputs. A missing comparison only breaks a tie.

The optional JSON `mutation` object includes `candidate_count`, `selection` (`empty_compatible`, `no_direct_comparison` or `observed_flow`), `assertion_line` when available, source locations, operation, distinct inputs seen in the control, inputs actually changed, extra runs and elapsed milliseconds. The ranking alone cannot establish a gap. Normal test status, exit code, proof cache and execution counts exclude diagnostic results.

An optional `unobserved` hint locates a simple exported function that passes one function's output to another in the loaded modules. Both ends ran with multiple distinct values but the control saw no matching transfer. This can accompany `no_flow`. Muninn never calls that function to manufacture an example. Check whether this test should exercise the connection.

Separately, the edit hook can flag a direct `apply_patch` replacement of a known nonempty assertion with a check that accepts an empty result on the same expression. It uses the old and new test source only. A remaining recognized comparison can suppress the hint. Custom assertion libraries and complex edits may not be recognized.

| Mutation status | What it means |
| --- | --- |
| `survived` | The changed result went undetected. Check whether that result matters to the contract. |
| `caught` | The changed behavior triggered an assertion failure. This is evidence for one specific change. |
| `no_flow` | No supported mutation had enough observed inputs. Field reads may still be available. |
| `skipped` | The project check did not pass or there was no single supported target. |
| `inconclusive` | A replay or transcript was incomplete, inconsistent or failed without clear assertion evidence. |

The two fresh copies contain selected dependencies, concrete file reads and minimal package metadata. Type-only declarations may be omitted from source modules. External dependencies can still have side effects. See [trust boundaries](../SECURITY.md). Test code that reads its own source, needs an external service, relies on runtime state or produces unstable values may not replay faithfully.

### Previewing checks and reviewing locale changes

When an edit already has a known project check, run that check directly. For uncertain scope, `muninn verify --fast` lists the planned tests, type checks and other checks under `preview` in JSON. It uses the same selection rules as full verification, including declared checks and separate project suites. It runs preflight checks only. Execution counts, selected execution units, proof hits and test evidence stay at zero. Explicitly naming a test still requires evidence and returns 4 on a preflight with no other failures. The terminal shows up to three test labels, prioritizing direct importers and then matching file stems. The plan preserves project order.

On the first scan, selection follows recognized file references through importers. Only paths under inspection trigger general ancestor directory watches. For recognized dynamic module loaders, selection also follows indexed modules under the observed directory. Custom loaders can still require explicit tests. Cached dependencies can preserve links to deleted files. Recorded reads from a previous test group can add the whole group when an individual reader is unknown.

Both modes can emit `locale_reviews` for inspected files with uncommitted changes. Each item gives the edited file, field, change kind and peers to review. It does not change the exit code, add a dependency, or record a rule. A hint identifies a difference without deciding which version is correct.

- For JSON under `messages`, `locales`, `lang`, `translations` or `i18n`, sibling language folders with the same relative path are compared by string key and simple named placeholders such as `{count}`. Values and translations are omitted. Arrays, complex message syntax and general translation quality are outside this check.
- For HTML with a language declaration, a page and its language-prefixed siblings are compared by unique RFC 3339 instants in `data-*` attributes, alternate URLs for the same `hreflang`, and simple `?v=` revisions on the same root-relative script or stylesheet path. Equivalent instants with different offsets agree. Display text and ambiguous repeated fields are excluded.
- A peer must still have the prior field shape from HEAD. The scan is best-effort and bounded to four families, 24 candidate files of up to 300 KiB each, and 12 grouped suggestions. It skips ignored, untracked, private and symlinked input. No hints do not establish full localization coverage.

With a supported post-edit hook active, there is no extra command to run. The project Codex workflow checks declared partners first. Both the project workflow and the full editing hook can surface a regression or locale hint. A partner saved or staged earlier counts. A translation difference must also be visible in this edit, using a pre-edit snapshot or a uniquely reversible patch. If that evidence is unavailable the hook can stay silent. Ordinary Codex code edits without matching pair rules skip locale discovery. A single complete translation line whose keys and placeholders stay the same can skip it too.

Regression reminders compare a known earlier version with the saved file. They can point to the following evidence.

- Static HTML and simple JSX can show a link or field reference losing its target, at least three local links and half of all distinct targets disappearing while the sections remain, or a sharp drop in named form controls. Form names and JSON object keys must shrink from at least three entries to a subset no larger than one third. Dynamic markup, arrays and whole-file deletions can escape detection.
- [Local relationship checks](#local-relationship-checks) can flag a lost link label association, a newly exposed escape or a divergence in structured values.
- A project invariant that starts failing can identify an existing requirement. A positive assertion can still mention a quoted literal removed from the source. The reminder names the rule or test location and omits the values. Unrecorded conversations and business intent are unavailable.
- An otherwise matching, unique line can change equality at a comparison boundary, shift an integer threshold or switch JavaScript fallback semantics. A reminder points to a related test when the available candidates are unchanged from HEAD. This does not establish that the condition is wrong or that coverage is missing.

The review examines up to eight eligible source files and eight test candidates, each up to 300 KiB. Test candidates come from local naming conventions, revalidated test links or a bounded existing co-change cache matching HEAD. The hook never builds the co-change cache, executes a test or creates a rule. Paths, syntax, staging and size limits can suppress a reminder. Use the project's usual check to settle it.

The project hook returns at most one review per patch and limits repeated reminders about the same topic within a turn. Only hashes are kept for deduplication in the recent notice list. Review the paths in context, especially for intentional regional rollouts. A hint is advisory and conveys no evidence that tests have run. Standalone verification can still review the entire uncommitted change.

The project Codex workflow also recognizes an existing standalone `git diff --check` or `git diff --check HEAD` before it runs. This covers some scripted edits. No extra command is required. It checks eligible modified files against HEAD for the regressions above, skipping staged files unless the command names HEAD. It also looks for locale groups where at least two locale files made the same change and outnumber those retaining the old field. Ties and conflicting targets stay quiet. A group with staged changes is skipped unless the command names HEAD. Path-limited, cached and compound commands do not trigger this review. The original Git command, permissions and result are unchanged.

The optional Git status query for this diff review has a 50 ms discovery budget. It may skip a cold or busy checkout. This budget excludes startup and the subsequent comparison of eligible files. The hook skips status-based reviews, including partner lookups, when Git reports a clean or process filter. This avoids running external content filters during discovery.

### Reviewing suggestions

A slice can include a possible match in nearby copy, identified by a threshold and shared fields. Inspect the cited lines before editing. Hints never create verification obligations.

A first local co-edit can produce a suggestion in a relevant slice. Independent observed recoveries can strengthen it. Counterexamples can lower its priority. Cached passes, repeated snapshots and changes in scope supply no additional support. `muninn contract export --json` reviews candidates and reports `exported: 0`. It no longer writes a manifest. After the owner explicitly approves a particular pair, use `muninn contract twin ANCHOR PARTNER "reason" --shared` for that pair. Omit `--shared` for a local manual reminder. Existing shared obligations stay in force.

## Run commands

Send one explicit batch to Huginn in a single tool call. The runner works without hooks. It returns results in input order. It cannot combine calls the agent has already made.

```sh
muninn run --jobs 4 --limit 256 --json -- git status -sb ::: git diff --stat
```

- Pass each argument separately. A standalone `:::` separates independent commands. With `--flow`, a standalone `:then:` starts a group only if its predecessor passed. Commands already running in a group finish. Without `--flow`, `:then:` is an ordinary argument.
- One batch accepts 1–16 programs, with 1–16 workers and a default of 4. The CLI validates batch syntax before launch. Children inherit the caller's environment, permissions and working directory. No interactive stdin or built-in timeout. Authorize each command separately.
- `--limit` accepts 1–65,536 UTF-8 bytes per program across both output streams. Metadata and JSON escaping cost extra. Normal previews keep the head and tail within 2,048 bytes by default. Use normal mode for data.
- `--json` returns `elapsed_ms` and ordered `results` with `index`, `exit`, `elapsed_ms`, original `bytes`, `truncated`, `stdout`, `stderr` and optional `inconclusive: true` or `incomplete: true`. A flow adds `skipped` with one-based indexes. A summary can set `truncated` even when it fits the budget.

### Reading Git previews

A heading such as `[1] exit=0 10ms 7699B truncated 2/69 lines` means the command succeeded and only two whole rows survived. The JSON result adds `"visible_lines": 2` and `"total_lines": 69`. Readers with strict schemas must accept both optional integers. Only direct Git commands in plain mode get counts. Invalid UTF-8 or NUL-delimited data omits both fields. Use `truncated` even when the counts are absent.

Each stream is counted separately, then combined per command. LF ends a row, including an empty row. CRLF counts once. A final nonempty unterminated row counts. A clipped row earns no credit, even when its text occurs elsewhere. Headers, inserted ellipses and summaries do not count. A missing match in truncated output is inconclusive. Only the caller can authorize another query.

### Run checks

```sh
muninn run --flow --focus -- cargo fmt --check ::: git diff --check :then: cargo test
```

- `--focus` uses 384 bytes by default. It can return just the exit status for a successful command, plus recognized summaries and warnings. It scans for diagnostics and failing tests before falling back to excerpts. Lines longer than 2,048 bytes skip recognition. Summaries can omit important details.
- For Python's `unittest`, a run count followed by a failing verdict confirms a failure. For the SymPy runner, a named traceback and a failing summary must appear in the same stream. The preview can show up to three test names. Expected failures alone do not stop the flow. Preserve the test process's exit status whenever possible. A nested test run or a replayed report can look like a real failure.
- `--receipt` enables `--focus` and adds a human-readable line counting successful, failed, incomplete, inconclusive and skipped **commands**, plus any historical hints actually shown. A hint does not prove that a repair worked. Choose either `--receipt` or `--json`.
- An actual failure takes precedence over incomplete verification. Within each category the first nonzero exit in input order wins. A launch error yields 127, a missing process exit code yields 1. With **both** `--flow --focus`, a group that exits zero with recognized evidence of failure or no tests stops the flow with exit 3. The child exit stays zero. Unknown formats may supply only an exit code.

### Understanding assertions

For a recognizable Rust equality assertion, a foreground diagnosis may show `FAIL check_discount src/lib.rs:3:5  left: 5, right: 7`. The names describe operand order. Either side could be the expected value. Both values must come from one unambiguous block in one stream, fit together and be lowercase booleans or canonical decimal integers from −999 to 999. Suspicious contexts, strings, containers and partial pairs lose both operands. There is no replay cache. Background results contain only a failure category, and later receipts contain counts.

This narrow rule covers recognized assertions in diagnostics. Plain output and unrecognized logs can contain sensitive text. The CLI cannot tell what every small number means. Keep private data out of commands and logs.

## Try it

| Command | Result |
| --- | --- |
| `muninn guide` | Print the agent skill without discovering a repo or installing anything |
| `muninn demo` | Measure parallel command batching offline in temporary directories (read-only) |
| `muninn replay PACK.json [BASELINE [CANDIDATE]] [--json]` | [Evaluate the project hook offline](./REPLAY.md) with optional trusted absolute binary paths. Reports event differences and label accuracy by source |

## First check

Run `muninn init` at the Git root. The read-only preview looks at file names in up to 300 recent commits and skips commits touching over 30 files. It shows up to one source/test pair and one documentation or Cargo manifest/lockfile pair. A pair needs at least five joint changes in at least 60% of the counted commits touching the first file. These are associations, not proof of a missing edit or passing test.

The preview prefers a focused Cargo test when the associated test maps to a supported target. It also looks for a known single-line `run` test in GitHub Actions, then a compatible root manifest. It does not evaluate YAML, scripts or workflow conditions. Unavailable history and Git output over 2 MiB leave the CI and manifest checks available. Review the suggested command before trying it in a trusted checkout.

## After-edit tests

Upgrading from 4.x starts with no trials, grants, queued jobs or reusable passes. [Pause new triggers and wait for active workers before switching](./ADE_SETUP.md#upgrading-from-4x).

Use a trusted Git worktree. Each command below is a separate decision. Substitute the root-relative source path shown by `muninn auto list`.

| Command | Effect |
| --- | --- |
| `muninn auto list` | Read-only. Show the strongest supported Cargo integration test per Rust source, the Git counts and the exact command |
| `muninn auto try src/lib.rs` | Run that test once. A zero exit and a positive Rust test count are required. The trial grants no ongoing permission |
| `muninn auto enable src/lib.rs` | Approve the tested pair for this worktree if the trial still matches. Review the test and trust future edits before granting permission |
| `muninn auto status` | Inspect trials, approvals, pending work and the last outcome per source |
| `muninn auto receipt [--json]` | Read the worktree's recent automated checks and current coverage. JSON includes the timestamp, command and outcome of each batch |
| `muninn auto revoke src/lib.rs` | Remove one trial or approval and discard queued work for it |
| `muninn auto revoke --all` | Clear all trials and approvals in this worktree. Running tests can finish |

These commands do not install hooks. An existing [PostToolUse integration](./ADE_SETUP.md) must invoke this build and use the same Muninn home. A successful file-edit event with changed contents queues the approved target. Ordinary saves and shell writes are outside this trigger. The existing edit pipeline reads UTF-8 files up to 300 KiB.

The background worker waits for **500 ms without another content change to the same approved command**. Five rapid edits can share one run, even across approved sources. Identical edits do not extend the wait. Another ready command can run first. One worker runs Cargo serially per worktree and exits when the queue is empty. The host must allow background children.

An in-flight run can finish. A newer edit to the same command supersedes its result and only the latest pending version runs. Revocation also works during the wait. Success adds no test message to the agent. A current failure or pause appears in `muninn status --short` and on the next supported prompt or session event, subject to deduplication and the context budget.

`muninn auto status` marks an expired result as `unverified`. Undoing an edit before the next run starts can restore the last automated pass as `reused`. The worker checks the approval inputs, HEAD and contents of the approved sources sharing the command. An observed edit outside that group disables reuse of that pass. Failed checks and trials never supply a reusable pass. Changes outside these checks, such as an unobserved dependency edit, can still require a manual rerun.

Changing the test, branch, relevant manifests, root lockfile, build or Cargo configuration invalidates the approval on recheck. Run a fresh trial and approve again. Set `MUNINN_AUTO=off` in the host to suppress new triggers. This is separate from `MUNINN_LEARN`. Read the [trust boundaries](../SECURITY.md) first.

### Reading the receipt

`muninn auto receipt` is a read-only report for people. Hooks never inject it into the agent context. The history covers up to 32 recent batches in this worktree, oldest first in JSON. Reading it does not reset it. Trials, identical contents, queued work cancelled before launch and failed launches do not count as runs.

- Each changed approved file counts once per observed content change. A batch with five changes contributes four to `merged`. The fifth change can trigger one Cargo run or reuse a matching pass. Reuse adds no run. These counts describe actual grouping and reuse without estimating time saved.
- A run starts when Cargo launches, even if multiple files share the command. A completed run has one outcome. Superseded and revoked runs contribute no passing tests. A started run without a recorded outcome stays unfinished. `tests_passed` is present only for an accepted pass.
- The final line rechecks current approved sources. A previous pass can coexist with an unverified source after an external edit. For the path and failure category use `muninn auto status`. An empty report carries no evidence of passing checks.

### Codex turn receipt

The [project workflow](./ADE_SETUP.md#openai-codex) sends one `systemMessage` at Stop for a turn with recorded activity. Stop adds no success message to the model context. A repeated Stop or a turn with no work is silent. `muninn receipt` reads the last recorded turn in this worktree with its UTC timestamp. Reading it again has no side effects. `muninn receipt --json` returns `null` before the first receipt.

| JSON field | Evidence |
| --- | --- |
| `at_ms` | UTC time of the Stop snapshot in Unix milliseconds |
| `checks.passed`, `failed`, `incomplete`, `inconclusive` | Foreground checks completed by the runner. A zero exit with a recognized empty suite or error is inconclusive |
| `checks.test_commands_passed`, `checks.static_commands_passed` | Successful test invocations and successful compilation, type, lint or format checks respectively. These count commands across the turn, including checks before later edits |
| `checks.hidden_bytes` | Sum of stdout and stderr bytes withheld from successful foreground checks. This measures output volume only |
| `checks.hints` | History hints actually included with a diagnostic |
| `auto` | Batch counters from the worktree receipt, restricted to the same session and turn. `queued` counts distinct commands waiting to start, `unfinished` counts started batches with no recorded outcome and `unverified` counts queued sources that could not proceed |

The snapshot reflects the moment the turn ended. A background test can finish later. Use `muninn auto status` for its current result. If a batch combines edits from several turns, only the worktree report takes credit. Successful checks are still quiet if storage is unavailable, and an unwritten result contributes no count.

## Memory vault, cortex & recall

| Command | Scope |
| --- | --- |
| `muninn memory status` | Show project count plus active and superseded Markdown card totals |
| `muninn memory search [--project DIR] [--json] QUERY` | Search active Markdown cards and one-pager clauses via the segmented v16 CSR index (0% superseded leakage) |
| `muninn memory show [DIR/]SLUG` | Read a topic card with its `[decided]` vs `[verified]` state |
| `muninn memory upsert --project DIR --slug SLUG --kind KIND --summary TEXT [...]` | Atomically write a card, optionally superseding and archiving an older slug (`--supersede OLD`) |
| `muninn memory brief-set --project DIR --section <status\|decisions\|todos\|glossary> --content TEXT` | Atomically update one section of `MEMORY.md` within the 120-line cap |
| `muninn memory todo-done [--project DIR] MATCH` | Remove matching completed item(s) from the one-pager todo section |
| `muninn memory pending [--project DIR]` | List open todos across non-private active projects |
| `muninn memory validate [--project DIR]` | Verify one-pager sections, 120-line cap, and core decision links |
| `muninn memory migrate [--apply]` | Preview or strip legacy `auto:cards` blocks from `MEMORY.md` |
| `muninn memory eval [--json]` | Run offline vault corpus evaluation (same engine as `muninn eval`) |
| `muninn cortex [list\|search\|pin\|drop\|prune\|dashboard]` | Recall, audit, pin, prune, or export cross-project toolchain genes |
| `muninn recall [--global] [--archived] [--limit N] [--json] [words...]` | Recall declarative notes stored in `muninn-vault` (3 active facts by default, limit 1–20; `--archived` for retired revisions) |
| `muninn remember [--global] KEY "FACT"` | Save a declarative decision (up to 160 chars) as a Markdown card in `muninn-vault` |
| `muninn archive [--global] KEY` | Retire a declarative note and keep its archive history |
| `muninn pin ["note"\|--show\|--clear]` | Pin a branch note of up to 120 characters in this worktree |
| `muninn status [--short\|--json] [--path WORKTREE]` | Read the [worktree handoff](./STATUS_SCHEMA.md). Short mode is silent when empty |

Vault root discovery checks `MUNINN_MEMORY_ROOT`, then `~/.muninn/vault.path` (single-line path with `~` expansion), then `~/.muninn/vault`. Configure optional local firewall rules (`forbidden_domains`, `forbidden_ssh_hosts`, `protected_private_dirs`, `blocked_ports`, `retired_slugs`, `outer_dirs`, `private_dirs`, `rule_reasons`) in `<vault>/.config/policy.json`, and optional `banned_words`, `exclude_dirs`, and `terminology_aliases` in `<vault>/.config/muninn.json`.

Use `MUNINN_LEARN=project` to keep automatic toolchain pattern reuse within the repository or `MUNINN_LEARN=off` to disable it. Manual notes are independent and take priority. Hints are history and never trigger edits, checks or retries.

## Project tools

| Command | Result |
| --- | --- |
| `muninn init` | Preview related files, a first check when available, project topology and compatible IDEs without writing files |
| `muninn init --codex-workflow` | Register three project handlers in `.codex/hooks.json`. Review them in Codex. No tests are approved by setup |
| `muninn init --claude\|--codex\|--antigravity\|--project-rules` | Register full hooks in the selected user profile or create starter project rules |
| `muninn uninstall --claude\|--codex\|--codex-workflow\|--antigravity\|--all` | Remove managed hooks, preserving later settings |
| `muninn doctor` | Inspect local Git, the Muninn home, legacy config and rules |
| `muninn brief [paths...]` | Inspect subprojects, exports, import-bound callers and the branch pin |
| `muninn check [files...] [--fast] [--json]` | Check code rules, caller signatures and affected subprojects. Fast mode skips subproject checks |
| `muninn undo [steps\|cp-id]` and `muninn redo` | Restore worktree files using per-file blob ledger or pure-Rust Merkle checkpoints (preserving untouched mtimes). Run only on request |
| `muninn checkpoint [label]` and `muninn timeline` | Create or list pure-Rust Merkle tree checkpoints without adding commits to your branch |
| `muninn rules list\|stats` | Inspect active global and project rules |
| `muninn lang list\|detected` | List built-ins or report detected languages |

The legacy `cm` alias prints a deprecation warning. Use `muninn` for new integrations.

### Local relationship checks

The project Codex workflow and full Claude/Codex hooks compare successful edits with an unambiguous earlier version. They can also inspect a standalone local `git diff --check`, `git diff --check HEAD` or a plain `git commit` with an optional simple message. An ordinary diff excludes staged and mixed files. The HEAD form includes both. The commit check requires a staged modification with no unstaged edits to that file. Shell chains, path-specific commits and automatic staging are out of scope. The hook returns at most one advisory message for these checks. It never runs a commit, changes permissions, requests an independent agent, or treats silence as verification. The previous host bridge remains available to legacy callers. New hooks do not emit its dispatch header.

For example, a link to a local page that becomes a plain paragraph with the same label can trigger a hint. So can a missing target of an existing fragment or label, a new literal whitespace escape between HTML tags, or repeated structured values that agreed before the edit. For numeric comparisons, the objects or tags must supply the same explicit identifier (`sku`, `product-id`, `plan-id` or `item-id`), field and currency. The supported fields are `price`, `amount`, `quantity`, `limit`, `duration` and `count`. Use JSON properties or their HTML `data-` equivalents. Dynamic templates, unrestricted prose, semantic equivalence, game rules and actual page rendering are outside the check.

Three more advisory checks use the same local entry points and appear in the transition reviews returned by verification. Existing project invariants take priority on the hook path. Neither hints nor silence change the verification result. Only positions, counts and eligible paths appear in these new hints.

- A JavaScript or TypeScript import or simple top-level declaration disappears, while a matching expression still reads the name. The old source must also contain a read. A possible rebinding anywhere in the new syntax tree vetoes the hint. The check skips invalid syntax, several common runtime globals and scripts declaring global environments. This is a conservative syntax check with a parsing budget, without type resolution or an extra lint process.
- Two named, static arrays in one script or at the top level of a JSON object establish a lookup. For example, product entries can point to a categories array through a categoryId field. The earlier version must have a unique matching registry key, two distinct references and no unresolved entries. At least one reference must still resolve. Ambiguous lookups, dynamic keys and arrays larger than 256 entries may be missed.
- Removing a static link from `guides/owl.html` to `catalog/owl.html` can trigger a hint if the destination still matches its tracked HEAD version. Only adjacent directories with matching filenames qualify. The check handles simple relative paths, extensions, fragments and query strings. It skips pages with a base URL, ignores several common redirect patterns and does not resolve server rewrites. Up to eight candidate destinations are checked as a group. A single hint reports the count found in the sample and one example.

A **round trip** hint means two declarations in the same file previously formed a unique inverse pair and the new versions can lose or misroute a value. For example, writing two JSON fields in swapped positions can break an unchanged reader. Changing both sides to preserve the field mapping is fine. The check supports direct JavaScript and TypeScript projections through JSON objects or arrays, delimited records, matching prefixes and slices, and literal lookup tables or switch cases. It also checks paired top-level dictionaries in JSON. The previous version must establish at least two matching entries for a field projection or lookup. A pre-existing exception in one entry does not hide a new failure in another. The comparison uses syntax and synthetic values, runs no project code and prints no field names or data. It skips ambiguous pairs, unsupported expressions and faults already present in the baseline. A clean result says nothing about arbitrary inputs, delimiter escaping or project-specific exceptions.

Behavior hints reuse the same JavaScript and TypeScript syntax trees. For a named single-argument predicate that returns only comparisons and Boolean logic, Muninn tries small integer thresholds and their neighbors. The message can show a generated input and both Boolean results. It does not print the function name or body. A direct single-line assertion of the new result in a related test can suppress that example. This does not establish test execution. Unsupported expressions, calls, complex arguments and large constants are skipped.

For a named handler inside a component with local state, Muninn can flag a conditional update or an input reset before an existing negative guard returns. It suggests testing the rejected path and identifies the two lines. Static ordering does not establish reachability or prove that a user lost input. No component or extra project command runs.

The local index stores up to 128 recent source records per worktree in the private Muninn home under `auto-v2`. A record can contain approved relative source and test paths, digests of their contents and relationships, and pending categories. A new edit can consult test links from a previous verification of that revision. A remembered peer must still pass the current ignore, privacy, path and content checks. Discovery is incremental, so an unseen peer can be missed. Each comparison samples at most eight source files, with separate limits of eight related tests, eight indexed peers and eight route destinations. Each file is capped at 300 KiB. The existing privacy filter excludes a whole file if its content resembles an inline credential, even if the relevant change is elsewhere. Ordinary hook execution does not build a workspace graph.

The learning modes also apply to this index. `MUNINN_LEARN=off` disables index access and promotion. `MUNINN_LEARN=project` keeps a separate worktree history. With sharing enabled, two distinct restored relationships of one category within 30 days can give that category priority in other projects. Only the category and time are shared. History cannot generate a finding by itself, run a command, grant test approval or change a contract. The owner must still approve shared rules.

`verify --json` includes `transition_reviews` for detected changes. Join `test_links` by target to `test_evidence`, which distinguishes `planned`, `passed`, `cached`, `group_only`, `failed` and `not_run`. A group result does not establish an individual file result. Test links do not measure statement or branch coverage. `--fast` previews the plan without learning new relationships. Existing project checks and the incomplete exit code for missing named evidence remain in effect.
