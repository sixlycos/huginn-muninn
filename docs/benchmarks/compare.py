"""Offline candidate check. Supply a trusted 4.0.0 executable and build 0.5.0 first."""
import hashlib
import json
import os
from pathlib import Path
import platform
import statistics
import subprocess
import sys
import tempfile
import time

import tiktoken

import evidence as e


def verify(ok, message):
    if not ok:
        raise ValueError(message)


def run(args, cwd, env, expected=0):
    result = subprocess.run(args, cwd=cwd, env=env, capture_output=True, timeout=90)
    verify(result.returncode == expected, f"Unexpected exit {result.returncode} for {args[0]}")
    return (result.stdout + result.stderr).decode()


def compare(old, new, cwd, env):
    encoder = tiktoken.get_encoding("o200k_base")
    encode = lambda text: len(encoder.encode_ordinary(text))
    versions = {"4.0.0": old, "0.5.0": new}
    report = {
        "platform": [platform.system(), platform.mac_ver()[0], platform.machine()],
        "git_version": run(["git", "--version"], cwd, env).strip(),
        "rust": run(["rustc", "--version"], cwd, env).strip(),
        "tokenizer": ["o200k_base", tiktoken.__version__],
        "sha256": {}, "git": {}, "checks": {}, "timings": {},
    }
    for version, binary in versions.items():
        verify(run([binary, "--version"], cwd, env).strip() == "muninn " + version, "Wrong version")
        report["sha256"][version] = hashlib.sha256(binary.read_bytes()).hexdigest()
        coverage = e.git_coverage(env, binary, version == "0.5.0")
        tokens = {limit: encode(run(e.invocation(e.QUERIES, limit, binary=binary, as_json=False),
                                    e.ROOT, env)) for limit in e.LIMITS}
        report["git"][version] = {**coverage, "tokens": tokens}
        samples = e.diagnostic_coverage(cwd, env, binary, [256])
        flags = {k: v[256]["focus"] for k, v in samples.items()}
        report["checks"][version] = {"diagnostics": flags, "assertions": {}}
        if version == "0.5.0":
            verify(all(all(v) for k, v in flags.items() if k != "Custom"), "Missing diagnostic fields")

    verify("git_store.rs:416:" in run(["git", "grep", "-n", "pub fn keep_blobs_alive",
                                      e.REV, "--", "crates/muninn-recorder/src"], e.ROOT, env),
           "Missing reference definition")
    verify(report["git"]["4.0.0"]["by_limit"] == report["git"]["0.5.0"]["by_limit"],
           "Changed preview coverage")
    counter = cwd / "starts"
    probe = ("from pathlib import Path; p = Path('starts'); "
             "p.open('ab').write(b'x'); print('omitted ' * 128); raise SystemExit(7)")
    run([new, "run", "--focus", "--limit", "1", "--", sys.executable, "-c", probe], cwd, env, 7)
    verify(counter.read_bytes() == b"x", "Incomplete evidence triggered an extra run")
    report["incomplete_command_launches"] = counter.stat().st_size
    (cwd / "src").mkdir()
    (cwd / "Cargo.toml").write_text("[workspace]\n[package]\nname='fixture'\nversion='1.0.0'\nedition='2021'\n")
    source = cwd / "src/lib.rs"
    fixture = "#[test]\nfn check_discount() {\n    assert_eq!(%s, %s);\n}\n"
    for left, right in [("5", "7"), ("true", "false")]:
        source.write_text(fixture % (left, right))
        raw = run(["cargo", "test"], cwd, env, 101)
        verify(all(s in raw for s in ("src/lib.rs:3:5", "check_discount", "left: " + left, "right: " + right)),
               "Invalid reference failure")
        for version, binary in versions.items():
            args = [binary, "run", "--focus", "--limit", "256"]
            text = run(args + ["--", "cargo", "test"], cwd, env, 101)
            obj = json.loads(run(args + ["--json", "--", "cargo", "test"], cwd, env, 101))["results"][0]
            short = obj["stdout"] + obj["stderr"]
            site = "FAIL check_discount src/lib.rs:3:5"
            pair = f"left: {left}, right: {right}"
            verify(site in text and site in short and obj["exit"] == 101, "Wrong location or exit")
            hit = pair in text and pair in short
            report["checks"][version]["assertions"][left] = hit
            if version == "0.5.0":
                verify(hit, "Expected safe pair")
    source.write_text(fixture % ('"private-fixture-name"', '"private-fixture-content"'))
    for mode in ([], ["--json"], ["--receipt"]):
        text = run([new, "run", "--focus", *mode, "--", "cargo", "test"], cwd, env, 101)
        verify("src/lib.rs:3:5" in text and "private-fixture" not in text, "Unsafe diagnostic")
    for directory in (Path(env["MUNINN_HOME"]), cwd / ".git/muninn"):
        for path in directory.rglob("*"):
            if path.is_file():
                verify(b"private-fixture" not in path.read_bytes(), "Private marker persisted")
    report["private_marker_exposures"] = 0
    source.write_text(fixture % ("5", "5"))
    for version, binary in versions.items():
        verify("1 passed" in run([binary, "run", "--focus", "--", "cargo", "test"], cwd, env),
               "Fix not confirmed")
        zero = json.loads(run([binary, "run", "--focus", "--flow", "--json", "--", "cargo", "test",
                               "not_in_fixture", ":then:", binary, "--version"], cwd, env, 3))
        verify(zero["skipped"] == [2] and zero["results"][0]["inconclusive"], "Empty suite advanced")
    source.write_text("\n".join(
        "#[test] fn test_case_%03d(){assert_eq!(2+2,4);}" % i for i in range(250)))
    for label, warmups in [("git", 1), ("cargo", 2)]:
        cases = {"direct": e.QUERIES if label == "git" else [["cargo", "test"]]}
        where = e.ROOT if label == "git" else cwd
        for version, binary in versions.items():
            args = (e.invocation(e.QUERIES, 256, binary=binary, as_json=False)
                    if label == "git" else [binary, "run", "--focus", "--", "cargo", "test"])
            cases[version] = [args]
        samples = {key: {"ms": [], "tokens": []} for key in cases}
        for i in range(-warmups, 11):
            for key in list(cases)[::1 if i % 2 == 0 else -1]:
                start = time.perf_counter()
                text = "".join(run(cmd, where, env) for cmd in cases[key])
                elapsed = (time.perf_counter() - start) * 1000
                if label == "cargo":
                    verify("250 passed" in text, "Unexpected test count")
                if i >= 0:
                    samples[key]["ms"].append(round(elapsed, 3))
                    samples[key]["tokens"].append(encode(text))
        for key, values in samples.items():
            values["median_ms"] = statistics.median(values["ms"])
            values["median_tokens"] = statistics.median(values["tokens"])
            if key != "direct":
                cmds = e.QUERIES if label == "git" else [["cargo", "test"]]
                limit = 256 if label == "git" else 384
                values["json_tokens_one_capture"] = encode(run(
                    e.invocation(cmds, limit, label == "cargo", versions[key]), where, env))
        report["timings"][label] = samples
    return report


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp:
        cwd = Path(tmp) / "tests"
        cwd.mkdir()
        env = dict(os.environ, MUNINN_HOME=str(cwd.parent / "home"), MUNINN_TEST_HOME=tmp,
                   MUNINN_LEARN="project", CARGO_NET_OFFLINE="true", CARGO_TERM_COLOR="never")
        env.pop("CARGO_TARGET_DIR", None)
        run(["git", "init", "-q"], cwd, env)
        print(json.dumps(compare(Path(sys.argv[1]).resolve(), e.EXE, cwd, env), indent=2))
