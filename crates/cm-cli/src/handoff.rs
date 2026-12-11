#![forbid(unsafe_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};
use chrono::Utc;
use cm_protocol::{resolve_user_home, DeliveryReport};
use cm_rules::candidates::list_pending_candidates;
use cm_rules::config::load_effective_rules;
use cm_timeline::checkpoints::resolve_git_toplevel_and_gitdir;
use cm_timeline::sandbox::list_sandboxes;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub fn current_git_branch(cwd: &Path) -> Option<String> {
    let out = Command::new("git")
        .args([
            "-C",
            &cwd.to_string_lossy(),
            "rev-parse",
            "--abbrev-ref",
            "HEAD",
        ])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let b = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!b.is_empty()).then_some(b)
}

fn handoff_file_path(cwd: &Path) -> Option<PathBuf> {
    let (_, git_dir) = resolve_git_toplevel_and_gitdir(cwd)?;
    Some(git_dir.join("cm").join("handoff.md"))
}

/// Write a `<20 lines` cross-ADE handoff note into `.git/cm/handoff.md`
/// (stored inside `.git/cm/` so it never pollutes `git status` or third-party commits).
pub fn write_handoff_note(cwd: &Path, note: &str) -> Result<PathBuf> {
    let (_, git_dir) =
        resolve_git_toplevel_and_gitdir(cwd).context("Not inside a Git repository")?;
    let branch = current_git_branch(cwd).unwrap_or_else(|| "HEAD".to_string());
    let cm_dir = git_dir.join("cm");
    fs::create_dir_all(&cm_dir)?;
    let p = cm_dir.join("handoff.md");

    let body: Vec<&str> = note
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty())
        .take(18)
        .collect();
    if body.is_empty() {
        bail!("Handoff note cannot be empty (use `cm handoff --clear` to clear).");
    }

    let doc = format!(
        "branch: {branch}\nupdated_at: {}\n---\n{}\n",
        Utc::now().to_rfc3339(),
        body.join("\n")
    );
    fs::write(&p, doc)?;
    Ok(p)
}

/// Read active handoff note ONLY if it matches the current Git branch (auto-invalidates on branch switch!).
pub fn read_active_handoff(cwd: &Path) -> Option<String> {
    let p = handoff_file_path(cwd)?;
    let raw = fs::read_to_string(&p).ok()?;
    let cur_branch = current_git_branch(cwd).unwrap_or_else(|| "HEAD".to_string());

    let (header, body) = raw.split_once("\n---\n")?;
    let recorded_branch = header
        .lines()
        .find_map(|l| l.strip_prefix("branch:"))
        .map(str::trim)?;

    if recorded_branch != cur_branch {
        return None;
    }
    let clean = body.trim().to_string();
    (!clean.is_empty()).then_some(clean)
}

