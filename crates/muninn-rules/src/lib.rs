#![forbid(unsafe_code)]

pub mod config;
pub mod contract;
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

    #[test]
    fn loads_legacy_cm_rules_without_auto_migrating_and_prefers_muninn_overrides() {
        let user_home = TempDir::new().unwrap();
        let legacy_home = user_home.path().join(".cm");
        let muninn_home = user_home.path().join(".muninn");
        std::fs::create_dir_all(&legacy_home).unwrap();
        std::fs::write(
            legacy_home.join("rules.toml"),
            r#"
[[rules]]
id = "legacy-global-rule"
languages = ["typescript"]
pattern = "legacyDanger($$$)"
message = "from legacy global ~/.cm"
"#,
        )
        .unwrap();

        let repo = TempDir::new().unwrap();
        std::fs::create_dir_all(repo.path().join(".cm")).unwrap();
        std::fs::write(
            repo.path().join(".cm/rules.toml"),
            r#"
[[rules]]
id = "project-shared-rule"
languages = ["typescript"]
pattern = "badCall($$$)"
message = "from legacy project .cm"
"#,
        )
        .unwrap();

        let rules1 = load_effective_rules(&muninn_home, Some(repo.path()));
        assert!(
            !muninn_home.exists(),
            "reading legacy ~/.cm/rules.toml must NOT auto-create or migrate ~/.muninn"
        );
        assert!(rules1.iter().any(|r| r.id == "legacy-global-rule"));
        assert_eq!(
            rules1
                .iter()
                .find(|r| r.id == "project-shared-rule")
                .map(|r| r.message.as_str()),
            Some("from legacy project .cm")
        );

        // New `.muninn/rules.toml` overrides legacy `.cm/rules.toml` for the same rule id
        std::fs::create_dir_all(repo.path().join(".muninn")).unwrap();
        std::fs::write(
            repo.path().join(".muninn/rules.toml"),
            r#"
[[rules]]
id = "project-shared-rule"
languages = ["typescript"]
pattern = "badCall($$$)"
message = "from new project .muninn"
"#,
        )
        .unwrap();
        let rules2 = load_effective_rules(&muninn_home, Some(repo.path()));
        assert_eq!(
            rules2
                .iter()
                .find(|r| r.id == "project-shared-rule")
                .map(|r| r.message.as_str()),
            Some("from new project .muninn")
        );
    }
}
