#![forbid(unsafe_code)]

use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{bail, Context, Result};
use chrono::Utc;
use muninn_protocol::CheckpointEntry;
use serde::{Deserialize, Serialize};

const MAX_CHECKPOINTS: usize = 50;
pub const AUTO_CHECKPOINT_MAX_UNTRACKED_BYTES: u64 = 1_048_576; // 1 MiB

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TimelineState {
    pub next_seq: u64,
    pub checkpoints: Vec<CheckpointEntry>,
    pub redo_stack: Vec<CheckpointEntry>,
}

pub fn resolve_git_toplevel_and_gitdir(cwd: &Path) -> Option<(PathBuf, PathBuf)> {
    let out = Command::new("git")
        .args([
            "-C",
            &cwd.to_string_lossy(),
            "rev-parse",
            "--show-toplevel",
            "--absolute-git-dir",
        ])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut lines = text.lines();
    let top = PathBuf::from(lines.next()?.trim());
    let gdir = PathBuf::from(lines.next()?.trim());
    Some((top, gdir))
}

fn timeline_file(git_dir: &Path) -> PathBuf {
    git_dir.join("muninn").join("timeline.json")
}

fn legacy_timeline_file(git_dir: &Path) -> PathBuf {
    git_dir.join("cm").join("timeline.json")
}

fn load_state(git_dir: &Path) -> TimelineState {
    let primary = timeline_file(git_dir);
    let path = if primary.is_file() {
        primary
    } else {
        legacy_timeline_file(git_dir)
    };
    fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_state(git_dir: &Path, state: &TimelineState) -> Result<()> {
    let state_dir = git_dir.join("muninn");
    fs::create_dir_all(&state_dir)?;
    fs::write(timeline_file(git_dir), serde_json::to_string_pretty(state)?)?;
    Ok(())
}

struct CaptureResult {
    tree_oid: String,
    changed: Vec<String>,
    untracked: Vec<String>,
    skipped_large_untracked: Vec<String>,
}

fn parse_porcelain_z_status(raw: &[u8]) -> (Vec<String>, Vec<String>) {
    let mut changed = Vec::new();
    let mut untracked = Vec::new();
    let mut parts = raw.split(|&b| b == 0);
    while let Some(entry) = parts.next() {
        if entry.len() < 4 {
            continue;
        }
        let x = entry[0] as char;
        let y = entry[1] as char;
        let rel = String::from_utf8_lossy(&entry[3..]).to_string();
        if matches!(x, 'R' | 'C') || matches!(y, 'R' | 'C') {
            // `-z` outputs a second NUL-terminated original path for renames/copies.
            let _ = parts.next();
        }
        if x == '?' && y == '?' {
            untracked.push(rel);
        } else {
            changed.push(rel);
        }
    }
    (changed, untracked)
}

fn parse_nul_paths(raw: &[u8]) -> HashSet<String> {
    raw.split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).to_string())
        .collect()
}

