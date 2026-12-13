#![forbid(unsafe_code)]

use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::{json, Value};
use tempfile::TempDir;

const CLAUDE: &str = ".claude/settings.json";
const CODEX: &str = ".codex/hooks.json";
const AGY: &str = ".gemini/config/hooks.json";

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
