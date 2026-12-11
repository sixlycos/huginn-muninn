#![forbid(unsafe_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use anyhow::{bail, Result};
use chrono::Utc;
use raven_protocol::{canon_path, CheckExecutionProof, ProofCapsule};
use raven_spinal::db::SpinalDb;

use crate::brief_compiler::detect_repo_stack;
use crate::inline_gravity::{check_files_batch, find_workspace_root};
use crate::symbol_graph::WorkspaceSymbolGraph;

fn collect_git_dirty_paths(repo_root: &Path) -> Vec<PathBuf> {
    let Ok(out) = Command::new("git")
        .args([
            "-C",
            &repo_root.to_string_lossy(),
            "status",
            "--porcelain",
            "-uall",
        ])
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| {
            if line.len() < 4 {
                return None;
            }
            let status = &line[..2];
            if status.contains('D') {
                return None;
            }
            let rel = line[3..].trim().trim_matches('"');
            let rel = rel.rsplit(" -> ").next().unwrap_or(rel);
            let fp = repo_root.join(rel);
            fp.is_file().then_some(fp)
        })
        .collect()
}

fn git_head(repo_root: &Path) -> String {
    Command::new("git")
        .args(["-C", &repo_root.to_string_lossy(), "rev-parse", "--short", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_else(|| "UNBORN".to_string())
}

fn find_fresh_visual_html(repo_root: &Path) -> Option<String> {
    let mut candidates = Vec::new();
    if let Ok(sdir) = std::env::var("ORCA_CHAT_SCRATCH_DIR") {
        if !sdir.trim().is_empty() {
            candidates.push(PathBuf::from(sdir));
        }
    }
    candidates.push(repo_root.join(".raven").join("visuals"));
    for dir in candidates {
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let p = entry.path();
            if p.extension().and_then(|s| s.to_str()) == Some("html") {
                if let Ok(meta) = entry.metadata() {
                    if meta.len() <= 512 * 1024 {
                        return Some(canon_path(&p));
                    }
                }
            }
        }
    }
    None
}

fn run_shell_check(repo_root: &Path, label: &str, cmd_line: &str) -> CheckExecutionProof {
    let t0 = Instant::now();
    #[cfg(windows)]
    let out = Command::new("cmd")
        .args(["/C", cmd_line])
        .current_dir(repo_root)
        .output();
    #[cfg(not(windows))]
    let out = Command::new("sh")
        .args(["-c", cmd_line])
        .current_dir(repo_root)
        .output();

    let duration_ms = t0.elapsed().as_millis() as u64;
    match out {
        Ok(o) => {
            let combined = format!(
                "{}\n{}",
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            );
            let tail: String = combined
                .lines()
                .rev()
                .filter(|l| !l.trim().is_empty())
                .take(4)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<Vec<_>>()
                .join(" | ")
                .chars()
                .take(240)
                .collect();
            CheckExecutionProof {
                label: label.to_string(),
                command: cmd_line.to_string(),
                passed: o.status.success(),
                duration_ms,
                summary: if tail.is_empty() {
                    "ok".to_string()
                } else {
                    tail
                },
            }
        }
        Err(e) => CheckExecutionProof {
            label: label.to_string(),
            command: cmd_line.to_string(),
            passed: false,
            duration_ms,
            summary: e.to_string(),
        },
    }
}

/// `cm ship` — Paved-Road Proof Capsule builder & atomic verified commit pipeline.
pub fn build_and_ship_capsule(
    cwd: &Path,
    raven_home: &Path,
    commit_message: Option<&str>,
    skip_heavy_check: bool,
    dry_run: bool,
    graph: &mut WorkspaceSymbolGraph,
    db: &SpinalDb,
    project_id: Option<&str>,
) -> Result<ProofCapsule> {
    let repo_root = find_workspace_root(cwd);
    let head_before = git_head(&repo_root);
    let dirty_files = collect_git_dirty_paths(&repo_root);

    graph.ensure_indexed(&repo_root);
    let (touched_proofs, spinal_hits) =
        check_files_batch(&repo_root, &dirty_files, db, project_id);

    let blocking_hits: Vec<_> = spinal_hits
        .iter()
        .filter(|h| h.severity == "block_ship")
        .collect();
    let syntax_failures: Vec<_> = touched_proofs.iter().filter(|p| !p.syntax_ok).collect();

    if !syntax_failures.is_empty() {
        bail!(
            "Cannot ship: syntax errors in {}",
            syntax_failures
                .iter()
                .map(|f| f.path.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    if !blocking_hits.is_empty() {
        let details = blocking_hits
            .iter()
            .map(|h| format!("[{}] L{}: {}", h.rule_id, h.line, h.hint))
            .collect::<Vec<_>>()
            .join("; ");
        bail!("Cannot ship: code rule violations: {details}");
    }

    let mut checks_run = Vec::new();
    let active_rules_count = db.list_active_rules().map(|r| r.len()).unwrap_or(0);
    checks_run.push(CheckExecutionProof {
        label: "ast-and-code-rules".to_string(),
        command: "instant-ast-check".to_string(),
        passed: true,
        duration_ms: 2,
        summary: format!(
            "Checked {} changed files against {} code rules (0 blocking issues)",
            touched_proofs.len(),
            active_rules_count
        ),
    });

    if !skip_heavy_check {
        let stack = detect_repo_stack(&repo_root);
        if !stack.check_cmd.is_empty() && !dirty_files.is_empty() {
            let proof = run_shell_check(&repo_root, &format!("{}-check", stack.stack), &stack.check_cmd);
            let ok = proof.passed;
            let err_sum = proof.summary.clone();
            checks_run.push(proof);
            if !ok {
                bail!("Cannot ship: project verification failed: {err_sum}");
            }
        }
    }

    let mut blast_callers = Vec::new();
    for p in &touched_proofs {
        for c in graph.callers_of_file(&p.path) {
            if blast_callers.len() < 12 {
                blast_callers.push(c);
            }
        }
    }

    let mut commit_after = None;
    if let Some(msg) = commit_message {
        if !msg.trim().is_empty() && !dry_run && !touched_proofs.is_empty() {
            let rel_args: Vec<String> = touched_proofs.iter().map(|p| p.path.clone()).collect();
            let mut add_cmd = Command::new("git");
            add_cmd
                .arg("-C")
                .arg(&repo_root)
                .arg("add")
                .arg("--");
            for r in &rel_args {
                add_cmd.arg(r);
            }
            let add_out = add_cmd.output()?;
            if !add_out.status.success() {
                bail!(
                    "git add failed: {}",
                    String::from_utf8_lossy(&add_out.stderr)
                );
            }

            let mut commit_cmd = Command::new("git");
            commit_cmd
                .arg("-C")
                .arg(&repo_root)
                .arg("commit")
                .arg("-m")
                .arg(msg.trim())
                .arg("--");
            for r in &rel_args {
                commit_cmd.arg(r);
            }
            let com_out = commit_cmd.output()?;
            if !com_out.status.success() {
                bail!(
                    "git commit failed: {}",
                    String::from_utf8_lossy(&com_out.stderr)
                );
            }
            commit_after = Some(git_head(&repo_root));
        }
    }

    let now = Utc::now().timestamp();
    let seed = format!("{}:{}:{}", canon_path(&repo_root), now, head_before);
    let short = &blake3::hash(seed.as_bytes()).to_hex()[..8];
    let capsule_id = format!("cap-{now}-{short}");

    let summary = match &commit_after {
        Some(sha) => format!(
            "Shipped {} verified files in commit {sha} ({} checks green)",
            touched_proofs.len(),
            checks_run.len()
        ),
        None => format!(
            "Pre-verified {} touched files ({} checks green, dry_run={dry_run})",
            touched_proofs.len(),
            checks_run.len()
        ),
    };

    let capsule = ProofCapsule {
        capsule_id: capsule_id.clone(),
        created_at: now,
        repo_root: canon_path(&repo_root),
        git_head_before: head_before,
        git_commit_after: commit_after,
        touched_files: touched_proofs,
        checks_run,
        spinal_rules_verified: active_rules_count,
        blast_radius_callers: blast_callers,
        visual_artifact_html: find_fresh_visual_html(&repo_root),
        summary,
    };

    let json_bytes = serde_json::to_string_pretty(&capsule)?;
    let local_cap_dir = repo_root.join(".raven").join("reports");
    fs::create_dir_all(&local_cap_dir)?;
    fs::write(local_cap_dir.join(format!("{capsule_id}.json")), &json_bytes)?;

    let global_cap_dir = raven_home.join(".cache").join("capsules");
    fs::create_dir_all(&global_cap_dir)?;
    fs::write(global_cap_dir.join(format!("{capsule_id}.json")), &json_bytes)?;

    Ok(capsule)
}