fn capture_working_tree_commit(
    repo_top: &Path,
    git_dir: &Path,
    seq: u64,
    label: &str,
    max_untracked_bytes: Option<u64>,
) -> Result<CaptureResult> {
    let state_dir = git_dir.join("muninn");
    fs::create_dir_all(&state_dir)?;
    let temp_index = state_dir.join("temp.index");
    let real_index = git_dir.join("index");
    if real_index.is_file() {
        let _ = fs::copy(&real_index, &temp_index);
    } else if temp_index.is_file() {
        let _ = fs::remove_file(&temp_index);
    }

    // Collect human-readable summary of dirty & untracked files (NUL-delimited for raw UTF-8 paths)
    let status_out = Command::new("git")
        .args([
            "-C",
            &repo_top.to_string_lossy(),
            "status",
            "--porcelain",
            "-z",
            "-uall",
        ])
        .output()?;
    let (changed, all_untracked) = parse_porcelain_z_status(&status_out.stdout);

    let (staged_untracked, skipped_large_untracked) = if let Some(limit) = max_untracked_bytes {
        let mut small = Vec::new();
        let mut skipped = Vec::new();
        for rel in all_untracked {
            let full = repo_top.join(&rel);
            let is_large = fs::metadata(&full)
                .map(|m| m.is_file() && m.len() > limit)
                .unwrap_or(false);
            if is_large {
                skipped.push(rel);
            } else {
                small.push(rel);
            }
        }
        (small, skipped)
    } else {
        (all_untracked, Vec::new())
    };

    // Stage into isolated `temp.index` (respects .gitignore, never touches user's real index!)
    if max_untracked_bytes.is_some() {
        // 1. Stage all tracked file modifications/deletions regardless of file size
        let upd_out = Command::new("git")
            .args([
                "-C",
                &repo_top.to_string_lossy(),
                "-c",
                "core.autocrlf=false",
                "-c",
                "core.safecrlf=false",
                "add",
                "-u",
            ])
            .env("GIT_INDEX_FILE", &temp_index)
            .output()
            .context("git add -u into shadow index failed")?;
        if !upd_out.status.success() {
            bail!(
                "git shadow index update failed: {}",
                String::from_utf8_lossy(&upd_out.stderr)
            );
        }

        // 2. Stage only untracked files <= size limit via `--pathspec-from-file=- --pathspec-file-nul`
        if !staged_untracked.is_empty() {
            let mut child = Command::new("git")
                .args([
                    "-C",
                    &repo_top.to_string_lossy(),
                    "-c",
                    "core.autocrlf=false",
                    "-c",
                    "core.safecrlf=false",
                    "add",
                    "--pathspec-from-file=-",
                    "--pathspec-file-nul",
                ])
                .env("GIT_INDEX_FILE", &temp_index)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .context("spawning git add --pathspec-from-file failed")?;
            if let Some(mut stdin) = child.stdin.take() {
                for rel in &staged_untracked {
                    stdin.write_all(rel.as_bytes())?;
                    stdin.write_all(&[0])?;
                }
            }
            let add_out = child.wait_with_output()?;
            if !add_out.status.success() {
                bail!(
                    "git shadow index untracked stage failed: {}",
                    String::from_utf8_lossy(&add_out.stderr)
                );
            }
        }
    } else {
        let add_out = Command::new("git")
            .args([
                "-C",
                &repo_top.to_string_lossy(),
                "-c",
                "core.autocrlf=false",
                "-c",
                "core.safecrlf=false",
                "add",
                "-A",
            ])
            .env("GIT_INDEX_FILE", &temp_index)
            .output()
            .context("git add -A into shadow index failed")?;
        if !add_out.status.success() {
            bail!(
                "git shadow index stage failed: {}",
                String::from_utf8_lossy(&add_out.stderr)
            );
        }
    }

    let tree_out = Command::new("git")
        .args(["-C", &repo_top.to_string_lossy(), "write-tree"])
        .env("GIT_INDEX_FILE", &temp_index)
        .output()
        .context("git write-tree failed")?;
    if !tree_out.status.success() {
        bail!(
            "git write-tree failed: {}",
            String::from_utf8_lossy(&tree_out.stderr)
        );
    }
    let tree_oid = String::from_utf8_lossy(&tree_out.stdout).trim().to_string();

    // Wrap tree in a parentless commit under `refs/muninn/checkpoints/<seq>` so `git fsck` is 100% happy,
    // `git gc` preserves blobs, and `git log` / `git branch` remain completely untouched!
    let commit_out = Command::new("git")
        .args([
            "-C",
            &repo_top.to_string_lossy(),
            "commit-tree",
            &tree_oid,
            "-m",
            &format!("muninn-checkpoint-{seq}: {label}"),
        ])
        .env("GIT_AUTHOR_NAME", "muninn-timeline")
        .env("GIT_AUTHOR_EMAIL", "muninn@localhost")
        .env("GIT_COMMITTER_NAME", "muninn-timeline")
        .env("GIT_COMMITTER_EMAIL", "muninn@localhost")
        .output()?;
    if commit_out.status.success() {
        let commit_oid = String::from_utf8_lossy(&commit_out.stdout)
            .trim()
            .to_string();
        let _ = Command::new("git")
            .args([
                "-C",
                &repo_top.to_string_lossy(),
                "update-ref",
                &format!("refs/muninn/checkpoints/{seq}"),
                &commit_oid,
            ])
            .output();
    }

    Ok(CaptureResult {
        tree_oid,
        changed,
        untracked: staged_untracked,
        skipped_large_untracked,
    })
}

