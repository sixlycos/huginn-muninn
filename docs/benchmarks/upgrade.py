"""Rehearse installation, worker drain and rollback in a disposable worktree only."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time

from evidence import EXE


def require(check, description):
    if not check:
        raise RuntimeError(description)


def rehearse(folder, baseline, candidate):
    repo, home = folder / "repo", folder / "home"
    installed = folder / EXE.name
    env = dict(os.environ, MUNINN_HOME=str(home), MUNINN_TEST_HOME=str(folder),
               CARGO_NET_OFFLINE="true", CARGO_TERM_COLOR="never")
    for name in ("CARGO_TARGET_DIR", "MUNINN_AUTO", "MUNINN_LEARN", "CM_HOME"):
        env.pop(name, None)
    (repo / "src").mkdir(parents=True)
    (repo / "tests").mkdir()
    source = repo / "src/lib.rs"
    runs = repo / "runs"

    def invoke(*args, event=None, paused=False, want=0):
        p = subprocess.run(args, cwd=repo, env=dict(env, MUNINN_AUTO="off") if paused else env,
                           input=json.dumps(event) if event else "", text=True, capture_output=True, timeout=60)
        require(p.returncode == want, f"Unexpected exit {p.returncode} for {args[0]}")
        return p.stdout

    def switch(binary, version):
        temp = folder / "next"
        shutil.copy2(binary, temp)
        os.replace(temp, installed)
        require(invoke(installed, "--version", paused=True).strip() == "muninn " + version, "Version mismatch")

    def write(n):
        source.write_text("pub fn value() -> i32 { %d }\n" % n)

    def edit(n, paused=False):
        write(n)
        invoke(installed, "hook", "codex", paused=paused, event={
            "hook_event_name": "PostToolUse", "session_id": "fixture", "cwd": str(repo),
            "tool_name": "apply_patch", "tool_use_id": f"edit-{n}",
            "tool_input": {"command": "*** Begin Patch\n*** Update File: src/lib.rs\n*** End Patch"}
        })

    def state():
        return invoke(installed, "auto", "status")

    def count():
        return len(runs.read_text().splitlines()) if runs.exists() else 0

    def wait(check):
        deadline = time.monotonic() + 40
        while not check():
            require(time.monotonic() < deadline, "Timed out waiting for the isolated worker")
            time.sleep(0.1)

    invoke("git", "init", "-q")
    (repo / "Cargo.toml").write_text("[package]\nname='fixture'\nversion='0.1.0'\nedition='2021'\n")
    for i in range(1, 6):
        write(i)
        (repo / "tests/case.rs").write_text("// revision %d\n" % i + """
#[test]
fn check() {
    use std::io::Write;
    let value = fixture::value();
    let mut log = std::fs::OpenOptions::new().append(true).create(true).open("runs").unwrap();
    writeln!(log, "{}", value).unwrap();
    if value == 8 {
        for _ in 0..300 {
            if std::path::Path::new("release").exists() { return; }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        panic!("fixture timed out");
    }
}
""")
        invoke("git", "add", "src/lib.rs", "tests/case.rs", "Cargo.toml")
        invoke("git", "-c", "user.name=Fixture", "-c", "user.email=test@example.invalid",
               "-c", "commit.gpgsign=false", "commit", "-qm", "fixture")

    switch(baseline, "4.0.0")
    args = ("src/lib.rs",)
    invoke(installed, "auto", "try", *args)
    invoke(installed, "auto", "enable", *args)
    edit(8)
    wait(lambda: count() == 2 and "running" in state())
    edit(9)
    require("queued" in state(), "Expected queued work behind a running check")
    # Pause new events. A process that has already started still owns its queue.
    (repo / "release").touch()
    wait(lambda: count() == 3 and "1 passed" in state())
    wait(lambda: "1 passed" in invoke(installed, "auto", "status", paused=True))
    legacy = next((home / "auto").glob("*/tests.json"))
    old_bytes = legacy.read_bytes()
    switch(candidate, "0.5.0")
    require("No trials" in state(), "Old approval was imported")
    require(json.loads(invoke(installed, "auto", "receipt", "--json"))["runs"] == 0, "Old history")
    invoke(installed, "auto", "enable", *args, want=1)
    automatic = []
    before = count()
    edit(10)
    invoke(installed, "auto", "--drain")
    automatic.append(count() - before)
    invoke(installed, "auto", "try", *args)
    require(count() == before + 1, "Expected exactly one manual trial")
    before = count()
    edit(11)
    invoke(installed, "auto", "--drain")
    automatic.append(count() - before)
    write(10)
    invoke(installed, "auto", "enable", *args)
    edit(12)
    wait(lambda: "1 passed" in state())
    automatic.append(count() - before)
    before = count()
    invoke(installed, "auto", "revoke", *args)
    edit(13)
    invoke(installed, "auto", "--drain")
    automatic.append(count() - before)
    require(automatic == [0, 0, 1, 0], "Unexpected automation count")
    require(legacy.read_bytes() == old_bytes, "Legacy file changed")
    # A new process using the rolled-back binary must start with hooks paused.
    switch(baseline, "4.0.0")
    require("src/lib.rs" in invoke(installed, "auto", "status", paused=True), "Cannot inspect old grant")
    edit(14, paused=True)
    require(count() == before, "Rollback resumed automatic work")
    return {"worker_inputs": runs.read_text().splitlines()[:3], "automatic": automatic,
            "legacy_unchanged": True, "paused_rollback": True}


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp:
        print(json.dumps(rehearse(Path(tmp).resolve(), Path(sys.argv[1]).resolve(), EXE)))
