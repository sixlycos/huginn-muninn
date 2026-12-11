#![forbid(unsafe_code)]

pub mod candidates;
pub mod config;
pub mod local_safety;
pub mod matcher;

#[cfg(test)]
mod tests {
    use std::path::Path;

    use cm_protocol::{normalize, GateAction, HarnessKind};
    use serde_json::json;
    use tempfile::TempDir;

    use crate::candidates::{
        approve_candidate, list_pending_candidates, observe_human_edit_for_candidate,
        record_ai_file_snapshot,
    };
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
    fn code_template_pattern_ignores_comments_and_candidates_require_explicit_approval() {
        let cm_home = TempDir::new().unwrap();
        let repo = TempDir::new().unwrap();

        // 1. Built-in `os.replace($SRC, $DST)` ignores comments, catches real SQLite replace
        let rules = load_effective_rules(cm_home.path(), Some(repo.path()));
        let comment_only = "# Never do os.replace('a.tmp', 'index.sqlite') on Windows\nx = 1\n";
        assert!(check_file(Path::new("db.py"), "db.py", comment_only, &rules).is_empty());

        let bad_sqlite = "import os\nos.replace('a.tmp', 'index.sqlite')\n";
        let diags = check_file(Path::new("db.py"), "db.py", bad_sqlite, &rules);
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].code, "win-sqlite-no-os-replace");
        assert_eq!(diags[0].line, 2);

        // 2. Human overrides AI code twice -> lands ONLY in pending candidates (does NOT auto-block!)
        let ai_code = "export function f(x: string) {\n  return legacyApi.parseUnsafe(x);\n}\n";
        let hu_code = "export function f(x: string) {\n  return modernApi.parseSafe(x);\n}\n";

        record_ai_file_snapshot(cm_home.path(), "/workspace/app/a.ts", ai_code).unwrap();
        let c1 = observe_human_edit_for_candidate(
            cm_home.path(),
            Path::new("a.ts"),
            "/workspace/app/a.ts",
            hu_code,
            0,
        )
        .unwrap()
        .unwrap();

        record_ai_file_snapshot(cm_home.path(), "/workspace/app/b.ts", ai_code).unwrap();
        let c2 = observe_human_edit_for_candidate(
            cm_home.path(),
            Path::new("b.ts"),
            "/workspace/app/b.ts",
            hu_code,
            0,
        )
        .unwrap()
        .unwrap();
        assert_eq!(c1, c2);

        // Before approval: active rules STILL produce 0 warnings on `legacyApi.parseUnsafe`!
        let rules_before = load_effective_rules(cm_home.path(), Some(repo.path()));
        assert!(check_file(Path::new("c.ts"), "c.ts", ai_code, &rules_before).is_empty());

        // Candidate is listed in pending pool
        let pending = list_pending_candidates(cm_home.path(), 2);
        assert_eq!(pending.len(), 1);

        // User explicitly approves candidate into project `.cm/rules.toml` -> now active!
        let approved = approve_candidate(cm_home.path(), Some(repo.path()), &c1, true).unwrap();
        assert!(repo.path().join(".cm/rules.toml").is_file());

        let rules_after = load_effective_rules(cm_home.path(), Some(repo.path()));
        let diags_after = check_file(Path::new("c.ts"), "c.ts", ai_code, &rules_after);
        assert_eq!(diags_after.len(), 1);
        assert_eq!(diags_after[0].code, approved.id);
    }
}