fn create_checkpoint_internal(
    cwd: &Path,
    source: &str,
    label: &str,
    max_untracked_bytes: Option<u64>,
) -> Result<Option<CheckpointEntry>> {
    let Some((repo_top, git_dir)) = resolve_git_toplevel_and_gitdir(cwd) else {
        return Ok(None);
    };
    let mut state = load_state(&git_dir);
    state.next_seq += 1;
    let seq = state.next_seq;

    let captured =
        capture_working_tree_commit(&repo_top, &git_dir, seq, label, max_untracked_bytes)?;

    if let Some(last) = state.checkpoints.last() {
        if last.tree_oid == captured.tree_oid
            && last.skipped_large_untracked == captured.skipped_large_untracked
        {
            return Ok(Some(last.clone()));
        }
    }

    let entry = CheckpointEntry {
        id: format!("cp-{seq}"),
        seq,
        tree_oid: captured.tree_oid,
        created_at: Utc::now().timestamp(),
        source: source.to_string(),
        label: label.to_string(),
        changed_files: captured.changed,
        untracked_files: captured.untracked,
        skipped_large_untracked: captured.skipped_large_untracked,
    };
    state.checkpoints.push(entry.clone());
    // Any new forward checkpoint clears stale redo history
    state.redo_stack.clear();

    if state.checkpoints.len() > MAX_CHECKPOINTS {
        let drain_count = state.checkpoints.len() - MAX_CHECKPOINTS;
        for old in state.checkpoints.drain(..drain_count) {
            for prefix in ["refs/muninn/checkpoints", "refs/cm/checkpoints"] {
                let _ = Command::new("git")
                    .args([
                        "-C",
                        &repo_top.to_string_lossy(),
                        "update-ref",
                        "-d",
                        &format!("{prefix}/{}", old.seq),
                    ])
                    .output();
            }
        }
    }

    save_state(&git_dir, &state)?;
    Ok(Some(entry))
}

/// Create an explicit shadow-index working-tree snapshot (captures all non-ignored files).
pub fn create_checkpoint(cwd: &Path, source: &str, label: &str) -> Result<Option<CheckpointEntry>> {
    create_checkpoint_internal(cwd, source, label, None)
}

/// Create an automatic pre-edit hook snapshot. Skips untracked files larger than 1 MB so
/// unignored dumps/archives/secrets do not bloat `.git/objects`, while keeping tracked files intact.
pub fn create_auto_checkpoint(
    cwd: &Path,
    source: &str,
    label: &str,
) -> Result<Option<CheckpointEntry>> {
    create_checkpoint_internal(
        cwd,
        source,
        label,
        Some(AUTO_CHECKPOINT_MAX_UNTRACKED_BYTES),
    )
}

pub fn list_checkpoints(cwd: &Path) -> Result<TimelineState> {
    let (_, git_dir) =
        resolve_git_toplevel_and_gitdir(cwd).context("Not inside a Git repository")?;
    Ok(load_state(&git_dir))
}

fn restore_working_tree_to_oid(
    repo_top: &Path,
    git_dir: &Path,
    tree_oid: &str,
    preserve_untracked: &HashSet<String>,
) -> Result<()> {
    // 1. List all non-ignored files currently in working tree
    let cur_ls = Command::new("git")
        .args([
            "-C",
            &repo_top.to_string_lossy(),
            "ls-files",
            "-z",
            "-co",
            "--exclude-standard",
        ])
        .output()?;
    let current_files = parse_nul_paths(&cur_ls.stdout);

    // 2. List all files inside target `tree_oid`
    let tgt_ls = Command::new("git")
        .args([
            "-C",
            &repo_top.to_string_lossy(),
            "ls-tree",
            "-z",
            "-r",
            "--name-only",
            tree_oid,
        ])
        .output()?;
    if !tgt_ls.status.success() {
        bail!(
            "Target snapshot tree {} not found in git object store",
            tree_oid
        );
    }
    let target_files = parse_nul_paths(&tgt_ls.stdout);

    // 3. Checkout target tree files into working directory via temporary index (leaves user's real staging index clean!)
    let state_dir = git_dir.join("muninn");
    let _ = fs::create_dir_all(&state_dir);
    let temp_restore_idx = state_dir.join("restore.index");
    let _ = fs::remove_file(&temp_restore_idx);

    let read_out = Command::new("git")
        .args(["-C", &repo_top.to_string_lossy(), "read-tree", tree_oid])
        .env("GIT_INDEX_FILE", &temp_restore_idx)
        .output()?;
    if !read_out.status.success() {
        bail!(
            "git read-tree failed: {}",
            String::from_utf8_lossy(&read_out.stderr)
        );
    }

    let co_out = Command::new("git")
        .args([
            "-C",
            &repo_top.to_string_lossy(),
            "-c",
            "core.autocrlf=false",
            "checkout-index",
            "-a",
            "-f",
        ])
        .env("GIT_INDEX_FILE", &temp_restore_idx)
        .output()?;
    if !co_out.status.success() {
        bail!(
            "git checkout-index failed: {}",
            String::from_utf8_lossy(&co_out.stderr)
        );
    }
    let _ = fs::remove_file(&temp_restore_idx);

    // 4. Remove files that were created AFTER the target snapshot, EXCEPT skipped large untracked files
    for extra in current_files.difference(&target_files) {
        if preserve_untracked.contains(extra) {
            continue;
        }
        let p = repo_top.join(extra);
        if p.is_file() {
            let _ = fs::remove_file(&p);
        }
    }

    Ok(())
}

