#![forbid(unsafe_code)]

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{json, Value};
use tempfile::tempdir;

fn cli(root: &Path, dir: &str) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_muninn"));
    cmd.current_dir(root.join(dir))
        .env("MUNINN_HOME", root.join("home"))
        .env_remove("MUNINN_MEMORY_ROOT")
        .env_remove("MEMORY_ROOT")
        .env_remove("MEMORY_SYNC_TARGET_ROOT");
    cmd
}

fn call(root: &Path, dir: &str, args: &[&str]) -> String {
    let out = cli(root, dir).args(args).output().unwrap();
    assert!(
        out.status.success(),
        "{args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn first_md_file_under(base: &Path) -> PathBuf {
    for entry in fs::read_dir(base).unwrap() {
        let p = entry.unwrap().path();
        if p.is_dir() {
            for inner in fs::read_dir(&p).unwrap() {
                let ip = inner.unwrap().path();
                if ip.extension().and_then(|s| s.to_str()) == Some("md") {
                    return ip;
                }
            }
        }
    }
    panic!("expected at least one .md card under {}", base.display());
}

#[test]
fn project_memory_follows_worktrees_and_global_sharing_is_explicit() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    for dir in ["a/.git/worktrees/linked", "b/.git", "linked"] {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    fs::write(
        root.join("linked/.git"),
        "gitdir: ../a/.git/worktrees/linked",
    )
    .unwrap();
    fs::write(root.join("a/.git/worktrees/linked/commondir"), "../..").unwrap();

    assert!(call(root, "a", &["recall"]).is_empty());
    assert!(!root.join("a/.git/muninn").exists());
    assert!(!root.join("home").exists());
    call(root, "a", &["remember", "支付", "退款先写入幂等键"]);
    assert!(!root.join("a/.git/muninn/memory").exists());
    assert!(first_md_file_under(&root.join("home/vault/projects")).is_file());
    assert!(call(root, "linked", &["recall", "退款", "幂等"]).contains("支付"));
    assert!(call(root, "b", &["recall"]).is_empty());
    call(root, "b", &["remember", "--global", "支付", "通用策略"]);
    let a = call(root, "a", &["recall", "支付"]);
    assert!(a.contains("幂等键") && !a.contains("通用策略"));
    assert!(call(root, "a", &["recall", "--global", "支付"]).contains("通用策略"));
    assert!(call(root, "b", &["recall", "支付"]).contains("通用策略"));
    assert!(!cli(root, "")
        .args(["remember", "private", "no project"])
        .output()
        .unwrap()
        .status
        .success());
    assert!(!call(root, "b", &["recall"]).contains("no project"));
}

#[test]
fn revisions_are_idempotent_and_searchable_after_archival() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join(".git")).unwrap();
    let run = |args: &[&str]| call(root, "", args);
    for _ in 0..2 {
        run(&["remember", "Build", "use make"]);
    }
    assert!(run(&["recall", "--archived"]).is_empty());
    run(&["remember", "build", "use cargo"]);
    assert!(run(&["recall", "make"]).is_empty());
    assert!(run(&["recall", "--archived", "MAKE"]).contains("use make"));
    assert!(run(&["recall", "BUILD"]).contains("use cargo"));
    run(&["archive", "build"]);
    assert!(run(&["recall"]).is_empty());
    let rows: Value = serde_json::from_str(&run(&["recall", "--archived", "--json"])).unwrap();
    assert_eq!(rows.as_array().unwrap().len(), 2);
    assert_eq!(rows[0]["scope"], "project");
    assert_eq!(rows[0]["text"], "use cargo");
    assert_eq!(rows[1]["text"], "use make");
    assert!(rows[0]["revision"].as_u64() > rows[1]["revision"].as_u64());
    assert!(call(root, "", &["recall", "--global", "--archived"]).is_empty());
}

#[test]
fn concurrent_writers_do_not_lose_notes_and_damaged_data_is_preserved() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join(".git")).unwrap();
    let writers: Vec<_> = (0..8)
        .map(|i| {
            cli(root, "")
                .args(["remember", &format!("topic{i}"), "verified"])
                .stdout(Stdio::null())
                .spawn()
                .unwrap()
        })
        .collect();
    for mut child in writers {
        assert!(child.wait().unwrap().success());
    }
    let run = |args: &[&str]| call(root, "", args);
    assert_eq!(run(&["recall"]).lines().count(), 3);
    assert_eq!(run(&["recall", "--limit", "8"]).lines().count(), 8);
    assert!(!root.join(".git/muninn/memory").exists());
    let cfg_dir = root.join("home/vault/.config");
    fs::create_dir_all(&cfg_dir).unwrap();
    let path = cfg_dir.join("projects.json");
    fs::write(&path, "{bad").unwrap();
    let failed = cli(root, "")
        .args(["remember", "topic9", "danger"])
        .output()
        .unwrap();
    assert!(!failed.status.success());
    assert_eq!(fs::read_to_string(&path).unwrap(), "{bad");
    assert_eq!(run(&["recall", "--limit", "8"]).lines().count(), 8);
}

