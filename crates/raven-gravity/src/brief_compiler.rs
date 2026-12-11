#![forbid(unsafe_code)]

use std::path::Path;
use std::process::Command;
use std::time::Instant;

use anyhow::Result;
use raven_spinal::db::SpinalDb;
use serde_json::{json, Value};

use crate::inline_gravity::{find_workspace_root, to_rel_path};
use crate::symbol_graph::WorkspaceSymbolGraph;

#[derive(Debug, Clone, serde::Serialize)]
pub struct DetectedStack {
    pub stack: String,
    pub package_manager: String,
    pub check_cmd: String,
    pub test_cmd: String,
}

pub fn detect_repo_stack(root: &Path) -> DetectedStack {
    if root.join("Cargo.toml").exists() {
        return DetectedStack {
            stack: "rust".to_string(),
            package_manager: "cargo".to_string(),
            check_cmd: "cargo check --workspace".to_string(),
            test_cmd: "cargo test --workspace".to_string(),
        };
    }
    if root.join("package.json").exists() {
        let pm = if root.join("pnpm-lock.yaml").exists() {
            "pnpm"
        } else if root.join("bun.lock").exists() || root.join("bun.lockb").exists() {
            "bun"
        } else {
            "npm"
        };
        let stack = if root.join("next.config.ts").exists()
            || root.join("next.config.mjs").exists()
            || root.join("next.config.js").exists()
        {
            "nextjs"
        } else if root.join("wrangler.toml").exists() || root.join("wrangler.jsonc").exists() {
            "cloudflare-workers"
        } else {
            "typescript/node"
        };
        let check_cmd = if root.join("tsconfig.json").exists() {
            "npx tsc --noEmit".to_string()
        } else {
            format!("{pm} test")
        };
        return DetectedStack {
            stack: stack.to_string(),
            package_manager: pm.to_string(),
            check_cmd,
            test_cmd: format!("{pm} test"),
        };
    }
    if root.join("pyproject.toml").exists() || root.join("pytest.ini").exists() {
        return DetectedStack {
            stack: "python".to_string(),
            package_manager: "uv/python".to_string(),
            check_cmd: "python -m pytest -q".to_string(),
            test_cmd: "python -m pytest -q".to_string(),
        };
    }
    if root.join("go.mod").exists() {
        return DetectedStack {
            stack: "go".to_string(),
            package_manager: "go".to_string(),
            check_cmd: "go test ./...".to_string(),
            test_cmd: "go test ./...".to_string(),
        };
    }
    DetectedStack {
        stack: "generic".to_string(),
        package_manager: "native".to_string(),
        check_cmd: String::new(),
        test_cmd: String::new(),
    }
}

/// `cm brief [targets...]` — `<25ms` Context Compiler replacing 10 turns of blind grep/read.
pub fn compile_tactical_brief(
    cwd: &Path,
    targets: &[String],
    graph: &mut WorkspaceSymbolGraph,
    db: &SpinalDb,
    project_id: Option<&str>,
) -> Result<Value> {
    let t0 = Instant::now();
    let ws_root = find_workspace_root(cwd);
    let stack = detect_repo_stack(&ws_root);
    graph.ensure_indexed(&ws_root);

    let git_recent: Vec<String> = Command::new("git")
        .args(["-C", &ws_root.to_string_lossy(), "log", "-n", "4", "--oneline"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();

    let dirty_files: Vec<String> = Command::new("git")
        .args(["-C", &ws_root.to_string_lossy(), "status", "--short"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .take(12)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();

    let mut focus_topology = Vec::new();
    for raw_t in targets.iter().take(6) {
        let cand = ws_root.join(raw_t);
        if cand.is_file() {
            let rel = to_rel_path(&ws_root, &cand);
            let exports = graph.exports_by_file.get(&rel).cloned().unwrap_or_default();
            let callers = graph.callers_of_file(&rel);
            focus_topology.push(json!({
                "file": rel,
                "exports": exports.iter().take(12).map(|e| format!("{}:L{}", e.name, e.line)).collect::<Vec<_>>(),
                "downstream_callers": callers.iter().take(8).map(|c| format!("{}:L{} ({})", c.caller_file, c.line, c.symbol)).collect::<Vec<_>>(),
            }));
        } else if cand.is_dir() {
            let rel_pref = to_rel_path(&ws_root, &cand);
            let mut dir_files: Vec<(&String, usize)> = graph
                .exports_by_file
                .iter()
                .filter(|(k, _)| k.starts_with(&rel_pref))
                .map(|(k, v)| (k, v.len()))
                .collect();
            dir_files.sort_by(|a, b| b.1.cmp(&a.1));
            focus_topology.push(json!({
                "module_dir": rel_pref,
                "indexed_files": dir_files.len(),
                "top_export_files": dir_files.into_iter().take(8).map(|(f, n)| format!("{f} ({n} exports)")).collect::<Vec<_>>(),
            }));
        }
    }

    let query_str = if targets.is_empty() {
        ws_root
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("project")
            .to_string()
    } else {
        targets.join(" ")
    };
    let active_decisions = db
        .query_active_cortical(&query_str, project_id, 3)
        .unwrap_or_default()
        .into_iter()
        .map(|c| {
            let summary: String = c.body.lines().next().unwrap_or("").chars().take(120).collect();
            json!({
                "card_id": c.card_id,
                "title": c.title,
                "summary": summary
            })
        })
        .collect::<Vec<_>>();

    let spinal_stats = db.stats().ok();

    Ok(json!({
        "ok": true,
        "duration_ms": t0.elapsed().as_millis() as u64,
        "workspace": ws_root.to_string_lossy().replace('\\', "/"),
        "stack": stack,
        "indexed_source_files": graph.exports_by_file.len(),
        "dirty_files": dirty_files,
        "recent_commits": git_recent,
        "topology": focus_topology,
        "project_notes": active_decisions,
        "auto_rules": {
            "active_code_rules": spinal_stats.as_ref().map(|s| s.active_spinal_rules).unwrap_or(0),
            "notes_converted_to_rules": spinal_stats.as_ref().map(|s| s.retired_prompt_cards).unwrap_or(0),
            "saved_prompt_tokens": spinal_stats.as_ref().map(|s| s.saved_prompt_tokens).unwrap_or(0),
        }
    }))
}
