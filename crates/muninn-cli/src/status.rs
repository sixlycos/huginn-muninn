#![forbid(unsafe_code)]

use std::path::Path;

use chrono::Utc;
use muninn_recorder::git_store::discover_git_repo;
use muninn_recorder::signals::{
    collect_worktree_status, CochangeStatsStatus, WorktreeStatusReport,
};

pub fn build_worktree_status(target_path: &Path) -> WorktreeStatusReport {
    let now = Utc::now().timestamp();
    let version = env!("CARGO_PKG_VERSION");
    match discover_git_repo(target_path) {
        Some(repo) => {
            let mut report = collect_worktree_status(&repo, version, now);
            if let Some(hint) =
                crate::memory::auto::warning(&repo, &muninn_protocol::resolve_muninn_home())
            {
                let context = report.blackbox_preview.as_deref().unwrap_or_default();
                if context.chars().count() + hint.chars().count() + 2
                    <= muninn_recorder::signals::BLACKBOX_MAX_CHARS
                {
                    report.blackbox_preview = Some(if context.is_empty() {
                        hint
                    } else {
                        format!("{context}\n\n{hint}")
                    });
                }
            }
            let context = report.blackbox_preview.as_deref().unwrap_or_default();
            if let Some(hint) = crate::memory::pending(&repo, context) {
                report.blackbox_preview = Some(if context.is_empty() {
                    hint
                } else {
                    format!("{context}\n\n{hint}")
                });
            }
            report
        }
        None => WorktreeStatusReport {
            schema_version: 1,
            version: version.to_string(),
            updated_at: now,
            workspace_path: target_path.to_string_lossy().replace('\\', "/"),
            is_git_repo: false,
            branch: None,
            worktree_name: None,
            blackbox_preview: None,
            external_changes: Vec::new(),
            open_failures: Vec::new(),
            recent_denials: Vec::new(),
            cochange_stats: CochangeStatsStatus::default(),
            uncommitted_ai_writes: Vec::new(),
            sibling_worktrees: Vec::new(),
        },
    }
}

pub fn format_worktree_status_human(rep: &WorktreeStatusReport) -> String {
    let mut lines = Vec::new();
    let branch = rep.branch.as_deref().unwrap_or("-");
    let wt = rep.worktree_name.as_deref().unwrap_or("-");
    lines.push(format!(
        "muninn status v{} · {} (worktree `{wt}`, branch `{branch}`)",
        rep.version, rep.workspace_path
    ));
    if !rep.is_git_repo {
        lines.push("  Not inside a Git repository.".to_string());
        return lines.join("\n");
    }
    lines.push(format!(
        "  External changes: {} | Open failures: {} | Recent denials: {} | Sibling worktree edits: {} | Co-change pairs: {} (reminded {})",
        rep.external_changes.len(),
        rep.open_failures.len(),
        rep.recent_denials.len(),
        rep.sibling_worktrees.len(),
        rep.cochange_stats.tracked_pairs,
        rep.cochange_stats.reminded_count
    ));
    for ext in &rep.external_changes {
        lines.push(format!(
            "  • [External] `{}` {} ({}) — last AI: {}",
            ext.path,
            ext.ranges.join(", "),
            ext.snippet,
            ext.last_ai_harness
        ));
    }
    for fail in &rep.open_failures {
        lines.push(format!(
            "  • [Failure {}x] {}",
            fail.occurrences,
            fail.summary()
        ));
    }
    for sib in &rep.sibling_worktrees {
        lines.push(format!(
            "  • [Sibling {} / {}] `{}` ({})",
            sib.worktree_name, sib.branch, sib.path, sib.harness
        ));
    }
    if let Some(bb) = &rep.blackbox_preview {
        lines.push("  Blackbox preview:".to_string());
        for l in bb.lines() {
            lines.push(format!("    {l}"));
        }
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::process::Command;

    use chrono::Utc;
    use muninn_recorder::git_store::discover_git_repo;
    use muninn_recorder::ledger::{record_after_edit, record_before_edit, DeliveredLedger};
    use muninn_recorder::signals::{evaluate_pre_edit_guard, record_shell_failure};
    use tempfile::TempDir;

    use super::build_worktree_status;

    fn init_repo(dir: &Path) {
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
        fs::write(dir.join("README.md"), "init\n").unwrap();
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
    fn status_json_reports_real_worktree_signals_read_only_and_omits_fabricated_metrics() {
        let ws = TempDir::new().unwrap();
        init_repo(ws.path());

        // 1. Clean repo status
        let clean = build_worktree_status(ws.path());
        assert!(clean.is_git_repo);
        assert_eq!(clean.branch.as_deref(), Some("main"));
        assert!(clean.blackbox_preview.is_none());
        assert!(clean.external_changes.is_empty());
        assert!(clean.open_failures.is_empty());
        assert!(clean.recent_denials.is_empty());

        let clean_val = serde_json::to_value(&clean).unwrap();
        let obj = clean_val.as_object().unwrap();
        for forbidden in [
            "daemon_online",
            "saved_prompt_tokens",
            "retired_prompt_cards",
            "total_spinal_hits",
            "raven_kernel",
        ] {
            assert!(!obj.contains_key(forbidden), "must omit `{forbidden}`");
        }

        // 2. Seed real AI edit -> external edit -> deny once -> open shell failure
        let repo = discover_git_repo(ws.path()).unwrap();
        fs::create_dir_all(ws.path().join("src")).unwrap();
        let app = ws.path().join("src/app.ts");
        fs::write(&app, "export function run() { return 1; }\n").unwrap();
        record_before_edit(&repo, std::slice::from_ref(&app), "pre", "Edit").unwrap();
        fs::write(&app, "export function run() { return 2; }\n").unwrap();
        record_after_edit(&repo, std::slice::from_ref(&app), "claude", "sess-a").unwrap();

        // External edit
        fs::write(
            &app,
            "// external rule\nexport const MAX = 9;\nexport function run() { return 2; }\n",
        )
        .unwrap();

        // Trigger deny once for sess-b
        let _ = evaluate_pre_edit_guard(&repo, "sess-b", std::slice::from_ref(&app), true);

        // Record open failure
        let _ = record_shell_failure(
            &repo,
            "claude",
            "sess-a",
            "npm test",
            1,
            None,
            Utc::now().timestamp(),
        );

        let delivered_before = DeliveredLedger::load(&repo);
        let status = build_worktree_status(ws.path());
        let delivered_after = DeliveredLedger::load(&repo);
        assert_eq!(
            delivered_before.blackbox_sessions, delivered_after.blackbox_sessions,
            "`cm status --json` must be strictly read-only and never mark sessions as delivered"
        );

        assert_eq!(status.external_changes.len(), 1);
        assert_eq!(status.external_changes[0].path, "src/app.ts");
        assert_eq!(status.open_failures.len(), 1);
        assert_eq!(
            status.open_failures[0].kind,
            muninn_recorder::ledger::FailureKind::JavaScriptTest
        );
        assert!(status.open_failures[0].stderr_tail.is_empty());
        assert_eq!(status.recent_denials.len(), 1);
        assert_eq!(status.recent_denials[0].path, "src/app.ts");
        assert!(status
            .blackbox_preview
            .as_deref()
            .unwrap_or("")
            .contains("[Muninn Workspace State]"));
    }
}
