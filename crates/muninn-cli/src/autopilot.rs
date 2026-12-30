#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

use anyhow::{bail, Context, Result};
use chrono::Utc;
use muninn_protocol::cortex::IntentKind;
use muninn_protocol::HarnessKind;
use muninn_recorder::git_store::{discover_git_repo, GitRepoPaths};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::hugin_jit::{compile_pipeline_with_mode, execute_pipeline, CompileMode};

const AUTOPILOT_STAMP_FILE: &str = "autopilot-green.stamp";
const AUTOPILOT_BLOCKED_FILE: &str = "autopilot-blocked.stamp";
const SESSION_WRITES_FILE: &str = "autopilot-session-writes.json";
const MUNINN_PRECOMMIT_MARKER: &str = "# Managed by Muninn Silent Autopilot";
static AUTOPILOT_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Default, Serialize, Deserialize)]
struct SessionWriteRegistry {
    /// session_id -> (updated_at_epoch_s, edited_rel_paths)
    sessions: BTreeMap<String, (i64, Vec<String>)>,
}

fn autopilot_mode() -> &'static str {
    if std::env::var("MUNINN_LEARN").is_ok_and(|v| v.eq_ignore_ascii_case("off") || v == "0") {
        return "off";
    }
    match std::env::var("MUNINN_AUTOPILOT").as_deref() {
        Ok(v) if v.eq_ignore_ascii_case("off") || v == "0" => "off",
        Ok(v) if v.eq_ignore_ascii_case("force") => "force",
        _ => "auto",
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutopilotStorage {
    /// Store session provenance & stamps inside `.git/muninn` (never touches global `MUNINN_HOME` on edits).
    RepoGitDir,
    /// Store session provenance & stamps inside `MUNINN_HOME/state/autopilot` (never touches `.git/muninn` in `codex-hook`).
    HomeState,
}

fn autopilot_state_dir(
    storage: AutopilotStorage,
    muninn_home: &Path,
    repo: &GitRepoPaths,
) -> PathBuf {
    match storage {
        AutopilotStorage::RepoGitDir => repo.git_dir.join("muninn"),
        AutopilotStorage::HomeState => {
            let key = muninn_protocol::canon_path(&repo.git_dir);
            let tag = &blake3::hash(key.as_bytes()).to_hex()[..24];
            muninn_home.join("state").join("autopilot").join(tag)
        }
    }
}

/// Resolve symlinks on existing ancestors (e.g. macOS `/var` vs `/private/var`) and lexically
/// collapse `.` / `..` components so relative subdirectory edits (`../locales/zh.json`) always
/// match `git status --porcelain` repo-relative paths.
fn canonical_repo_rel_path(repo_top: &Path, target: &Path) -> Option<String> {
    let canon_top = resolve_existing_ancestors(repo_top);
    let abs_target = if target.is_absolute() {
        target.to_path_buf()
    } else {
        canon_top.join(target)
    };
    let canon_target = resolve_existing_ancestors(&abs_target);
    let rel = canon_target.strip_prefix(&canon_top).ok()?;
    let norm = rel.to_string_lossy().replace('\\', "/");
    (!norm.is_empty()).then_some(norm)
}

fn resolve_existing_ancestors(p: &Path) -> PathBuf {
    let lex = lexical_clean(p);
    let mut cur = lex.as_path();
    let mut tail = Vec::new();
    while !cur.exists() {
        let Some(name) = cur.file_name() else {
            break;
        };
        tail.push(name.to_os_string());
        let Some(parent) = cur.parent() else {
            break;
        };
        cur = parent;
    }
    let mut base = cur.canonicalize().unwrap_or_else(|_| cur.to_path_buf());
    for part in tail.into_iter().rev() {
        base.push(part);
    }
    lexical_clean(&base)
}

fn lexical_clean(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in p.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                let _ = out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Record that `session_id` actually mutated `edited_paths` in this worktree.
/// Ensures pure read-only Q&A sessions, concurrent `research` subagents, and unedited repos
/// never run `Stop` subprocesses on pre-existing WIP files.
pub fn record_session_write_activity(
    repo: &GitRepoPaths,
    muninn_home: &Path,
    storage: AutopilotStorage,
    session_id: &str,
    edited_paths: &[PathBuf],
) {
    if autopilot_mode() == "off" || session_id.trim().is_empty() || edited_paths.is_empty() {
        return;
    }
    let rel_norms: Vec<String> = edited_paths
        .iter()
        .filter_map(|p| canonical_repo_rel_path(&repo.repo_top, p))
        .collect();
    if rel_norms.is_empty() {
        return;
    }

    let dir = autopilot_state_dir(storage, muninn_home, repo);
    let _ = fs::create_dir_all(&dir);
    let path = dir.join(SESSION_WRITES_FILE);
    let lock_path = path.with_extension("lock");
    let Ok(lock) = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path)
    else {
        return;
    };
    if lock.lock().is_err() {
        return;
    }

    let mut reg: SessionWriteRegistry = fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();

    let now = Utc::now().timestamp();
    // Prune stale sessions older than 12 hours
    reg.sessions.retain(|_, (ts, _)| now - *ts <= 43_200);

    let entry = reg
        .sessions
        .entry(session_id.to_string())
        .or_insert_with(|| (now, Vec::new()));
    entry.0 = now;
    for norm in rel_norms {
        if !entry.1.contains(&norm) {
            entry.1.push(norm);
        }
    }

    if let Ok(bytes) = serde_json::to_vec(&reg) {
        let seq = AUTOPILOT_TMP_SEQ.fetch_add(1, AtomicOrdering::Relaxed);
        let tmp = path.with_extension(format!("tmp.{}.{seq}", std::process::id()));
        if fs::write(&tmp, bytes).is_ok() && fs::rename(&tmp, &path).is_err() {
            let _ = fs::remove_file(&path);
            let _ = fs::rename(&tmp, &path);
        }
    }
}

fn is_primary_agent_turn(harness: HarnessKind, payload: &Value) -> bool {
    if !crate::hook::advice::main_agent(payload) {
        return false;
    }
    if harness == HarnessKind::Antigravity {
        // Skip Antigravity subagents (`rootConversationId != conversationId`), cancellations, and errors
        let conv = payload.get("conversationId").and_then(Value::as_str);
        let root_conv = payload.get("rootConversationId").and_then(Value::as_str);
        if let (Some(c), Some(rc)) = (conv, root_conv) {
            if !rc.is_empty() && rc != c {
                return false;
            }
        }
        if payload
            .get("continuationActive")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            return false;
        }
        if payload.get("fullyIdle").and_then(Value::as_bool) == Some(false) {
            return false;
        }
        if let Some(reason) = payload.get("terminationReason").and_then(Value::as_str) {
            if !reason.is_empty() && reason != "NO_TOOL_CALL" {
                return false;
            }
        }
    }
    true
}

