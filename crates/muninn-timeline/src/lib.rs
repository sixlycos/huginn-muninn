#![forbid(unsafe_code)]

pub mod checkpoints;
mod git_index;
mod gitignore;
mod merkle;

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::process::Command;
    use tempfile::TempDir;

    use crate::checkpoints::{
        create_auto_checkpoint, create_checkpoint, list_checkpoints, redo,
        resolve_git_toplevel_and_gitdir, undo,
    };

    fn pseudo_random_bytes(len: usize, mut seed: u64) -> Vec<u8> {
        let mut out = Vec::with_capacity(len);
        for _ in 0..len {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            out.push((seed & 0xff) as u8);
        }
        out
    }

    fn dir_bytes(path: &Path) -> u64 {
        let mut total = 0u64;
        if let Ok(entries) = std::fs::read_dir(path) {
            for e in entries.flatten() {
                let p = e.path();
                if p.is_dir() {
                    total += dir_bytes(&p);
                } else if let Ok(m) = p.metadata() {
                    total += m.len();
                }
            }
        }
        total
    }

    fn ls_tree_names(root: &Path, tree_oid: &str) -> Vec<String> {
        let out = Command::new("git")
            .args(["ls-tree", "-r", "--name-only", tree_oid])
            .current_dir(root)
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(|s| s.trim().trim_matches('"').to_string())
            .filter(|s| !s.is_empty())
            .collect()
    }

    fn init_git_repo(root: &Path) {
        let out = Command::new("git")
            .args(["init", "-b", "main"])
            .current_dir(root)
            .output()
            .unwrap();
        assert!(out.status.success());
        Command::new("git")
            .args(["config", "core.autocrlf", "false"])
            .current_dir(root)
            .output()
            .unwrap();
        Command::new("git")
            .args(["config", "user.email", "dev@example.com"])
            .current_dir(root)
            .output()
            .unwrap();
        Command::new("git")
            .args(["config", "user.name", "Dev"])
            .current_dir(root)
            .output()
            .unwrap();
    }

    fn git_shadow_write_tree(root: &Path) -> String {
        let shadow = TempDir::new().unwrap();
        let idx = shadow.path().join("shadow.index");
        let real_idx = root.join(".git/index");
        if real_idx.is_file() {
            std::fs::copy(&real_idx, &idx).unwrap();
        }
        let add = Command::new("git")
            .args([
                "-c",
                "core.autocrlf=false",
                "-c",
                "core.safecrlf=false",
                "add",
                "-A",
            ])
            .env("GIT_INDEX_FILE", &idx)
            .current_dir(root)
            .output()
            .unwrap();
        assert!(
            add.status.success(),
            "shadow git add -A failed: {}",
            String::from_utf8_lossy(&add.stderr)
        );
        let wt = Command::new("git")
            .args(["write-tree"])
            .env("GIT_INDEX_FILE", &idx)
            .current_dir(root)
            .output()
            .unwrap();
        assert!(wt.status.success());
        String::from_utf8_lossy(&wt.stdout).trim().to_string()
    }

    fn assert_git_fsck_clean(root: &Path) {
        let fsck = Command::new("git")
            .args(["fsck", "--full"])
            .current_dir(root)
            .output()
            .unwrap();
        assert!(
            fsck.status.success(),
            "git fsck --full failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&fsck.stdout),
            String::from_utf8_lossy(&fsck.stderr)
        );
        let stderr = String::from_utf8_lossy(&fsck.stderr);
        assert!(
            !stderr.contains("warning") && !stderr.contains("error"),
            "git fsck --full emitted warnings/errors: {stderr}"
        );
    }

    #[test]
    fn undo_and_redo_preserve_handwritten_uncommitted_code_without_polluting_git_log() {
        let repo = TempDir::new().unwrap();
        let root = repo.path();

        Command::new("git")
            .args(["init", "-b", "main"])
            .current_dir(root)
            .output()
            .unwrap();
        Command::new("git")
            .args(["config", "user.email", "dev@example.com"])
            .current_dir(root)
            .output()
            .unwrap();
        Command::new("git")
            .args(["config", "user.name", "Dev"])
            .current_dir(root)
            .output()
            .unwrap();

        std::fs::write(root.join("app.ts"), "export const v = 1;\n").unwrap();
        Command::new("git")
            .args(["add", "app.ts"])
            .current_dir(root)
            .output()
            .unwrap();
        Command::new("git")
            .args(["commit", "-m", "initial"])
            .current_dir(root)
            .output()
            .unwrap();

        // 1. Pre-AI checkpoint (v1)
        let cp1 = create_checkpoint(root, "hook", "before AI edit")
            .unwrap()
            .unwrap();
        assert_eq!(cp1.id, "cp-1");

        // 2. AI messes up `app.ts` and adds an unwanted file `junk.ts`, PLUS human writes `handwritten.ts`
        std::fs::write(root.join("app.ts"), "export const v = 'BROKEN';\n").unwrap();
        std::fs::write(root.join("junk.ts"), "bad code\n").unwrap();
        std::fs::write(
            root.join("handwritten.ts"),
            "export const myPreciousWork = 99;\n",
        )
        .unwrap();

        // 3. Run `cm undo` -> restores clean v1 AND removes junk files
        let restored = undo(root, None).unwrap();
        assert_eq!(restored.id, "cp-1");
        assert_eq!(
            std::fs::read_to_string(root.join("app.ts")).unwrap(),
            "export const v = 1;\n"
        );
        assert!(!root.join("junk.ts").exists());

        // Verify `git log` was NEVER polluted with extra commits!
        let log_out = Command::new("git")
            .args(["log", "--oneline"])
            .current_dir(root)
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&log_out.stdout).lines().count(), 1);

        // 4. Run `cm redo` -> brings back 100% of `handwritten.ts` byte-for-byte!
        redo(root).unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("handwritten.ts")).unwrap(),
            "export const myPreciousWork = 99;\n"
        );
    }

    #[test]
    fn auto_checkpoint_skips_large_untracked_files_preserves_them_on_undo_and_keeps_manual_checkpoint_unchanged(
    ) {
        let repo = TempDir::new().unwrap();
        let root = repo.path();

        init_git_repo(root);

        // Commit a small tracked file and a >1 MB tracked file
        std::fs::write(root.join("app.ts"), "export const v = 1;\n").unwrap();
        let mut tracked_big = vec![b'A'; 1_200_000];
        std::fs::write(root.join("tracked_big.dat"), &tracked_big).unwrap();
        Command::new("git")
            .args(["add", "app.ts", "tracked_big.dat"])
            .current_dir(root)
            .output()
            .unwrap();
        Command::new("git")
            .args(["commit", "-m", "initial"])
            .current_dir(root)
            .output()
            .unwrap();

        // Modify the tracked large file (must still be captured!)
        tracked_big[0..4].copy_from_slice(b"MOD!");
        std::fs::write(root.join("tracked_big.dat"), &tracked_big).unwrap();

        // Add untracked 2 MB incompressible file + untracked 10 KB file
        let big_untracked_bytes = pseudo_random_bytes(2 * 1024 * 1024, 0x1234_5678_9abc_def0);
        std::fs::write(root.join("big_dump.bin"), &big_untracked_bytes).unwrap();
        std::fs::write(root.join("small_note.txt"), "x".repeat(10 * 1024)).unwrap();

        let objects_dir = root.join(".git/objects");
        let objects_before = dir_bytes(&objects_dir);

        // 1. Hook auto-checkpoint must skip >1 MB untracked file, keep 10 KB untracked & tracked big file
        let auto_cp = create_auto_checkpoint(root, "pre-ai-edit", "edit_file")
            .unwrap()
            .unwrap();
        let objects_after = dir_bytes(&objects_dir);
        let objects_growth = objects_after.saturating_sub(objects_before);

        let auto_tree_files = ls_tree_names(root, &auto_cp.tree_oid);
        assert!(
            !auto_tree_files.iter().any(|f| f == "big_dump.bin"),
            "Auto-checkpoint tree must NOT contain >1 MB untracked file: {auto_tree_files:?}"
        );
        assert!(
            auto_tree_files.iter().any(|f| f == "small_note.txt"),
            "Auto-checkpoint tree must still contain 10 KB untracked file: {auto_tree_files:?}"
        );
        assert!(
            auto_tree_files.iter().any(|f| f == "tracked_big.dat"),
            "Auto-checkpoint tree must still contain tracked large file: {auto_tree_files:?}"
        );
        assert!(
            objects_growth < 100 * 1024,
            ".git/objects growth must be < 100 KB when skipping 2 MB untracked file, got {objects_growth} bytes"
        );
        assert_eq!(
            auto_cp.skipped_large_untracked,
            vec!["big_dump.bin".to_string()],
            "timeline entry must record skipped_large_untracked"
        );

        // Verify tracked_big.dat modification was actually captured in snapshot tree
        let blob_out = Command::new("git")
            .args(["show", &format!("{}:tracked_big.dat", auto_cp.tree_oid)])
            .current_dir(root)
            .output()
            .unwrap();
        assert!(blob_out.stdout.starts_with(b"MOD!"));

        // Verify timeline.json persisted skipped_large_untracked
        let timeline_json =
            std::fs::read_to_string(root.join(".git/muninn/timeline.json")).unwrap();
        assert!(timeline_json.contains("\"skipped_large_untracked\""));
        assert!(timeline_json.contains("big_dump.bin"));

        // 2. AI edits app.ts -> `undo` must restore app.ts WITHOUT deleting big_dump.bin or bloating .git/objects
        std::fs::write(root.join("app.ts"), "export const v = 999;\n").unwrap();
        let objects_pre_undo = dir_bytes(&objects_dir);
        let restored = undo(root, None).unwrap();
        let objects_post_undo = dir_bytes(&objects_dir);
        assert_eq!(
            std::fs::read_to_string(root.join("app.ts")).unwrap(),
            "export const v = 1;\n"
        );
        assert!(
            root.join("big_dump.bin").is_file(),
            "cm undo must NOT delete skipped large untracked file from disk!"
        );
        assert_eq!(
            std::fs::metadata(root.join("big_dump.bin")).unwrap().len(),
            (2 * 1024 * 1024) as u64
        );
        assert_eq!(
            restored.skipped_large_untracked,
            vec!["big_dump.bin".to_string()]
        );
        assert!(
            objects_post_undo.saturating_sub(objects_pre_undo) < 100 * 1024,
            "cm undo must not bloat .git/objects with skipped 2 MB untracked file"
        );

        // 3. Explicit manual `cm checkpoint` keeps existing full-tree behavior (includes big_dump.bin)
        let manual_cp = create_checkpoint(root, "cli", "manual full snapshot")
            .unwrap()
            .unwrap();
        let manual_tree_files = ls_tree_names(root, &manual_cp.tree_oid);
        assert!(
            manual_tree_files.iter().any(|f| f == "big_dump.bin"),
            "Explicit cm checkpoint must keep existing behavior and include big_dump.bin: {manual_tree_files:?}"
        );
        assert!(manual_cp.skipped_large_untracked.is_empty());
    }

    #[test]
    fn symlinks_redo_large_untracked_orphan_ref_cleanup_and_corrupt_timeline_backup() {
        use crate::checkpoints::AUTO_CHECKPOINT_MAX_UNTRACKED_BYTES;

        let repo = TempDir::new().unwrap();
        let root = repo.path();
        Command::new("git")
            .args(["init", "-b", "main"])
            .current_dir(root)
            .output()
            .unwrap();
        Command::new("git")
            .args(["config", "user.email", "dev@example.com"])
            .current_dir(root)
            .output()
            .unwrap();
        Command::new("git")
            .args(["config", "user.name", "Dev"])
            .current_dir(root)
            .output()
            .unwrap();

        std::fs::write(root.join("app.ts"), "export const v = 1;\n").unwrap();
        Command::new("git")
            .args(["add", "app.ts"])
            .current_dir(root)
            .output()
            .unwrap();
        Command::new("git")
            .args(["commit", "-m", "init"])
            .current_dir(root)
            .output()
            .unwrap();

        // 1. Short symlink pointing to an external >1 MB file must NOT be misclassified as >1 MB skipped file
        #[cfg(unix)]
        let ext_dir = TempDir::new().unwrap();
        #[cfg(unix)]
        {
            let ext_big = ext_dir.path().join("external_2mb.bin");
            std::fs::write(&ext_big, vec![b'Z'; 2 * 1024 * 1024]).unwrap();
            std::os::unix::fs::symlink(&ext_big, root.join("link_to_big")).unwrap();
        }

        let cp1 = create_auto_checkpoint(root, "hook", "cp1")
            .unwrap()
            .unwrap();
        #[cfg(unix)]
        {
            assert!(
                !cp1.skipped_large_untracked
                    .contains(&"link_to_big".to_string()),
                "Short symlink to >1MB file must NOT be misclassified as >1MB untracked file"
            );
            assert!(ls_tree_names(root, &cp1.tree_oid).contains(&"link_to_big".to_string()));
        }

        // 2. Dedup early-return MUST delete temporary orphan `refs/muninn/checkpoints/<seq>` ref!
        let cp1_dup = create_auto_checkpoint(root, "hook", "cp1-dup")
            .unwrap()
            .unwrap();
        assert_eq!(cp1_dup.id, cp1.id);
        let list_refs = |root: &Path| -> Vec<String> {
            let out = Command::new("git")
                .args([
                    "for-each-ref",
                    "--format=%(refname)",
                    "refs/muninn/checkpoints",
                ])
                .current_dir(root)
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        };
        assert_eq!(
            list_refs(root),
            vec![format!("refs/muninn/checkpoints/{}", cp1.seq)],
            "dedup early-return must delete orphan checkpoint ref"
        );

        // 3. Create a dangling symlink after cp1 -> `undo` MUST remove the dangling symlink!
        std::fs::write(root.join("app.ts"), "export const v = 2;\n").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(
                root.join("does-not-exist-target"),
                root.join("dangling_link"),
            )
            .unwrap();
            assert!(std::fs::symlink_metadata(root.join("dangling_link")).is_ok());
        }

        undo(root, None).unwrap();
        #[cfg(unix)]
        assert!(
            std::fs::symlink_metadata(root.join("dangling_link")).is_err(),
            "undo must remove newly created dangling symlink!"
        );

        // 4. User creates a new >1 MB untracked file AFTER `undo`; `redo` MUST preserve it!
        let post_undo_big = root.join("user_post_undo_big.bin");
        let big_len = (AUTO_CHECKPOINT_MAX_UNTRACKED_BYTES + 256 * 1024) as usize;
        std::fs::write(&post_undo_big, vec![b'U'; big_len]).unwrap();
        redo(root).unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("app.ts")).unwrap(),
            "export const v = 2;\n"
        );
        assert!(
            post_undo_big.is_file(),
            "redo must preserve >1MB untracked file created after undo!"
        );
        assert_eq!(
            std::fs::metadata(&post_undo_big).unwrap().len(),
            big_len as u64
        );

        // 5. Undo again (populating redo_stack), then take a new forward checkpoint -> redo_stack ref MUST be deleted!
        std::fs::remove_file(&post_undo_big).unwrap();
        undo(root, None).unwrap();
        assert_eq!(list_checkpoints(root).unwrap().redo_stack.len(), 1);
        std::fs::write(root.join("app.ts"), "export const v = 3;\n").unwrap();
        let cp_new = create_auto_checkpoint(root, "hook", "forward")
            .unwrap()
            .unwrap();
        let active_refs = list_refs(root);
        assert_eq!(
            active_refs,
            vec![
                format!("refs/muninn/checkpoints/{}", cp1.seq),
                format!("refs/muninn/checkpoints/{}", cp_new.seq),
            ],
            "clearing redo_stack on forward checkpoint must delete orphan redo checkpoint refs"
        );

        // 6. Corrupt `timeline.json` is backed up to `timeline.json.corrupt.<ts>` instead of silent overwrite
        let tl_path = root.join(".git/muninn/timeline.json");
        std::fs::write(&tl_path, "{ invalid json").unwrap();
        let recovered = list_checkpoints(root).unwrap();
        assert!(recovered.checkpoints.is_empty());
        let backups: Vec<_> = std::fs::read_dir(root.join(".git/muninn"))
            .unwrap()
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("timeline.json.corrupt.")
            })
            .collect();
        assert_eq!(
            backups.len(),
            1,
            "corrupt timeline.json must be backed up to timeline.json.corrupt.<ts>"
        );
        assert_eq!(
            std::fs::read_to_string(backups[0].path()).unwrap(),
            "{ invalid json"
        );
    }

    #[test]
    fn pure_rust_checkpoint_tree_oid_matches_git_write_tree_bit_for_bit_and_passes_fsck() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        init_git_repo(root);

        // Tricky Git `base_name_compare` sort order around directory `foo` (`/` = 0x2f):
        // `foo-a` (`-` = 0x2d) < `foo.ts` (`.` = 0x2e) < `foo/` (`/` = 0x2f) < `foo_b` (`_` = 0x5f)
        std::fs::create_dir_all(root.join("foo/nested")).unwrap();
        std::fs::create_dir_all(root.join("packages/web/cache")).unwrap();
        std::fs::create_dir_all(root.join("ignored_dir")).unwrap();
        std::fs::create_dir_all(root.join("dist_glob")).unwrap();
        std::fs::create_dir_all(root.join(".git/info")).unwrap();

        std::fs::write(root.join("foo/inside.rs"), "pub fn inside() {}\n").unwrap();
        std::fs::write(root.join("foo/nested/deep.rs"), "pub fn deep() {}\n").unwrap();
        std::fs::write(root.join("foo-a"), "dash before slash\n").unwrap();
        std::fs::write(root.join("foo.ts"), "dot before slash\n").unwrap();
        std::fs::write(root.join("foo_b"), "underscore after slash\n").unwrap();
        std::fs::write(root.join("to_delete.txt"), "will be deleted\n").unwrap();
        std::fs::write(root.join("ignored_dir/force_tracked.txt"), "tracked v1\n").unwrap();

        // `.gitignore` with nested rules, `!` negation, parent exclusion, braces, and `.git/info/exclude`
        std::fs::write(root.join(".git/info/exclude"), "*.excluded\n").unwrap();
        std::fs::write(
            root.join(".gitignore"),
            concat!(
                "# comment\n",
                "ignored_dir/\n",
                "!ignored_dir/untracked_cannot_negate.txt\n",
                "dist_glob/**\n",
                "!dist_glob/keep.ts\n",
                "*.gen.ts\n",
                "!packages/web/keep.gen.ts\n",
                "literal_{a,b}.tmp\n",
            ),
        )
        .unwrap();
        std::fs::write(
            root.join("packages/web/.gitignore"),
            "cache/\n*.local\n!allowed.local\n",
        )
        .unwrap();

        Command::new("git")
            .args(["add", "."])
            .current_dir(root)
            .output()
            .unwrap();
        Command::new("git")
            .args(["add", "-f", "ignored_dir/force_tracked.txt"])
            .current_dir(root)
            .output()
            .unwrap();
        Command::new("git")
            .args(["commit", "-m", "base"])
            .current_dir(root)
            .output()
            .unwrap();

        // Mutate working tree across every category:
        // 1. Delete tracked file
        std::fs::remove_file(root.join("to_delete.txt")).unwrap();
        // 2. Modify tracked file & force-tracked file inside ignored dir
        std::fs::write(root.join("foo.ts"), "dot before slash v2\n").unwrap();
        std::fs::write(root.join("ignored_dir/force_tracked.txt"), "tracked v2\n").unwrap();
        // 3. Add ignored vs negated untracked files
        std::fs::write(
            root.join("ignored_dir/untracked_cannot_negate.txt"),
            "ignored\n",
        )
        .unwrap();
        std::fs::write(root.join("dist_glob/drop.ts"), "ignored\n").unwrap();
        std::fs::write(root.join("dist_glob/keep.ts"), "kept!\n").unwrap();
        std::fs::write(root.join("packages/web/drop.gen.ts"), "ignored\n").unwrap();
        std::fs::write(root.join("packages/web/keep.gen.ts"), "kept gen!\n").unwrap();
        std::fs::write(root.join("packages/web/cache/junk.json"), "{}\n").unwrap();
        std::fs::write(root.join("packages/web/secret.local"), "ignored\n").unwrap();
        std::fs::write(root.join("packages/web/allowed.local"), "allowed!\n").unwrap();
        std::fs::write(root.join("literal_{a,b}.tmp"), "ignored literal brace\n").unwrap();
        std::fs::write(root.join("literal_a.tmp"), "NOT ignored brace expansion\n").unwrap();
        std::fs::write(root.join("skip.excluded"), "excluded\n").unwrap();

        // 4. Executable `+x` script & symlink
        let script_path = root.join("run_tool.sh");
        std::fs::write(&script_path, "#!/bin/sh\necho ok\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::os::unix::fs::symlink("foo/inside.rs", root.join("inside_link")).unwrap();
        }

        let expected_git_oid = git_shadow_write_tree(root);
        let cp_auto = create_auto_checkpoint(root, "hook", "bit-for-bit-auto")
            .unwrap()
            .unwrap();
        assert_eq!(
            cp_auto.tree_oid, expected_git_oid,
            "Pure-Rust create_auto_checkpoint tree_oid must match `git write-tree` bit-for-bit!"
        );

        let cp_manual = create_checkpoint(root, "cli", "bit-for-bit-manual")
            .unwrap()
            .unwrap();
        assert_eq!(
            cp_manual.tree_oid, expected_git_oid,
            "Pure-Rust create_checkpoint tree_oid must match `git write-tree` bit-for-bit!"
        );

        assert!(cp_auto.changed_files.contains(&"foo.ts".to_string()));
        assert!(cp_auto.changed_files.contains(&"to_delete.txt".to_string()));
        assert!(cp_auto
            .changed_files
            .contains(&"ignored_dir/force_tracked.txt".to_string()));
        assert!(cp_auto
            .untracked_files
            .contains(&"dist_glob/keep.ts".to_string()));
        assert!(cp_auto
            .untracked_files
            .contains(&"packages/web/keep.gen.ts".to_string()));
        assert!(cp_auto
            .untracked_files
            .contains(&"packages/web/allowed.local".to_string()));
        assert!(cp_auto
            .untracked_files
            .contains(&"literal_a.tmp".to_string()));
        assert!(!cp_auto
            .untracked_files
            .contains(&"literal_{a,b}.tmp".to_string()));

        assert_git_fsck_clean(root);
    }

    #[test]
    fn packed_repo_merkle_undo_and_redo_preserve_untouched_mtimes_and_handle_modes_symlinks() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        init_git_repo(root);

        // Build a multi-directory repository
        for d in 0..12 {
            let dir = root.join(format!("crates/mod_{d:02}/src"));
            std::fs::create_dir_all(&dir).unwrap();
            for f in 0..10 {
                std::fs::write(
                    dir.join(format!("file_{f:02}.rs")),
                    format!("pub const VAL_{d}_{f}: usize = {};\n", d * 100 + f),
                )
                .unwrap();
            }
        }
        let exec_file = root.join("crates/mod_01/src/deploy.sh");
        std::fs::write(&exec_file, "#!/bin/sh\necho v1\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&exec_file, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::os::unix::fs::symlink("file_00.rs", root.join("crates/mod_02/src/sym_ref.rs"))
                .unwrap();
        }
        // Include a path that exercises file <-> directory transition across undo/redo
        std::fs::write(root.join("crates/mod_03/switch_node"), "initially a file\n").unwrap();

        Command::new("git")
            .args(["add", "-A"])
            .current_dir(root)
            .output()
            .unwrap();
        Command::new("git")
            .args(["commit", "-m", "multi-dir initial"])
            .current_dir(root)
            .output()
            .unwrap();

        let cp1 = create_auto_checkpoint(root, "hook", "clean packed baseline")
            .unwrap()
            .unwrap();

        // Pack all objects aggressively into `.pack` / `.idx` v2 (zero loose objects!)
        let gc = Command::new("git")
            .args(["gc", "--aggressive", "--prune=now"])
            .current_dir(root)
            .output()
            .unwrap();
        assert!(gc.status.success());

        // Record exact mtime & inode on untouched files across untouched & partially-touched dirs
        let untouched_other_dir = root.join("crates/mod_09/src/file_05.rs");
        let untouched_same_dir = root.join("crates/mod_00/src/file_07.rs");
        let stat_before_other = std::fs::symlink_metadata(&untouched_other_dir).unwrap();
        let stat_before_same = std::fs::symlink_metadata(&untouched_same_dir).unwrap();
        let mtime_other = stat_before_other.modified().unwrap();
        let mtime_same = stat_before_same.modified().unwrap();

        // Sleep briefly so any accidental file rewrite would visibly advance mtime
        std::thread::sleep(std::time::Duration::from_millis(25));

        // Modify 1 file, delete 1 file, add 1 file + nested dir, flip `+x` -> `-x`, change symlink,
        // and replace file `switch_node` with directory `switch_node/child.txt`!
        let edited_file = root.join("crates/mod_00/src/file_00.rs");
        let deleted_file = root.join("crates/mod_04/src/file_03.rs");
        let added_file = root.join("crates/new_pkg/added.rs");
        std::fs::write(&edited_file, "pub const EDITED: usize = 9999;\n").unwrap();
        std::fs::remove_file(&deleted_file).unwrap();
        std::fs::create_dir_all(added_file.parent().unwrap()).unwrap();
        std::fs::write(&added_file, "pub fn brand_new() {}\n").unwrap();
        std::fs::write(&exec_file, "#!/bin/sh\necho v2_non_exec\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&exec_file, std::fs::Permissions::from_mode(0o644)).unwrap();
            std::fs::remove_file(root.join("crates/mod_02/src/sym_ref.rs")).unwrap();
            std::os::unix::fs::symlink("file_09.rs", root.join("crates/mod_02/src/sym_ref.rs"))
                .unwrap();
        }
        std::fs::remove_file(root.join("crates/mod_03/switch_node")).unwrap();
        std::fs::create_dir_all(root.join("crates/mod_03/switch_node")).unwrap();
        std::fs::write(
            root.join("crates/mod_03/switch_node/child.txt"),
            "now inside dir\n",
        )
        .unwrap();

        // `undo` against packed `.pack` ODB!
        let undone = undo(root, None).unwrap();
        assert_eq!(undone.id, cp1.id);

        assert_eq!(
            std::fs::read_to_string(&edited_file).unwrap(),
            "pub const VAL_0_0: usize = 0;\n"
        );
        assert!(deleted_file.is_file(), "deleted file must be restored");
        assert!(!added_file.exists(), "added file must be removed");
        assert!(
            !root.join("crates/new_pkg").exists(),
            "newly-empty added directory must be pruned"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("crates/mod_03/switch_node")).unwrap(),
            "initially a file\n"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            use std::os::unix::fs::PermissionsExt;
            let exec_mode = std::fs::symlink_metadata(&exec_file)
                .unwrap()
                .permissions()
                .mode();
            assert_ne!(exec_mode & 0o111, 0, "+x permission must be restored");
            assert_eq!(
                std::fs::read_link(root.join("crates/mod_02/src/sym_ref.rs"))
                    .unwrap()
                    .to_string_lossy(),
                "file_00.rs"
            );

            // Untouched files MUST retain exact mtime AND exact inode!
            let post_undo_other = std::fs::symlink_metadata(&untouched_other_dir).unwrap();
            let post_undo_same = std::fs::symlink_metadata(&untouched_same_dir).unwrap();
            assert_eq!(post_undo_other.modified().unwrap(), mtime_other);
            assert_eq!(post_undo_same.modified().unwrap(), mtime_same);
            assert_eq!(post_undo_other.ino(), stat_before_other.ino());
            assert_eq!(post_undo_same.ino(), stat_before_same.ino());
        }
        #[cfg(not(unix))]
        {
            assert_eq!(
                std::fs::symlink_metadata(&untouched_other_dir)
                    .unwrap()
                    .modified()
                    .unwrap(),
                mtime_other
            );
            assert_eq!(
                std::fs::symlink_metadata(&untouched_same_dir)
                    .unwrap()
                    .modified()
                    .unwrap(),
                mtime_same
            );
        }

        // Pack AGAIN before `redo` so `redo` also reads packed deltas and preserves mtimes!
        let gc2 = Command::new("git")
            .args(["gc", "--aggressive", "--prune=now"])
            .current_dir(root)
            .output()
            .unwrap();
        assert!(gc2.status.success());
        std::thread::sleep(std::time::Duration::from_millis(25));

        redo(root).unwrap();

        assert_eq!(
            std::fs::read_to_string(&edited_file).unwrap(),
            "pub const EDITED: usize = 9999;\n"
        );
        assert!(!deleted_file.exists());
        assert_eq!(
            std::fs::read_to_string(&added_file).unwrap(),
            "pub fn brand_new() {}\n"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("crates/mod_03/switch_node/child.txt")).unwrap(),
            "now inside dir\n"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            use std::os::unix::fs::PermissionsExt;
            let exec_mode = std::fs::symlink_metadata(&exec_file)
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(exec_mode & 0o111, 0, "-x mode must be restored on redo");
            assert_eq!(
                std::fs::read_link(root.join("crates/mod_02/src/sym_ref.rs"))
                    .unwrap()
                    .to_string_lossy(),
                "file_09.rs"
            );

            let post_redo_other = std::fs::symlink_metadata(&untouched_other_dir).unwrap();
            let post_redo_same = std::fs::symlink_metadata(&untouched_same_dir).unwrap();
            assert_eq!(post_redo_other.modified().unwrap(), mtime_other);
            assert_eq!(post_redo_same.modified().unwrap(), mtime_same);
            assert_eq!(post_redo_other.ino(), stat_before_other.ino());
            assert_eq!(post_redo_same.ino(), stat_before_same.ino());
        }

        assert_git_fsck_clean(root);
    }

    #[test]
    fn linked_git_worktree_checkpoints_undo_and_redo_work_seamlessly_via_common_git_dir() {
        let main_tmp = TempDir::new().unwrap();
        let wt_parent = TempDir::new().unwrap();
        let main_root = main_tmp.path();
        let wt_root = wt_parent.path().join("linked-wt");

        init_git_repo(main_root);
        std::fs::create_dir_all(main_root.join("src")).unwrap();
        std::fs::write(main_root.join("src/lib.rs"), "pub fn v() -> i32 { 1 }\n").unwrap();
        Command::new("git")
            .args(["add", "-A"])
            .current_dir(main_root)
            .output()
            .unwrap();
        Command::new("git")
            .args(["commit", "-m", "init"])
            .current_dir(main_root)
            .output()
            .unwrap();

        let wt_add = Command::new("git")
            .args([
                "worktree",
                "add",
                "-b",
                "feature-branch",
                &wt_root.to_string_lossy(),
            ])
            .current_dir(main_root)
            .output()
            .unwrap();
        assert!(wt_add.status.success());

        // Zero-subprocess discovery from nested subdir inside linked worktree
        let (resolved_top, resolved_git_dir) =
            resolve_git_toplevel_and_gitdir(&wt_root.join("src")).unwrap();
        assert_eq!(
            std::fs::canonicalize(&resolved_top).unwrap(),
            std::fs::canonicalize(&wt_root).unwrap()
        );
        assert_ne!(
            std::fs::canonicalize(&resolved_git_dir).unwrap(),
            std::fs::canonicalize(main_root.join(".git")).unwrap(),
            "linked worktree must store timeline.json in per-worktree git_dir"
        );

        let wt_cp1 = create_auto_checkpoint(&wt_root, "hook", "wt-v1")
            .unwrap()
            .unwrap();
        assert!(
            resolved_git_dir.join("muninn/timeline.json").is_file(),
            "timeline.json must live under worktree git_dir"
        );
        assert!(
            !main_root.join(".git/muninn/timeline.json").exists(),
            "main repo timeline.json must stay isolated from linked worktree"
        );
        assert!(
            main_root
                .join(format!(".git/refs/muninn/checkpoints/{}", wt_cp1.seq))
                .is_file(),
            "checkpoint ref must be written under common_git_dir"
        );

        // Edit & add untracked file in linked worktree
        std::fs::write(wt_root.join("src/lib.rs"), "pub fn v() -> i32 { 42 }\n").unwrap();
        std::fs::write(
            wt_root.join("src/extra.rs"),
            "pub const EXTRA: bool = true;\n",
        )
        .unwrap();

        // Run `git gc --prune=now` from main worktree -> common_git_dir ref keeps wt_cp1 alive!
        let gc = Command::new("git")
            .args(["gc", "--prune=now"])
            .current_dir(main_root)
            .output()
            .unwrap();
        assert!(gc.status.success());

        undo(&wt_root, None).unwrap();
        assert_eq!(
            std::fs::read_to_string(wt_root.join("src/lib.rs")).unwrap(),
            "pub fn v() -> i32 { 1 }\n"
        );
        assert!(!wt_root.join("src/extra.rs").exists());

        redo(&wt_root).unwrap();
        assert_eq!(
            std::fs::read_to_string(wt_root.join("src/lib.rs")).unwrap(),
            "pub fn v() -> i32 { 42 }\n"
        );
        assert_eq!(
            std::fs::read_to_string(wt_root.join("src/extra.rs")).unwrap(),
            "pub const EXTRA: bool = true;\n"
        );

        assert_git_fsck_clean(&wt_root);
        assert_git_fsck_clean(main_root);
    }

    #[test]
    fn gitattributes_lf_fast_path_crlf_fallback_autocrlf_fallback_and_missing_tree_error() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        init_git_repo(root);

        // Mirror real-world `.gitattributes` (`* text=auto eol=lf` + `*.bat text eol=crlf`)
        std::fs::write(
            root.join(".gitattributes"),
            "* text=auto eol=lf\n*.bat text eol=crlf\n*.png binary\n",
        )
        .unwrap();
        std::fs::create_dir_all(root.join("a/x/y")).unwrap();
        std::fs::write(root.join(".gitignore"), "a/**/skip.txt\n").unwrap();
        std::fs::write(root.join("a/skip.txt"), "ignored zero intermediate dirs\n").unwrap();
        std::fs::write(root.join("a/x/y/skip.txt"), "ignored deep dirs\n").unwrap();
        std::fs::write(root.join("untouched.rs"), "pub const KEEP: u32 = 1;\n").unwrap();
        std::fs::write(root.join("edit.rs"), "pub const EDIT: u32 = 1;\n").unwrap();
        std::fs::write(
            root.join("logo.png"),
            [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n'],
        )
        .unwrap();

        Command::new("git")
            .args(["add", "-A"])
            .current_dir(root)
            .output()
            .unwrap();
        Command::new("git")
            .args(["commit", "-m", "attrs init"])
            .current_dir(root)
            .output()
            .unwrap();

        let cp1 = create_auto_checkpoint(root, "hook", "attrs-v1")
            .unwrap()
            .unwrap();
        assert_eq!(cp1.tree_oid, git_shadow_write_tree(root));
        assert!(!ls_tree_names(root, &cp1.tree_oid).contains(&"a/skip.txt".to_string()));
        assert!(!ls_tree_names(root, &cp1.tree_oid).contains(&"a/x/y/skip.txt".to_string()));

        // Untouched `.rs` file must keep exact mtime on pure-Rust fast path even with `* text=auto eol=lf`!
        let untouched_mtime = std::fs::symlink_metadata(root.join("untouched.rs"))
            .unwrap()
            .modified()
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(25));
        std::fs::write(root.join("edit.rs"), "pub const EDIT: u32 = 2;\n").unwrap();
        // Also modify binary `.png` containing `\r` bytes — `*.png binary` keeps pure-Rust fast path!
        std::fs::write(
            root.join("logo.png"),
            [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x00, 0xff],
        )
        .unwrap();

        let cp2 = create_auto_checkpoint(root, "hook", "attrs-v2")
            .unwrap()
            .unwrap();
        assert_eq!(cp2.tree_oid, git_shadow_write_tree(root));

        undo(root, Some(&cp1.id)).unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("edit.rs")).unwrap(),
            "pub const EDIT: u32 = 1;\n"
        );
        assert_eq!(
            std::fs::symlink_metadata(root.join("untouched.rs"))
                .unwrap()
                .modified()
                .unwrap(),
            untouched_mtime,
            "pure-Rust Merkle fast path must stay active under `* text=auto eol=lf`!"
        );

        // Now modify a `*.bat` (`eol=crlf`) file and switch `core.autocrlf = true` -> graceful Git fallback
        std::fs::write(root.join("build.bat"), "@echo off\r\necho hi\r\n").unwrap();
        Command::new("git")
            .args(["config", "core.autocrlf", "true"])
            .current_dir(root)
            .output()
            .unwrap();
        let cp3 = create_auto_checkpoint(root, "hook", "autocrlf-bat")
            .unwrap()
            .unwrap();
        assert!(ls_tree_names(root, &cp3.tree_oid).contains(&"build.bat".to_string()));
        std::fs::remove_file(root.join("build.bat")).unwrap();
        undo(root, Some(&cp3.id)).unwrap();
        assert!(root.join("build.bat").is_file());

        // Missing target tree OID must produce the exact error message contract
        let tl_path = root.join(".git/muninn/timeline.json");
        let raw_tl = std::fs::read_to_string(&tl_path).unwrap();
        let bogus_oid = "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef";
        std::fs::write(&tl_path, raw_tl.replace(&cp1.tree_oid, bogus_oid)).unwrap();
        let err = undo(root, Some(&cp1.id)).unwrap_err().to_string();
        assert!(
            err.contains(&format!(
                "Target snapshot tree {bogus_oid} not found in git object store"
            )),
            "unexpected missing-tree error: {err}"
        );
    }

    #[test]
    fn benchmark_3000_files_merkle_pruning_preserves_2998_untouched_mtimes() {
        use std::time::Instant;

        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        init_git_repo(root);

        // Populate 3,000 tracked files across 60 directories (50 files each)
        for d in 0..60 {
            let dir = root.join(format!("packages/pkg_{d:02}/src"));
            std::fs::create_dir_all(&dir).unwrap();
            for f in 0..50 {
                std::fs::write(
                    dir.join(format!("mod_{f:02}.ts")),
                    format!("export const K_{d}_{f} = {};\n", d * 50 + f),
                )
                .unwrap();
            }
        }
        Command::new("git")
            .args(["add", "-A"])
            .current_dir(root)
            .output()
            .unwrap();
        Command::new("git")
            .args(["commit", "-m", "3000 files"])
            .current_dir(root)
            .output()
            .unwrap();

        let cp_base = create_auto_checkpoint(root, "hook", "base-3000")
            .unwrap()
            .unwrap();
        assert_eq!(cp_base.tree_oid, git_shadow_write_tree(root));

        let sample_untouched = [
            root.join("packages/pkg_00/src/mod_49.ts"),
            root.join("packages/pkg_30/src/mod_25.ts"),
            root.join("packages/pkg_59/src/mod_00.ts"),
        ];
        let untouched_mtimes: Vec<_> = sample_untouched
            .iter()
            .map(|p| std::fs::symlink_metadata(p).unwrap().modified().unwrap())
            .collect();

        std::thread::sleep(std::time::Duration::from_millis(20));

        // Modify only 2 files out of 3,000
        let f1 = root.join("packages/pkg_00/src/mod_00.ts");
        let f2 = root.join("packages/pkg_42/src/mod_17.ts");
        std::fs::write(&f1, "export const K_0_0 = 'CHANGED_1';\n").unwrap();
        std::fs::write(&f2, "export const K_42_17 = 'CHANGED_2';\n").unwrap();

        let t0 = Instant::now();
        let st = list_checkpoints(root).unwrap();
        let list_us = t0.elapsed().as_micros();
        assert_eq!(st.checkpoints.len(), 1);

        let t1 = Instant::now();
        let cp2 = create_auto_checkpoint(root, "hook", "2-files-changed")
            .unwrap()
            .unwrap();
        let cp_us = t1.elapsed().as_micros();
        assert_eq!(cp2.tree_oid, git_shadow_write_tree(root));

        // Mutate those 2 files again before `undo` (so `undo` restores `cp2` and saves `redo`)
        std::fs::write(&f1, "export const K_0_0 = 'BROKEN_LIVE';\n").unwrap();
        std::fs::write(&f2, "export const K_42_17 = 'BROKEN_LIVE_2';\n").unwrap();

        let t2 = Instant::now();
        let restored = undo(root, None).unwrap();
        let undo_us = t2.elapsed().as_micros();
        assert_eq!(restored.id, cp2.id);
        assert_eq!(
            std::fs::read_to_string(&f1).unwrap(),
            "export const K_0_0 = 'CHANGED_1';\n"
        );

        let t3 = Instant::now();
        redo(root).unwrap();
        let redo_us = t3.elapsed().as_micros();
        assert_eq!(
            std::fs::read_to_string(&f1).unwrap(),
            "export const K_0_0 = 'BROKEN_LIVE';\n"
        );

        for (p, expected_mtime) in sample_untouched.iter().zip(untouched_mtimes.iter()) {
            assert_eq!(
                &std::fs::symlink_metadata(p).unwrap().modified().unwrap(),
                expected_mtime,
                "untouched file {} mtime must remain 100% intact across undo & redo!",
                p.display()
            );
        }

        eprintln!(
            "[3000-file bench] list_checkpoints={list_us} µs | create_auto_checkpoint={cp_us} µs | undo={undo_us} µs | redo={redo_us} µs"
        );
        assert_git_fsck_clean(root);
    }
}
