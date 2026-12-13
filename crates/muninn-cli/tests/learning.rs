#![forbid(unsafe_code)]

use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use serde_json::{json, Value};
use tempfile::TempDir;

fn workspace() -> TempDir {
    let temp = TempDir::new().unwrap();
    for dir in ["a", "b", "unrelated"] {
        let repo = temp.path().join(dir);
        fs::create_dir_all(repo.join(".git")).unwrap();
        if dir != "unrelated" {
            fs::write(repo.join("Cargo.toml"), "[workspace]\nmembers = []\n").unwrap();
        }
    }
    temp
}

fn cli(root: &Path, repo: &str) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_muninn"));
    cmd.current_dir(root.join(repo))
        .env("MUNINN_HOME", root.join("private-home"))
        .env_remove("MUNINN_LEARN");
    cmd
}

fn hook(cmd: &mut Command, harness: &str, event: Value) -> Value {
    let mut child = cmd
        .args(["hook", harness])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(event.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
    serde_json::from_slice(&out.stdout).unwrap()
}

fn shell(session: &str, command: &str) -> Value {
    json!({"session_id":session,"tool_name":"Bash","tool_use_id":"test-call",
        "hook_event_name":"PostToolUse","tool_input":{"command":command},
        "tool_response":"private-output-do-not-copy"})
}

fn prompts(root: &Path, repo: &str, query: &str) -> Value {
    hook(
        &mut cli(root, repo),
        "codex",
        json!({"session_id":"new-session","hook_event_name":"UserPromptSubmit","prompt":query}),
    )
}

fn recall(root: &Path, repo: &str, words: &[&str]) -> Vec<Value> {
    let out = cli(root, repo)
        .args(["recall", "--json", "--auto"])
        .args(words)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn confirmation_sharing_replacement_and_manual_priority_need_no_training_command() {
    let tmp = workspace();
    let root = tmp.path();
    let pass = |sid: &str, cmd: &str| {
        assert_eq!(
            hook(&mut cli(root, "a"), "claude", shell(sid, cmd)),
            json!({})
        );
    };
    pass("private-session-1", "cargo test");
    pass("private-session-1", "cargo test");
    assert!(recall(root, "a", &[]).is_empty());
    pass("private-session-2", "cargo test");
    let local = recall(root, "a", &[]);
    assert_eq!(local.len(), 1);
    assert_eq!(local[0]["scope"], "project");
    assert_eq!(local[0]["evidence"], "passed");
    let shared = recall(root, "b", &[]);
    assert_eq!(shared.len(), 1);
    assert_eq!(shared[0]["scope"], "global");
    assert_eq!(shared[0]["text"], "cargo test");
    assert!(recall(root, "unrelated", &[]).is_empty());
    assert_eq!(prompts(root, "b", "review CSS"), json!({}));
    let hint = prompts(root, "b", "怎么跑测试？");
    let line = hint["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(line.contains("cargo test") && line.chars().count() <= 100);
    assert_eq!(prompts(root, "b", "怎么跑测试？"), json!({}));
    let global = root.join("private-home/memory/learned.json");
    let bytes = fs::read(&global).unwrap();
    let payload = String::from_utf8_lossy(&bytes);
    assert!(!payload.contains("private-") && !payload.contains("test-call"));
    pass("3", "cargo test");
    assert_eq!(fs::read(global).unwrap(), bytes);
    assert_eq!(recall(root, "a", &[]), local);
    pass("4", "cargo test --workspace");
    assert_eq!(recall(root, "a", &[]), local);
    pass("5", "cargo test --workspace");
    assert_eq!(recall(root, "a", &[])[0]["text"], "cargo test --workspace");
    let old = recall(root, "a", &["--archived"]);
    assert_eq!(old.len(), 1);
    assert_eq!(old[0]["text"], "cargo test");
    assert_eq!(recall(root, "b", &[])[0]["text"], "cargo test --workspace");
    let saved = cli(root, "a")
        .args(["remember", "test", "Use the reviewed checklist"])
        .output()
        .unwrap();
    assert!(saved.status.success());
    let first = prompts(root, "a", "please test");
    assert!(first.to_string().contains("reviewed checklist"));
    assert!(!first.to_string().contains("cargo test"));
    assert!(!prompts(root, "a", "怎么跑测试")
        .to_string()
        .contains("cargo test"));
}

#[test]
fn codex_usage_is_local_and_never_mistaken_for_success() {
    let tmp = workspace();
    let root = tmp.path();
    for sid in ["1", "2"] {
        hook(&mut cli(root, "a"), "codex", shell(sid, "cargo check"));
    }
    assert_eq!(recall(root, "a", &[])[0]["evidence"], "observed");
    assert!(recall(root, "b", &[]).is_empty());
    assert!(!root.join("private-home").exists());
    for sid in ["3", "4"] {
        hook(&mut cli(root, "a"), "codex", shell(sid, "cargo check"));
        hook(
            &mut cli(root, "a"),
            "antigravity",
            json!({
                "conversationId":sid,"hookEventName":"PostToolUse","toolCall":{"name":"run_command","args":{"CommandLine":"cargo check"}},
                "result":"Command exited with code 0.\n\nDone."
            }),
        );
    }
    assert_eq!(recall(root, "b", &[])[0]["evidence"], "passed");
    assert_eq!(
        recall(root, "a", &["--archived"])[0]["evidence"],
        "observed"
    );
}

#[test]
fn ambiguous_failed_and_private_inputs_stay_out_of_memory() {
    let tmp = workspace();
    let root = tmp.path();
    for sid in ["1", "2"] {
        for cmd in [
            "cargo test --token secret",
            "cargo test && echo secret",
            "cargo test\npwd",
            "echo cargo test",
        ] {
            hook(&mut cli(root, "a"), "claude", shell(sid, cmd));
        }
        let mut interrupted = shell(sid, "cargo test");
        interrupted["is_interrupt"] = json!(true);
        hook(&mut cli(root, "a"), "claude", interrupted);
        let mut background = shell(sid, "cargo test");
        background["tool_input"]["run_in_background"] = json!(true);
        hook(&mut cli(root, "a"), "claude", background);
        for message in ["no output", "Command exited with code 1.\n\nfailure"] {
            hook(
                &mut cli(root, "a"),
                "antigravity",
                json!({
                    "conversationId":sid,"hookEventName":"PostToolUse","toolCall":{"id":sid,"name":"run_command","args":{"CommandLine":"cargo check"}},
                    "result":message
                }),
            );
        }
        hook(
            cli(root, "a").env("MUNINN_LEARN", "off"),
            "claude",
            shell(sid, "cargo test"),
        );
    }
    assert!(!root.join("a/.git/muninn/memory").exists());
    assert!(!root.join("private-home").exists());
    for sid in ["1", "2"] {
        hook(
            cli(root, "a").env("MUNINN_LEARN", "project"),
            "claude",
            shell(sid, "cargo test"),
        );
    }
    assert_eq!(recall(root, "a", &[]).len(), 1);
    assert!(!root.join("private-home").exists());
    let handoff = hook(
        cli(root, "a").env("MUNINN_LEARN", "off"),
        "codex",
        json!({"session_id":"s","hook_event_name":"UserPromptSubmit","prompt":"run tests"}),
    );
    assert!(!handoff.to_string().contains("cargo test"));
    assert!(handoff.to_string().contains("Fail(2x)"));
}

#[test]
fn independent_runner_invocations_confirm_and_failures_reset_pending_evidence() {
    let tmp = workspace();
    let root = tmp.path();
    let file = root.join("a/src/lib.rs");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(
        root.join("a/Cargo.toml"),
        "[package]\nname='fixture'\nversion='0.1.0'\nedition='2021'",
    )
    .unwrap();
    let run = |success: bool| {
        fs::write(
            &file,
            if success {
                "pub fn ok() {}"
            } else {
                "compile_error!(\"oops\");"
            },
        )
        .unwrap();
        let out = cli(root, "a")
            .env_remove("CARGO_TARGET_DIR")
            .env("CARGO_NET_OFFLINE", "true")
            .args([
                "run", "--jobs", "1", "--", "cargo", "check", ":::", "cargo", "check",
            ])
            .output()
            .unwrap();
        assert_eq!(out.status.success(), success, "{out:?}");
    };
    run(true);
    assert!(recall(root, "a", &[]).is_empty());
    run(false);
    run(true);
    assert!(recall(root, "a", &[]).is_empty());
    run(true);
    assert_eq!(recall(root, "b", &[])[0]["text"], "cargo check");
}

#[test]
fn real_edits_reuse_cached_git_partners_and_retire_weaker_associations() {
    use muninn_recorder::{cochange::CochangeCache, git_store::discover_git_repo};
    let tmp = workspace();
    let root = tmp.path();
    let repo = discover_git_repo(&root.join("a")).unwrap();
    let oid = "a".repeat(40);
    fs::write(repo.git_dir.join("HEAD"), &oid).unwrap();
    for file in ["src/parse.rs", "tests/syntax.rs"] {
        let path = repo.repo_top.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "pub fn parse() {}").unwrap();
    }
    let mut cache = CochangeCache {
        head_oid: oid,
        ..Default::default()
    };
    cache.file_commits.insert("src/parse.rs".into(), 7);
    cache
        .partners
        .insert("src/parse.rs".into(), vec!["tests/syntax.rs".into()]);
    let edit = |sid: &str| {
        hook(
            &mut cli(root, "a"),
            "codex",
            json!({"session_id":sid,
        "hook_event_name":"PostToolUse","tool_use_id":sid,"tool_name":"apply_patch",
        "tool_input":{"command":"*** Begin Patch\n*** Update File: src/parse.rs\n*** End Patch"}}),
        )
    };
    cache.save(&repo);
    edit("one");
    let learned = recall(root, "a", &[]);
    assert_eq!(learned.len(), 1);
    assert_eq!(learned[0]["evidence"], "cochange");
    assert_eq!(learned[0]["text"], "tests/syntax.rs");
    assert!(prompts(root, "a", "change parse.rs")
        .to_string()
        .contains("tests/syntax.rs"));
    assert!(!root.join("private-home").exists());
    cache.partners.clear();
    cache.save(&repo);
    edit("two");
    assert!(recall(root, "a", &[]).is_empty());
    assert_eq!(recall(root, "a", &["--archived"]), learned);
}

#[test]
fn prompts_respect_stack_and_ignore_subpackage_runs() {
    let tmp = workspace();
    let root = tmp.path();
    fs::write(root.join("a/go.mod"), "module local").unwrap();
    for sid in ["1", "2"] {
        let mut sub = shell(sid, "cargo check");
        sub["tool_input"]["workdir"] = json!("subdir");
        hook(&mut cli(root, "a"), "claude", sub);
        hook(&mut cli(root, "a"), "claude", shell(sid, "go test ./..."));
        hook(&mut cli(root, "a"), "claude", shell(sid, "cargo test"));
    }
    assert!(recall(root, "a", &["check"]).is_empty());
    assert!(prompts(root, "a", "go test")
        .to_string()
        .contains("go test ./..."));
    assert_eq!(prompts(root, "a", "怎么测试？"), json!({}));
    assert!(prompts(root, "a", "cargo test")
        .to_string()
        .contains("cargo test"));
}

#[test]
fn shared_node_recipes_survive_switching_package_managers() {
    let tmp = workspace();
    let root = tmp.path();
    for (dir, lock, cmd) in [
        ("a", "package-lock.json", "npm test"),
        ("b", "pnpm-lock.yaml", "pnpm test"),
        ("unrelated", "package-lock.json", ""),
    ] {
        fs::write(
            root.join(dir).join("package.json"),
            r#"{"scripts":{"test":"private-suite"}}"#,
        )
        .unwrap();
        fs::write(root.join(dir).join(lock), "").unwrap();
        if !cmd.is_empty() {
            for sid in ["1", "2"] {
                hook(&mut cli(root, dir), "claude", shell(sid, cmd));
            }
        }
    }
    assert_eq!(recall(root, "unrelated", &[])[0]["text"], "npm test");
    fs::write(root.join("unrelated/package.json"), "{}").unwrap();
    assert!(recall(root, "unrelated", &[]).is_empty());
}

#[test]
fn recovery_links_a_changed_file_to_a_real_failure_and_success_only_locally() {
    let tmp = workspace();
    let root = tmp.path();
    let file = root.join("a/parser.rs");
    fs::write(&file, "before").unwrap();
    let mut failed = shell("fix", "cargo check");
    failed["hook_event_name"] = json!("PostToolUseFailure");
    failed["error"] = json!("Exit code 101\nerror[E0308]: mismatch in parser.rs private-log");
    hook(&mut cli(root, "a"), "claude", failed);
    fs::write(file, "after").unwrap();
    hook(&mut cli(root, "a"), "claude", shell("fix", "cargo check"));
    let hits = recall(root, "a", &["E0308"]);
    assert_eq!(hits.len(), 1);
    assert!(hits[0]["text"].as_str().unwrap().contains("parser.rs"));
    assert!(!hits[0].to_string().contains("private"));
    assert!(recall(root, "b", &[]).is_empty());
    assert!(prompts(root, "a", "investigate E0308")
        .to_string()
        .contains("parser.rs"));
}

#[test]
fn repeated_recoveries_share_only_a_validated_recheck_command() {
    let tmp = workspace();
    let root = tmp.path();
    for (sid, file) in [("a1", "secret_project.rs"), ("a2", "private_module.rs")] {
        let path = root.join("a").join(file);
        fs::write(&path, "before").unwrap();
        let mut failed = shell(sid, "cargo check");
        failed["hook_event_name"] = json!("PostToolUseFailure");
        failed["tool_use_id"] = json!(sid);
        failed["error"] = json!(format!(
            "Exit code 101\nerror[E0308]: mismatch in {file} private-log"
        ));
        hook(&mut cli(root, "a"), "claude", failed);
        fs::write(path, "after").unwrap();
        hook(&mut cli(root, "a"), "claude", shell(sid, "cargo check"));
        if sid == "a1" {
            assert!(recall(root, "b", &["E0308"]).is_empty());
        }
    }
    let hint = prompts(root, "b", "E0308 怎么检查？").to_string();
    assert!(
        hint.contains("recheck") && hint.contains("cargo check"),
        "{hint}"
    );
    let bytes = fs::read_to_string(root.join("private-home/memory/learned.json")).unwrap();
    assert!(
        !bytes.contains("private") && !bytes.contains("secret_project") && !bytes.contains(".rs")
    );
    assert!(recall(root, "unrelated", &["E0308"]).is_empty());
    assert_eq!(recall(root, "a", &["E0308"])[0]["evidence"], "recovery");
    assert!(recall(root, "a", &["--archived", "E0308"])[0]["text"]
        .as_str()
        .unwrap()
        .starts_with("secret_project.rs"));
}

#[test]
fn invalid_or_busy_automatic_storage_never_blocks_commands_or_overwrites_notes() {
    let tmp = workspace();
    let root = tmp.path();
    let dir = root.join("a/.git/muninn/memory");
    fs::create_dir_all(&dir).unwrap();
    let lock = fs::File::create(dir.join("learned.lock")).unwrap();
    lock.lock().unwrap();
    hook(&mut cli(root, "a"), "claude", shell("1", "cargo test"));
    let file = dir.join("learned.json");
    assert!(!file.exists());
    drop(lock);
    fs::write(&file, "{broken").unwrap();
    hook(&mut cli(root, "a"), "claude", shell("2", "cargo test"));
    assert_eq!(fs::read_to_string(file).unwrap(), "{broken");
    assert!(recall(root, "a", &[]).is_empty());
    assert_eq!(prompts(root, "a", "run tests"), json!({}));
}
