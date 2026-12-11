#![forbid(unsafe_code)]

pub mod checkpoints;
pub mod sandbox;

#[cfg(test)]
mod tests {
    use std::process::Command;
    use tempfile::TempDir;

    use crate::checkpoints::{create_checkpoint, redo, undo};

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
}
