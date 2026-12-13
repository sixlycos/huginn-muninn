#![forbid(unsafe_code)]

use std::fs;
use std::process::Command;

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
        "muninn run",
    ] {
        assert!(report.contains(expected), "{report}");
    }
    assert!(report.len() < 600);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}
