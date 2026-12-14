#![forbid(unsafe_code)]

use serde_json::{json, Value};
use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};
use tempfile::TempDir;

#[test]
fn approved_edit_tests_are_quiet_deduplicated_and_revocable() {
    let temp = TempDir::new().unwrap();
    let repo = temp.path().join("project");
    let home = temp.path().join("private-home");
    let source = repo.join("src/lib.rs");
    let test = repo.join("tests/login.rs");
    let runs = repo.join("runs.txt");
    fs::create_dir_all(repo.join("src")).unwrap();
    fs::create_dir_all(repo.join("tests")).unwrap();
    fs::write(
        repo.join("Cargo.toml"),
        "[package]\nname='fixture'\nversion='0.1.0'\nedition='2021'\n",
    )
    .unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(&repo)
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=disabled",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    };
    git(&["init", "-q"]);
    for i in 1..=5 {
        fs::write(&source, format!("pub fn value() -> i32 {{ {i} }}")).unwrap();
        fs::write(repo.join("src/peer.rs"), format!("// revision {i}")).unwrap();
        fs::write(
            &test,
            format!(
                r#"// revision {i}
use std::io::Write;
#[test]
fn login() {{
    let reject = std::fs::read_to_string("src/peer.rs").unwrap().contains("reject");
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open("runs.txt").unwrap();
    writeln!(f, "{{}}", fixture::value()).unwrap();
    if fixture::value() == 39 {{
        for _ in 0..300 {{
            if std::path::Path::new("release").exists() {{ break; }}
            std::thread::sleep(std::time::Duration::from_millis(50));
        }}
        std::fs::write("finished", "").unwrap();
    }}
    assert!(!reject && fixture::value() > 0, "private-assertion");
}}"#
            ),
        )
        .unwrap();
        git(&[
            "add",
            "Cargo.toml",
            "src/lib.rs",
            "src/peer.rs",
            "tests/login.rs",
        ]);
        git(&["commit", "-qm", "update login"]);
    }
    let cli = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_muninn"));
        cmd.current_dir(&repo)
            .env("MUNINN_HOME", &home)
            .env("MUNINN_TEST_HOME", temp.path())
            .env_remove("CM_HOME")
            .env_remove("MUNINN_LEARN")
            .env_remove("MUNINN_AUTO")
            .env_remove("CARGO_TARGET_DIR")
            .env("CARGO_NET_OFFLINE", "true")
            .env("CARGO_TERM_COLOR", "never");
        cmd
    };
    let auto = |args: &[&str], ok: bool| {
        let out = cli().arg("auto").args(args).output().unwrap();
        assert_eq!(out.status.success(), ok, "{args:?} {out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let send = |cmd: &mut Command, body: Value| {
        let mut child = cmd
            .args(["hook", "codex"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(body.to_string().as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let event = |body| send(&mut cli(), body);
    let edit = |id: &str, value: i32| {
        let started = Instant::now();
        fs::write(&source, format!("pub fn value() -> i32 {{ {value} }}")).unwrap();
        let output = event(json!({
            "hook_event_name": "PostToolUse", "session_id": "edits", "cwd": repo,
            "tool_name": "apply_patch", "tool_use_id": id,
            "tool_input": {"command": "*** Begin Patch\n*** Update File: src/lib.rs\n*** End Patch"}
        }));
        eprintln!("{id}: {:?}", started.elapsed());
        output
    };
    let count = || {
        fs::read_to_string(&runs)
            .unwrap_or_default()
            .lines()
            .count()
    };
    let wait = |expected: usize, word: &str| {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let status = auto(&["status"], true);
            assert!(!status.contains("private-assertion"));
            if count() == expected && status.contains(word) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "expect={word} runs={} status={status}",
                count()
            );
            sleep(Duration::from_millis(75));
        }
    };
    let receipt =
        || -> Value { serde_json::from_str(&auto(&["receipt", "--json"], true)).unwrap() };
    assert!(auto(&["receipt"], true).contains("No automatic"));
    assert_eq!(receipt()["runs"], 0);
    let list = auto(&["list"], true);
    assert!(
        list.contains("5/5") && list.contains("cargo test --test login"),
        "{list}"
    );
    assert!(!home.exists() && !runs.exists() && !repo.join(".git/muninn").exists());
    let enable = ["enable", "src/lib.rs"];
    let trial = ["try", "src/lib.rs"];
    // Model the 4.x storage key for this exact worktree, not a different checkout.
    let key = blake3::hash(
        &serde_json::to_vec(&(
            repo.canonicalize().unwrap(),
            repo.join(".git").canonicalize().unwrap(),
        ))
        .unwrap(),
    )
    .to_hex()
    .to_string();
    let legacy = home.join("auto").join(&key);
    fs::create_dir_all(&legacy).unwrap();
    let old = br#"{"rules":{"src/lib.rs":{"command":"cargo test --test login","test":"tests/login.rs","inputs":"","source_hash":"","state":"queued"}},"history":[]}"#;
    fs::write(legacy.join("tests.json"), old).unwrap();
    fs::write(legacy.join("codex.json"), "OLD-TURN-MARKER").unwrap();
    assert!(auto(&["status"], true).contains("No trials or approvals"));
    auto(&["--drain"], true);
    edit("upgrade", 6);
    assert!(!home.join("auto-v2").join(&key).join("tests.json").exists());
    assert_eq!(count(), 0);
    fs::write(&source, "pub fn value() -> i32 { 5 }").unwrap();
    auto(&enable, false);
    auto(&["try", "../src/lib.rs"], false);
    assert!(!cli()
        .env("MUNINN_HOME", repo.join(".muninn"))
        .arg("auto")
        .args(trial)
        .output()
        .unwrap()
        .status
        .success());
    let body = fs::read(&test).unwrap();
    fs::write(&test, "").unwrap();
    auto(&trial, false);
    auto(&enable, false);
    assert_eq!(count(), 0);
    fs::write(&test, &body).unwrap();
    auto(&trial, true);
    assert_eq!(count(), 1);
    edit("before", 6);
    auto(&enable, false);
    assert_eq!(count(), 1);
    fs::write(&source, "pub fn value() -> i32 { 5 }").unwrap();
    auto(&enable, true);
    assert_eq!(receipt()["batches"], json!([]), "trials are not automation");
    let other = temp.path().join("other");
    fs::create_dir_all(other.join(".git")).unwrap();
    let isolated = cli()
        .current_dir(&other)
        .args(["auto", "status"])
        .output()
        .unwrap();
    assert!(
        isolated.status.success()
            && !String::from_utf8(isolated.stdout)
                .unwrap()
                .contains("login")
    );
    fs::write(&source, "pub fn value() -> i32 { 13 }").unwrap();
    send(
        cli().env("MUNINN_AUTO", "off"),
        json!({"hook_event_name":"PostToolUse","session_id":"edits","tool_use_id":"off",
        "tool_name":"apply_patch","tool_input":{"command":"*** Update File: src/lib.rs"}}),
    );
    event(
        json!({"hook_event_name":"PostToolUse","session_id":"edits","tool_use_id":"err",
        "tool_name":"apply_patch","error":"edit failed","tool_input":{"command":"*** Update File: src/lib.rs"}}),
    );
    assert!(auto(&["status"], true).contains("waiting for edit"));
    for value in [11, 12, 13, 14, 7] {
        assert_eq!(edit(&format!("burst-{value}"), value), json!({}));
        sleep(Duration::from_millis(55));
    }
    assert!(
        auto(&["status"], true).contains("queued"),
        "Cargo started before the edit burst settled"
    );
    wait(2, "passed");
    let burst = receipt();
    assert_eq!(burst["source_changes"], 5);
    assert_eq!(burst["runs"], 1);
    assert_eq!(burst["merged"], 4);
    assert_eq!(burst["passed"], 1);
    assert_eq!(burst["batches"][0]["command"], "cargo test --test login");
    assert_eq!(burst["batches"][0]["tests_passed"], 1);
    assert_eq!(burst, receipt(), "reading must not consume a receipt");
    assert!(auto(&["receipt"], true).contains("4 merged"));
    assert_eq!(
        fs::read_to_string(&runs)
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        ["5", "7"]
    );
    assert_eq!(edit("duplicate", 7), json!({}));
    assert_eq!(edit("temporary", -2), json!({}));
    assert_eq!(edit("undo", 7), json!({}));
    wait(2, "reused");
    let undo = receipt();
    assert_eq!(undo["source_changes"], 7);
    assert_eq!(undo["merged"], 5);
    assert_eq!(undo["reused"], 1);
    assert_eq!(undo["runs"], 1);
    assert_eq!(undo["current"]["verified"], 1);
    let quiet = event(
        json!({"hook_event_name":"UserPromptSubmit","session_id":"quiet","prompt":"continue"}),
    );
    assert!(!quiet.to_string().contains("reused") && !quiet.to_string().contains("passed"));
    sleep(Duration::from_millis(650));
    assert_eq!(count(), 2);
    edit("failure", -1);
    wait(3, "failed");
    let ledger = fs::read(home.join("auto-v2").join(&key).join("tests.json")).unwrap();
    let saved: Value = serde_json::from_slice(&ledger).unwrap();
    assert_eq!(
        saved["rules"]["src/lib.rs"]["state"],
        json!({"failed":"check"})
    );
    assert!(!saved.to_string().contains("private-assertion"));
    assert_eq!(receipt()["current"]["failed"], 1);
    assert!(!receipt().to_string().contains("private-assertion"));
    let handoff = cli().args(["status", "--short"]).output().unwrap();
    assert!(String::from_utf8(handoff.stdout)
        .unwrap()
        .contains("auto test failed"));
    let prompt = || {
        event(json!({"hook_event_name":"UserPromptSubmit","session_id":"next","prompt":"continue"}))
            .to_string()
    };
    assert!(prompt().contains("login"));
    assert!(!prompt().contains("login"));
    fs::write(&source, "pub fn value() -> i32 { 8 }").unwrap();
    let stale = auto(&["status"], true);
    assert_eq!(receipt()["current"]["failed"], 0);
    assert_eq!(receipt()["current"]["unverified"], 1);
    assert!(
        stale.contains("unverified") && !stale.contains("failed"),
        "{stale}"
    );
    let handoff = cli().args(["status", "--short"]).output().unwrap();
    assert!(!String::from_utf8(handoff.stdout)
        .unwrap()
        .contains("auto test failed"));
    edit("fix", 8);
    wait(4, "passed");
    edit("slow", 39);
    assert!(
        !repo.join("finished").exists(),
        "hook waited for a blocked test"
    );
    wait(5, "running");
    edit("queued", 40);
    wait(5, "queued");
    auto(&["revoke", "src/lib.rs"], true);
    fs::write(repo.join("release"), "").unwrap();
    for _ in 0..300 {
        if repo.join("finished").exists() {
            break;
        }
        sleep(Duration::from_millis(50));
    }
    assert!(repo.join("finished").exists());
    edit("revoked", 9);
    sleep(Duration::from_millis(300));
    assert_eq!(count(), 5);
    assert!(!auto(&["status"], true).contains("login"));
    auto(&enable, false);
    auto(&trial, true);
    auto(&enable, true);
    fs::remove_file(repo.join("release")).unwrap();
    edit("concurrent", 39);
    wait(7, "running");
    // A second write lands just before the first test finishes, ahead of its hook.
    fs::write(&source, "pub fn value() -> i32 { 41 }").unwrap();
    fs::write(repo.join("release"), "").unwrap();
    for _ in 0..150 {
        if !auto(&["status"], true).contains("running") {
            break;
        }
        sleep(Duration::from_millis(50));
    }
    assert!(auto(&["status"], true).contains("unverified"));
    edit("latest", 41);
    wait(8, "passed");
    edit("undo-across-head", 42);
    git(&["commit", "--allow-empty", "-qm", "new head"]);
    edit("old-bytes", 41);
    wait(9, "passed");
    assert!(!auto(&["status"], true).contains("reused"));
    // Two independently approved files share the same test. Only the second
    // changes while a failing run is blocked. The first must not retain its failure.
    auto(&["try", "src/peer.rs"], true);
    auto(&["enable", "src/peer.rs"], true);
    let peer = |id: &str, text: &str| {
        fs::write(repo.join("src/peer.rs"), text).unwrap();
        event(json!({
            "hook_event_name": "PostToolUse", "session_id": "edits", "cwd": repo,
            "tool_name": "apply_patch", "tool_use_id": id,
            "tool_input": {"command": "*** Begin Patch\n*** Update File: src/peer.rs\n*** End Patch"}
        }))
    };
    fs::remove_file(repo.join("release")).unwrap();
    edit("joint", 39);
    peer("peer", "// reject");
    wait(11, "running");
    assert_eq!(auto(&["status"], true).matches("running").count(), 2);
    peer("peer-fix", "// accept");
    fs::write(repo.join("release"), "").unwrap();
    wait(12, "passed");
    let joint = receipt();
    assert_eq!(joint["superseded"], 2, "{joint}");
    assert_eq!(joint["runs"], 9, "{joint}");
    assert_eq!(joint["current"]["failed"], 0);
    let latest = auto(&["status"], true);
    assert!(
        !latest.contains("failed") && latest.contains("unverified"),
        "{latest}"
    );
    assert!(!prompt().contains("auto test failed"));
    peer("undo-across-drift", "// temporary");
    fs::write(&test, "// changed").unwrap();
    peer("drift", "// accept");
    wait(12, "paused");
    assert_eq!(receipt()["current"]["paused"], 1);
    auto(&["revoke", "--all"], true);
    assert_eq!(receipt()["batches"], json!([]));
    assert!(!auto(&["status"], true).contains("login"));
    edit("revoked", 54);
    auto(&["--drain"], true);
    assert_eq!(count(), 12);
    assert_eq!(fs::read(legacy.join("tests.json")).unwrap(), old);
    assert_eq!(
        fs::read(legacy.join("codex.json")).unwrap(),
        b"OLD-TURN-MARKER"
    );
}