fn extract_session_id(payload: &Value) -> Option<&str> {
    payload
        .get("session_id")
        .or_else(|| payload.get("conversationId"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn is_verifiable_code_or_locale_path(rel: &str) -> bool {
    let lower = rel.to_ascii_lowercase();
    if lower.starts_with("locales/") || lower.starts_with("messages/") || lower.starts_with("i18n/")
    {
        return true;
    }
    let Some(ext) = Path::new(&lower).extension().and_then(|e| e.to_str()) else {
        return false;
    };
    !matches!(
        ext,
        "md" | "txt"
            | "rst"
            | "png"
            | "jpg"
            | "jpeg"
            | "webp"
            | "gif"
            | "svg"
            | "ico"
            | "pdf"
            | "woff"
            | "woff2"
            | "ttf"
            | "mp4"
            | "mp3"
    )
}

pub fn evaluate_silent_stop_gate(
    cwd: &Path,
    muninn_home: &Path,
    storage: AutopilotStorage,
    harness: HarnessKind,
    payload: &Value,
) -> Option<Value> {
    let mode = autopilot_mode();
    if mode == "off" {
        return None;
    }
    if payload
        .get("stop_hook_active")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return None;
    }
    if !is_primary_agent_turn(harness, payload) {
        return None;
    }

    let repo = discover_git_repo(cwd)?;
    if !has_runnable_project_manifest(&repo.repo_top) {
        return None;
    }

    let state_dir = autopilot_state_dir(storage, muninn_home, &repo);
    let session_id = extract_session_id(payload).unwrap_or("default");

    // Fast O(1) read-only check BEFORE spawning `git status --porcelain`:
    // if this session never mutated any file in this worktree, return in < 0.02 ms!
    let session_edited_files: Option<Vec<String>> = if mode == "force" {
        None
    } else {
        let reg_path = state_dir.join(SESSION_WRITES_FILE);
        let reg: SessionWriteRegistry = fs::read(&reg_path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let (_, files) = reg.sessions.get(session_id)?;
        if files.is_empty() {
            return None;
        }
        Some(files.clone())
    };

    let all_dirty = crate::collect_git_dirty_files_including_deleted(&repo.repo_top);
    if all_dirty.is_empty() {
        return None;
    }

    let candidate_files: Vec<String> = match session_edited_files {
        None => all_dirty,
        Some(session_files) => all_dirty
            .into_iter()
            .filter(|f| session_files.contains(f))
            .collect(),
    };

    let verifiable_files: Vec<String> = candidate_files
        .into_iter()
        .filter(|f| is_verifiable_code_or_locale_path(f))
        .collect();
    if verifiable_files.is_empty() {
        return None;
    }

    let stamp = compute_dirty_content_stamp(&repo.repo_top, &verifiable_files);
    if fs::read_to_string(state_dir.join(AUTOPILOT_STAMP_FILE))
        .ok()
        .is_some_and(|saved| saved.trim() == stamp)
    {
        return None;
    }
    // Never block more than once on the exact same session + file content digest
    let block_key = format!("{session_id}:{stamp}");
    if fs::read_to_string(state_dir.join(AUTOPILOT_BLOCKED_FILE))
        .ok()
        .is_some_and(|saved| saved.trim() == block_key)
    {
        return None;
    }

    let mut spec = compile_pipeline_with_mode(
        &repo.repo_top,
        muninn_home,
        Some(&state_dir),
        IntentKind::Test,
        &verifiable_files,
        CompileMode::StopGate,
    );
    if spec.dag_layers.is_empty() {
        return None;
    }
    // Keep total Stop-gate execution strictly under Codex 5s / Antigravity 10s hook timeout
    for layer in &mut spec.dag_layers {
        for st in layer {
            st.idle_timeout_ms = st.idle_timeout_ms.clamp(1_000, 3_500);
        }
    }

    let report = execute_pipeline(&repo.repo_top, muninn_home, Some(&state_dir), &spec);
    if report.ok {
        let _ = write_marker(&state_dir, AUTOPILOT_STAMP_FILE, &stamp);
        return None;
    }
    // Fail-open on slow/timeout stages so we never falsely block on long compilation
    if report.any_timed_out {
        return None;
    }

    let _ = write_marker(&state_dir, AUTOPILOT_BLOCKED_FILE, &block_key);
    let excerpt = summarize_failure_excerpt(&report.output_log);
    let msg = format!(
        "[Muninn Silent Autopilot] 交付前自发终检发现未通过项（请先修复再结束本轮）：\n{excerpt}"
    );

    Some(format_stop_block_for_harness(harness, &msg))
}

fn format_stop_block_for_harness(harness: HarnessKind, reason: &str) -> Value {
    match harness {
        // Per official Antigravity hooks.md §6: `"decision": "continue"` blocks stop and re-enters loop
        HarnessKind::Antigravity => json!({
            "decision": "continue",
            "reason": reason,
        }),
        HarnessKind::Claude | HarnessKind::Codex => json!({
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

fn compute_dirty_content_stamp(ws_root: &Path, dirty_files: &[String]) -> String {
    let mut hasher = blake3::Hasher::new();
    for rel in dirty_files {
        hasher.update(rel.as_bytes());
        hasher.update(&[0]);
        if let Ok(bytes) = fs::read(ws_root.join(rel)) {
            hasher.update(blake3::hash(&bytes).as_bytes());
        } else {
            hasher.update(b"<deleted>");
        }
    }
    hasher.finalize().to_hex().to_string()
}

fn write_marker(state_dir: &Path, name: &str, content: &str) -> Result<()> {
    fs::create_dir_all(state_dir)?;
    fs::write(state_dir.join(name), content)?;
    Ok(())
}

/// Non-destructive Git `pre-commit` silent scaffold installer:
/// resolves real `core.hooksPath` / worktree `common_git_dir/hooks`, refuses to overwrite
/// existing custom/Husky hooks, and verifies only `--staged` files silently.
pub fn install_git_precommit_scaffold(ws_root: &Path) -> Result<String> {
    let repo = discover_git_repo(ws_root).context("Not inside a Git repository")?;
    let hooks_dir = Command::new("git")
        .args([
            "-C",
            &repo.repo_top.to_string_lossy(),
            "rev-parse",
            "--git-path",
            "hooks",
        ])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .map(|s| {
            let p = PathBuf::from(s);
            if p.is_absolute() {
                p
            } else {
                repo.repo_top.join(p)
            }
        })
        .unwrap_or_else(|| repo.common_git_dir.join("hooks"));
    fs::create_dir_all(&hooks_dir)?;
    let hook_file = hooks_dir.join("pre-commit");
    if let Ok(existing) = fs::read_to_string(&hook_file) {
        if !existing.contains(MUNINN_PRECOMMIT_MARKER) && !existing.trim().is_empty() {
            bail!(
                "Existing custom pre-commit hook detected at {}; refusing to overwrite.",
                hook_file.display()
            );
        }
    }
    let exe = std::env::current_exe()?;
    let exe_str = exe.to_string_lossy().replace('\'', "'\\''");
    let script = format!(
        "#!/bin/sh\n{MUNINN_PRECOMMIT_MARKER} (set MUNINN_AUTOPILOT=off to bypass)\ncase \"${{MUNINN_AUTOPILOT:-1}}:${{MUNINN_LEARN:-1}}\" in\n  off:*|OFF:*|0:*|*:off|*:OFF|*:0) exit 0 ;;\nesac\n'{exe_str}' h test --staged --quiet-on-pass\n"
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
