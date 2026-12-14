"""Offline README experiment. Run from the repository root after a release build."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[2]
EXE = ROOT / "target/release" / ("muninn.exe" if os.name == "nt" else "muninn")
REV = "a8cd4a9"
QUERIES = [
    ["git", "log", "-50", "--oneline", REV],
    ["git", "ls-tree", "-r", "--name-only", REV],
    ["git", "diff", "--stat", REV + "~10", REV],
    ["git", "grep", "-n", "pub fn", REV, "--", "crates/muninn-recorder/src"],
]
# Each case specifies a literal log and all fields needed to locate the issue.
# Alternatives allow the CLI's compact location and type notation.
CASES = {
    "Rust": (
        "error[E0308]: mismatched types\n  --> src/lib.rs:7:19\n"
        "   | expected `String`, found `&str`",
        ["E0308", "src/lib.rs:7:19", ("expected `String`, found `&str`", "&str -> String")],
    ),
    "TypeScript": (
        "src/label.ts(17,4): error TS2322: Type 'number' is not assignable to type 'string'.",
        ["TS2322", ("src/label.ts(17,4)", "src/label.ts:17:4"),
         ("Type 'number' is not assignable to type 'string'", "number -> string")],
    ),
    "pytest": (
        "FAILED tests/test_amount.py::test_round - AssertionError: amount",
        ["tests/test_amount.py::test_round"],
    ),
    "Go": (
        "--- FAIL: TestParse (0.10s)\n    parse_test.go:17: unexpected value",
        ["TestParse", "parse_test.go:17"],
    ),
    "Rust panic": (
        "thread 'check_discount' panicked at src/lib.rs:3:5:\nassertion failed",
        ["check_discount", "src/lib.rs:3:5"],
    ),
    "Custom": (
        "Reconciliation stopped | row 47 | invalid currency EURR",
        ["row 47", "invalid currency EURR"],
    ),
}


def execute(args, cwd, env, expected=0):
    r = subprocess.run(args, cwd=cwd, env=env, capture_output=True, check=False)
    if r.returncode != expected:
        raise RuntimeError(f"Expected exit {expected}, got {r.returncode} from {args[0]}")
    return r.stdout.decode()


def batch(commands, cwd, env, limit, focus=False, expected=0):
    args = [EXE, "run", "--json", "--limit", str(limit)]
    if focus:
        args.append("--focus")
    for i, cmd in enumerate(commands):
        args.extend(["--" if i == 0 else ":::", *cmd])
    rows = json.loads(execute(args, cwd, env, expected))["results"]
    if len(rows) != len(commands) or any(r["index"] != i or r["exit"] != expected
                                        for i, r in enumerate(rows, 1)):
        raise RuntimeError("Unexpected order or exit status")
    return [r["stdout"] + r["stderr"] for r in rows]


def git_coverage(env):
    originals = [execute(cmd, ROOT, env).splitlines() for cmd in QUERIES]
    result = {"total_by_query": list(map(len, originals)), "by_limit": {}}
    for limit in (64, 128, 256, 512, 1024, 2048, 4096, 8192):
        previews = batch(QUERIES, ROOT, env, limit)
        result["by_limit"][limit] = [
            sum(line in visible for line in full)
            for full, visible in zip(originals, [set(p.splitlines()) for p in previews])
        ]
    return result


def covers(text, fields):
    return all(field in text if isinstance(field, str) else any(s in text for s in field)
               for field in fields)


def diagnostic_coverage(cwd, env):
    padding = "building module 001\n" * 128
    result = {}
    for name, (log, fields) in CASES.items():
        messages = [log + "\n" + padding * 2, padding + log + "\n" + padding, padding * 2 + log + "\n"]
        # Emit the same bytes in both modes. No compilers or external projects needed.
        commands = []
        for i, message in enumerate(messages):
            path = cwd / f"{i}.txt"
            path.write_bytes(message.encode())
            commands.append([sys.executable, "-c",
                             "import sys; sys.stdout.buffer.write(open(sys.argv[1], 'rb').read()); sys.exit(1)",
                             str(path)])
        if not all(covers(execute(c, cwd, env, 1), fields) for c in commands):
            raise RuntimeError("Incomplete reference log")
        result[name] = {}
        for limit in (32, 64, 128, 256, 512, 1024, 2048, 4096, 8192):
            by_mode = {}
            for mode in ("preview", "focus"):
                outputs = batch(commands, cwd, env, limit, focus=mode == "focus", expected=1)
                by_mode[mode] = [int(covers(s, fields)) for s in outputs]
            result[name][limit] = by_mode
    return result


def main():
    with tempfile.TemporaryDirectory() as tmp:
        cwd = Path(tmp)
        env = dict(os.environ, MUNINN_TEST_HOME=tmp, MUNINN_HOME=str(cwd / "home"), MUNINN_LEARN="off")
        execute(["git", "init", "-q"], cwd, env)
        diagnostics = diagnostic_coverage(cwd, env)
        by_limit = {}
        for limit in next(iter(diagnostics.values())):
            by_limit[limit] = {
                mode: sum(sum(case[limit][mode]) for case in diagnostics.values())
                for mode in ("preview", "focus")
            }
        at_256 = {name: case[256] for name, case in diagnostics.items()}
        print(json.dumps({"git": git_coverage(env), "positions": ["start", "middle", "end"],
                          "at_256": at_256, "out_of_18": by_limit}, indent=2))


if __name__ == "__main__":
    main()
