# Reproducing the numbers

## Release benchmarks

We ran two separate experiments on Windows x64 with the 4.0.0 release build. Each figure is the median of 11 warm-cache runs, including process startup. The [raw measurements](./benchmarks/windows-v4.json) include every timing, the commands, output sizes, tool versions and commit IDs.

| Workload | Direct | Muninn | Difference |
| --- | ---: | ---: | ---: |
| Four independent Git queries, sequential vs. four workers | 134.775 ms | 72.427 ms | 46.3% less time |
| The same four queries, full output vs. 256-byte previews | 5,837 tokens | 369 tokens | 93.7% fewer tokens |
| 250 passing Rust tests, output tokens | 2,139 | 11 | 99.5% fewer tokens |
| The same 250 tests, wall time | 112.896 ms | 124.110 ms | 11.214 ms longer |

**Repeat run.** After updating the bundled guide and package description at `e082e95`, we repeated the same protocol. The four queries took 121.478 ms sequentially and 68.183 ms in parallel. The 250 tests took 103.658 ms directly and 111.668 ms with `--focus`. Output sizes and token counts matched the first run in all six variants. Both sets of timings are in the [raw data](./benchmarks/windows-v4.json).

**Where the speedup came from.** The same four Git queries took 145.170 ms with one worker. Running independent processes together saved time. Use the [fixed Git commands](#parallel-execution) below, warm each variant once, then alternate the order of the direct, one-worker and four-worker runs. Check each exit code, the original byte counts and the start and end of each preview. We measured local process time. Model and network latency are outside this comparison.

**What the token count covers.** We counted stdout and stderr with `o200k_base`, including CLI headers. For Git, we compared 18,691 bytes of complete output with a 1,152-byte preview. The 256-byte allowance per command discards the middle of long results. Narrow the query or raise the limit when a preview leaves a question open. For the [separate test fixture](#how-much-output-reaches-the-agent), `--focus` kept the exit status and pass count, omitting individual test names and build logs. The measurement excludes tool protocol framing, prompts, model processing and billing.

## One tool call in Codex

We also timed the [README example](../README.md) inside Codex on Windows x64. It asks Git for status, two diff summaries and the latest commit. All three approaches ran in **one turn**. Huginn reduced the number of shell calls from four to one.

| Median time per turn | Four sequential calls | Four parallel calls | One `muninn run` call |
| --- | ---: | ---: | ---: |
| Fresh clone, no hooks | 1,595.28 ms | 472.38 ms | 434.89 ms |
| Working checkout, three project hooks | 2,900.82 ms | 1,126.55 ms | 968.82 ms |

Against **native parallel calls**, the batch took 7.9% less time in the fresh clone and 14.0% less in the configured checkout. Most of the improvement over sequential calls came from parallelism. Hooks add work. With the three project hooks, each batch triggered one `PreToolUse` instead of four. Both paths still triggered `Stop` once. Compare methods within a row. The two checkouts have different local state.

**Method.** We used Codex desktop app-server 0.177.4 in code mode at [`5cf673c`](https://github.com/sixlycos/huginn-muninn/commit/5cf673c50e8fa7a4e7055495235fa5fdf25179f3). A local scripted Responses service requested four successive shell calls, one `Promise.all` over four calls, or the single README command. Each configuration used an isolated Codex profile. After one warmup per method, we varied the order and timed five turns per method from `turn/start` through `turn/completed`, each in a new thread. Git and the tools ran locally. The numbers include host and hook overhead and exclude app startup, cloud inference and internet latency.

All 144 Git results across 36 turns, including warmups, matched direct execution. Both worktrees stayed clean and these reads produced no test receipts. This small experiment uses short outputs and differs from the fixed Git benchmark above. [Individual turn times and hook durations](./benchmarks/codex-batch.json)

## Codex after-edit example

In one controlled turn on [this checkout at `0c8a3e9`](https://github.com/sixlycos/huginn-muninn/commit/0c8a3e975cb92811441c252197ac5bd6b824da49), two rapid edits triggered **one background run with 25 tests passing**. We used Codex desktop app-server 0.177.4 on Windows x64 with a temporary Codex profile. A local scripted Responses service requested the tools. The project hooks, worktree, Muninn approval and Cargo runs were real.

| What happened | What we measured |
| --- | --- |
| `muninn init` inspected Git history | Of 11 recent commits touching `memory.rs`, 8 also touched `learning.rs` |
| Codex requested a separate foreground check | Exit 0, 2,414 bytes of successful output withheld, 0 bytes of command output returned |
| Two `apply_patch` calls added and removed a comment on the approved source | 2 changes, 1 merged, 1 background Cargo run, 25 passing tests, 0 reused passes |
| The turn ended after verification | One host receipt, no receipt in model input, no repeated message in the idle turn that followed |

The [recorded counters](./benchmarks/codex-after-edit.json) cover that turn. The foreground check and the background run each executed `cargo test -p muninn-cli --test learning`. The trial was separate. Hidden bytes measure command output only. Timing, compiler messages and the number of tests can vary.

To repeat the check, use a trusted clone with history and cached Cargo dependencies. Review the [three project hooks](./ADE_SETUP.md#openai-codex), then trial and separately approve `crates/muninn-cli/src/memory.rs` using the [after-edit commands](./CLI.md#after-edit-tests). Start with no reusable pass. In a fresh Codex session, request the foreground check and two successful local patches less than 500 ms apart. Wait for `muninn auto status` to settle before ending the turn. Compare `muninn receipt --json` with the latest batch in `muninn auto receipt --json`. A slower second edit may start another run. Revoke the trial or approval after the experiment.

## Earlier measurements

The original samples below use the release binary built from `f1e85a6` on Windows x86_64 with Rust 1.94.1 and Git 2.44.0. Each measurement starts a new process. Times include startup. We alternate the order after warmup and report the median. [Machine-readable results](./benchmarks/windows-x86_64.json) include p95 or range and sample counts. The edit hook comparison at the end uses a separate protocol.

### Parallel execution

Four independent Git queries read the same commit every time. After one warmup and 11 measured runs, sequential Git took **127.19 ms**, the runner with one worker took **136.04 ms**, and four workers took **70.50 ms**. The 256-byte allowance per child reduced the combined result from 5,837 to 369 tokens. The JSON check compared exit codes, order, original output lengths and both ends of each preview.

```sh
muninn run --jobs 4 --limit 256 -- git log -50 --oneline a8cd4a9 ::: git ls-tree -r --name-only a8cd4a9 ::: git diff --stat a8cd4a9~10 a8cd4a9 ::: git grep -n "pub fn" a8cd4a9 -- crates/muninn-recorder/src
```

Run from a checkout with history. Repeat with `--jobs 1` and time the four Git commands separately. A single command can take longer through the wrapper.

### How much output reaches the agent

We generated a small Rust crate with 250 passing unit tests. Cargo ran offline with a warm cache. Automatic learning was enabled in an isolated home. Each variant ran twice to warm up and 11 more times for measurement.

| Invocation | Output tokens | Median | p95 |
| --- | ---: | ---: | ---: |
| `cargo test` | 2,139 | 105.03 ms | 119.48 ms |
| `muninn run -- cargo test` | 660 | 116.31 ms | 136.80 ms |
| `muninn run --focus -- cargo test` | **11** | 115.89 ms | 130.91 ms |

The 11 tokens include both lines of stdout. This run saved 99.49% of the output tokens and cost 10.86 ms of additional wall time. Input, IDE protocol framing and model processing are outside the count. The CLI does not load a tokenizer or call a model.

```text
[1] exit=0 summary
250 passed
```

The following optional measurement script needs Python with `tiktoken` and the `o200k_base` encoding available. Run from the checkout after `cargo build --release --locked --bin muninn`. It uses a temporary directory and local Git. No Python dependency ships with the CLI.

```python
import os, pathlib, statistics, subprocess, tempfile, time
import tiktoken

encoder = tiktoken.get_encoding("o200k_base")
exe = pathlib.Path("target/release", "muninn.exe" if os.name == "nt" else "muninn").resolve()
with tempfile.TemporaryDirectory() as tmp:
    repo = pathlib.Path(tmp) / "tests"
    (repo / "src").mkdir(parents=True)
    subprocess.run(["git", "init", "-q"], cwd=repo, check=True)
    (repo / "Cargo.toml").write_text("[workspace]\n[package]\nname='fixture'\nversion='1.0.0'\nedition='2021'")
    (repo / "src/lib.rs").write_text("\n".join(
        "#[test] fn test_case_%03d(){assert_eq!(2+2,4);}" % i for i in range(250)
    ))
    env = dict(os.environ, MUNINN_HOME=str(repo.parent / "home"), MUNINN_LEARN="shared",
               CARGO_NET_OFFLINE="true", CARGO_TERM_COLOR="never")
    env.pop("CARGO_TARGET_DIR", None)
    prefixes = [[], [exe, "run", "--"], [exe, "run", "--focus", "--"]]
    samples = [[], [], []]
    for i in range(-2, 11):
        for k in ([0, 1, 2] if i % 2 == 0 else [2, 1, 0]):
            start = time.perf_counter()
            p = subprocess.run(prefixes[k] + ["cargo", "test"], cwd=repo, env=env,
                               capture_output=True, check=True)
            ms = (time.perf_counter() - start) * 1000
            text = (p.stdout + p.stderr).decode()
            if k != 1:
                assert "250 passed" in text
            if i >= 0:
                samples[k].append((len(encoder.encode_ordinary(text)), ms))
    for label, runs in zip(["raw", "normal", "focus"], samples):
        tokens, times = zip(*runs)
        print(label, statistics.median(tokens), "tokens", round(statistics.median(times), 2), "ms")
```

## Harder cases

- **Buried error.** A [test fixture](../crates/muninn-cli/tests/run.rs) wrote 6,480,150 bytes across both pipes with a colored Rust diagnostic in the middle. At 128 bytes per command, the normal preview showed progress only. `--focus` returned the exit code, `E0308`, location and type pair in 24 tokens. Median time was 17.80 ms versus 14.76 ms for the normal preview over 21 runs.
- **This repository.** A raw `cargo test --workspace --offline --locked` run produced 3,808 tokens. A separate focused flow including format and diff checks returned 50 tokens with the same 110 passes and a Git warning. Learning was disabled for this comparison. Test counts and warnings will change over time.
- **Quiet hooks.** In a temporary project, the Claude hook replay added zero context tokens on unrelated prompts and ordinary pre/post command events. The compatible project previews in `demo --html` used 20 tokens for Rust and 21 for TypeScript after two matching repairs. These counts cover just the additional context. This was a local payload replay without a live IDE or model.
- **Learning checks.** `cargo test --locked --test learning --test run --test demo` exercises real Cargo failures and recoveries, replayed tool events, compatibility checks, archiving, masked failures, report privacy and byte budgets.

```sh
muninn run --flow --focus -- cargo fmt --all -- --check ::: git diff --check :then: cargo test --workspace --offline --locked
```

Hardware, caches, versions and the text being summarized affect these results. A condensed response is partial evidence. Inspect details with a narrower command when needed.

## Edit hooks without a saved caller index

On Windows x86_64, we compared the release build at `f0f75d5` with the import-filtered caller scan on the same checkout. Each cell shows the median and range for edits 2–9 in milliseconds.

| Codex events per edit | Before | With import filtering |
| --- | ---: | ---: |
| PostToolUse alone | 305.7 (303.8–315.5) | 52.7 (51.8–53.5) |
| PreToolUse and PostToolUse combined | 38.9 (38.4–39.2) | 38.4 (38.1–41.5) |

For each row, run the baseline first and use a fresh local clone of `f0f75d5` and isolated `MUNINN_HOME` and `MUNINN_TEST_HOME` for each build. Leave automatic tests disabled and verify that `.git/muninn/index.bin` stays absent. Replay 12 `apply_patch` edits to `crates/muninn-cli/src/memory.rs`, replacing a trailing comment with the edit number. Keep the session ID fixed and use a new tool ID per edit. Time each `muninn hook codex` process with Python's `time.perf_counter()`, including stdin and stdout. Send PreToolUse before writing the file in the paired run. Exclude the write itself. Make an empty commit before edit 10. Output hashes matched across builds for all 36 events.

The first post-only edit took 897 ms before and 611 ms after. The first edit after the empty commit took 336 ms and 83 ms respectively. These are single samples. A pre-edit snapshot lets the hook skip caller analysis when export signatures are unchanged. Otherwise, the fallback still reads up to 800 eligible files to resolve imports, then parses the edited files and their importers with Tree-sitter. Actual test execution, IDE latency and model time are outside this measurement.