/// Revert working directory to a previous checkpoint while automatically saving current live edits onto `redo_stack`!
pub fn undo(cwd: &Path, target_id_or_steps: Option<&str>) -> Result<CheckpointEntry> {
    let (repo_top, git_dir) =
        resolve_git_toplevel_and_gitdir(cwd).context("Not inside a Git repository")?;
    let mut state = load_state(&git_dir);
    if state.checkpoints.is_empty() {
        bail!("No checkpoints recorded yet in this repository.");
    }

    // Decide whether the pre-undo redo snapshot should apply the >1 MB untracked filter:
    // keep manual `cli` checkpoints full-tree, while auto-checkpoints never bloat `.git/objects` on undo.
    let tentative_idx =
        match target_id_or_steps {
            Some(arg) if arg.starts_with("cp-") => state
                .checkpoints
                .iter()
                .position(|c| c.id == arg)
                .with_context(|| format!("Checkpoint `{arg}` not found"))?,
            Some(num_str) => {
                let steps: usize = num_str.parse().unwrap_or(1).max(1);
                state.checkpoints.len().saturating_sub(steps)
            }
            None => state.checkpoints.len() - 1,
        };
    let redo_limit = if state.checkpoints[tentative_idx].source == "cli"
        && state.checkpoints[tentative_idx]
            .skipped_large_untracked
            .is_empty()
    {
        None
    } else {
        Some(AUTO_CHECKPOINT_MAX_UNTRACKED_BYTES)
    };

    // Snapshot current live working tree first so `cm redo` can ALWAYS recover 100% of hand-written code!
    state.next_seq += 1;
    let redo_seq = state.next_seq;
    let cur = capture_working_tree_commit(
        &repo_top,
        &git_dir,
        redo_seq,
        "pre-undo-live-state",
        redo_limit,
    )?;

    // Pick target checkpoint: if latest checkpoint equals current tree and no explicit id given, step back one more!
    let target_idx = match target_id_or_steps {
        Some(arg) if arg.starts_with("cp-") => tentative_idx,
        Some(num_str) => {
            let steps: usize = num_str.parse().unwrap_or(1).max(1);
            let mut idx = tentative_idx;
            if steps == 1 && state.checkpoints[idx].tree_oid == cur.tree_oid && idx > 0 {
                idx -= 1;
            }
            idx
        }
        None => {
            let last_idx = state.checkpoints.len() - 1;
            if state.checkpoints[last_idx].tree_oid == cur.tree_oid && last_idx > 0 {
                last_idx - 1
            } else {
                last_idx
            }
        }
    };

    let mut target = state.checkpoints[target_idx].clone();

    let mut preserve: HashSet<String> = target.skipped_large_untracked.iter().cloned().collect();
    for p in &cur.skipped_large_untracked {
        if preserve.insert(p.clone()) {
            target.skipped_large_untracked.push(p.clone());
        }
    }

    state.redo_stack.push(CheckpointEntry {
        id: format!("redo-{redo_seq}"),
        seq: redo_seq,
        tree_oid: cur.tree_oid,
        created_at: Utc::now().timestamp(),
        source: "auto-redo-guard".to_string(),
        label: "Working state before `muninn undo`".to_string(),
        changed_files: cur.changed,
        untracked_files: cur.untracked,
        skipped_large_untracked: cur.skipped_large_untracked,
    });

    restore_working_tree_to_oid(&repo_top, &git_dir, &target.tree_oid, &preserve)?;
    save_state(&git_dir, &state)?;
    Ok(target)
}

pub fn redo(cwd: &Path) -> Result<CheckpointEntry> {
    let (repo_top, git_dir) =
        resolve_git_toplevel_and_gitdir(cwd).context("Not inside a Git repository")?;
    let mut state = load_state(&git_dir);
    let entry = state
        .redo_stack
        .pop()
        .context("Nothing to redo (`redo` stack is empty).")?;
    let preserve: HashSet<String> = entry.skipped_large_untracked.iter().cloned().collect();
    restore_working_tree_to_oid(&repo_top, &git_dir, &entry.tree_oid, &preserve)?;
    save_state(&git_dir, &state)?;
    Ok(entry)
}
