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
fn focused_tests_need_independent_passes_stay_local_and_expire_with_the_target() {
    let temp = workspace();
    let root = temp.path();
    for repo in ["a", "b"] {
        let dir = root.join(repo);
        fs::write(dir.join("Cargo.toml"), "[workspace]\nmembers=['app']").unwrap();
        fs::create_dir_all(dir.join("app/tests")).unwrap();
        fs::write(
            dir.join("app/Cargo.toml"),
            "[package]\nname='my-app'\nversion='0.1.0'",
        )
        .unwrap();
        fs::write(dir.join("app/tests/login.rs"), "").unwrap();
    }
    let cmd = "cargo test -p my-app --test login";
    let pass = |sid: &str, command: &str| {
        assert_eq!(
            hook(&mut cli(root, "a"), "claude", shell(sid, command)),
            json!({})
        );
    };
    for sid in ["x", "y"] {
        hook(&mut cli(root, "a"), "codex", shell(sid, cmd));
        pass(sid, "cargo test -p my-app --test login -- --ignored");
        pass(sid, "cargo test -p my-app --test login && echo private");
        pass(sid, "cargo test -p my-app --test login --locked");
        pass(sid, "cargo test -p my-app --test absent");
        pass(sid, "cargo test -p other --test login");
    }
    pass("one", cmd);
    pass("one", cmd);
    assert!(recall(root, "a", &[]).is_empty());
    let mut failure = shell("failed", cmd);
    failure["hook_event_name"] = json!("PostToolUseFailure");
    failure["error"] = json!("exit code 1");
    hook(&mut cli(root, "a"), "claude", failure);
    pass("two", cmd);
    assert!(recall(root, "a", &[]).is_empty());
    pass("three", cmd);
    let local = recall(root, "a", &["test"]);
    assert_eq!(local.len(), 1);
    assert_eq!(local[0]["text"], cmd);
    assert_eq!(local[0]["evidence"], "passed");
    assert_eq!(local[0]["scope"], "project");
    assert!(recall(root, "b", &[]).is_empty());
    assert!(!root.join("private-home/memory/learned-v2.json").exists());
    pass("four", "cargo test --workspace");
    pass("five", "cargo test --workspace");
    assert_eq!(recall(root, "a", &["test"]).len(), 2);
    assert!(prompts(root, "a", "run tests")
        .to_string()
        .contains("cargo test --workspace"));
    assert!(prompts(root, "a", "run tests for login.rs")
        .to_string()
        .contains(cmd));
    fs::write(root.join("a/Cargo.lock"), "").unwrap();
    pass("six", "cargo test --locked -p my-app --test login");
    pass("seven", "cargo test -p my-app --test login --locked");
    assert_eq!(
        recall(root, "a", &["login"])[0]["text"],
        format!("{cmd} --locked")
    );
    assert!(
        !fs::read_to_string(root.join("private-home/memory/learned-v2.json"))
            .unwrap()
            .contains("login")
    );
    fs::remove_file(root.join("a/app/tests/login.rs")).unwrap();
    assert!(recall(root, "a", &["login"]).is_empty());
    assert_eq!(recall(root, "a", &["--archived", "login"]).len(), 2);
}

