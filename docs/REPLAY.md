# Offline project-hook evaluation

Use a frozen sequence of edits and shell observations to ask when Muninn would intervene. Replay is opt-in. It needs Git and a local build. It makes no model calls and adds no recording or extra steps to ordinary development.

From this checkout, try the six labelled [examples](../examples/replay.json).

```sh
cargo run --quiet --locked --bin muninn -- replay examples/replay.json
```

The [timing pack](../examples/replay-timing.json) adds multi-step controls. It tests complementary assertions, changes between checks, path scope, repeated checks and quiet reads. Use the same command with `examples/replay-timing.json`. Score each event so that an advisory on the wrong step cannot earn a hit.

The [cross-file pack](../examples/replay-links.json) scores both ends of a source relationship. For example, `{"gap":{"file":"view.js","line":4,"peer":{"file":"events.js","line":2}}}` requires the changed site and its counterpart on the same event. A generic reminder with only one site counts as a wrong target. JSON reports the optional `peer` using the same ordinal and line convention as `target`. Replaying an edit and a shell observation cannot provide runtime field reads.

The [transformation pack](../examples/replay-transfers.json) exercises changed producers, intermediate mappings and consumers through nested calls, forwarding wrappers and adjacent bindings. Its 24 cases include conversions with unchanged final values, intervening writes, shadowing, cycles and opaque functions. Score the 10 expected two-site reminders and 86 quiet events separately. The optional Node control has separate integration tests for actual operand reads, copies and changes between stages.

To compare releases, supply absolute paths to trusted Muninn binaries. With one binary, it serves as the baseline and the running CLI serves as the candidate. With two, the running CLI is just the evaluator.

```sh
muninn replay cases.json /absolute/path/to/old /absolute/path/to/new --json
```

## Score a defect and its repair

Run the [paired controls](../examples/replay-discovery.json) with a local build.

```sh
cargo run --quiet --locked --bin muninn -- replay examples/replay-discovery.json
```

Set `repair_of` on a repair case to the numeric ID of its defect case. Both cases start from identical files in separate repositories, with the same provenance, event kinds and shell commands. Edits may differ. Missing events, duplicate repairs and chains of repairs are rejected. In the defect case, label each edit and shell event with `quiet` or a located `gap` and include at least one gap. At each gap the file or its labelled peer must differ between the snapshots. Label every edit and shell observation in the repair case `quiet`. Stops must also be quiet.

The optional `pairs` score in each arm counts `total`, `defect_passed`, `repair_passed` and `passed`. Only the last requires both cases to satisfy every label and leave command actions unchanged. A silent defect, wrong location, early hint, repeated reminder or noisy repair fails the pair. The evaluator checks experimental conditions. Establish independently that the repair fixes the intended behavior.

## Build a pack

Use a regular UTF-8 JSON file. Each case starts from an independent Git snapshot with no learned state. Use a unique numeric ID per case and keep any mapping to real tasks private.

```json
{
  "version": 1,
  "cases": [{
    "id": 1,
    "source": "reconstructed",
    "base": {"a.js": "export const n = 1;\n"},
    "events": [
      {"kind": "edit", "patch": "*** Begin Patch\n*** Update File: a.js\n@@\n-export const n = 1;\n+export const n = 2;\n*** End Patch"},
      {"kind": "missing", "count": 2},
      {"kind": "shell", "command": "git status -sb", "expect": "quiet"},
      {"kind": "stop"}
    ]
  }]
}
```

Choose the provenance before running. Results stay separate for each source.

| Source | Use |
| --- | --- |
| `recorded` | Exact observed inputs in order, with the necessary snapshot |
| `reconstructed` | Recovered or simplified history. Mark known omissions with `missing` |
| `simulated` | Synthetic examples or any change to the observed workflow, including an extra check |

The evaluator trusts the supplied provenance and labels. Only include files needed to reproduce the checks. Treat the pack as private source material and remove sensitive data before use. See [trust boundaries](../SECURITY.md).

- `edit` applies a successful text patch and sends the project hook a Codex `PostToolUse` for `apply_patch`. Use `*** Add File` or `*** Update File`, one section per path. Each update hunk needs a unique old-side match in the remaining lines. Indicate context with a space. Hunk headers beginning with `@@` separate hunks, with no line-number lookup. Output uses LF and a final newline for nonempty files. List paths in the optional `no_newline` array to strip the final LF. Deletes, moves and binary files are unsupported.
- `shell` sends the command string as a Codex Bash `PreToolUse` at the repository root. Neither the command nor any returned replacement runs. There is no test outcome, shell state or runner receipt. Encode later file changes explicitly.
- `stop` ends the turn. Later events keep the same repository and session with a new turn ID.
- `missing` accounts for a positive number of unavailable events. It sends nothing to the hook. Missing context can affect all subsequent decisions. Skip cases with no recoverable observations and account for them separately.

Version 1 accepts up to 32 MiB, 256 cases, 4,096 event entries total and 128 per case. Snapshots have up to 128 files, 300 KiB per file and 8 MiB total. Use simple ASCII relative paths with forward slashes and no hidden components. Private names, suspected credentials, duplicate paths and ambiguous edits are rejected. Each edit supports up to 32 paths and 2 MiB of patch text. Command text is limited to 32 KiB.

## Interpret the result

On `edit` or `shell`, optionally set `expect` to `"quiet"`, `"hint"` (any hint), or `{"gap":{"file":"a.js","line":1}}` for a verification gap on a specific source line. Freeze expectations independently of the compared outputs. Pair positive cases with relevant negative controls, such as a test already checking the changed result. Unlabelled steps contribute to counts and differences only.

A hit requires a matching label at that event. A silent response to an expected hint is a miss. A different hint at a labelled location is counted under `wrong_target`. A hint on a quiet control counts under `unexpected_hints`. Rewrites and permission decisions are tracked separately. Quiet means no hint. A hook can still rewrite or deny a command.

In JSON, inspect `groups` first, then cases with a non-null `first_difference`. Event numbers index the input array from one, including each missing block as one entry. A gap's optional `target` is the one-based file ordinal in sorted snapshot order at that step, followed by the one-based line. Compare hint text by digest in memory. The report omits raw text and paths. Action differences compare decision categories only. A hint can change at the same time as an action, so the counts can overlap.

The evaluator validates the pack before launching a hook, alternates run order by case and creates a fresh temporary Git repository and home for each arm. JSON includes BLAKE3 fingerprints of the pack and binaries. Per-event time measures one hook process including startup. The median and nearest-rank p95 exclude repository setup. Total elapsed time includes setup and teardown. Repeat under comparable load before interpreting small timing differences.

Exit 0 means the run completed, including any label misses. Invalid packs, unsupported responses, hook failures and timeouts (five seconds per hook) return 2. A replay can demonstrate a change in reminders. Determining whether an agent followed the advice or improved the final code requires separate evidence.
