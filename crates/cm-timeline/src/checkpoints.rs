#![forbid(unsafe_code)]

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};
use chrono::Utc;
use cm_protocol::CheckpointEntry;
use serde::{Deserialize, Serialize};

const MAX_CHECKPOINTS: usize = 50;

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
    git_dir.join("cm").join("timeline.json")
}

fn load_state(git_dir: &Path) -> TimelineState {
    fs::read_to_string(timeline_file(git_dir))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_state(git_dir: &Path, state: &TimelineState) -> Result<()> {
    let cm_dir = git_dir.join("cm");
    fs::create_dir_all(&cm_dir)?;
    fs::write(timeline_file(git_dir), serde_json::to_string_pretty(state)?)?;
    Ok(())
}

fn capture_working_tree_commit(
    repo_top: &Path,
    git_dir: &Path,
    seq: u64,
    label: &str,
) -> Result<(String, Vec<String>, Vec<String>)> {
    let cm_dir = git_dir.join("cm");
    fs::create_dir_all(&cm_dir)?;
    let temp_index = cm_dir.join("temp.index");
    let real_index = git_dir.join("index");
    if real_index.is_file() {
        let _ = fs::copy(&real_index, &temp_index);
    } else if temp_index.is_file() {
        let _ = fs::remove_file(&temp_index);
    }

    // Collect human-readable summary of dirty & untracked files
    let status_out = Command::new("git")
        .args([
            "-C",
            &repo_top.to_string_lossy(),
            "status",
            "--porcelain",
            "-uall",
        ])
        .output()?;
    let mut changed = Vec::new();
    let mut untracked = Vec::new();
    for line in String::from_utf8_lossy(&status_out.stdout).lines() {
        if line.len() < 4 {
            continue;
        }
        let code = &line[..2];
        let rel = line[3..].trim().trim_matches('"').to_string();
        if code == "??" {
            untracked.push(rel);
        } else {
            changed.push(rel);
        }
    }

    // Stage everything into isolated `temp.index` (respects .gitignore, never touches user's real index!)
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

    // Wrap tree in a parentless commit under `refs/cm/checkpoints/<seq>` so `git fsck` is 100% happy,
    // `git gc` preserves blobs, and `git log` / `git branch` remain completely untouched!
    let commit_out = Command::new("git")
        .args([
            "-C",
            &repo_top.to_string_lossy(),
            "commit-tree",
            &tree_oid,
            "-m",
            &format!("cm-checkpoint-{seq}: {label}"),
        ])
        .env("GIT_AUTHOR_NAME", "cm-timeline")
        .env("GIT_AUTHOR_EMAIL", "cm@localhost")
        .env("GIT_COMMITTER_NAME", "cm-timeline")
        .env("GIT_COMMITTER_EMAIL", "cm@localhost")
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
                &format!("refs/cm/checkpoints/{seq}"),
                &commit_oid,
            ])
            .output();
    }

    Ok((tree_oid, changed, untracked))
}

/// Create a zero-copy shadow-index working-tree snapshot. Skips creating duplicate consecutive trees.
pub fn create_checkpoint(cwd: &Path, source: &str, label: &str) -> Result<Option<CheckpointEntry>> {
    let Some((repo_top, git_dir)) = resolve_git_toplevel_and_gitdir(cwd) else {
        return Ok(None);
    };
    let mut state = load_state(&git_dir);
    state.next_seq += 1;
    let seq = state.next_seq;

    let (tree_oid, changed, untracked) =
        capture_working_tree_commit(&repo_top, &git_dir, seq, label)?;

    if let Some(last) = state.checkpoints.last() {
        if last.tree_oid == tree_oid {
            return Ok(Some(last.clone()));
        }
    }

    let entry = CheckpointEntry {
        id: format!("cp-{seq}"),
        seq,
        tree_oid,
        created_at: Utc::now().timestamp(),
        source: source.to_string(),
        label: label.to_string(),
        changed_files: changed,
        untracked_files: untracked,
    };
    state.checkpoints.push(entry.clone());
    // Any new forward checkpoint clears stale redo history
    state.redo_stack.clear();

    if state.checkpoints.len() > MAX_CHECKPOINTS {
        let drain_count = state.checkpoints.len() - MAX_CHECKPOINTS;
        for old in state.checkpoints.drain(..drain_count) {
            let _ = Command::new("git")
                .args([
                    "-C",
                    &repo_top.to_string_lossy(),
                    "update-ref",
                    "-d",
                    &format!("refs/cm/checkpoints/{}", old.seq),
                ])
                .output();
        }
    }

    save_state(&git_dir, &state)?;
    Ok(Some(entry))
}

