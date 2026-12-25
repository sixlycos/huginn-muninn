#![forbid(unsafe_code)]

use std::fs;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result};
use muninn_protocol::cortex::IntentKind;
use muninn_protocol::HarnessKind;
use muninn_recorder::git_store::{discover_git_repo, GitRepoPaths};
use serde_json::{json, Value};

use crate::hugin_jit::{compile_pipeline, execute_pipeline};

const AUTOPILOT_STAMP_FILE: &str = "autopilot-green.stamp";

fn autopilot_enabled() -> bool {
    if std::env::var("MUNINN_LEARN").is_ok_and(|v| v.eq_ignore_ascii_case("off") || v == "0") {
        return false;
    }
    if std::env::var("MUNINN_AUTOPILOT").is_ok_and(|v| v.eq_ignore_ascii_case("off") || v == "0") {
        return false;
    }
    true
}

/// Zero-Command Silent Autopilot Stop-Gate:
/// Triggered automatically when an AI coding agent (Claude Code, Codex, Antigravity) finishes a turn (`Stop`)
/// without requiring the human or AI to remember or invoke `h` or `muninn`!
///
/// Behavior:
/// - 0 dirty files or unchanged content hash since last green verification -> 0.1ms instant silent allow (`None`).
/// - Synthesizes and runs fast affected checks/guards (<= 8s cap, dangerous scripts strictly fenced).
/// - All checks pass -> stamps content hash & returns `None` (100% silent, 0 extra tokens!).
/// - Caught a real defect / draft leak / missing locale key -> returns harness-native block/feedback JSON
///   so the AI fixes its own omission before reporting "done" to the user!
pub fn evaluate_silent_stop_gate(
    cwd: &Path,
    muninn_home: &Path,
    harness: HarnessKind,
    payload: &Value,
) -> Option<Value> {
    if !autopilot_enabled() {
        return None;
    }
    // Prevent infinite stop-hook loops: honor standard `stop_hook_active` guard
    if payload
        .get("stop_hook_active")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return None;
    }

    let repo = discover_git_repo(cwd)?;
    let dirty_files = collect_dirty_rel_paths(&repo.repo_top);
    if dirty_files.is_empty() {
        return None;
    }

    // Require a real runnable project manifest so synthetic single-file replay snippets stay untouched
    if !has_runnable_project_manifest(&repo.repo_top) {
        return None;
    }

    let stamp = compute_dirty_content_stamp(&repo.repo_top, &dirty_files);
    let stamp_path = repo.git_dir.join("muninn").join(AUTOPILOT_STAMP_FILE);
    if fs::read_to_string(&stamp_path)
        .ok()
        .is_some_and(|saved| saved.trim() == stamp)
    {
        return None;
    }

    let mut spec = compile_pipeline(
        &repo.repo_top,
        muninn_home,
        None,
        IntentKind::Test,
        &dirty_files,
    );
    if spec.dag_layers.is_empty() {
        return None;
    }
    // Enforce tight interactive Stop-gate budget (<= 8s per stage) so it never hangs an IDE turn
    for layer in &mut spec.dag_layers {
        for st in layer {
            st.idle_timeout_ms = st.idle_timeout_ms.clamp(1_000, 8_000);
        }
    }

    let report = execute_pipeline(&repo.repo_top, muninn_home, None, &spec, None);
    if report.ok {
        let _ = write_stamp(&repo, &stamp);
        return None;
    }

    // Extract concise <= 360-char failure evidence so the agent fixes the exact omission immediately
    let excerpt = summarize_failure_excerpt(&report.output_log);
    let msg = format!(
        "[Muninn Silent Autopilot] 交付前自发终检发现未通过项（请先修复再结束本轮）：\n{excerpt}"
    );

    Some(format_stop_block_for_harness(harness, &msg))
}

fn format_stop_block_for_harness(harness: HarnessKind, reason: &str) -> Value {
    match harness {
        HarnessKind::Claude | HarnessKind::Codex => json!({
            "decision": "block",
            "reason": reason,
        }),
        HarnessKind::Antigravity => json!({
            "decision": "block",
            "reason": reason,
        }),
    }
}

fn summarize_failure_excerpt(raw: &str) -> String {
    let important: Vec<&str> = raw
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .filter(|l| {
            let low = l.to_ascii_lowercase();
            low.contains("fail")
                || low.contains("error")
                || low.contains("assert")
                || low.contains("leak-guard")
                || low.contains("verify-repo")
                || low.contains("not ok")
                || low.contains("missing")
        })
        .take(4)
        .collect();

    let joined = if important.is_empty() {
        raw.lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .take(3)
            .collect::<Vec<_>>()
            .join(" | ")
    } else {
        important.join("\n")
    };
    joined.chars().take(360).collect()
}

fn has_runnable_project_manifest(ws_root: &Path) -> bool {
    ws_root.join("package.json").is_file()
        || ws_root.join("Cargo.toml").is_file()
        || ws_root.join("pyproject.toml").is_file()
        || ws_root.join("pytest.ini").is_file()
        || ws_root.join("go.mod").is_file()
}

fn collect_dirty_rel_paths(ws_root: &Path) -> Vec<String> {
    let Ok(out) = Command::new("git")
        .args([
            "-C",
            &ws_root.to_string_lossy(),
            "status",
            "--porcelain",
            "-z",
            "-uall",
        ])
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let mut files = Vec::new();
    for row in out.stdout.split(|b| *b == 0) {
        if row.len() < 4 || row[..2].contains(&b'D') {
            continue;
        }
        let rel = String::from_utf8_lossy(&row[3..]).replace('\\', "/");
        if !rel.is_empty() && !rel.starts_with(".muninn/") && !rel.starts_with(".cm/") {
            files.push(rel);
        }
    }
    files.sort();
    files.dedup();
    files
}

fn compute_dirty_content_stamp(ws_root: &Path, dirty_files: &[String]) -> String {
    let mut hasher = blake3::Hasher::new();
    for rel in dirty_files {
        hasher.update(rel.as_bytes());
        hasher.update(&[0]);
        if let Ok(bytes) = fs::read(ws_root.join(rel)) {
            hasher.update(blake3::hash(&bytes).as_bytes());
        }
    }
    hasher.finalize().to_hex().to_string()
}

fn write_stamp(repo: &GitRepoPaths, stamp: &str) -> Result<()> {
    let dir = repo.git_dir.join("muninn");
    fs::create_dir_all(&dir)?;
    fs::write(dir.join(AUTOPILOT_STAMP_FILE), stamp)?;
    Ok(())
}

/// Optional Git `pre-commit` silent scaffold installer/runner (`muninn autopilot pre-commit`)
/// so even manual commits without an AI session get silent affected-cone protection.
pub fn install_git_precommit_scaffold(ws_root: &Path) -> Result<String> {
    let repo = discover_git_repo(ws_root).context("Not inside a Git repository")?;
    let hooks_dir = repo.git_dir.join("hooks");
    fs::create_dir_all(&hooks_dir)?;
    let hook_file = hooks_dir.join("pre-commit");
    let exe = std::env::current_exe()?;
    let script = format!(
        "#!/bin/sh\n# Managed by Muninn Silent Autopilot (set MUNINN_AUTOPILOT=off to bypass)\n[ \"${{MUNINN_AUTOPILOT:-1}}\" = \"off\" ] && exit 0\n'{}' h test --quiet-on-pass\n",
        exe.display()
    );
    fs::write(&hook_file, script)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(&hook_file)?.permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&hook_file, perms)?;
    }
    Ok(format!(
        "Installed silent Git pre-commit scaffold at {}",
        hook_file.display()
    ))
}
