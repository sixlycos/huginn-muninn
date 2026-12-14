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
        git(&root, &["init", "-q"]);
        Self { temp, root }
    }

    fn cli(&self) -> Command {
        let mut cli = Command::new(BIN);
        cli.current_dir(&self.root)
            .env("MUNINN_HOME", self.temp.path().join("home"))
            .env("MUNINN_TEST_HOME", self.temp.path())
            .env_remove("MUNINN_AUTO")
            .env_remove("CM_HOME");
        cli
    }

    fn hook(&self, body: Value) -> Value {
        let mut child = self
            .cli()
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
        "src/bin.rs",
        "src/oversize.rs",
    ] {
        let bytes = match file {
            "src/live.rs" => format!("// {}{}", "ghp_", "Q".repeat(34)).into_bytes(),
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
