#![forbid(unsafe_code)]

use std::fs;
use std::path::Path;

use anyhow::Result;
use chrono::Utc;
use raven_protocol::{canon_path, ProofCapsule, ProofCapsuleSummary, RavenKernelMetrics};
use raven_sandbox::worktree_tx::list_txs;
use serde_json::{json, Value};

use crate::db::SpinalDb;

/// Build `<5ms` native JSON snapshot for Orca `local.muninn-panel` v8.0
/// (100% backwards-compatible with v7.3 `MuninnSnapshot`, enriched with `raven_kernel` live telemetry).
pub fn build_orca_panel_snapshot(
    db: &mut SpinalDb,
    raven_home: &Path,
    workspace_path: Option<&str>,
    daemon_online: bool,
) -> Result<Value> {
    let _ = db.sync_from_markdown_projects(raven_home);
    let stats = db.stats()?;
    let active_sandboxes = list_txs(raven_home).map(|v| v.len()).unwrap_or(0);

    let ws_canon = workspace_path
        .filter(|s| !s.trim().is_empty())
        .map(canon_path)
        .unwrap_or_default();

    let registry_path = raven_home.join(".config").join("projects.json");
    let registry_val: Value = fs::read_to_string(&registry_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| json!({ "projects": [] }));

    let projects_arr = registry_val
        .get("projects")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let mut matched_project: Option<String> = None;
    let mut rows = Vec::new();
    let mut active_projects = 0usize;
    let mut total_pending_owner = 0usize;

    for proj in projects_arr {
        if proj.get("retired").and_then(Value::as_bool).unwrap_or(false) {
            continue;
        }
        let Some(pdir) = proj.get("dir").and_then(Value::as_str) else {
            continue;
        };
        if pdir.is_empty() {
            continue;
        }
        let display = proj
            .get("display")
            .and_then(Value::as_str)
            .unwrap_or(pdir)
            .to_string();
        let paused = proj.get("paused").and_then(Value::as_bool).unwrap_or(false);
        let private = proj.get("private").and_then(Value::as_bool).unwrap_or(false);
        let ppath = proj
            .get("path")
            .and_then(Value::as_str)
            .or_else(|| {
                proj.get("paths")
                    .and_then(Value::as_array)
                    .and_then(|a| a.first())
                    .and_then(Value::as_str)
            })
            .unwrap_or("")
            .to_string();

        if !ws_canon.is_empty() && !ppath.is_empty() {
            let pc = canon_path(&ppath);
            if !pc.is_empty() && (ws_canon == pc || ws_canon.starts_with(&format!("{pc}/"))) {
                matched_project = Some(pdir.to_string());
            }
        }

        let mem_dir = raven_home.join("projects").join(pdir);
        let mem_md_path = mem_dir.join("MEMORY.md");
        let mem_raw = fs::read_to_string(&mem_md_path).unwrap_or_default();
        let (owner_items, todo_items, watch_items) = parse_memory_pending(&mem_raw);

        let lifecycle = if private {
            "private"
        } else if paused {
            "paused"
        } else {
            active_projects += 1;
            total_pending_owner += owner_items.len();
            "active"
        };

        rows.push(json!({
            "dir": pdir,
            "display": display,
            "lifecycle": lifecycle,
            "private": private,
            "paused": paused,
            "is_outer": proj.get("is_outer").and_then(Value::as_bool).unwrap_or(false),
            "is_global": pdir == "_global",
            "project_path": ppath,
            "lines": mem_raw.lines().count(),
            "chars": mem_raw.chars().count(),
            "max_lines": 200,
            "max_chars": 25000,
            "page_full": false,
            "stuck": false,
            "noshow_alert": false,
            "curator_status": "spinal_auto",
            "curator_reason": "0-token_native_metabolism",
            "unread_logs": 0,
            "modified_cards": 0,
            "hard_rules": stats.active_spinal_rules,
            "decisions": 0,
            "card_count": stats.active_cortical_cards,
            "module_count": 0,
            "pending_owner_count": owner_items.len(),
            "pending_todo_count": todo_items.len(),
            "pending_watch_count": watch_items.len(),
            "pending_owner": owner_items,
            "pending_todo": todo_items,
            "pending_watch": watch_items,
            "repeat_lessons": []
        }));
    }

    let recent_capsules = load_recent_capsules(raven_home, workspace_path);
    let kernel_metrics = RavenKernelMetrics {
        version: "3.0.0".to_string(),
        daemon_online,
        active_spinal_rules: stats.active_spinal_rules,
        retired_prompt_cards: stats.retired_prompt_cards,
        saved_prompt_tokens: stats.saved_prompt_tokens,
        total_spinal_hits: stats.total_spinal_hits,
        captured_human_overrides: stats.captured_human_overrides,
        active_sandboxes,
        recent_capsules,
    };

    Ok(json!({
        "ok": true,
        "updated_at": Utc::now().timestamp(),
        "workspace_path": workspace_path.unwrap_or(""),
        "matched_project": matched_project,
        "summary": {
            "active_projects": active_projects,
            "total_unread_logs": 0,
            "alerts": 0,
            "total_pending_owner": total_pending_owner,
            "total_repeat_lessons": 0
        },
        "projects": rows,
        "repeat_lessons": [],
        "raven_kernel": kernel_metrics
    }))
}

