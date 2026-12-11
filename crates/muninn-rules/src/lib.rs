#![forbid(unsafe_code)]

pub mod config;
pub mod local_safety;
pub mod matcher;

#[cfg(test)]
mod tests {
    use std::path::Path;

    use muninn_protocol::{normalize, GateAction, HarnessKind};
    use serde_json::json;
    use tempfile::TempDir;

    use crate::config::load_effective_rules;
    use crate::local_safety::evaluate_local_safety;
    use crate::matcher::check_file;

    #[test]
    fn never_intercepts_git_push_or_remote_workflows() {
        for cmd in [
            "git push origin main",
            "git push --force-with-lease origin feat/x",
            "gh pr merge 42 --squash",
            "wrangler deploy",
            "ssh deploy@prod.example.com 'systemctl status app'",
            "Get-ChildItem | python -c 'print(1)'",
        ] {
            let payload = json!({
                "tool_name": "run_command",
                "tool_input": { "CommandLine": cmd }
            });
            let ev = normalize(HarnessKind::Claude, "PreToolUse", &payload);
            assert_eq!(
                evaluate_local_safety(&ev).action,
                GateAction::Allow,
                "Command MUST never be intercepted: {cmd}"
            );
        }
    }

    #[test]
    fn code_template_pattern_ignores_comments_and_catches_real_matches() {
        let cm_home = TempDir::new().unwrap();
        let repo = TempDir::new().unwrap();

        // Built-in `os.replace($SRC, $DST)` ignores comments, catches real SQLite replace
        let rules = load_effective_rules(cm_home.path(), Some(repo.path()));
        let comment_only = "# Never do os.replace('a.tmp', 'index.sqlite') on Windows\nx = 1\n";
        assert!(check_file(Path::new("db.py"), "db.py", comment_only, &rules).is_empty());

        let bad_sqlite = "import os\nos.replace('a.tmp', 'index.sqlite')\n";
        let diags = check_file(Path::new("db.py"), "db.py", bad_sqlite, &rules);
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].code, "win-sqlite-no-os-replace");
        assert_eq!(diags[0].line, 2);
    }
}