pub fn clear_handoff(cwd: &Path) -> Result<bool> {
    let Some(p) = handoff_file_path(cwd) else {
        return Ok(false);
    };
    if p.is_file() {
        fs::remove_file(&p)?;
        return Ok(true);
    }
    Ok(false)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NoteEntry {
    pub id: String,
    pub title: String,
    pub body: String,
    pub workspace: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct NotesFile {
    #[serde(default)]
    notes: Vec<NoteEntry>,
}

pub fn add_note(cm_home: &Path, cwd: &Path, title: &str, body: &str) -> Result<NoteEntry> {
    fs::create_dir_all(cm_home)?;
    let np = cm_home.join("notes.toml");
    let mut nf: NotesFile = fs::read_to_string(&np)
        .ok()
        .and_then(|s| toml::from_str(&s).ok())
        .unwrap_or_default();

    let now = Utc::now().timestamp();
    let short = &blake3::hash(format!("{title}:{now}").as_bytes()).to_hex()[..8];
    let entry = NoteEntry {
        id: format!("note-{short}"),
        title: title.trim().to_string(),
        body: body.trim().to_string(),
        workspace: cwd.to_string_lossy().replace('\\', "/"),
        created_at: now,
    };
    nf.notes.push(entry.clone());
    fs::write(&np, toml::to_string_pretty(&nf)?)?;
    Ok(entry)
}

pub fn find_notes(cm_home: &Path, query: Option<&str>) -> Vec<NoteEntry> {
    let np = cm_home.join("notes.toml");
    let nf: NotesFile = fs::read_to_string(&np)
        .ok()
        .and_then(|s| toml::from_str(&s).ok())
        .unwrap_or_default();
    let q = query.unwrap_or("").trim().to_ascii_lowercase();
    nf.notes
        .into_iter()
        .filter(|n| {
            q.is_empty()
                || n.title.to_ascii_lowercase().contains(&q)
                || n.body.to_ascii_lowercase().contains(&q)
                || n.workspace.to_ascii_lowercase().contains(&q)
        })
        .collect()
}

/// Orca `local.muninn-panel` compatible JSON snapshot (`cm panel snapshot [--path <ws>]`).
pub fn build_panel_snapshot_json(cm_home: &Path, ws_path: &str) -> Value {
    let ws_dir = if ws_path.trim().is_empty() {
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
    } else {
        PathBuf::from(ws_path)
    };
    let rules = load_effective_rules(cm_home, Some(&ws_dir));
    let candidates = list_pending_candidates(cm_home, 1);
    let sandboxes = list_sandboxes(cm_home).unwrap_or_default();

    // Load recent delivery reports from `<ws>/.cm/reports/*.json` (and legacy `.raven/reports/*.json`)
    let mut recent_capsules = Vec::new();
    for dir_name in [".cm", ".raven"] {
        let rep_dir = ws_dir.join(dir_name).join("reports");
        if let Ok(rd) = fs::read_dir(&rep_dir) {
            for e in rd.flatten().take(8) {
                if let Ok(raw) = fs::read_to_string(e.path()) {
                    if let Ok(rep) = serde_json::from_str::<DeliveryReport>(&raw) {
                        recent_capsules.push(json!({
                            "capsule_id": rep.report_id,
                            "created_at": rep.created_at,
                            "repo_root": rep.repo_root,
                            "touched_count": rep.touched_files.len(),
                            "passed": rep.checks_passed,
                            "commit": rep.git_commit_after,
                            "summary": rep.check_summary,
                        }));
                    }
                }
            }
        }
    }

    // If user has existing local `~/.ai-hq/memory/.config/projects.json`, preserve project list for Orca panel
    let mut projects = Vec::new();
    let mut matched_project: Option<String> = None;
    let mem_projects_path = resolve_user_home()
        .join(".ai-hq")
        .join("memory")
        .join(".config")
        .join("projects.json");
    if let Ok(raw) = fs::read_to_string(&mem_projects_path) {
        if let Ok(val) = serde_json::from_str::<Value>(&raw) {
            if let Some(obj) = val.get("projects").and_then(Value::as_object) {
                let norm_ws = ws_path.replace('\\', "/").to_ascii_lowercase();
                for (slug, info) in obj {
                    let p_path = info
                        .get("path")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    if !norm_ws.is_empty()
                        && !p_path.is_empty()
                        && norm_ws.starts_with(&p_path.replace('\\', "/").to_ascii_lowercase())
                    {
                        matched_project = Some(slug.clone());
                    }
                    let lifecycle = info
                        .get("lifecycle")
                        .and_then(Value::as_str)
                        .unwrap_or("active");
                    projects.push(json!({
                        "dir": slug,
                        "display": info.get("display").and_then(Value::as_str).unwrap_or(slug),
                        "lifecycle": lifecycle,
                        "private": lifecycle == "private",
                        "paused": lifecycle == "paused",
                        "is_outer": false,
                        "is_global": slug == "_global",
                        "project_path": p_path,
                        "lines": 0,
                        "chars": 0,
                        "max_lines": 120,
                        "max_chars": 6000,
                        "page_full": false,
                        "stuck": false,
                        "noshow_alert": false,
                        "curator_status": "clean",
                        "curator_reason": "cm v3.1 zero-daemon active",
                        "unread_logs": 0,
                        "modified_cards": 0,
                        "hard_rules": rules.len(),
                        "decisions": 0,
                        "card_count": 0,
                        "module_count": 0,
                        "pending_owner_count": 0,
                        "pending_todo_count": 0,
                        "pending_watch_count": 0,
                        "pending_owner": [],
                        "pending_todo": [],
                        "pending_watch": [],
                        "repeat_lessons": []
                    }));
                }
            }
        }
    }

    let active_projects = projects
        .iter()
        .filter(|p| p.get("lifecycle").and_then(Value::as_str) == Some("active"))
        .count();

    json!({
        "ok": true,
        "updated_at": Utc::now().timestamp(),
        "workspace_path": ws_path,
        "matched_project": matched_project,
        "summary": {
            "active_projects": active_projects,
            "total_unread_logs": 0,
            "alerts": 0,
            "total_pending_owner": 0,
            "total_repeat_lessons": candidates.len()
        },
        "projects": projects,
        "repeat_lessons": [],
        "raven_kernel": {
            "version": env!("CARGO_PKG_VERSION"),
            "active_spinal_rules": rules.len(),
            "captured_human_overrides": candidates.len(),
            "active_sandboxes": sandboxes.len(),
            "recent_capsules": recent_capsules
        }
    })
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::build_panel_snapshot_json;

    #[test]
    fn panel_snapshot_omits_fabricated_metrics() {
        let cm_home = TempDir::new().unwrap();
        let ws = TempDir::new().unwrap();
        let snap = build_panel_snapshot_json(cm_home.path(), &ws.path().to_string_lossy());
        let kernel = snap["raven_kernel"]
            .as_object()
            .expect("raven_kernel must be an object");

        for forbidden in [
            "daemon_online",
            "saved_prompt_tokens",
            "retired_prompt_cards",
            "total_spinal_hits",
        ] {
            assert!(
                !kernel.contains_key(forbidden),
                "Fabricated metric `{forbidden}` must not exist in panel snapshot: {snap}"
            );
        }

        // Real computed fields remain present
        assert!(kernel.contains_key("version"));
        assert!(kernel.contains_key("active_spinal_rules"));
        assert!(kernel.contains_key("captured_human_overrides"));
        assert!(kernel.contains_key("active_sandboxes"));
        assert!(kernel.contains_key("recent_capsules"));
    }
}