fn load_recent_capsules(raven_home: &Path, workspace_path: Option<&str>) -> Vec<ProofCapsuleSummary> {
    let mut dirs = vec![raven_home.join(".cache").join("capsules")];
    if let Some(ws) = workspace_path {
        if !ws.trim().is_empty() {
            dirs.push(Path::new(ws).join(".raven").join("reports"));
            dirs.push(Path::new(ws).join(".raven").join("capsules"));
        }
    }
    let mut list = Vec::new();
    for d in dirs {
        let Ok(rd) = fs::read_dir(&d) else {
            continue;
        };
        for entry in rd.flatten() {
            let p = entry.path();
            if p.extension().and_then(|s| s.to_str()) == Some("json") {
                if let Ok(raw) = fs::read_to_string(&p) {
                    if let Ok(cap) = serde_json::from_str::<ProofCapsule>(&raw) {
                        let passed = cap.checks_run.iter().all(|c| c.passed);
                        list.push(ProofCapsuleSummary {
                            capsule_id: cap.capsule_id,
                            created_at: cap.created_at,
                            repo_root: cap.repo_root,
                            touched_count: cap.touched_files.len(),
                            passed,
                            commit: cap.git_commit_after,
                            summary: cap.summary,
                        });
                    }
                }
            }
        }
    }
    list.sort_by_key(|c| -c.created_at);
    list.dedup_by(|a, b| a.capsule_id == b.capsule_id);
    list.truncate(6);
    list
}

fn parse_memory_pending(raw: &str) -> (Vec<Value>, Vec<Value>, Vec<Value>) {
    let mut owner = Vec::new();
    let mut todo = Vec::new();
    let mut watch = Vec::new();
    let mut cur_group = "";
    let mut in_pending = false;

    for line in raw.lines() {
        let t = line.trim();
        if t.starts_with("### ") {
            in_pending = t.contains("未了事项");
            cur_group = "";
            continue;
        }
        if !in_pending {
            continue;
        }
        if t.starts_with("## ") {
            break;
        }
        if let Some(h4) = t.strip_prefix("#### ") {
            cur_group = h4.trim();
            continue;
        }
        if let Some(item_txt) = t.strip_prefix("- [ ] ").or_else(|| t.strip_prefix("- ")) {
            let clean = item_txt.trim();
            if clean.is_empty() || clean == "（无）" || clean == "无" {
                continue;
            }
            let obj = json!({
                "group": cur_group,
                "raw": line,
                "text": clean,
                "refs": [],
                "continuation": []
            });
            if cur_group.contains("负责人") {
                owner.push(obj);
            } else if cur_group.contains("开工") {
                todo.push(obj);
            } else if cur_group.contains("数据") || cur_group.contains("复看") {
                watch.push(obj);
            }
        }
    }
    (owner, todo, watch)
}
