#![forbid(unsafe_code)]

pub mod checkpoints;
pub mod sandbox;

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::process::Command;
    use tempfile::TempDir;

    use crate::checkpoints::{create_auto_checkpoint, create_checkpoint, redo, undo};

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

        Command::new("git")
            .args(["init", "-b", "main"])
            .current_dir(root)
            .output()
            .unwrap();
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
        let timeline_json = std::fs::read_to_string(root.join(".git/cm/timeline.json")).unwrap();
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
}