pub fn list_checkpoints(cwd: &Path) -> Result<TimelineState> {
    let (_, git_dir) =
        resolve_git_toplevel_and_gitdir(cwd).context("Not inside a Git repository")?;
    Ok(load_state(&git_dir))
}

fn restore_working_tree_to_oid(repo_top: &Path, git_dir: &Path, tree_oid: &str) -> Result<()> {
    // 1. List all non-ignored files currently in working tree
    let cur_ls = Command::new("git")
        .args([
            "-C",
            &repo_top.to_string_lossy(),
            "ls-files",
            "-co",
            "--exclude-standard",
        ])
        .output()?;
    let current_files: HashSet<String> = String::from_utf8_lossy(&cur_ls.stdout)
        .lines()
        .map(|s| s.trim().trim_matches('"').to_string())
        .filter(|s| !s.is_empty())
        .collect();

    // 2. List all files inside target `tree_oid`
    let tgt_ls = Command::new("git")
        .args([
            "-C",
            &repo_top.to_string_lossy(),
            "ls-tree",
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
    let target_files: HashSet<String> = String::from_utf8_lossy(&tgt_ls.stdout)
        .lines()
        .map(|s| s.trim().trim_matches('"').to_string())
        .filter(|s| !s.is_empty())
        .collect();

    // 3. Checkout target tree files into working directory via temporary index (leaves user's real staging index clean!)
    let temp_restore_idx = git_dir.join("cm").join("restore.index");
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

    // 4. Remove files that were created AFTER the target snapshot
    for extra in current_files.difference(&target_files) {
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

    // Snapshot current live working tree first so `cm redo` can ALWAYS recover 100% of hand-written code!
    state.next_seq += 1;
    let redo_seq = state.next_seq;
    let (cur_tree, cur_chg, cur_untracked) =
        capture_working_tree_commit(&repo_top, &git_dir, redo_seq, "pre-undo-live-state")?;

    // Pick target checkpoint: if latest checkpoint equals current tree and no explicit id given, step back one more!
    let target_idx =
        match target_id_or_steps {
            Some(arg) if arg.starts_with("cp-") => state
                .checkpoints
                .iter()
                .position(|c| c.id == arg)
                .with_context(|| format!("Checkpoint `{arg}` not found"))?,
            Some(num_str) => {
                let steps: usize = num_str.parse().unwrap_or(1).max(1);
                let mut idx = state.checkpoints.len().saturating_sub(steps);
                if steps == 1 && state.checkpoints[idx].tree_oid == cur_tree && idx > 0 {
                    idx -= 1;
                }
                idx
            }
            None => {
                let last_idx = state.checkpoints.len() - 1;
                if state.checkpoints[last_idx].tree_oid == cur_tree && last_idx > 0 {
                    last_idx - 1
                } else {
                    last_idx
                }
            }
        };

    let target = state.checkpoints[target_idx].clone();

    state.redo_stack.push(CheckpointEntry {
        id: format!("redo-{redo_seq}"),
        seq: redo_seq,
        tree_oid: cur_tree,
        created_at: Utc::now().timestamp(),
        source: "auto-redo-guard".to_string(),
        label: "Working state before `cm undo`".to_string(),
        changed_files: cur_chg,
        untracked_files: cur_untracked,
    });

    restore_working_tree_to_oid(&repo_top, &git_dir, &target.tree_oid)?;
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
    restore_working_tree_to_oid(&repo_top, &git_dir, &entry.tree_oid)?;
    save_state(&git_dir, &state)?;
    Ok(entry)
}
