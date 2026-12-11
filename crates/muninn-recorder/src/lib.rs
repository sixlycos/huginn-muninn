#![forbid(unsafe_code)]

pub mod drift;
pub mod git_store;
pub mod ledger;

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::process::Command;

    use tempfile::TempDir;

    use crate::drift::{classify_drift, Drift};
    use crate::git_store::{
        discover_git_repo, keep_blobs_alive, read_blob, read_head_and_branch, write_loose_blob,
    };
    use crate::ledger::{
        check_and_record_dedupe, record_after_edit, record_before_edit, redo_file_edit,
        undo_file_edit, WriteEntry, WritesLedger, KEEP_ALIVE_WRITE_INTERVAL, MAX_LEDGER_BYTES,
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

        // Trigger KEEP_ALIVE_WRITE_INTERVAL (50th write) -> `refs/muninn/keep` created
        for i in 2..=KEEP_ALIVE_WRITE_INTERVAL {
            fs::write(&existing, format!("export const v = {i};\n")).unwrap();
            record_after_edit(&repo, std::slice::from_ref(&existing), "claude", "sess-a").unwrap();
        }
        let keep_ref = Command::new("git")
            .args(["rev-parse", "--verify", "refs/muninn/keep"])
            .current_dir(ws.path())
            .output()
            .unwrap();
        assert!(
            keep_ref.status.success(),
            "refs/muninn/keep must exist after 50 writes"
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
}
