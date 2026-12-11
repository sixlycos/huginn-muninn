#![forbid(unsafe_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use anyhow::Result;
use raven_protocol::{canon_path, CallerImpact, FileDeltaProof, SpinalHit};
use raven_spinal::ast_engine::{evaluate_spinal_rules, parse_and_mask, SourceLang};
use raven_spinal::db::SpinalDb;
use raven_spinal::implicit_collector::record_ai_edit;

use crate::symbol_graph::WorkspaceSymbolGraph;

#[derive(Debug, Clone, serde::Serialize)]
pub struct InlineGravityReport {
    pub rel_path: String,
    pub duration_ms: u64,
    pub syntax_ok: bool,
    pub syntax_error_line: Option<usize>,
    pub spinal_hits: Vec<SpinalHit>,
    pub caller_impacts: Vec<CallerImpact>,
    pub formatted_feedback: Option<String>,
}

pub fn find_workspace_root(file_or_cwd: &Path) -> PathBuf {
    let probe = if file_or_cwd.is_file() {
        file_or_cwd.parent().unwrap_or(file_or_cwd)
    } else {
        file_or_cwd
    };
    if let Ok(out) = Command::new("git")
        .args(["-C", &probe.to_string_lossy(), "rev-parse", "--show-toplevel"])
        .output()
    {
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !s.is_empty() {
                return PathBuf::from(s);
            }
        }
    }
    probe.to_path_buf()
}

pub fn to_rel_path(ws_root: &Path, target: &Path) -> String {
    let wc = canon_path(ws_root);
    let tc = canon_path(target);
    if let Some(stripped) = tc.strip_prefix(&format!("{wc}/")) {
        stripped.to_string()
    } else {
        target
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(&tc)
            .to_string()
    }
}

/// Core `<80ms` Edit-Verify Gravity executed inline on every AI file modification.
/// Returns `formatted_feedback = None` when 100% clean (Strict Silence = 0 wasted tokens!).
pub fn evaluate_edit_gravity(
    file_path: &Path,
    ws_root: &Path,
    session_id: &str,
    harness: &str,
    graph: &mut WorkspaceSymbolGraph,
    db: &SpinalDb,
    project_id: Option<&str>,
) -> Result<InlineGravityReport> {
    let t0 = Instant::now();
    let rel_path = to_rel_path(ws_root, file_path);

    if !file_path.is_file() || SourceLang::from_path(file_path) == SourceLang::Other {
        return Ok(InlineGravityReport {
            rel_path,
            duration_ms: t0.elapsed().as_millis() as u64,
            syntax_ok: true,
            syntax_error_line: None,
            spinal_hits: Vec::new(),
            caller_impacts: Vec::new(),
            formatted_feedback: None,
        });
    }

    let source = fs::read_to_string(file_path).unwrap_or_default();
    let ws_canon = canon_path(ws_root);
    let _ = record_ai_edit(db, &ws_canon, &rel_path, session_id, harness, &source);

    graph.ensure_indexed(ws_root);
    let analysis = parse_and_mask(file_path, &source);
    let rules = db.list_active_rules().unwrap_or_default();
    let spinal_hits = evaluate_spinal_rules(&rel_path, &source, &analysis, &rules, project_id);

    if !spinal_hits.is_empty() {
        let hit_ids: Vec<String> = spinal_hits.iter().map(|h| h.rule_id.clone()).collect();
        let _ = db.increment_rule_hits(&hit_ids);
    }

    let caller_impacts = graph.on_file_edited(&rel_path, &source);
    let duration_ms = t0.elapsed().as_millis() as u64;

    let mut lines = Vec::new();
    if !analysis.syntax_ok {
        lines.push(format!(
            "✗ Syntax error near L{} (tree-sitter parse incomplete)",
            analysis.syntax_error_line.unwrap_or(1)
        ));
    }
    for h in spinal_hits.iter().take(4) {
        lines.push(format!(
            "! Rule [{}] L{}: {}",
            h.rule_id, h.line, h.hint
        ));
    }
    if !caller_impacts.is_empty() {
        let first = &caller_impacts[0];
        let locs: Vec<String> = caller_impacts
            .iter()
            .take(4)
            .map(|c| format!("{}:{}", c.caller_file, c.line))
            .collect();
        lines.push(format!(
            "! Callers affected: {} -> check: {}",
            first.reason,
            locs.join(", ")
        ));
    }

    let formatted_feedback = if lines.is_empty() {
        None
    } else {
        Some(format!(
            "[Instant Check · {rel_path} ({duration_ms}ms)]\n{}",
            lines.join("\n")
        ))
    };

    Ok(InlineGravityReport {
        rel_path,
        duration_ms,
        syntax_ok: analysis.syntax_ok,
        syntax_error_line: analysis.syntax_error_line,
        spinal_hits,
        caller_impacts,
        formatted_feedback,
    })
}

pub fn check_files_batch(
    ws_root: &Path,
    files: &[PathBuf],
    db: &SpinalDb,
    project_id: Option<&str>,
) -> (Vec<FileDeltaProof>, Vec<SpinalHit>) {
    let rules = db.list_active_rules().unwrap_or_default();
    let mut proofs = Vec::new();
    let mut all_hits = Vec::new();

    for fp in files {
        if !fp.is_file() {
            continue;
        }
        let rel = to_rel_path(ws_root, fp);
        let Ok(bytes) = fs::read(fp) else {
            continue;
        };
        let hash = blake3::hash(&bytes).to_hex().to_string();
        if SourceLang::from_path(fp) == SourceLang::Other {
            proofs.push(FileDeltaProof {
                path: rel,
                blake3: hash,
                syntax_ok: true,
                spinal_hits: 0,
            });
            continue;
        }
        let src = String::from_utf8_lossy(&bytes);
        let analysis = parse_and_mask(fp, &src);
        let hits = evaluate_spinal_rules(&rel, &src, &analysis, &rules, project_id);
        proofs.push(FileDeltaProof {
            path: rel,
            blake3: hash,
            syntax_ok: analysis.syntax_ok,
            spinal_hits: hits.len(),
        });
        all_hits.extend(hits);
    }

    (proofs, all_hits)
}