#[test]
fn workflow_only_export_shows_archives_without_promoting_unverified_or_pending_commands() {
    let temp = workspace();
    let root = temp.path();
    for (i, cmd) in [
        "cargo test",
        "cargo test",
        "cargo test --workspace",
        "cargo test --workspace",
        "cargo build",
    ]
    .iter()
    .enumerate()
    {
        hook(&mut cli(root, "a"), "claude", shell(&format!("p-{i}"), cmd));
    }
    for sid in ["q-1", "q-2"] {
        hook(&mut cli(root, "a"), "codex", shell(sid, "cargo check"));
    }
    let out = cli(root, "a")
        .args(["recall", "--html", "commands.html"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let html = fs::read_to_string(root.join("a/commands.html")).unwrap();
    let raw = html
        .split_once(r#"id="evidence">"#)
        .unwrap()
        .1
        .split_once("</script>")
        .unwrap()
        .0;
    let value: Value = serde_json::from_str(raw).unwrap();
    let commands = value["commands"].as_array().unwrap();
    assert_eq!(commands.len(), 3);
    assert_eq!(commands[0]["command"], "cargo check");
    assert_eq!(commands[0]["evidence"], "observed");
    assert_eq!(commands[0]["shared"], false);
    assert_eq!(commands[1]["command"], "cargo test --workspace");
    assert_eq!(commands[1]["shared"], true);
    assert_eq!(commands[2]["archived"], true);
    assert!(
        !raw.contains("cargo build") && !raw.contains("private-output") && !raw.contains("q-1")
    );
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
    let global = root.join("private-home/memory/learned-v2.json");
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
    // The Codex edit filter asks Git to evaluate local and global ignore rules.
    assert!(Command::new("git")
        .current_dir(root.join("a"))
        .args(["init", "-q"])
        .status()
        .unwrap()
        .success());
    let repo = discover_git_repo(&root.join("a")).unwrap();
    fs::write(
        repo.repo_top.join("Cargo.toml"),
        "[package]\nname='fixture'\nversion='0.1.0'\nedition='2021'",
    )
    .unwrap();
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
    let run = || {
        let output = cli(root, "a")
            .env_remove("CARGO_TARGET_DIR")
            .env("CARGO_NET_OFFLINE", "true")
            .args([
                "run",
                "--focus",
                "--receipt",
                "--",
                "cargo",
                "test",
                "--test",
                "syntax",
            ])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    assert!(run().contains("1 inconclusive"));
    fs::write(
        repo.repo_top.join("tests/syntax.rs"),
        "#[test] fn parses() {}",
    )
    .unwrap();
    assert!(run().contains("1 succeeded"));
    assert_eq!(recall(root, "a", &[]), learned);
    assert!(run().contains("1 succeeded"));
    assert!(prompts(root, "a", "test parse.rs")
        .to_string()
        .contains("cargo test --test syntax"));
    cache.partners.clear();
    cache.save(&repo);
    edit("two");
    assert!(recall(root, "a", &["parse.rs"]).is_empty());
    assert_eq!(prompts(root, "a", "test parse.rs"), json!({}));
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
    let bytes = fs::read_to_string(root.join("private-home/memory/learned-v2.json")).unwrap();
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

fn cargo_fixture(root: &Path, dir: &str) -> std::path::PathBuf {
    let repo = root.join(dir);
    fs::create_dir_all(repo.join("src")).unwrap();
    fs::write(
        repo.join("Cargo.toml"),
        "[package]\nname='local_case'\nversion='0.1.0'\nedition='2021'",
    )
    .unwrap();
    repo.join("src/lib.rs")
}

fn check_fixture(root: &Path, dir: &str, success: bool) -> String {
    let out = cli(root, dir)
        .env_remove("CARGO_TARGET_DIR")
        .env("CARGO_NET_OFFLINE", "true")
        .env("CARGO_TERM_COLOR", "never")
        .args(["run", "--receipt", "--limit", "180", "--", "cargo", "check"])
        .output()
        .unwrap();
    assert_eq!(out.status.success(), success, "{out:?}");
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn an_ide_can_finish_a_direct_check_with_matching_before_and_after_events() {
    let tmp = workspace();
    let root = tmp.path();
    let file = cargo_fixture(root, "a");
    fs::write(&file, "pub fn title() -> String {\n    \"before\"\n}").unwrap();
    check_fixture(root, "a", false);
    fs::write(
        &file,
        "pub fn title() -> String {\n    \"before\".to_owned()\n}",
    )
    .unwrap();
    let status = || {
        cli(root, "a")
            .args(["status", "--short"])
            .output()
            .unwrap()
            .stdout
    };
    hook(&mut cli(root, "a"), "codex", shell("codex", "cargo check"));
    assert!(!status().is_empty());
    let mut event = shell("new-session", "cargo check");
    event["hook_event_name"] = json!("PreToolUse");
    hook(&mut cli(root, "a"), "claude", event);
    hook(
        &mut cli(root, "a"),
        "claude",
        shell("new-session", "cargo check"),
    );
    assert!(status().is_empty());
    assert_eq!(
        recall(root, "a", &["E0308"])[0]["repair"]["edit"],
        "x.to_owned()"
    );
}

#[test]
fn runner_hands_off_only_the_pending_check_in_this_worktree_then_goes_quiet() {
    let tmp = workspace();
    let root = tmp.path();
    let path = cargo_fixture(root, "a");
    let head = root.join("a/.git/HEAD");
    fs::write(&head, "ref: refs/heads/one\n").unwrap();
    fs::write(&path, "pub fn f() -> String {\n    \"private\"\n}").unwrap();
    check_fixture(root, "a", false);
    let status = |repo: &str| {
        let output = cli(root, repo)
            .args(["status", "--short"])
            .output()
            .unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap()
    };
    let initial = status("a");
    assert!(
        initial.contains("E0308")
            && initial.contains("src/lib.rs:2:5")
            && !initial.contains("cargo check"),
        "{initial}"
    );
    assert!(
        !initial.contains("private")
            && !initial.contains("changed")
            && initial.chars().count() <= 121
    );
    assert!(status("b").is_empty());
    assert!(cli(root, "a")
        .env("MUNINN_LEARN", "off")
        .args(["status", "--short"])
        .output()
        .unwrap()
        .stdout
        .is_empty());
    fs::write(&head, "ref: refs/heads/two\n").unwrap();
    assert!(status("a").is_empty());
    fs::write(&head, "ref: refs/heads/one\n").unwrap();
    fs::write(
        &path,
        "pub fn f() -> String {\n    \"private\".to_owned()\n}",
    )
    .unwrap();
    let before = fs::read(root.join("a/.git/muninn/memory/learned-v2.json")).unwrap();
    let edited = status("a");
    assert!(
        edited.contains("changed") && edited.contains("unverified"),
        "{edited}"
    );
    assert_eq!(
        before,
        fs::read(root.join("a/.git/muninn/memory/learned-v2.json")).unwrap()
    );
    let start = json!({"session_id":"next-ide","hook_event_name":"SessionStart"});
    let ctx = hook(&mut cli(root, "a"), "codex", start.clone());
    assert_eq!(
        ctx["hookSpecificOutput"]["additionalContext"],
        edited.trim()
    );
    assert_eq!(hook(&mut cli(root, "a"), "codex", start), json!({}));
    check_fixture(root, "a", true);
    assert!(status("a").is_empty());
    let fresh = json!({"session_id":"third-ide","hook_event_name":"SessionStart"});
    assert_eq!(hook(&mut cli(root, "a"), "claude", fresh), json!({}));
}

#[test]
fn real_rust_recovery_learns_an_edit_and_reuses_it_only_for_a_matching_signature() {
    let tmp = workspace();
    let root = tmp.path();
    let file = cargo_fixture(root, "a");
    let other = cargo_fixture(root, "b");
    for n in 1..=2 {
        let bad = format!("pub fn internal_{n}() -> String {{\n    \"private-value-{n}\"\n}}\n");
        fs::write(&file, &bad).unwrap();
        let output = check_fixture(root, "a", false);
        assert!(
            output.contains("E0308") && output.contains("src/lib.rs:2:5"),
            "{output}"
        );
        assert!(!output.contains("private-value"));
        assert_eq!(output.contains("x.to_owned()"), n == 2, "{output}");
        let good = bad.replace("\"\n", "\".to_owned()\n");
        fs::write(&file, &good).unwrap();
        check_fixture(root, "a", true);
        let local = recall(root, "a", &["E0308"]);
        assert_eq!(local.len(), 1, "{local:?}");
        assert_eq!(local[0]["repair"]["edit"], "x.to_owned()");
        assert_eq!(local[0]["repair"]["types"], "&str -> String");
        assert_eq!(local[0]["repair"]["site"]["line"], 2);
        assert_eq!(local[0]["repair"]["site"]["exit"], 101);
        assert_eq!(local[0]["file_state"], "same");
        if n == 1 {
            assert!(recall(root, "b", &["E0308"]).is_empty());
        }
    }
    let shared = recall(root, "b", &["E0308"]);
    assert_eq!(shared[0]["repair"]["edit"], "x.to_owned()");
    assert!(shared[0]["repair"].get("site").is_none());
    assert!(prompts(root, "b", "E0308")
        .to_string()
        .contains("x.to_owned()"));
    assert!(cli(root, "a")
        .args(["remember", "db", "private-manual-note"])
        .status()
        .unwrap()
        .success());
    assert!(cli(root, "a")
        .args(["recall", "--html", "case.html"])
        .status()
        .unwrap()
        .success());
    let html = fs::read_to_string(root.join("a/case.html")).unwrap();
    assert!(html.contains("x.to_owned()") && html.contains("src/lib.rs"));
    assert!(html.contains(r"\u0026str -\u003e String"));
    assert!(!html.contains("private-") && !html.contains("internal_") && !html.contains("digest"));
    fs::write(&file, "pub fn changed_after_check() {}").unwrap();
    assert_eq!(recall(root, "a", &["E0308"])[0]["file_state"], "changed");
    for relative in [
        "a/.git/muninn/memory/learned-v2.json",
        "private-home/memory/learned-v2.json",
    ] {
        let record = fs::read_to_string(root.join(relative)).unwrap();
        assert!(!record.contains("private-value") && !record.contains("internal_"));
        if relative.starts_with("private") {
            assert!(!record.contains("src/") && !record.contains("site"));
        }
    }
    fs::write(&other, "pub fn other() -> i32 {\n    \"different\"\n}\n").unwrap();
    let mismatch = check_fixture(root, "b", false);
    assert!(
        mismatch.contains("E0308")
            && !mismatch.contains("x.to_owned()")
            && !mismatch.contains("history hint"),
        "{mismatch}"
    );
    fs::write(&other, "pub fn next() -> String {\n    \"another\"\n}\n").unwrap();
    let hit = check_fixture(root, "b", false);
    assert!(
        hit.contains("x.to_owned()")
            && !hit.contains("internal_")
            && hit.contains("1 failed, 1 history hint shown"),
        "{hit}"
    );
}

#[test]
fn tsc_columns_are_utf16_offsets_even_with_an_astral_character_on_the_line() {
    let tmp = workspace();
    let root = tmp.path();
    let file = root.join("a/case.ts");
    fs::write(root.join("a/package-lock.json"), "{}").unwrap();
    fs::write(
        root.join("a/package.json"),
        r#"{"scripts":{"typecheck":"tsc --noEmit"}}"#,
    )
    .unwrap();
    let before = "const bird = '🐦'; const label: string = 7;";
    fs::write(&file, before).unwrap();
    let mut error = shell("ts", "npm run typecheck");
    error["hook_event_name"] = json!("PostToolUseFailure");
    error["error"]=json!("Exit code 2\ncase.ts(1,26): error TS2322: Type 'number' is not assignable to type 'string'.");
    hook(&mut cli(root, "a"), "claude", error);
    fs::write(file, before.replace("7;", "String(7);")).unwrap();
    hook(
        &mut cli(root, "a"),
        "claude",
        shell("ts", "npm run typecheck"),
    );
    assert_eq!(
        recall(root, "a", &["TS2322"])[0]["repair"]["edit"],
        "String(x)"
    );
}

#[test]
fn typescript_hook_recovery_keeps_private_names_and_unrelated_edits_out() {
    let tmp = workspace();
    let root = tmp.path();
    let file = root.join("a/form.ts");
    fs::write(root.join("a/pnpm-lock.yaml"), "").unwrap();
    fs::write(
        root.join("a/package.json"),
        r#"{"scripts":{"typecheck":"tsc --noEmit"}}"#,
    )
    .unwrap();
    for (sid, extra) in [("one", ""), ("two", "\nconst unrelated = 2;")] {
        fs::write(&file, "const privateField: string = 123;").unwrap();
        let mut failed = shell(sid, "pnpm typecheck");
        failed["hook_event_name"] = json!("PostToolUseFailure");
        failed["tool_use_id"] = json!(sid);
        failed["error"]=json!("Exit code 2\nform.ts(1,7): error TS2322: Type 'number' is not assignable to type 'string'.");
        hook(&mut cli(root, "a"), "claude", failed);
        fs::write(
            &file,
            format!("const privateField: string = String(123);{extra}"),
        )
        .unwrap();
        hook(&mut cli(root, "a"), "claude", shell(sid, "pnpm typecheck"));
        let local = recall(root, "a", &["TS2322"]);
        assert_eq!(local.len(), 1);
        if extra.is_empty() {
            assert_eq!(local[0]["repair"]["edit"], "String(x)");
        } else {
            assert!(local[0]["repair"].get("edit").is_none());
        }
    }
    assert!(
        !fs::read_to_string(root.join("private-home/memory/learned-v2.json"))
            .unwrap()
            .contains("String(x)")
    );
}

fn rust_error(file: &str, first: bool) -> String {
    let pair = if first {
        "expected \x60String\x60, found \x60&str\x60"
    } else {
        "expected \x60&str\x60, found \x60String\x60"
    };
    format!("Exit code 101\nerror[E0308]: mismatched types\n  --> {file}:1:5\n   | {pair}")
}

fn failure_event(sid: &str, file: &str, first: bool) -> Value {
    let mut failed = shell(sid, "cargo check");
    failed["hook_event_name"] = json!("PostToolUseFailure");
    failed["tool_use_id"] = json!(sid);
    failed["error"] = json!(rust_error(file, first));
    failed
}

fn learn_cases(root: &Path, first: bool) {
    let file = if first { "owned.rs" } else { "borrowed.rs" };
    let edit = if first { ".to_owned()" } else { ".as_str()" };
    for n in 0..2 {
        let sid = format!("{file}-{n}");
        fs::write(root.join("a").join(file), "    x\n").unwrap();
        hook(
            &mut cli(root, "a"),
            "claude",
            failure_event(&sid, file, first),
        );
        fs::write(root.join("a").join(file), format!("    x{edit}\n")).unwrap();
        hook(&mut cli(root, "a"), "claude", shell(&sid, "cargo check"));
    }
}

#[test]
fn recovery_cannot_cross_a_branch_or_revive_a_discarded_failure() {
    for branch in [true, false] {
        let tmp = workspace();
        let root = tmp.path();
        let path = root.join("a/f.rs");
        let head = root.join("a/.git/HEAD");
        fs::write(&path, "    x\n").unwrap();
        fs::write(&head, "ref: refs/heads/one\n").unwrap();
        let mut event = failure_event("s", "f.rs", true);
        if !branch {
            event["error"] = json!(format!(
                "{}\n{}",
                rust_error("f.rs", true),
                rust_error("f.rs", true)
            ));
        }
        hook(&mut cli(root, "a"), "claude", event);
        if branch {
            fs::write(&head, "ref: refs/heads/two\n").unwrap();
        }
        fs::write(path, "    x.to_owned()\n").unwrap();
        hook(&mut cli(root, "a"), "claude", shell("s", "cargo check"));
        let hits = recall(root, "a", &["E0308"]);
        assert!(hits.is_empty(), "branch={branch} {hits:?}");
    }
}

#[test]
fn a_hook_retry_can_only_certify_a_file_already_edited_at_launch() {
    for generated in [true, false] {
        let tmp = workspace();
        let root = tmp.path();
        let path = root.join("a/name.rs");
        fs::write(&path, "    x\n").unwrap();
        hook(
            &mut cli(root, "a"),
            "claude",
            failure_event("s", "name.rs", true),
        );
        if !generated {
            fs::write(&path, "    x.to_owned()\n").unwrap();
        }
        let mut pre = shell("s", "cargo check");
        pre["hook_event_name"] = json!("PreToolUse");
        hook(&mut cli(root, "a"), "claude", pre);
        if generated {
            fs::write(path, "    x.to_owned()\n").unwrap();
        }
        hook(&mut cli(root, "a"), "claude", shell("s", "cargo check"));
        assert_eq!(recall(root, "a", &["E0308"]).is_empty(), generated);
    }
}

#[test]
fn a_file_generated_while_rechecking_is_not_a_prior_edit() {
    let tmp = workspace();
    let root = tmp.path();
    let file = cargo_fixture(root, "a");
    fs::write(&file, "pub fn label() -> String {\n    \"text\"\n}").unwrap();
    fs::write(root.join("a/build.rs"),r#"
        fn main() {
            println!("cargo:rerun-if-env-changed=GENERATE_OUTPUT");
            if std::env::var_os("GENERATE_OUTPUT").is_some() {
                std::fs::write("src/lib.rs","pub fn label() -> String {\n    \"text\".to_owned()\n}").unwrap();
            }
        }
    "#).unwrap();
    assert!(check_fixture(root, "a", false).contains("E0308"));
    let out = cli(root, "a")
        .env_remove("CARGO_TARGET_DIR")
        .env("CARGO_NET_OFFLINE", "true")
        .env("GENERATE_OUTPUT", "1")
        .args(["run", "--focus", "--", "cargo", "check"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(fs::read_to_string(file).unwrap().contains("to_owned"));
    let hits = recall(root, "a", &["E0308"]);
    assert!(hits.is_empty(), "{hits:?}");
}

#[test]
fn private_or_conflicting_signatures_do_not_reuse_an_unrelated_edit() {
    let tmp = workspace();
    let root = tmp.path();
    learn_cases(root, true);
    for query in [
        "E0308 expected `AppConfig`, found `&str`",
        "E0308 expected `String`, found `&str`; expected `i32`, found `&str`",
    ] {
        assert_eq!(prompts(root, "b", query), json!({}), "{query}");
    }
}

#[test]
fn distinct_type_pairs_under_one_error_code_coexist_and_match_in_both_directions() {
    let tmp = workspace();
    let root = tmp.path();
    learn_cases(root, true);
    learn_cases(root, false);
    for dir in ["a", "b"] {
        assert_eq!(recall(root, dir, &["E0308"]).len(), 2);
        assert_eq!(prompts(root, dir, "E0308"), json!({}));
        let one = prompts(root, dir, &rust_error("other.rs", true)).to_string();
        let two = prompts(root, dir, &rust_error("other.rs", false)).to_string();
        assert!(
            one.contains("x.to_owned()") && !one.contains(".as_str()"),
            "{one}"
        );
        assert!(
            two.contains("x.as_str()") && !two.contains(".to_owned()"),
            "{two}"
        );
    }
}

#[test]
fn failure_hook_surfaces_a_matching_lesson_once_without_prompt_or_manual_recall() {
    let tmp = workspace();
    let root = tmp.path();
    learn_cases(root, true);
    fs::write(root.join("b/new.rs"), "    y\n").unwrap();
    let mut event = failure_event("new-user", "new.rs", true);
    let first = hook(&mut cli(root, "b"), "claude", event.clone());
    let line = first["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(
        line.contains("x.to_owned()") && !line.contains("owned.rs") && line.chars().count() <= 120,
        "{line}"
    );
    event["tool_use_id"] = json!("another");
    assert_eq!(hook(&mut cli(root, "b"), "claude", event), json!({}));
    let mut codex = shell("new-codex", "cargo check");
    codex["tool_response"] = json!(rust_error("new.rs", true));
    assert!(hook(&mut cli(root, "b"), "codex", codex)
        .to_string()
        .contains("x.to_owned()"));
    let unrelated = failure_event("unrelated", "new.rs", false);
    let wall = hook(&mut cli(root, "b"), "claude", unrelated).to_string();
    assert!(
        !wall.contains("to_owned") && wall.contains("Same failure 3x"),
        "{wall}"
    );
    assert!(recall(root, "b", &[])
        .iter()
        .all(|h| h["scope"] == "global"));
}

#[test]
fn only_a_real_expression_at_the_diagnostic_can_become_a_lesson() {
    for (before, after) in [
        ("    x // text", "    x // text.to_owned()"),
        ("    x; unrelated();", "    x; unrelated().to_owned();"),
        ("    \"text\"", "    \"text.to_owned()\""),
    ] {
        let tmp = workspace();
        let root = tmp.path();
        let file = root.join("a/f.rs");
        fs::write(&file, before).unwrap();
        hook(
            &mut cli(root, "a"),
            "claude",
            failure_event("private", "f.rs", true),
        );
        fs::write(&file, after).unwrap();
        hook(
            &mut cli(root, "a"),
            "claude",
            shell("private", "cargo check"),
        );
        let local = recall(root, "a", &["E0308"]);
        assert!(
            local[0]["repair"].get("edit").is_none(),
            "{after}: {local:?}"
        );
    }
}

#[test]
fn zero_tests_or_diagnostics_with_success_status_never_confirm_a_workflow() {
    let tmp = workspace();
    let root = tmp.path();
    for (path, content) in [
        ("go.mod", "module example.com/team"),
        ("pytest.ini", "[pytest]"),
        ("package-lock.json", "{}"),
        ("package.json", r#"{"scripts":{"test":"node --test"}}"#),
    ] {
        fs::write(root.join("a").join(path), content).unwrap();
    }
    for sid in ["one", "two"] {
        for (command, body) in [
            ("go test ./...", "?   \texample.com/team\t[no test files]"),
            ("pytest -q", "1 skipped in 0.01s"),
            ("npm test", "TAP version 13\n# tests 0\n# pass 0\n# fail 0"),
            (
                "cargo test",
                "test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 3 filtered out",
            ),
            (
                "cargo check",
                "error[E0308]: mismatched types\n  --> src/lib.rs:2:3",
            ),
        ] {
            let mut event = shell(sid, command);
            event["tool_response"] = json!({"stdout":body,"stderr":""});
            hook(&mut cli(root, "a"), "claude", event);
        }
    }
    assert!(recall(root, "a", &[]).is_empty());
    assert!(recall(root, "b", &[]).is_empty());
}

#[test]
fn upgrading_keeps_confirmed_facts_without_replaying_old_attempts() {
    let tmp = workspace();
    let root = tmp.path();
    let dir = root.join("a/.git/muninn/memory");
    let fresh = dir.join("learned-v2.json");
    for id in ["one", "two"] {
        hook(&mut cli(root, "a"), "claude", shell(id, "cargo test"));
    }
    let mut data: Value = serde_json::from_slice(&fs::read(&fresh).unwrap()).unwrap();
    data["attempts"] = json!({"old":{"command":"OLD-FAILURE-MARKER"}});
    data["pending"] = json!({"old":{"command":"OLD-TRIAL-MARKER"}});
    let old = serde_json::to_vec(&data).unwrap();
    let path = dir.join("learned.json");
    fs::rename(&fresh, &path).unwrap();
    fs::write(&path, &old).unwrap();
    assert_eq!(recall(root, "a", &[])[0]["text"], "cargo test");
    assert!(!fresh.exists(), "reads must not migrate anything");
    hook(&mut cli(root, "a"), "claude", shell("new", "cargo check"));
    let next = fs::read_to_string(fresh).unwrap();
    assert!(!next.contains("MARKER") && next.contains("cargo test"));
    assert_eq!(fs::read(path).unwrap(), old);
}

#[test]
fn invalid_or_busy_automatic_storage_never_blocks_commands_or_overwrites_notes() {
    let tmp = workspace();
    let root = tmp.path();
    let dir = root.join("a/.git/muninn/memory");
    fs::create_dir_all(&dir).unwrap();
    let lock = fs::File::create(dir.join("learned-v2.lock")).unwrap();
    lock.lock().unwrap();
    hook(&mut cli(root, "a"), "claude", shell("1", "cargo test"));
    let file = dir.join("learned-v2.json");
    assert!(!file.exists());
    drop(lock);
    fs::write(&file, "{broken").unwrap();
    hook(&mut cli(root, "a"), "claude", shell("2", "cargo test"));
    assert_eq!(fs::read_to_string(file).unwrap(), "{broken");
    assert!(recall(root, "a", &[]).is_empty());
    assert_eq!(prompts(root, "a", "run tests"), json!({}));
}
