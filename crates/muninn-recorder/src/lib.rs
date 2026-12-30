#![forbid(unsafe_code)]

pub mod cochange;
pub mod drift;
pub mod git_store;
pub mod ledger;
pub mod signals;

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::process::Command;

    use chrono::Utc;
    use tempfile::TempDir;

    use crate::cochange::{cochange_reminder_for_edit, load_or_update_cochange};
    use crate::drift::{classify_drift, Drift};
    use crate::git_store::{
        discover_git_repo, keep_alive_ref_name, keep_blobs_alive, read_blob, read_head_and_branch,
        write_loose_blob,
    };
    use crate::ledger::{
        check_and_record_dedupe, record_after_edit, record_before_edit,
        record_before_edit_with_external, redo_file_edit, undo_file_edit, FailureKind,
        FailuresLedger, RevertsLedger, WriteEntry, WritesLedger, KEEP_ALIVE_WRITE_INTERVAL,
        MAX_LEDGER_BYTES,
    };
    use crate::signals::{
        build_session_blackbox, check_sibling_worktree_reminder, classify_check,
        clear_shell_failure_on_success, detect_post_edit_overwrites, evaluate_pre_edit_guard,
        list_sibling_worktree_edits, parse_claude_exit_code, record_shell_failure, scrub_secrets,
        PreEditGuardOutcome,
    };

    fn init_repo(dir: &std::path::Path) {
        Command::new("git")
            .args(["init", "-b", "main"])
            .current_dir(dir)
            .output()
            .unwrap();
        Command::new("git")
            .args(["config", "core.autocrlf", "false"])
            .current_dir(dir)
            .output()
            .unwrap();
        Command::new("git")
            .args(["config", "user.email", "test@example.com"])
            .current_dir(dir)
            .output()
            .unwrap();
        Command::new("git")
            .args(["config", "user.name", "Test"])
            .current_dir(dir)
            .output()
            .unwrap();
        fs::write(dir.join("README.md"), "hello\n").unwrap();
        Command::new("git")
            .args(["add", "README.md"])
            .current_dir(dir)
            .output()
            .unwrap();
        Command::new("git")
            .args(["commit", "-m", "init"])
            .current_dir(dir)
            .output()
            .unwrap();
    }

    #[test]
    fn pure_rust_loose_blob_matches_git_cat_file_and_survives_gc_via_keep_ref() {
        let ws = TempDir::new().unwrap();
        init_repo(ws.path());

        let repo = discover_git_repo(ws.path()).expect("must discover git repo");
        let (head_oid, branch) = read_head_and_branch(&repo);
        assert_eq!(branch, "main");
        assert!(head_oid.as_ref().is_some_and(|h| h.len() == 40));

        // Verify pure-Rust HEAD matches `git rev-parse HEAD`
        let git_head = Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(ws.path())
            .output()
            .unwrap();
        assert_eq!(
            head_oid.unwrap(),
            String::from_utf8_lossy(&git_head.stdout).trim()
        );

        let payload = b"export function alpha(x: number) { return x * 2; }\r\n";
        let oid = write_loose_blob(&repo, payload).unwrap();

        // Real git must recognize our pure-Rust loose blob object!
        let cat = Command::new("git")
            .args(["cat-file", "blob", &oid])
            .current_dir(ws.path())
            .output()
            .unwrap();
        assert!(cat.status.success(), "git cat-file failed");
        assert_eq!(cat.stdout, payload);

        // Pure-Rust reader must return exact bytes
        assert_eq!(read_blob(&repo, &oid).unwrap().unwrap(), payload);

        // Pin via refs/muninn/keep and run `git gc --prune=now`, blob must survive!
        let keep_commit = keep_blobs_alive(&repo, std::slice::from_ref(&oid)).unwrap();
        assert!(keep_commit.is_some());
        let gc = Command::new("git")
            .args(["gc", "--prune=now"])
            .current_dir(ws.path())
            .output()
            .unwrap();
        assert!(gc.status.success());

        // Blob must still be readable even after being packed by `git gc`!
        assert_eq!(read_blob(&repo, &oid).unwrap().unwrap(), payload);
        // And `git log` remains completely untouched (still 1 commit)
        let log = Command::new("git")
            .args(["log", "--oneline"])
            .current_dir(ws.path())
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&log.stdout).lines().count(), 1);
    }

    #[test]
    fn discover_git_repo_isolates_worktree_git_dir_while_sharing_common_objects() {
        let ws = TempDir::new().unwrap();
        let wt_parent = TempDir::new().unwrap();
        let wt_path = wt_parent.path().join("feature-wt");
        init_repo(ws.path());

        let wt_out = Command::new("git")
            .args([
                "worktree",
                "add",
                "-b",
                "feat-wt",
                &wt_path.to_string_lossy(),
            ])
            .current_dir(ws.path())
            .output()
            .unwrap();
        assert!(
            wt_out.status.success(),
            "git worktree add failed: {}",
            String::from_utf8_lossy(&wt_out.stderr)
        );

        let main_repo = discover_git_repo(ws.path()).unwrap();
        let wt_repo = discover_git_repo(&wt_path).unwrap();

        assert_ne!(
            main_repo.git_dir, wt_repo.git_dir,
            "worktree must have its own isolated git_dir for <git-dir>/muninn/"
        );
        assert_eq!(
            fs::canonicalize(&main_repo.common_git_dir).unwrap(),
            fs::canonicalize(&wt_repo.common_git_dir).unwrap(),
            "worktree must share common_git_dir for objects/"
        );
        let (_, wt_branch) = read_head_and_branch(&wt_repo);
        assert_eq!(wt_branch, "feat-wt");

        let oid = write_loose_blob(&wt_repo, b"worktree-blob").unwrap();
        assert_eq!(
            read_blob(&main_repo, &oid).unwrap().unwrap(),
            b"worktree-blob"
        );
    }

    #[test]
    fn dedupe_enforces_tool_use_id_and_2s_fallback_window() {
        let ws = TempDir::new().unwrap();
        init_repo(ws.path());
        let repo = discover_git_repo(ws.path()).unwrap();

        // 1. With tool_use_id: duplicate same event -> true; different event -> false
        assert!(!check_and_record_dedupe(
            &repo,
            "claude",
            "sess-1",
            "PostToolUse",
            Some("toolu_99"),
            "hashA",
            10_000
        )
        .unwrap());
        assert!(check_and_record_dedupe(
            &repo,
            "claude",
            "sess-1",
            "PostToolUse",
            Some("toolu_99"),
            "hashA",
            10_500
        )
        .unwrap());
        assert!(!check_and_record_dedupe(
            &repo,
            "claude",
            "sess-1",
            "PreToolUse",
            Some("toolu_99"),
            "hashA",
            10_500
        )
        .unwrap());

        // 2. Without tool_use_id: 2s window fallback
        assert!(!check_and_record_dedupe(
            &repo,
            "windsurf",
            "traj-1",
            "PostToolUse",
            None,
            "args_xyz",
            20_000
        )
        .unwrap());
        assert!(check_and_record_dedupe(
            &repo,
            "windsurf",
            "traj-1",
            "PostToolUse",
            None,
            "args_xyz",
            21_500
        )
        .unwrap());
        assert!(!check_and_record_dedupe(
            &repo,
            "windsurf",
            "traj-1",
            "PostToolUse",
            None,
            "args_xyz",
            22_500
        )
        .unwrap());
    }

    #[test]
    fn ledger_evicts_oldest_entries_when_exceeding_256kb_cap() {
        let ws = TempDir::new().unwrap();
        init_repo(ws.path());
        let repo = discover_git_repo(ws.path()).unwrap();

        let mut ledger = WritesLedger::default();
        for i in 0..1_800i64 {
            ledger.entries.insert(
                format!("src/module_{i:04}/very_long_component_filename_{i:04}.ts"),
                WriteEntry {
                    agent_blob_oid: "a".repeat(40),
                    pre_blob_oid: Some("b".repeat(40)),
                    head_oid: "c".repeat(40),
                    branch: "main".to_string(),
                    harness: "claude".to_string(),
                    session_id: format!("session-id-{i:04}"),
                    at: 1_700_000_000 + i,
                    disk_mtime_sec: None,
                    disk_mtime_nsec: None,
                    disk_size: None,
                    disk_ino: None,
                    disk_lf_blob_oid: None,
                },
            );
        }
        ledger.save(&repo).unwrap();

        let saved_bytes = fs::read(WritesLedger::path(&repo)).unwrap();
        assert!(
            saved_bytes.len() <= MAX_LEDGER_BYTES,
            "writes.json must be <= 256 KB after eviction, got {} bytes",
            saved_bytes.len()
        );
        let reloaded = WritesLedger::load(&repo);
        assert!(
            !reloaded
                .entries
                .contains_key("src/module_0000/very_long_component_filename_0000.ts"),
            "oldest entry must be evicted first"
        );
        assert!(
            reloaded
                .entries
                .contains_key("src/module_1799/very_long_component_filename_1799.ts"),
            "newest entry must be retained"
        );
    }

    #[test]
    fn per_file_blob_undo_redo_and_keep_alive_ref_at_50_writes() {
        let ws = TempDir::new().unwrap();
        init_repo(ws.path());
        let repo = discover_git_repo(ws.path()).unwrap();

        let existing = ws.path().join("app.ts");
        let created = ws.path().join("new_file.ts");
        fs::write(&existing, "export const v = 1;\r\n").unwrap();

        // PreToolUse snapshots existing (v1) + brand new (None)
        record_before_edit(&repo, &[existing.clone(), created.clone()], "hook", "Edit").unwrap();

        // Simulate AI editing existing and creating new_file.ts
        fs::write(&existing, "export const v = 'AI_BROKEN';\r\n").unwrap();
        fs::write(&created, "export const added = true;\r\n").unwrap();
        let after = record_after_edit(
            &repo,
            &[existing.clone(), created.clone()],
            "claude",
            "sess-a",
        )
        .unwrap();
        assert_eq!(after.len(), 2);
        assert_eq!(
            after[0].old_bytes.as_deref(),
            Some(&b"export const v = 1;\r\n"[..])
        );
        assert!(after[1].old_bytes.is_none());

        // User also edits `app.ts` slightly before deciding to undo
        fs::write(&existing, "export const v = 'USER_LIVE_CRLF';\r\n").unwrap();

        // Undo reverts `app.ts` to v1 AND removes `new_file.ts`
        let undone = undo_file_edit(&repo, 1).unwrap();
        assert_eq!(undone.id, "edit-1");
        assert_eq!(fs::read(&existing).unwrap(), b"export const v = 1;\r\n");
        assert!(!created.exists());

        // Redo restores 100% byte-for-byte (including exact CRLF and `new_file.ts`)
        redo_file_edit(&repo).unwrap();
        assert_eq!(
            fs::read(&existing).unwrap(),
            b"export const v = 'USER_LIVE_CRLF';\r\n"
        );
        assert_eq!(
            fs::read(&created).unwrap(),
            b"export const added = true;\r\n"
        );

        // Trigger KEEP_ALIVE_WRITE_INTERVAL (50th write) -> per-worktree `refs/muninn/keep/<wt_key>` created
        for i in 2..=KEEP_ALIVE_WRITE_INTERVAL {
            fs::write(&existing, format!("export const v = {i};\n")).unwrap();
            record_after_edit(&repo, std::slice::from_ref(&existing), "claude", "sess-a").unwrap();
        }
        let expected_ref = keep_alive_ref_name(&repo);
        assert!(expected_ref.starts_with("refs/muninn/keep/"));
        let keep_ref = Command::new("git")
            .args(["rev-parse", "--verify", &expected_ref])
            .current_dir(ws.path())
            .output()
            .unwrap();
        assert!(
            keep_ref.status.success(),
            "{expected_ref} must exist after 50 writes"
        );
    }

    fn record_ai_write_and_get_entry(
        ws: &Path,
        rel: &str,
        content: &[u8],
    ) -> (crate::git_store::GitRepoPaths, WriteEntry) {
        let full = ws.join(rel);
        if let Some(p) = full.parent() {
            fs::create_dir_all(p).unwrap();
        }
        fs::write(&full, content).unwrap();
        let repo = discover_git_repo(ws).unwrap();
        record_after_edit(&repo, &[full], "claude", "sess-drift").unwrap();
        let ledger = WritesLedger::load(&repo);
        let entry = ledger.entries.get(rel).unwrap().clone();
        (repo, entry)
    }

    #[test]
    fn drift_matrix_format_only_across_ts_python_go_rust_and_comment_preservation() {
        let ws = TempDir::new().unwrap();
        init_repo(ws.path());

        // 1. TS: Prettier-style reformat (line-wrapping, indent, trailing comma, quotes)
        let ts_old = b"import { a, b } from 'mod';\nexport function calc(x: number, y: number) { return a(x, y) + b('hi'); }\n";
        let ts_new = b"import { a, b } from \"mod\";\nexport function calc(\n  x: number,\n  y: number,\n) {\n  return a(x, y) + b(\"hi\");\n}\n";
        let (repo, e_ts) = record_ai_write_and_get_entry(ws.path(), "src/app.ts", ts_old);
        assert_eq!(
            classify_drift("src/app.ts", ts_old, &e_ts, &repo),
            Drift::None
        );
        assert_eq!(
            classify_drift("src/app.ts", ts_new, &e_ts, &repo),
            Drift::FormatOnly,
            "TS Prettier reformat must be FormatOnly"
        );

        // Comment change in TS MUST NOT be FormatOnly!
        let ts_comment = b"// Important: keep retry guard\nimport { a, b } from 'mod';\nexport function calc(x: number, y: number) { return a(x, y) + b('hi'); }\n";
        assert!(
            matches!(
                classify_drift("src/app.ts", ts_comment, &e_ts, &repo),
                Drift::External(_)
            ),
            "Comment edits must be External, never FormatOnly"
        );

        // 2. Python: Black-style reformat + singleton tuple protection
        let py_old = b"def calc(x, y):\n    return [x, y, 'ok']\n";
        let py_new = b"def calc(\n    x,\n    y,\n):\n    return [\n        x,\n        y,\n        \"ok\",\n    ]\n";
        let (repo, e_py) = record_ai_write_and_get_entry(ws.path(), "src/app.py", py_old);
        assert_eq!(
            classify_drift("src/app.py", py_new, &e_py, &repo),
            Drift::FormatOnly,
            "Python Black reformat must be FormatOnly"
        );
        // Python singleton tuple `(x,)` vs `(x)` changes runtime type -> must be External!
        let py_tup_old = b"def wrap(x):\n    return (x,)\n";
        let py_tup_new = b"def wrap(x):\n    return (x)\n";
        let (repo, e_tup) = record_ai_write_and_get_entry(ws.path(), "src/tup.py", py_tup_old);
        assert!(matches!(
            classify_drift("src/tup.py", py_tup_new, &e_tup, &repo),
            Drift::External(_)
        ));

        // 3. Go: gofmt-style spaces -> tabs & alignment
        let go_old = b"package main\n\nfunc add(a int,b int) int {\n    return a+b\n}\n";
        let go_new = b"package main\n\nfunc add(a int, b int) int {\n\treturn a + b\n}\n";
        let (repo, e_go) = record_ai_write_and_get_entry(ws.path(), "main.go", go_old);
        assert_eq!(
            classify_drift("main.go", go_new, &e_go, &repo),
            Drift::FormatOnly,
            "Go gofmt indentation must be FormatOnly"
        );

        // 4. Rust: rustfmt-style multiline wrap + trailing comma
        let rs_old = b"pub fn add(a: i32, b: i32) -> i32 { a + b }\n";
        let rs_new = b"pub fn add(\n    a: i32,\n    b: i32,\n) -> i32 {\n    a + b\n}\n";
        let (repo, e_rs) = record_ai_write_and_get_entry(ws.path(), "src/lib.rs", rs_old);
        assert_eq!(
            classify_drift("src/lib.rs", rs_new, &e_rs, &repo),
            Drift::FormatOnly,
            "Rust rustfmt wrap must be FormatOnly"
        );
    }

    #[test]
    fn drift_matrix_import_reorder_across_ts_python_go_rust() {
        let ws = TempDir::new().unwrap();
        init_repo(ws.path());

        // 1. TS import line + named specifier reorder
        let ts_old = b"import { b, a } from './x';\nimport { z } from './z';\nexport const v = a() + b() + z();\n";
        let ts_new = b"import { z } from './z';\nimport { a, b } from './x';\nexport const v = a() + b() + z();\n";
        let (repo, e_ts) = record_ai_write_and_get_entry(ws.path(), "src/imp.ts", ts_old);
        assert_eq!(
            classify_drift("src/imp.ts", ts_new, &e_ts, &repo),
            Drift::ImportReorder
        );

        // 2. Python isort-style reorder
        let py_old =
            b"import sys\nimport os\nfrom pkg import beta, alpha\n\ndef f():\n    return os.name\n";
        let py_new = b"import os\nimport sys\nfrom pkg import (\n    alpha,\n    beta,\n)\n\ndef f():\n    return os.name\n";
        let (repo, e_py) = record_ai_write_and_get_entry(ws.path(), "src/imp.py", py_old);
        assert_eq!(
            classify_drift("src/imp.py", py_new, &e_py, &repo),
            Drift::ImportReorder
        );

        // Negative: swapping module binding (`from a import x; from b import y` -> `from b import x; from a import y`) is External!
        let py_swap_old = b"from a import x\nfrom b import y\nval = x + y\n";
        let py_swap_new = b"from b import x\nfrom a import y\nval = x + y\n";
        let (repo, e_swap) = record_ai_write_and_get_entry(ws.path(), "src/swap.py", py_swap_old);
        assert!(matches!(
            classify_drift("src/swap.py", py_swap_new, &e_swap, &repo),
            Drift::External(_)
        ));

        // 3. Go import reorder (and single -> grouped)
        let go_old = b"package main\n\nimport \"os\"\nimport \"fmt\"\n\nfunc main() { fmt.Println(os.Args) }\n";
        let go_new = b"package main\n\nimport (\n\t\"fmt\"\n\t\"os\"\n)\n\nfunc main() { fmt.Println(os.Args) }\n";
        let (repo, e_go) = record_ai_write_and_get_entry(ws.path(), "imp.go", go_old);
        assert_eq!(
            classify_drift("imp.go", go_new, &e_go, &repo),
            Drift::ImportReorder
        );

        // 4. Rust use reorder (both lines and `{}` list)
        let rs_old = b"use std::io;\nuse std::collections::{HashSet, HashMap};\nuse std::fs;\n\npub fn ok() {}\n";
        let rs_new = b"use std::collections::{HashMap, HashSet};\nuse std::fs;\nuse std::io;\n\npub fn ok() {}\n";
        let (repo, e_rs) = record_ai_write_and_get_entry(ws.path(), "src/imp.rs", rs_old);
        assert_eq!(
            classify_drift("src/imp.rs", rs_new, &e_rs, &repo),
            Drift::ImportReorder
        );
    }

    #[test]
    fn drift_matrix_syntax_error_and_real_logic_edits_across_ts_python_go_rust() {
        let ws = TempDir::new().unwrap();
        init_repo(ws.path());

        struct LogicCase {
            rel: &'static str,
            old_src: &'static [u8],
            logic_src: &'static [u8],
            broken_src: &'static [u8],
            expected_first: &'static str,
        }
        let cases = [
            LogicCase {
                rel: "src/logic.ts",
                old_src: b"const a = 1;\nconst b = 2;\nexport function run() {\n  return a + b;\n}\nconst z = 9;\n",
                logic_src: b"const a = 1;\nconst b = 2;\nexport function run() {\n  return a * b + 10;\n}\nconst z = 9;\n",
                broken_src: b"export function run( {\n  return a +\n",
                expected_first: "return a * b + 10;",
            },
            LogicCase {
                rel: "src/logic.py",
                old_src: b"a = 1\nb = 2\ndef run():\n    return a + b\nz = 9\n",
                logic_src: b"a = 1\nb = 2\ndef run():\n    return a * b + 10\nz = 9\n",
                broken_src: b"def run(:\n    return (\n",
                expected_first: "return a * b + 10",
            },
            LogicCase {
                rel: "logic.go",
                old_src: b"package main\n\nfunc run(a, b int) int {\n\treturn a + b\n}\n",
                logic_src: b"package main\n\nfunc run(a, b int) int {\n\treturn a*b + 10\n}\n",
                broken_src: b"package main\n\nfunc run( {\n",
                expected_first: "return a*b + 10",
            },
            LogicCase {
                rel: "src/logic.rs",
                old_src: b"pub fn run(a: i32, b: i32) -> i32 {\n    let base = a + b;\n    base\n}\n",
                logic_src: b"pub fn run(a: i32, b: i32) -> i32 {\n    let base = a * b + 10;\n    base\n}\n",
                broken_src: b"pub fn run(a: i32 -> {\n",
                expected_first: "let base = a * b + 10;",
            },
        ];

        for c in cases {
            let (rel, old_src, logic_src, broken_src, expected_first) = (
                c.rel,
                c.old_src,
                c.logic_src,
                c.broken_src,
                c.expected_first,
            );
            let (repo, entry) = record_ai_write_and_get_entry(ws.path(), rel, old_src);

            // Real logic edit -> External with anchor, line numbers, ±2 context lines
            let d_logic = classify_drift(rel, logic_src, &entry, &repo);
            match d_logic {
                Drift::External(hunks) => {
                    assert_eq!(hunks.len(), 1, "{rel}: expected 1 hunk, got {hunks:?}");
                    let h = &hunks[0];
                    assert_eq!(
                        h.anchor.len(),
                        64,
                        "{rel}: anchor must be 64-char blake3 hex"
                    );
                    assert!(h.start_line >= 1 && h.end_line >= h.start_line);
                    assert!(
                        !h.context_before.is_empty(),
                        "{rel}: missing context_before"
                    );
                    assert!(!h.context_after.is_empty(), "{rel}: missing context_after");
                    assert_eq!(h.first_line, expected_first, "{rel}: first_line mismatch");
                }
                other => panic!("{rel}: expected External for logic edit, got {other:?}"),
            }

            // Half-written syntax-error file -> MUST fall back to External, NEVER FormatOnly
            let d_broken = classify_drift(rel, broken_src, &entry, &repo);
            assert!(
                matches!(d_broken, Drift::External(ref hs) if !hs.is_empty()),
                "{rel}: syntax-error half-written file must return External, got {d_broken:?}"
            );
        }
    }

    #[test]
    fn drift_matrix_git_checkout_and_git_pull_fast_forward_and_autocrlf() {
        for autocrlf in ["false", "true"] {
            let remote = TempDir::new().unwrap();
            Command::new("git")
                .args(["init", "--bare", "-b", "main"])
                .current_dir(remote.path())
                .output()
                .unwrap();

            let ws = TempDir::new().unwrap();
            init_repo(ws.path());
            Command::new("git")
                .args(["config", "core.autocrlf", autocrlf])
                .current_dir(ws.path())
                .output()
                .unwrap();
            Command::new("git")
                .args(["remote", "add", "origin", &remote.path().to_string_lossy()])
                .current_dir(ws.path())
                .output()
                .unwrap();

            // Commit 4 language files on main and push to local bare origin
            for (rel, body) in [
                ("src/a.ts", "export const v = 1;\n"),
                ("src/a.py", "v = 1\n"),
                ("a.go", "package main\nvar v = 1\n"),
                ("src/a.rs", "pub const V: i32 = 1;\n"),
            ] {
                let full = ws.path().join(rel);
                if let Some(p) = full.parent() {
                    fs::create_dir_all(p).unwrap();
                }
                fs::write(&full, body).unwrap();
            }
            Command::new("git")
                .args(["add", "-A"])
                .current_dir(ws.path())
                .output()
                .unwrap();
            Command::new("git")
                .args(["commit", "-m", "v1"])
                .current_dir(ws.path())
                .output()
                .unwrap();
            let push1 = Command::new("git")
                .args(["push", "-u", "origin", "main"])
                .current_dir(ws.path())
                .output()
                .unwrap();
            assert!(push1.status.success());

            // --- Case A: `git checkout` branch switch ---
            Command::new("git")
                .args(["checkout", "-b", "feat"])
                .current_dir(ws.path())
                .output()
                .unwrap();
            let (repo, e_ts) =
                record_ai_write_and_get_entry(ws.path(), "src/a.ts", b"export const v = 2;\n");
            Command::new("git")
                .args(["add", "src/a.ts"])
                .current_dir(ws.path())
                .output()
                .unwrap();
            Command::new("git")
                .args(["commit", "-m", "feat v2"])
                .current_dir(ws.path())
                .output()
                .unwrap();

            // Switch back to `main` (HEAD changes and disk gets main's `v = 1`)
            let co = Command::new("git")
                .args(["checkout", "main"])
                .current_dir(ws.path())
                .output()
                .unwrap();
            assert!(co.status.success());
            let disk_after_co = fs::read(ws.path().join("src/a.ts")).unwrap();
            assert_eq!(
                classify_drift("src/a.ts", &disk_after_co, &e_ts, &repo),
                Drift::GitOp,
                "autocrlf={autocrlf}: git checkout must classify as GitOp"
            );
            assert!(
                !WritesLedger::load(&repo).entries.contains_key("src/a.ts"),
                "GitOp must delete stale ledger entry from writes.json"
            );

            // --- Case B: `git pull` fast-forward ---
            // Record current AI write on `main` for `src/a.py`
            let (repo, e_py) = record_ai_write_and_get_entry(ws.path(), "src/a.py", b"v = 1\n");

            // Another clone pushes a commit to origin/main
            let peer = TempDir::new().unwrap();
            let cl = Command::new("git")
                .args([
                    "clone",
                    &remote.path().to_string_lossy(),
                    &peer.path().to_string_lossy(),
                ])
                .output()
                .unwrap();
            assert!(cl.status.success());
            Command::new("git")
                .args(["config", "user.email", "peer@example.com"])
                .current_dir(peer.path())
                .output()
                .unwrap();
            Command::new("git")
                .args(["config", "user.name", "Peer"])
                .current_dir(peer.path())
                .output()
                .unwrap();
            fs::write(peer.path().join("src/a.py"), "v = 42\n").unwrap();
            Command::new("git")
                .args(["add", "src/a.py"])
                .current_dir(peer.path())
                .output()
                .unwrap();
            Command::new("git")
                .args(["commit", "-m", "peer ff"])
                .current_dir(peer.path())
                .output()
                .unwrap();
            Command::new("git")
                .args(["push", "origin", "main"])
                .current_dir(peer.path())
                .output()
                .unwrap();

            // Pull fast-forward in `ws`
            let pull = Command::new("git")
                .args(["pull", "--ff-only", "origin", "main"])
                .current_dir(ws.path())
                .output()
                .unwrap();
            assert!(pull.status.success());
            let disk_after_pull = fs::read(ws.path().join("src/a.py")).unwrap();
            assert_eq!(
                classify_drift("src/a.py", &disk_after_pull, &e_py, &repo),
                Drift::GitOp,
                "autocrlf={autocrlf}: git pull --ff-only must classify as GitOp"
            );

            // --- Case C: Pure CRLF <-> LF line-ending change without HEAD change ---
            let (repo, e_crlf) = record_ai_write_and_get_entry(
                ws.path(),
                "src/a.rs",
                b"pub const V: i32 = 1;\npub const W: i32 = 2;\n",
            );
            let crlf_disk = b"pub const V: i32 = 1;\r\npub const W: i32 = 2;\r\n";
            assert_eq!(
                classify_drift("src/a.rs", crlf_disk, &e_crlf, &repo),
                Drift::FormatOnly,
                "autocrlf={autocrlf}: pure LF->CRLF change must classify as FormatOnly, not External"
            );
        }
    }

    #[test]
    fn phase3_pre_edit_deny_once_and_post_edit_overwrite_detection() {
        let ws = TempDir::new().unwrap();
        init_repo(ws.path());
        let file = ws.path().join("src/pay.ts");
        fs::create_dir_all(file.parent().unwrap()).unwrap();

        let ai_v1 = "export function charge(x: number) {\n  return x * 100;\n}\n";
        let (repo, _) = record_ai_write_and_get_entry(ws.path(), "src/pay.ts", ai_v1.as_bytes());

        // FormatOnly must NOT deny
        let formatted = "export function charge(\n  x: number,\n) {\n  return x * 100;\n}\n";
        fs::write(&file, formatted).unwrap();
        assert!(matches!(
            evaluate_pre_edit_guard(&repo, "sess-1", std::slice::from_ref(&file), true),
            PreEditGuardOutcome::Allow { .. }
        ));

        // Real external logic change -> 1st edit DENIED once (<= 400 chars)
        let human_edit = "export function charge(x: number) {\n  if (x <= 0) throw new Error('bad');\n  return x * 100;\n}\n";
        fs::write(&file, human_edit).unwrap();
        let r1 = evaluate_pre_edit_guard(&repo, "sess-1", std::slice::from_ref(&file), true);
        match r1 {
            PreEditGuardOutcome::Deny { reason } => {
                assert!(reason.chars().count() <= 400);
                assert!(reason.contains("File changed outside any agent since the last AI write:"));
                assert!(reason.contains("L2"));
                assert!(reason.contains("Retry the edit to proceed."));
            }
            other => panic!("1st PreToolUse on external edit must Deny, got {other:?}"),
        }

        // 2nd retry with same content -> ALLOWED and captures external hunks
        let r2 = evaluate_pre_edit_guard(&repo, "sess-1", std::slice::from_ref(&file), true);
        let ext_map = match r2 {
            PreEditGuardOutcome::Allow {
                external_by_rel, ..
            } => external_by_rel,
            other => panic!("2nd retry must Allow, got {other:?}"),
        };
        assert!(ext_map.contains_key("src/pay.ts"));

        // External content changes AGAIN -> DENIED once again!
        let human_edit_2 = "export function charge(x: number) {\n  if (x <= 0) throw new Error('negative');\n  return x * 100;\n}\n";
        fs::write(&file, human_edit_2).unwrap();
        assert!(matches!(
            evaluate_pre_edit_guard(&repo, "sess-1", std::slice::from_ref(&file), true),
            PreEditGuardOutcome::Deny { .. }
        ));

        // Retry allowed -> save pending external hunks, simulate AI clobbering the human line -> 3.2 warns & logs revert
        let ext_map_2 =
            match evaluate_pre_edit_guard(&repo, "sess-1", std::slice::from_ref(&file), true) {
                PreEditGuardOutcome::Allow {
                    external_by_rel, ..
                } => external_by_rel,
                other => panic!("expected Allow, got {other:?}"),
            };
        record_before_edit_with_external(
            &repo,
            std::slice::from_ref(&file),
            "pre-ai-edit",
            "Edit",
            &ext_map_2,
        )
        .unwrap();

        // AI writes back code WITHOUT the external guard line
        let ai_clobber = "export function charge(x: number) {\n  return x * 100 + 1;\n}\n";
        fs::write(&file, ai_clobber).unwrap();
        let after =
            record_after_edit(&repo, std::slice::from_ref(&file), "claude", "sess-1").unwrap();
        let warnings = detect_post_edit_overwrites(
            &repo,
            &after[0].rel_path,
            ai_clobber,
            &after[0].pre_external_hunks,
        );
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("You just removed externally-written lines L2"));
        assert!(warnings[0].contains("muninn undo"));
        let reverts = RevertsLedger::load(&repo);
        assert!(reverts
            .entries
            .iter()
            .any(|r| r.rel_path == "src/pay.ts" && r.reason == "ai_overwrote_external"));
    }

    #[test]
    fn structured_shell_failures_warn_and_clear_on_source_change_or_known_success() {
        let ws = TempDir::new().unwrap();
        init_repo(ws.path());
        let repo = discover_git_repo(ws.path()).unwrap();
        let src_file = ws.path().join("src/main.rs");
        fs::create_dir_all(src_file.parent().unwrap()).unwrap();
        fs::write(&src_file, "fn main() { let x: i32 = \"bad\"; }\n").unwrap();

        assert_eq!(
            parse_claude_exit_code("Exit code 101\nerror[E0308]"),
            Some(101)
        );
        assert!(
            scrub_secrets("token=ghp_1234567890abcdef123456 sk-proj-abcdefgh1234567890")
                .contains("[REDACTED_KEY]")
        );
        let status = Command::new("git")
            .args(["add", "--", "src/main.rs"])
            .current_dir(ws.path())
            .status()
            .unwrap();
        assert!(status.success());

        let issue = Some(("E0308", "src/main.rs", 1, 27));
        let t0 = 1_700_000_000i64;
        let _ = record_shell_failure(&repo, "claude", "s1", "cargo test", 101, issue, t0 - 1);
        let staged = FailuresLedger::load(&repo);
        let record = staged.entries.values().next().unwrap();
        assert_eq!(record.diagnostic_code.as_deref(), Some("E0308"));
        assert!(record.location.is_none());

        assert!(Command::new("git")
            .args(["commit", "-qm", "track test source"])
            .current_dir(ws.path())
            .status()
            .unwrap()
            .success());
        clear_shell_failure_on_success(&repo, "cargo test");
        for seconds in [0, 60] {
            assert!(record_shell_failure(
                &repo,
                "claude",
                "s1",
                "cargo test",
                101,
                issue,
                t0 + seconds
            )
            .is_none());
        }
        let warn_msg =
            record_shell_failure(&repo, "claude", "s1", "cargo test", 101, issue, t0 + 120)
                .expect("3rd failure within 20 min must trigger wall-hit warning");
        assert!(warn_msg.contains("Same failure 3x in 20 min:"));
        assert!(warn_msg.contains("E0308 src/main.rs:1:27"));

        // Changing mentioned file clears failure automatically on next prune/read
        fs::write(&src_file, "fn main() { let x: i32 = 42; }\n").unwrap();
        let mut fl = FailuresLedger::load(&repo);
        assert!(crate::signals::prune_stale_failures(
            &repo,
            &mut fl,
            t0 + 130
        ));
        assert!(fl.entries.is_empty());

        // Exit-0 success clears matching normalized command
        let _ = record_shell_failure(
            &repo,
            "claude",
            "s1",
            "npm test",
            1,
            Some(("E0308", "src/secret-fixture.ts", 1, 2)),
            t0 + 200,
        );
        let failures = FailuresLedger::load(&repo);
        assert_eq!(failures.entries.len(), 1);
        assert!(failures.entries.values().next().unwrap().location.is_none());
        clear_shell_failure_on_success(&repo, "npm test");
        assert!(FailuresLedger::load(&repo).entries.is_empty());

        for cmd in ["custom-a", "custom-b", "custom-c"] {
            assert!(record_shell_failure(&repo, "claude", "s1", cmd, 1, None, t0 + 201).is_none());
        }
        let ledger = FailuresLedger::load(&repo);
        assert_eq!(ledger.entries.values().next().unwrap().occurrences, 1);
        assert!(!serde_json::to_string(&ledger).unwrap().contains("custom-"));
    }

    #[test]
    fn status_and_session_agree_on_mixed_loose_and_packed_blobs() {
        use crate::signals::collect_worktree_status;

        let ws = TempDir::new().unwrap();
        init_repo(ws.path());
        let dir = ws.path();
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .args(args)
                .current_dir(dir)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        // A reply longer than a pipe buffer and embedded line breaks must not
        // desynchronise the next lookup, even when that lookup is missing.
        let binary = [0, 255, b'\n', 1].repeat(65536);
        record_ai_write_and_get_entry(dir, "a.bin", &binary);
        record_ai_write_and_get_entry(dir, "c empty", b"");
        record_ai_write_and_get_entry(dir, "d 跨项目.txt", b"agent\n");
        record_ai_write_and_get_entry(dir, "e.txt", b"line\n");
        #[cfg(unix)]
        record_ai_write_and_get_entry(dir, "f\nREADME.md", b"embedded newline\n");
        git(&["add", "."]);
        git(&["commit", "-m", "tracked blobs"]);
        let (repo, _) = record_ai_write_and_get_entry(dir, "b missing", b"new\n");
        fs::write(dir.join("d 跨项目.txt"), b"external\n").unwrap();
        fs::write(dir.join("e.txt"), b"line\r\n").unwrap();

        let path = WritesLedger::path(&repo);
        let original = fs::read(&path).unwrap();
        let now = Utc::now().timestamp();
        for session in ["loose", "packed"] {
            if session == "packed" {
                git(&["repack", "-ad"]);
                fs::write(&path, &original).unwrap();
            }
            let report = collect_worktree_status(&repo, "test", now);
            assert_eq!(fs::read(&path).unwrap(), original);
            assert_eq!(report.uncommitted_ai_writes.len(), 2);
            assert_eq!(report.external_changes.len(), 1);
            assert_eq!(report.external_changes[0].path, "d 跨项目.txt");
            let context = build_session_blackbox(&repo, session, now).unwrap();
            assert!(context.contains("b missing") && context.contains("external"));
            assert_eq!(WritesLedger::load(&repo).entries.len(), 2);
        }
    }

    #[test]
    fn phase3_new_session_blackbox_clean_priority_cap_and_cross_harness() {
        let ws = TempDir::new().unwrap();
        init_repo(ws.path());
        let repo = discover_git_repo(ws.path()).unwrap();
        let now = Utc::now().timestamp();

        // 1. Clean branch -> None (`{}`)
        assert_eq!(build_session_blackbox(&repo, "clean-sess", now), None);

        // 2. Claude writes 6 files; human externally edits 4 of them; Claude also hits a shell failure
        for i in 1..=6 {
            let rel = format!("src/module_very_long_name_{i}.ts");
            let v1 = format!("export function f{i}() {{ return {i}; }}\n");
            let _ = record_ai_write_and_get_entry(ws.path(), &rel, v1.as_bytes());
            if i <= 4 {
                let v2 = format!(
                    "export function f{i}() {{ return {i} + 999; /* external logic */ }}\n"
                );
                fs::write(ws.path().join(&rel), v2).unwrap();
            }
        }
        let _ = record_shell_failure(&repo, "claude", "sess-drift", "npm run build", 2, None, now);

        // Same session (`sess-drift`) MUST NOT receive its own edits/failure
        assert_eq!(build_session_blackbox(&repo, "sess-drift", now + 5), None);

        // New Codex session receives blackbox <= 600 chars, prioritizing External (<=3) -> Fail (<=1) -> Recent (<=5)
        let bb = build_session_blackbox(&repo, "codex-new-sess", now + 10)
            .expect("new cross-harness session must receive blackbox");
        assert!(
            bb.chars().count() <= 600,
            "blackbox must be <= 600 chars, got {}",
            bb.chars().count()
        );
        assert!(bb.contains("Ext `src/module_very_long_name_"));
        assert!(bb.contains("Fail(1x) JavaScript build (exit 2)"));
        // At most 3 Ext lines
        let ext_count = bb.lines().filter(|l| l.starts_with("- Ext ")).count();
        assert!(ext_count <= 3, "expected <= 3 Ext lines, got {ext_count}");

        // Same new session does NOT receive blackbox a second time
        assert_eq!(
            build_session_blackbox(&repo, "codex-new-sess", now + 20),
            None
        );
    }

    #[test]
    fn phase3_cochange_history_threshold_naming_map_and_single_session_dedupe() {
        let ws = TempDir::new().unwrap();
        init_repo(ws.path());

        let a = ws.path().join("src/auth.ts");
        let b = ws.path().join("src/session.ts");
        let c = ws.path().join("src/rare.ts");
        let a_test = ws.path().join("src/auth.test.ts");
        fs::create_dir_all(a.parent().unwrap()).unwrap();
        fs::write(&a_test, "test('auth', () => {});\n").unwrap();
        fs::write(&c, "export const r = 0;\n").unwrap();

        // Create 5 commits changing auth.ts + session.ts together (5/5 = 100% >= 60%),
        // and only 2 commits also touching rare.ts (2/5 < 5 threshold).
        for i in 1..=5 {
            fs::write(&a, format!("export const a = {i};\n")).unwrap();
            fs::write(&b, format!("export const b = {i};\n")).unwrap();
            if i <= 2 {
                fs::write(&c, format!("export const r = {i};\n")).unwrap();
            }
            Command::new("git")
                .args(["add", "-A"])
                .current_dir(ws.path())
                .output()
                .unwrap();
            Command::new("git")
                .args(["commit", "-m", &format!("cochange {i}")])
                .current_dir(ws.path())
                .output()
                .unwrap();
        }

        let repo = discover_git_repo(ws.path()).unwrap();
        let cache = load_or_update_cochange(&repo);
        assert!(cache
            .partners
            .get("src/auth.ts")
            .is_some_and(|p| p.contains(&"src/session.ts".to_string())));
        assert!(!cache
            .partners
            .get("src/auth.ts")
            .is_some_and(|p| p.contains(&"src/rare.ts".to_string())));

        // Editing auth.ts in sess-1 reminds session.ts once
        let r1 = cochange_reminder_for_edit(&repo, "sess-1", "src/auth.ts")
            .expect("must remind co-change partner src/session.ts");
        assert!(r1.contains("src/session.ts"));

        // Editing auth.ts again in sess-1 reminds auth.test.ts (naming mapping) once, NOT repeating session.ts
        let r2 = cochange_reminder_for_edit(&repo, "sess-1", "src/auth.ts")
            .expect("must remind naming-mapped src/auth.test.ts");
        assert!(r2.contains("src/auth.test.ts"));

        // 3rd edit in sess-1 -> no more reminders
        assert_eq!(
            cochange_reminder_for_edit(&repo, "sess-1", "src/auth.ts"),
            None
        );

        // In sess-2, if session.ts and auth.test.ts were ALREADY touched first -> no reminder on auth.ts!
        let _ = cochange_reminder_for_edit(&repo, "sess-2", "src/session.ts");
        let _ = cochange_reminder_for_edit(&repo, "sess-2", "src/auth.test.ts");
        assert_eq!(
            cochange_reminder_for_edit(&repo, "sess-2", "src/auth.ts"),
            None
        );
    }

    #[test]
    fn phase4_2b_sibling_worktree_parallel_edit_reminder_and_suppression() {
        let base = TempDir::new().unwrap();
        let wt_main = base.path().join("repo-main");
        let wt_b = base.path().join("wt-feat-b");
        fs::create_dir_all(&wt_main).unwrap();
        init_repo(&wt_main);
        fs::create_dir_all(wt_main.join("src")).unwrap();
        fs::write(wt_main.join("src/shared.ts"), "export const a = 1;\n").unwrap();
        fs::write(wt_main.join("src/other.ts"), "export const b = 2;\n").unwrap();
        Command::new("git")
            .args(["add", "."])
            .current_dir(&wt_main)
            .output()
            .unwrap();
        Command::new("git")
            .args(["commit", "-m", "add src files"])
            .current_dir(&wt_main)
            .output()
            .unwrap();

        // Create a linked worktree `wt-feat-b` on branch `feat/b`
        let add_out = Command::new("git")
            .args(["worktree", "add", "-b", "feat/b", &wt_b.to_string_lossy()])
            .current_dir(&wt_main)
            .output()
            .unwrap();
        assert!(
            add_out.status.success(),
            "git worktree add failed: {}",
            String::from_utf8_lossy(&add_out.stderr)
        );

        let repo_main = discover_git_repo(&wt_main).unwrap();
        let repo_b = discover_git_repo(&wt_b).unwrap();

        // 1. Agent in `wt-feat-b` edits `src/shared.ts` (uncommitted)
        let b_shared = wt_b.join("src/shared.ts");
        record_before_edit(&repo_b, std::slice::from_ref(&b_shared), "pre", "Edit").unwrap();
        fs::write(&b_shared, "export const a = 42;\n").unwrap();
        record_after_edit(&repo_b, std::slice::from_ref(&b_shared), "codex", "sess-b").unwrap();

        let now = Utc::now().timestamp();

        // 2. Agent in `repo-main` edits DIFFERENT file `src/other.ts` -> NO reminder!
        let main_other = wt_main.join("src/other.ts");
        assert_eq!(
            check_sibling_worktree_reminder(&repo_main, "sess-m1", &[main_other], now),
            None,
            "editing a different file must not emit sibling worktree reminder"
        );

        // 3. Agent in `repo-main` edits SAME file `src/shared.ts` -> reminds ONCE with worktree & branch!
        let main_shared = wt_main.join("src/shared.ts");
        let t0 = std::time::Instant::now();
        let rem = check_sibling_worktree_reminder(
            &repo_main,
            "sess-m1",
            std::slice::from_ref(&main_shared),
            now,
        )
        .expect("must remind when sibling worktree has uncommitted edit to same file");
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        assert!(
            rem.contains("worktree wt-feat-b") && rem.contains("branch feat/b"),
            "unexpected reminder format: {rem}"
        );
        assert!(
            rem.contains("expect a merge conflict"),
            "reminder must warn of merge conflict: {rem}"
        );
        assert!(
            elapsed_ms < 50.0,
            "pure-Rust sibling check must be fast (got {elapsed_ms:.2} ms)"
        );

        // 4. Same session & same file 2nd time -> suppressed (reminded once per session/file)
        assert_eq!(
            check_sibling_worktree_reminder(
                &repo_main,
                "sess-m1",
                std::slice::from_ref(&main_shared),
                now + 1
            ),
            None
        );

        // 5. Stale (> 24h) sibling record -> ignored for a fresh session!
        assert_eq!(
            check_sibling_worktree_reminder(
                &repo_main,
                "sess-m-stale",
                std::slice::from_ref(&main_shared),
                now + 24 * 3600 + 10
            ),
            None,
            "sibling worktree edits older than 24h must be ignored"
        );

        // Verify list_sibling_worktree_edits sees it now
        assert_eq!(list_sibling_worktree_edits(&repo_main, now).len(), 1);

        // 6. Sibling commits its edit -> NO reminder for fresh session!
        Command::new("git")
            .args(["add", "src/shared.ts"])
            .current_dir(&wt_b)
            .output()
            .unwrap();
        Command::new("git")
            .args(["commit", "-m", "commit sibling edit"])
            .current_dir(&wt_b)
            .output()
            .unwrap();
        assert_eq!(
            check_sibling_worktree_reminder(
                &repo_main,
                "sess-m2",
                std::slice::from_ref(&main_shared),
                now + 5
            ),
            None,
            "committed sibling worktree edits must not trigger reminder"
        );
        assert!(list_sibling_worktree_edits(&repo_main, now + 5).is_empty());

        // 7. Even after `git gc --prune=now` packs all commit/tree/blob objects (no loose HEAD blob),
        //    the committed sibling file MUST STILL report clean (not inverted into 24h uncommitted!),
        //    while a genuinely uncommitted sibling edit in a packed repo MUST still be detected!
        let gc_out = Command::new("git")
            .args(["gc", "--prune=now"])
            .current_dir(&wt_main)
            .output()
            .unwrap();
        assert!(gc_out.status.success());
        assert_eq!(
            check_sibling_worktree_reminder(
                &repo_main,
                "sess-m3",
                std::slice::from_ref(&main_shared),
                now + 6
            ),
            None,
            "packed repo after git gc must NOT invert committed sibling edit into uncommitted"
        );
        assert!(list_sibling_worktree_edits(&repo_main, now + 6).is_empty());

        fs::write(&b_shared, "export const a = 999;\n").unwrap();
        record_after_edit(&repo_b, std::slice::from_ref(&b_shared), "codex", "sess-b2").unwrap();
        assert_eq!(list_sibling_worktree_edits(&repo_main, now + 7).len(), 1);
    }

    #[test]
    fn drift_catches_python_indent_shift_js_return_asi_complex_singleton_tuple_and_sparse_array() {
        let ws = TempDir::new().unwrap();
        init_repo(ws.path());

        // 1. Python indentation control-flow change (dedenting statement out of `if` block)
        let py_indent_old =
            b"def run(flag):\n    if flag:\n        step_one()\n        step_two()\n";
        let py_indent_new = b"def run(flag):\n    if flag:\n        step_one()\n    step_two()\n";
        let (repo, e_py_ind) =
            record_ai_write_and_get_entry(ws.path(), "src/indent.py", py_indent_old);
        assert!(
            matches!(
                classify_drift("src/indent.py", py_indent_new, &e_py_ind, &repo),
                Drift::External(_)
            ),
            "Python indentation control-flow change must be External, never FormatOnly!"
        );

        // 2. JS `return\nx` ASI vs `return x`
        let js_asi_old = b"export function getVal(x) {\n  return\n  x\n}\n";
        let js_asi_new = b"export function getVal(x) {\n  return x\n}\n";
        let (repo, e_js_asi) = record_ai_write_and_get_entry(ws.path(), "src/asi.js", js_asi_old);
        assert!(
            matches!(
                classify_drift("src/asi.js", js_asi_new, &e_js_asi, &repo),
                Drift::External(_)
            ),
            "JS `return\\nx` ASI semantic change must be External, never FormatOnly!"
        );

        // 3. Complex single-element Python tuple `(a.b,)` vs `(a.b)` (while 2-element `(a.b, c.d,)` vs `(a.b, c.d)` stays FormatOnly!)
        let py_ctup_old = b"def wrap(a):\n    return (a.b,)\n";
        let py_ctup_new = b"def wrap(a):\n    return (a.b)\n";
        let (repo, e_ctup) = record_ai_write_and_get_entry(ws.path(), "src/ctup.py", py_ctup_old);
        assert!(
            matches!(
                classify_drift("src/ctup.py", py_ctup_new, &e_ctup, &repo),
                Drift::External(_)
            ),
            "Complex 1-element Python tuple `(a.b,)` -> `(a.b)` must be External!"
        );
        let py_mtup_old = b"def pair(a, c):\n    return (a.b, c.d)\n";
        let py_mtup_new = b"def pair(a, c):\n    return (\n        a.b,\n        c.d,\n    )\n";
        let (repo, e_mtup) = record_ai_write_and_get_entry(ws.path(), "src/mtup.py", py_mtup_old);
        assert_eq!(
            classify_drift("src/mtup.py", py_mtup_new, &e_mtup, &repo),
            Drift::FormatOnly,
            "Multi-element Python tuple trailing comma must remain FormatOnly"
        );

        // 4. JS sparse array `[1,,]` vs `[1,]` and `[,]` vs `[]` (while `[1,]` vs `[1]` stays FormatOnly!)
        let js_arr_old = b"export const arr = [1,];\n";
        let js_arr_fmt = b"export const arr = [1];\n";
        let js_arr_sparse = b"export const arr = [1,,];\n";
        let (repo, e_arr) = record_ai_write_and_get_entry(ws.path(), "src/sparse.js", js_arr_old);
        assert_eq!(
            classify_drift("src/sparse.js", js_arr_fmt, &e_arr, &repo),
            Drift::FormatOnly,
            "`[1,]` <-> `[1]` trailing comma must be FormatOnly"
        );
        assert!(
            matches!(
                classify_drift("src/sparse.js", js_arr_sparse, &e_arr, &repo),
                Drift::External(_)
            ),
            "JS sparse array `[1,,]` vs `[1,]` changes `.length` (2 vs 1) and must be External!"
        );
        let (repo, e_hole) =
            record_ai_write_and_get_entry(ws.path(), "src/hole.js", b"export const h = [,];\n");
        assert!(
            matches!(
                classify_drift("src/hole.js", b"export const h = [];\n", &e_hole, &repo),
                Drift::External(_)
            ),
            "JS 1-hole sparse array `[,]` vs `[]` must be External!"
        );
    }

    #[test]
    fn classify_check_supports_args_codex_harness_multi_wt_keep_alive_and_corrupt_ledger_backup() {
        use crate::signals::collect_worktree_status;

        // 1. Parameterized `classify_check` coverage
        assert_eq!(
            classify_check("cargo check --workspace --all-targets"),
            FailureKind::CargoCheck
        );
        assert_eq!(
            classify_check("cargo clippy --workspace --locked -- -D warnings"),
            FailureKind::CargoCheck
        );
        assert_eq!(
            classify_check("cargo build --release -p demo"),
            FailureKind::CargoBuild
        );
        assert_eq!(
            classify_check("RUST_BACKTRACE=1 cargo test -p muninn-recorder -- --nocapture"),
            FailureKind::CargoTest
        );
        assert_eq!(
            classify_check("cargo test -- single_filtered_case"),
            FailureKind::Shell
        );
        assert_eq!(
            classify_check("npm test -- --watch=false"),
            FailureKind::JavaScriptTest
        );
        assert_eq!(
            classify_check("corepack pnpm@10.17.1 --filter web test"),
            FailureKind::JavaScriptTest
        );
        assert_eq!(
            classify_check("yarn run build:prod"),
            FailureKind::JavaScriptBuild
        );
        assert_eq!(
            classify_check("pnpm run build -- --webpack"),
            FailureKind::JavaScriptBuild
        );
        assert_eq!(
            classify_check("cargo test && rm -rf target"),
            FailureKind::Shell
        );

        // 2. Preserve `"codex"` harness name in failure ledger + status report
        let base = TempDir::new().unwrap();
        let wt_a = base.path().join("main-wt");
        let wt_b = base.path().join("linked-wt");
        fs::create_dir_all(&wt_a).unwrap();
        init_repo(&wt_a);
        let add_wt = Command::new("git")
            .args(["worktree", "add", "-b", "feat/iso", &wt_b.to_string_lossy()])
            .current_dir(&wt_a)
            .output()
            .unwrap();
        assert!(add_wt.status.success());

        let repo_a = discover_git_repo(&wt_a).unwrap();
        let repo_b = discover_git_repo(&wt_b).unwrap();
        let now = Utc::now().timestamp();
        let _ = record_shell_failure(
            &repo_a,
            "codex",
            "sess-cx",
            "cargo clippy --workspace -- -D warnings",
            101,
            None,
            now,
        );
        let st = collect_worktree_status(&repo_a, "test", now);
        assert_eq!(st.open_failures.len(), 1);
        assert_eq!(st.open_failures[0].kind, FailureKind::CargoCheck);
        assert_eq!(st.open_failures[0].harness, "codex");

        // 3. Per-worktree keep-alive isolation across `git gc --prune=now` + multi-file step crossing 50 (`49 -> 51`)
        assert_ne!(keep_alive_ref_name(&repo_a), keep_alive_ref_name(&repo_b));
        let oid_a = write_loose_blob(&repo_a, b"uncommitted snapshot in worktree A").unwrap();
        let oid_b = write_loose_blob(&repo_b, b"uncommitted snapshot in worktree B").unwrap();
        keep_blobs_alive(&repo_a, std::slice::from_ref(&oid_a)).unwrap();
        keep_blobs_alive(&repo_b, std::slice::from_ref(&oid_b)).unwrap();

        let gc = Command::new("git")
            .args(["gc", "--prune=now"])
            .current_dir(&wt_a)
            .output()
            .unwrap();
        assert!(gc.status.success());
        assert_eq!(
            read_blob(&repo_a, &oid_a).unwrap().as_deref(),
            Some(&b"uncommitted snapshot in worktree A"[..]),
            "worktree B keep_blobs_alive must NOT overwrite worktree A keep ref!"
        );
        assert_eq!(
            read_blob(&repo_b, &oid_b).unwrap().as_deref(),
            Some(&b"uncommitted snapshot in worktree B"[..])
        );

        // Step across 50 (`write_count = 49` + 2-file batch -> `51`) must still trigger `keep_blobs_alive`!
        let _ = Command::new("git")
            .args(["update-ref", "-d", &keep_alive_ref_name(&repo_b)])
            .current_dir(&wt_b)
            .output();
        let mut wl = WritesLedger::load(&repo_b);
        wl.write_count = 49;
        wl.save(&repo_b).unwrap();
        let f1 = wt_b.join("f1.ts");
        let f2 = wt_b.join("f2.ts");
        fs::write(&f1, "export const x = 1;\n").unwrap();
        fs::write(&f2, "export const y = 2;\n").unwrap();
        record_after_edit(&repo_b, &[f1, f2], "codex", "sess-step").unwrap();
        assert_eq!(WritesLedger::load(&repo_b).write_count, 51);
        let verify_keep = Command::new("git")
            .args(["rev-parse", "--verify", &keep_alive_ref_name(&repo_b)])
            .current_dir(&wt_b)
            .output()
            .unwrap();
        assert!(
            verify_keep.status.success(),
            "2-file batch stepping from 49 to 51 must trigger keep_blobs_alive!"
        );

        // 4. Corrupt non-empty ledger JSON is backed up to `.corrupt.<ts>` instead of silent destruction
        let writes_path = WritesLedger::path(&repo_b);
        fs::write(&writes_path, "{ broken json payload").unwrap();
        let recovered = WritesLedger::load(&repo_b);
        assert!(recovered.entries.is_empty());
        let backups: Vec<_> = fs::read_dir(writes_path.parent().unwrap())
            .unwrap()
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("writes.json.corrupt.")
            })
            .collect();
        assert_eq!(
            backups.len(),
            1,
            "corrupt writes.json must be backed up to writes.json.corrupt.<ts>"
        );
        assert_eq!(
            fs::read_to_string(backups[0].path()).unwrap(),
            "{ broken json payload"
        );
    }

    #[test]
    fn cochange_mncohb02_hot_partial_read_ignores_cold_tail_and_supports_legacy_json() {
        use crate::cochange::{load_or_update_cochange_partners, CochangeCache};

        let ws = TempDir::new().unwrap();
        init_repo(ws.path());
        let a = ws.path().join("src/alpha.ts");
        let b = ws.path().join("src/beta.ts");
        fs::create_dir_all(a.parent().unwrap()).unwrap();

        for i in 1..=5 {
            fs::write(&a, format!("export const a = {i};\n")).unwrap();
            fs::write(&b, format!("export const b = {i};\n")).unwrap();
            Command::new("git")
                .args(["add", "-A"])
                .current_dir(ws.path())
                .output()
                .unwrap();
            Command::new("git")
                .args(["commit", "-m", &format!("pair {i}")])
                .current_dir(ws.path())
                .output()
                .unwrap();
        }

        let repo = discover_git_repo(ws.path()).unwrap();
        let built = load_or_update_cochange(&repo);
        let bin_path = CochangeCache::path(&repo);
        let raw = fs::read(&bin_path).unwrap();
        assert_eq!(
            &raw[..8],
            b"MNCOHB02",
            "saved cochange.bin must use MNCOHB02 header"
        );

        // Full binary round-trip preserves file_commits, pair_commits, and partners
        let full = CochangeCache::load(&repo).expect("must decode MNCOHB02 full cache");
        assert_eq!(full.head_oid, built.head_oid);
        assert_eq!(full.partners, built.partners);
        assert_eq!(full.together("src/alpha.ts", "src/beta.ts"), 5);

        // Truncate/corrupt ONLY the cold section tail after `16 + hot_len`:
        // `load_or_update_cochange_partners` MUST still succeed because it reads only `16 + hot_len` bytes!
        let hot_len = u32::from_le_bytes([raw[8], raw[9], raw[10], raw[11]]) as usize;
        let mut hot_only_corrupt_tail = raw[..16 + hot_len].to_vec();
        hot_only_corrupt_tail.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF, 0x00]);
        fs::write(&bin_path, &hot_only_corrupt_tail).unwrap();

        let fast_partners = load_or_update_cochange_partners(&repo);
        assert_eq!(fast_partners, built.partners);
        assert!(
            CochangeCache::load(&repo).is_none(),
            "full load must detect corrupt cold CRC"
        );

        // Legacy JSON written directly into `cochange.bin` (matching `tests/codex.rs:1335`)
        let (head_oid, _) = read_head_and_branch(&repo);
        let legacy_json = serde_json::json!({
            "head_oid": head_oid.unwrap(),
            "partners": { "web/menu.ts": ["tests/sidebar.spec.ts"] }
        })
        .to_string();
        fs::write(&bin_path, legacy_json.as_bytes()).unwrap();

        let legacy_hot = load_or_update_cochange_partners(&repo);
        assert_eq!(
            legacy_hot.get("web/menu.ts"),
            Some(&vec!["tests/sidebar.spec.ts".to_string()])
        );
        let legacy_full = CochangeCache::load(&repo).expect("full load must accept legacy JSON");
        assert_eq!(legacy_full.partners, legacy_hot);
    }

    #[test]
    fn pure_rust_odb_handles_packed_deltas_head_lookup_and_keep_blobs_alive_passes_git_fsck() {
        use crate::git_store::{
            odb_has_object, odb_read_object, read_head_blob_oid, read_head_file_blob, GIT_OBJ_BLOB,
            GIT_OBJ_COMMIT, GIT_OBJ_TREE,
        };

        let ws = TempDir::new().unwrap();
        init_repo(ws.path());
        fs::create_dir_all(ws.path().join("pkg/deep")).unwrap();

        // Create multiple commits mutating a large file slightly so `git gc --aggressive` produces delta-compressed pack entries!
        let base_lines: String = (0..300)
            .map(|i| format!("pub fn helper_fn_{i:04}(x: usize) -> usize {{ x + {i} }}\n"))
            .collect();
        for rev in 1..=6 {
            let content = format!("{base_lines}// revision {rev}\n");
            fs::write(ws.path().join("pkg/deep/mod.rs"), content).unwrap();
            Command::new("git")
                .args(["add", "pkg/deep/mod.rs"])
                .current_dir(ws.path())
                .output()
                .unwrap();
            Command::new("git")
                .args(["commit", "-m", &format!("rev {rev}")])
                .current_dir(ws.path())
                .output()
                .unwrap();
        }

        let gc = Command::new("git")
            .args(["gc", "--aggressive", "--prune=now"])
            .current_dir(ws.path())
            .output()
            .unwrap();
        assert!(gc.status.success());

        let repo = discover_git_repo(ws.path()).unwrap();
        let (head_oid, _) = read_head_and_branch(&repo);
        let head_oid = head_oid.unwrap();
        assert!(odb_has_object(&repo, &head_oid));
        let (ctype, _) = odb_read_object(&repo, &head_oid).expect("must read packed HEAD commit");
        assert_eq!(ctype, GIT_OBJ_COMMIT);

        // Resolve `HEAD:pkg/deep/mod.rs` purely via `GitOdb` against packed commit + subtrees + delta blob
        let expected_disk = fs::read(ws.path().join("pkg/deep/mod.rs")).unwrap();
        let head_blob_oid =
            read_head_blob_oid(&repo, "pkg/deep/mod.rs").expect("must resolve packed HEAD path");
        assert!(odb_has_object(&repo, &head_blob_oid));
        let (btype, bbytes) = odb_read_object(&repo, &head_blob_oid).unwrap();
        assert_eq!(btype, GIT_OBJ_BLOB);
        assert_eq!(bbytes, expected_disk);
        assert_eq!(
            read_head_file_blob(&repo, "pkg/deep/mod.rs").unwrap(),
            expected_disk
        );
        assert!(read_head_file_blob(&repo, "pkg/deep/nonexistent.rs").is_none());
        assert!(read_head_file_blob(&repo, "pkg/deep").is_none());

        // Pin both a packed blob AND a new loose blob via zero-subprocess `keep_blobs_alive`,
        // then verify `git fsck --full` and `git ls-tree` accept our pure-Rust tree & commit objects!
        let extra_oid = write_loose_blob(&repo, b"uncommitted keep-alive payload\n").unwrap();
        // Simulate legacy flat `refs/muninn/keep` file before calling `keep_blobs_alive`
        let legacy_ref = repo.common_git_dir.join("refs/muninn/keep");
        fs::create_dir_all(legacy_ref.parent().unwrap()).unwrap();
        fs::write(&legacy_ref, format!("{head_oid}\n")).unwrap();

        let keep_commit = keep_blobs_alive(
            &repo,
            &[
                head_blob_oid.clone(),
                extra_oid.clone(),
                "0".repeat(40), // nonexistent OID must be filtered out via odb_has_object
            ],
        )
        .unwrap()
        .expect("must write keep-alive commit");
        assert!(!legacy_ref.is_file(), "legacy flat ref must be removed");

        let (ktype, kbody) = odb_read_object(&repo, &keep_commit).unwrap();
        assert_eq!(ktype, GIT_OBJ_COMMIT);
        let ktext = std::str::from_utf8(&kbody).unwrap();
        let ktree_oid = ktext
            .lines()
            .find_map(|l| l.strip_prefix("tree "))
            .unwrap()
            .trim();
        assert_eq!(odb_read_object(&repo, ktree_oid).unwrap().0, GIT_OBJ_TREE);

        let ls_tree = Command::new("git")
            .args(["ls-tree", &keep_commit])
            .current_dir(ws.path())
            .output()
            .unwrap();
        assert!(
            ls_tree.status.success(),
            "git ls-tree failed: {}",
            String::from_utf8_lossy(&ls_tree.stderr)
        );
        let ls_out = String::from_utf8_lossy(&ls_tree.stdout);
        assert!(ls_out.contains(&head_blob_oid));
        assert!(ls_out.contains(&extra_oid));
        assert!(ls_out.contains("100644 blob "));

        let fsck = Command::new("git")
            .args(["fsck", "--full"])
            .current_dir(ws.path())
            .output()
            .unwrap();
        assert!(
            fsck.status.success(),
            "git fsck --full failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&fsck.stdout),
            String::from_utf8_lossy(&fsck.stderr)
        );
    }

    #[test]
    fn myers_large_file_diff_and_stat_fast_path_preserve_exact_hunks_and_survival() {
        use crate::drift::hunk_survives_in_source;

        let ws = TempDir::new().unwrap();
        init_repo(ws.path());

        // 2,500-line file with 2 localized edits far apart (`m * n > 4,000,000` — Myers isolates exact 2 hunks!)
        let mut old_lines: Vec<String> = (0..2500)
            .map(|i| format!("export const item_{i:04} = {i};"))
            .collect();
        let old_src = old_lines.join("\n") + "\n";
        let (repo, entry) =
            record_ai_write_and_get_entry(ws.path(), "src/big.ts", old_src.as_bytes());
        assert!(entry.disk_mtime_sec.is_some());
        assert_eq!(entry.disk_size, Some(old_src.len() as u64));

        old_lines[10] = "export const item_0010 = 99999; // external edit 1".to_string();
        let very_long_val = "x".repeat(140);
        old_lines[2480] = format!("export const item_2480 = \"{very_long_val}\";");
        let new_src = old_lines.join("\n") + "\n";

        let drift = classify_drift("src/big.ts", new_src.as_bytes(), &entry, &repo);
        let Drift::External(hunks) = drift else {
            panic!("expected 2 isolated Myers hunks on 2,500-line file, got {drift:?}");
        };
        assert_eq!(hunks.len(), 2, "Myers diff must isolate exact 2 hunks");
        assert_eq!(hunks[0].start_line, 11);
        assert_eq!(hunks[1].start_line, 2481);
        assert!(
            hunks[1].first_line.ends_with('…'),
            "long hunk first_line must be truncated with ellipsis"
        );

        // Both normal and >120-char ellipsis-truncated hunks survive line shifts & indentation changes
        let shifted = format!("// header comment\n  {new_src}");
        assert!(hunk_survives_in_source(&hunks[0], &shifted));
        assert!(hunk_survives_in_source(&hunks[1], &shifted));
        assert!(
            detect_post_edit_overwrites(&repo, "src/big.ts", &shifted, &hunks).is_empty(),
            "surviving hunks must emit 0 overwrite warnings"
        );
    }
}
