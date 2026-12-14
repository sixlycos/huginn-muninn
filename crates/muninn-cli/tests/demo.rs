#![forbid(unsafe_code)]

use serde_json::Value;
use std::fs;
use std::process::Command;

fn payload(html: &str) -> Value {
    let data = html
        .split_once(r#"<script type="application/json" id="evidence">"#)
        .unwrap()
        .1
        .split_once("</script>")
        .unwrap()
        .0;
    serde_json::from_str(data).unwrap()
}

#[test]
fn standalone_replay_uses_real_learning_decisions_and_does_not_clobber_files() {
    let temp = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_muninn"))
            .args(args)
            .current_dir(temp.path())
            .env("MUNINN_HOME", temp.path().join("never"))
            .env_remove("MUNINN_LEARN")
            .env("PATH", "")
            .output()
            .unwrap()
    };
    let out = run(&["demo", "--html", "demo.html"]);
    assert!(out.status.success(), "{out:?}");
    let path = temp.path().join("demo.html");
    let html = fs::read_to_string(&path).unwrap();
    assert!(
        html.contains("Content-Security-Policy")
            && !html.contains("https://")
            && !html.contains("http://")
    );
    let report = payload(&html);
    assert_eq!(report["demo"], true);
    let commands = report["commands"].as_array().unwrap();
    assert!(commands
        .iter()
        .any(|c| c["command"] == "cargo test --workspace"
            && c["shared"] == true
            && c["archived"] == false));
    assert!(commands
        .iter()
        .any(|c| c["command"] == "cargo test" && c["archived"] == true));
    for (idx, code, action) in [(0, "E0308", "x.to_owned()"), (1, "TS2322", "String(x)")] {
        let case = &report["cases"][idx];
        assert_eq!(case["code"], code);
        assert_eq!(case["edit"], action);
        let steps = &case["steps"];
        assert!(steps[0]["project"].as_str().unwrap().contains(action));
        assert!(steps[0]["compatible"].is_null());
        let shared = steps[1]["compatible"].as_str().unwrap();
        assert!(
            shared.contains(action) && !shared.contains("src/") && shared.chars().count() <= 120
        );
        assert!(steps[1]["unrelated"].is_null());
    }
    assert!(!run(&["demo", "--html", "demo.html"]).status.success());
    assert!(!run(&["demo", "--html", "other.exe"]).status.success());
    assert!(!run(&["demo", "--html"]).status.success());
    assert_eq!(fs::read_to_string(path).unwrap(), html);
    assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
}

#[test]
fn empty_report_is_offline_and_excludes_manual_notes() {
    let tmp = tempfile::tempdir().unwrap();
    fs::create_dir(tmp.path().join(".git")).unwrap();
    let call = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_muninn"))
            .args(args)
            .current_dir(tmp.path())
            .env("MUNINN_HOME", tmp.path().join("home"))
            .output()
            .unwrap()
    };
    assert!(call(&["remember", "api", "private-manual-note"])
        .status
        .success());
    let out = call(&["recall", "--html", "empty.html"]);
    assert!(out.status.success(), "{out:?}");
    let html = fs::read_to_string(tmp.path().join("empty.html")).unwrap();
    assert!(!html.contains("private-manual-note"));
    let data = payload(&html);
    assert_eq!(data["demo"], false);
    assert!(data["cases"].as_array().unwrap().is_empty());
    assert!(data["commands"].as_array().unwrap().is_empty());
    assert!(!tmp
        .path()
        .join(".git/muninn/memory/learned-v2.json")
        .exists());
}

#[test]
fn demo_needs_no_git_and_leaves_home_and_workspace_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_muninn"))
        .current_dir(dir.path())
        .env("MUNINN_TEST_HOME", dir.path())
        .env("MUNINN_HOME", dir.path().join("home"))
        .env_remove("MUNINN_LEARN")
        .env("PATH", "")
        .arg("demo")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = String::from_utf8(output.stdout).unwrap();
    for expected in [
        "2 commands",
        "bytes",
        "no remember",
        "[project passed] rust.test: cargo test --workspace",
        "[global passed] rust.test: cargo test --workspace",
        "archived  [project passed] rust.test: cargo test\n",
        "[global recheck] E0308 (&str -> String) x.to_owned() | cargo check",
        "[global recheck] TS2322 (number -> string) String(x) | pnpm typecheck",
        "muninn run",
    ] {
        assert!(report.contains(expected), "{report}");
    }
    assert!(report.len() < 600);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn agent_guide_is_portable_and_read_only() {
    let tmp = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_muninn"))
        .current_dir(tmp.path())
        .env("MUNINN_HOME", tmp.path().join("home"))
        .env("PATH", "")
        .arg("guide")
        .output()
        .unwrap();
    assert!(output.status.success() && output.stderr.is_empty());
    assert_eq!(
        output.stdout,
        include_bytes!("../../../skills/muninn/SKILL.md")
    );
    assert!(output.stdout.len() < 900);
    assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 0);
}

#[test]
fn demo_respects_learning_preferences() {
    let tmp = tempfile::tempdir().unwrap();
    for (mode, expected) in [
        ("project", "sharing disabled"),
        ("off", "Check MUNINN_LEARN"),
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_muninn"))
            .current_dir(tmp.path())
            .env("MUNINN_HOME", tmp.path().join("home"))
            .env("MUNINN_LEARN", mode)
            .arg("demo")
            .output()
            .unwrap();
        let report = String::from_utf8(out.stdout).unwrap();
        assert!(
            out.status.success() && report.contains(expected),
            "{report}"
        );
        assert!(!report.contains("[global"));
    }
    assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 0);
}
