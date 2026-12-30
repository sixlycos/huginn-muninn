#![forbid(unsafe_code)]

use std::fs;
use std::process::Command;

#[test]
fn demo_needs_no_git_and_leaves_home_and_workspace_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_muninn"))
            .current_dir(dir.path())
            .env("MUNINN_TEST_HOME", dir.path())
            .env("MUNINN_HOME", dir.path().join("home"))
            .env_remove("MUNINN_LEARN")
            .env("PATH", "")
            .args(args)
            .output()
            .unwrap()
    };
    let output = run(&["demo"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = String::from_utf8(output.stdout).unwrap();
    for expected in [
        "2 commands",
        "bytes",
        "muninn remember",
        "muninn recall",
        "muninn run",
    ] {
        assert!(report.contains(expected), "{report}");
    }
    assert!(report.len() < 600);
    assert!(!run(&["demo", "--html", "demo.html"]).status.success());
    assert!(!run(&["demo", "--unknown"]).status.success());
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
fn recall_rejects_removed_html_and_auto_flags_without_creating_legacy_dirs() {
    let tmp = tempfile::tempdir().unwrap();
    fs::create_dir(tmp.path().join(".git")).unwrap();
    let call = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_muninn"))
            .args(args)
            .current_dir(tmp.path())
            .env("MUNINN_HOME", tmp.path().join("home"))
            .env_remove("MUNINN_MEMORY_ROOT")
            .output()
            .unwrap()
    };
    assert!(call(&["remember", "api", "private-manual-note"])
        .status
        .success());
    assert!(!call(&["recall", "--html", "empty.html"]).status.success());
    assert!(!call(&["recall", "--auto"]).status.success());
    assert!(!tmp.path().join("empty.html").exists());
    assert!(!tmp.path().join(".git/muninn/memory").exists());
}
