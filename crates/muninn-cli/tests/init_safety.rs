#![forbid(unsafe_code)]

use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::{json, Value};
use tempfile::TempDir;

const CLAUDE: &str = ".claude/settings.json";
const CODEX: &str = ".codex/hooks.json";
const AGY: &str = ".gemini/config/hooks.json";

#[test]
fn first_run_finds_a_focused_test_without_writing_or_running_it() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .current_dir(root)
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
        assert!(output.status.success(), "{output:?}");
    };
    let preview = || {
        let output = Command::new(env!("CARGO_BIN_EXE_muninn"))
            .current_dir(root)
            .env("MUNINN_TEST_HOME", root)
            .env("MUNINN_HOME", root.join("private-home"))
            .arg("init")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    git(&["init", "-q"]);
    for dir in ["app/src", "app/tests", ".github/workflows"] {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    fs::write(root.join("Cargo.toml"), "[workspace]\nmembers=['app']").unwrap();
    fs::write(
        root.join("app/Cargo.toml"),
        "[package]\nname='my-app'\nversion='0.1.0'",
    )
    .unwrap();
    fs::write(
        root.join(".github/workflows/ci.yml"),
        "steps:\n  - run: cargo test && echo do-not-print\n  - run: cargo test --workspace",
    )
    .unwrap();
    let cold = preview();
    assert!(
        cold.contains("muninn run --receipt -- cargo test --workspace"),
        "{cold}"
    );
    assert!(!cold.contains("do-not-print"));
    for i in 0..6 {
        if i == 4 {
            assert!(!preview().contains("--test login"));
        }
        fs::write(root.join("app/src/lib.rs"), format!("// {i}")).unwrap();
        for file in ["README.md", "README.fr.md"] {
            fs::write(root.join(file), format!("Revision {i}")).unwrap();
        }
        if i < 5 {
            fs::write(root.join("app/tests/login.rs"), format!("// {i}")).unwrap();
        }
        git(&["add", "."]);
        git(&["commit", "-qm", "private-message"]);
    }
    let found = preview();
    assert!(
        found.contains("app/src/lib.rs")
            && found.contains("app/tests/login.rs")
            && found.contains("5/6")
            && found.contains("README.fr.md")
            && found.contains("6/6")
            && !found.contains("private-message"),
        "{found}"
    );
    assert!(
        found.contains("cargo test -p my-app --test login")
            && found.contains("muninn auto try app/src/lib.rs"),
        "{found}"
    );
    assert!(!root.join(".git/muninn").exists());
    assert!(!root.join("private-home").exists());
    assert!(!root.join("target").exists());
    fs::remove_file(root.join("app/tests/login.rs")).unwrap();
    assert!(!preview().contains("login"));
}

fn run(home: &Path, action: &str, flag: &str) -> bool {
    Command::new(env!("CARGO_BIN_EXE_muninn"))
        .current_dir(home)
        .env("MUNINN_TEST_HOME", home)
        .env_remove("MUNINN_HOME")
        .env_remove("CM_HOME")
        .args([action, flag])
        .output()
        .unwrap()
        .status
        .success()
}

#[test]
fn init_rejects_invalid_or_conflicting_config_before_backup() {
    for (flag, path, original) in [
        ("--claude", CLAUDE, "{"),
        ("--codex", CODEX, "[]"),
        ("--antigravity", AGY, "null"),
        ("--claude", CLAUDE, r#"{"hooks":42}"#),
        ("--codex", CODEX, r#"{"hooks":{"Stop":{}}}"#),
        ("--antigravity", AGY, r#"{"muninn":{"custom":true}}"#),
    ] {
        let dir = TempDir::new().unwrap();
        let file = dir.path().join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, original).unwrap();
        assert!(!run(dir.path(), "init", flag), "{flag} accepted {original}");
        assert_eq!(fs::read_to_string(&file).unwrap(), original);
        assert!(!dir.path().join(format!("{path}.muninn.bak")).exists());
    }
}

#[test]
fn uninstall_restores_original_empty_events_and_keeps_non_hook_commands() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join(CODEX);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    let original = r#"{"hooks":{"Stop":[],"PreToolUse":[{"hooks":[{"command":"muninn run -- echo hook codex"}]}]}}"#;
    fs::write(&file, original).unwrap();
    assert!(run(dir.path(), "init", "--codex"));
    assert!(fs::read_to_string(&file)
        .unwrap()
        .contains("hook codex --event"));
    assert!(run(dir.path(), "uninstall", "--codex"));
    assert_eq!(fs::read_to_string(file).unwrap(), original);
}

#[test]
fn uninstall_preserves_changes_made_after_init() {
    for (flag, path) in [
        ("--claude", CLAUDE),
        ("--codex", CODEX),
        ("--antigravity", AGY),
    ] {
        let dir = TempDir::new().unwrap();
        let file = dir.path().join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, r#"{"theme":"light"}"#).unwrap();
        assert!(run(dir.path(), "init", flag));
        let mut live: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        live["theme"] = json!("dark");
        let group = if path == AGY { "muninn" } else { "hooks" };
        let own_hook = json!({"command":"echo user"});
        live[group]["PreToolUse"][0]["hooks"]
            .as_array_mut()
            .unwrap()
            .push(own_hook.clone());
        live[group]["Custom"] = json!([]);
        fs::write(&file, live.to_string()).unwrap();
        assert!(run(dir.path(), "uninstall", flag));
        let after: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        assert_eq!(after["theme"], "dark", "{flag}");
        assert_eq!(after[group]["PreToolUse"][0]["hooks"], json!([own_hook]));
        assert_eq!(after[group]["Custom"], json!([]));
        assert!(after[group].get("Stop").is_none());
    }
}

#[test]
fn uninstall_leaves_an_unmanaged_group_and_invalid_live_config_intact() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join(AGY);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    let custom = r#"{"muninn":{"enabled":true,"Stop":[{"command":"echo user"}]}}"#;
    fs::write(&file, custom).unwrap();
    assert!(run(dir.path(), "uninstall", "--antigravity"));
    assert_eq!(fs::read_to_string(&file).unwrap(), custom);

    fs::write(&file, "{").unwrap();
    fs::write(dir.path().join(format!("{AGY}.cm.bak")), "{}").unwrap();
    assert!(!run(dir.path(), "uninstall", "--antigravity"));
    assert_eq!(fs::read_to_string(file).unwrap(), "{");
}