#[test]
fn secrets_and_invalid_keys_are_rejected_before_persistence() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let secret_key = format!("{}{}", "AKIA", "A".repeat(16));
    for args in [
        [secret_key.as_str(), "do not store key"],
        ["../secret", "invalid path"],
        ["payment", "password='never save this'"],
        ["payment", r#"{"api_key":"do-not-keep"}"#],
        ["payment", concat!("-----", "BEGIN PRIVATE", " KEY-----")],
        ["payment", "Bearer this-is-a-test-token"],
        ["payment", "DATABASE_PASSWORD=avoidthis"],
        ["payment", "https://user:secret@example.org"],
    ] {
        let out = cli(root, "")
            .args(["remember", "--global"])
            .args(args)
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert!(out.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&out.stderr).contains(args[1]));
    }
    assert!(!root.join("home").exists());
}

#[test]
fn an_incomplete_catalog_cannot_clobber_an_archive() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join(".git")).unwrap();
    call(root, "", &["remember", "build", "preserve"]);
    call(root, "", &["archive", "build"]);
    assert!(!root.join(".git/muninn/memory").exists());
    let archived_md = first_md_file_under(&root.join("home/vault/archive"));
    assert!(fs::read_to_string(&archived_md)
        .unwrap()
        .contains("preserve"));
    let cfg_dir = root.join("home/vault/.config");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::write(cfg_dir.join("projects.json"), "{bad").unwrap();
    let out = cli(root, "")
        .args(["remember", "other", "new"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(fs::read_to_string(&archived_md)
        .unwrap()
        .contains("preserve"));
}

#[test]
fn prompt_prioritizes_project_even_when_global_catalog_breaks() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join(".git")).unwrap();
    call(root, "", &["remember", "api", "local note"]);
    call(
        root,
        "",
        &["remember", "--global", "architecture", "shared note"],
    );
    let first = prompt(root, "codex", "review architecture and api").to_string();
    assert!(first.contains("local note") && !first.contains("shared note"));
    let global_dir = root.join("home/vault/projects/shared-global");
    fs::remove_dir_all(&global_dir).unwrap();
    fs::write(&global_dir, "{bad").unwrap();
    assert!(prompt(root, "claude", "review api")
        .to_string()
        .contains("local note"));
}

fn prompt(root: &Path, harness: &str, query: &str) -> Value {
    let mut child = cli(root, "")
        .args(["hook", harness])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let payload = if harness == "antigravity" {
        json!({"hookEventName":"PreInvocation","conversationId":harness,"lastUserInput":query})
    } else {
        json!({"hook_event_name":"UserPromptSubmit","session_id":harness,"prompt":query})
    };
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn short_status_has_no_boilerplate_and_never_marks_a_pin_delivered() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join(".git")).unwrap();
    let run = |args: &[&str]| call(root, "", args);
    assert!(run(&["status", "--short"]).is_empty());
    run(&["pin", "Check the migration"]);
    run(&["remember", "ci", "Run the workspace tests"]);
    let report: Value = serde_json::from_str(&run(&["status", "--json"])).unwrap();
    let preview = run(&["status", "--short"]);
    assert_eq!(
        preview.trim_end(),
        report["blackbox_preview"].as_str().unwrap()
    );
    assert!(!preview.contains("workspace tests"));
    let first = prompt(root, "codex", "CI");
    let hint = first["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(hint.contains("Check the migration") && hint.contains("workspace tests"));
    assert!(hint.chars().count() <= 600);
    assert_eq!(prompt(root, "codex", "CI"), json!({}));
}

#[test]
fn prompt_recall_is_relevant_bounded_and_deduplicated_per_session() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join(".git")).unwrap();
    let run = |args: &[&str]| call(root, "", args);
    run(&["remember", "支付", "先校验签名"]);
    run(&["remember", "--global", "rust", "cargo test"]);
    for harness in ["claude", "codex", "antigravity"] {
        let unrelated = prompt(root, harness, "trust this document");
        assert!(!unrelated.to_string().contains("cargo test"));
        let first = prompt(root, harness, "请检查支付流程");
        assert!(first.to_string().contains("先校验签名"));
        assert!(!first.to_string().contains("cargo test"));
        assert!(prompt(root, harness, "check Rust")
            .to_string()
            .contains("cargo test"));
        assert!(!prompt(root, harness, "支付")
            .to_string()
            .contains("先校验签名"));
    }
    run(&["remember", "支付", "先检查幂等"]);
    assert!(prompt(root, "codex", "支付")
        .to_string()
        .contains("先检查幂等"));
    run(&["archive", "支付"]);
    assert_eq!(prompt(root, "codex", "支付"), json!({}));
    assert_eq!(prompt(root, "claude", "支付"), json!({}));
    let state = fs::read_dir(root.join(".git/muninn")).unwrap();
    for path in state.flatten().map(|e| e.path()).filter(|p| p.is_file()) {
        assert!(!fs::read_to_string(path).unwrap().contains("请检查支付流程"));
    }
}
