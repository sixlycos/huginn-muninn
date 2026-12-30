#![forbid(unsafe_code)]

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{bail, Context, Result};
use chrono::Utc;
use muninn_protocol::CheckpointEntry;
use muninn_recorder::git_store::{discover_git_repo, GitRepoPaths};
use serde::{Deserialize, Serialize};

use crate::merkle::{
    compute_git_object_sha1, hex_to_sha1, restore_working_tree_merkle, scan_working_tree_pure,
    write_loose_object_if_missing, BuiltMerkleTree, CurTreeRef, MerkleRestoreOutcome,
    PureScanOutcome,
};

const MAX_CHECKPOINTS: usize = 50;
pub const AUTO_CHECKPOINT_MAX_UNTRACKED_BYTES: u64 = 1_048_576; // 1 MiB

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn next_unique_path(dir: &Path, stem: &str) -> PathBuf {
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    dir.join(format!("{stem}.{}.{seq}", std::process::id()))
}

fn acquire_timeline_lock(git_dir: &Path) -> Result<File> {
    let state_dir = git_dir.join("muninn");
    fs::create_dir_all(&state_dir)?;
    let lock_file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(state_dir.join("timeline.lock"))?;
    lock_file.lock()?;
    Ok(lock_file)
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TimelineState {
    pub next_seq: u64,
    pub checkpoints: Vec<CheckpointEntry>,
    pub redo_stack: Vec<CheckpointEntry>,
}

fn discover_repo(cwd: &Path) -> Option<GitRepoPaths> {
    if !cwd.exists() {
        return None;
    }
    if cwd.is_absolute() {
        discover_git_repo(cwd)
    } else {
        let abs = fs::canonicalize(cwd).ok()?;
        discover_git_repo(&abs)
    }
}

pub fn resolve_git_toplevel_and_gitdir(cwd: &Path) -> Option<(PathBuf, PathBuf)> {
    let repo = discover_repo(cwd)?;
    Some((repo.repo_top, repo.git_dir))
}

fn timeline_file(git_dir: &Path) -> PathBuf {
    git_dir.join("muninn").join("timeline.json")
}

fn legacy_timeline_file(git_dir: &Path) -> PathBuf {
    git_dir.join("cm").join("timeline.json")
}

fn backup_corrupt_timeline(path: &Path) {
    let ts = Utc::now().timestamp_millis();
    let fname = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("timeline.json");
    let mut backup = path.with_file_name(format!("{fname}.corrupt.{ts}"));
    if backup.exists() {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        backup = path.with_file_name(format!("{fname}.corrupt.{ts}.{seq}"));
    }
    if fs::rename(path, &backup).is_err() {
        let _ = fs::copy(path, &backup);
    }
}

fn load_state(git_dir: &Path) -> TimelineState {
    let primary = timeline_file(git_dir);
    let path = if primary.is_file() {
        primary
    } else {
        legacy_timeline_file(git_dir)
    };
    let Ok(bytes) = fs::read(&path) else {
        return TimelineState::default();
    };
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return TimelineState::default();
    }
    match serde_json::from_slice::<TimelineState>(&bytes) {
        Ok(parsed) => parsed,
        Err(_) => {
            backup_corrupt_timeline(&path);
            TimelineState::default()
        }
    }
}

fn save_state(git_dir: &Path, state: &TimelineState) -> Result<()> {
    let state_dir = git_dir.join("muninn");
    fs::create_dir_all(&state_dir)?;
    let target = timeline_file(git_dir);
    let bytes = serde_json::to_vec_pretty(state)?;
    let tmp = next_unique_path(&state_dir, "timeline.json.tmp");
    fs::write(&tmp, &bytes)?;
    if let Err(err) = fs::rename(&tmp, &target) {
        let _ = fs::remove_file(&target);
        if let Err(err2) = fs::rename(&tmp, &target) {
            let _ = fs::remove_file(&tmp);
            return Err(err2).with_context(|| {
                format!(
                    "atomic rename failed for {} (initial error: {err})",
                    target.display()
                )
            });
        }
    }
    Ok(())
}

fn packed_refs_contains(common_git_dir: &Path, ref_name: &str) -> bool {
    let packed = common_git_dir.join("packed-refs");
    let Ok(text) = fs::read_to_string(&packed) else {
        return false;
    };
    text.lines().any(|line| {
        let l = line.trim();
        !l.is_empty()
            && !l.starts_with('#')
            && !l.starts_with('^')
            && l.split_once(' ')
                .is_some_and(|(_, rname)| rname.trim() == ref_name)
    })
}

fn delete_checkpoint_ref(repo: &GitRepoPaths, seq: u64) {
    for prefix in ["refs/muninn/checkpoints", "refs/cm/checkpoints"] {
        let ref_rel = format!("{prefix}/{seq}");
        let loose_common = repo.common_git_dir.join(&ref_rel);
        if loose_common.is_file() {
            let _ = fs::remove_file(&loose_common);
        }
        if repo.git_dir != repo.common_git_dir {
            let loose_wt = repo.git_dir.join(&ref_rel);
            if loose_wt.is_file() {
                let _ = fs::remove_file(&loose_wt);
            }
        }
        if packed_refs_contains(&repo.common_git_dir, &ref_rel) {
            let _ = Command::new("git")
                .args([
                    "-C",
                    &repo.repo_top.to_string_lossy(),
                    "update-ref",
                    "-d",
                    &ref_rel,
                ])
                .output();
        }
    }
}

/// Write a parentless loose Git `commit` object and atomically update
/// `<common_git_dir>/refs/muninn/checkpoints/<seq>` with 0 subprocesses!
fn pin_checkpoint_commit_ref(
    repo: &GitRepoPaths,
    seq: u64,
    label: &str,
    tree_oid: &str,
) -> Result<()> {
    if hex_to_sha1(tree_oid).is_none() {
        // Fallback for non-SHA-1 (e.g. SHA-256) repos
        let commit_out = Command::new("git")
            .args([
                "-C",
                &repo.repo_top.to_string_lossy(),
                "commit-tree",
                tree_oid,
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
                    &repo.repo_top.to_string_lossy(),
                    "update-ref",
                    &format!("refs/muninn/checkpoints/{seq}"),
                    &commit_oid,
                ])
                .output();
        }
        return Ok(());
    }

    let ts = Utc::now().timestamp().max(0);
    let clean_label = label.replace('\0', "");
    let commit_body = format!(
        "tree {tree_oid}\nauthor muninn-timeline <muninn@localhost> {ts} +0000\ncommitter muninn-timeline <muninn@localhost> {ts} +0000\n\nmuninn-checkpoint-{seq}: {clean_label}\n"
    );
    let commit_sha = compute_git_object_sha1("commit", commit_body.as_bytes());
    let commit_oid =
        write_loose_object_if_missing(repo, "commit", commit_body.as_bytes(), &commit_sha)?;

    let ref_path = repo
        .common_git_dir
        .join("refs/muninn/checkpoints")
        .join(seq.to_string());
    if let Some(parent) = ref_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let stage_dir = repo.common_git_dir.join("muninn");
    fs::create_dir_all(&stage_dir)?;
    let tmp_ref = next_unique_path(&stage_dir, "checkpoint_ref.tmp");
    let payload = format!("{commit_oid}\n");
    fs::write(&tmp_ref, payload.as_bytes())?;
    if let Err(err) = fs::rename(&tmp_ref, &ref_path) {
        let _ = fs::remove_file(&ref_path);
        if let Err(err2) = fs::rename(&tmp_ref, &ref_path) {
            let _ = fs::remove_file(&tmp_ref);
            return Err(err2).with_context(|| {
                format!(
                    "failed updating checkpoint ref {} (initial error: {err})",
                    ref_path.display()
                )
            });
        }
    }
    Ok(())
}

fn find_large_untracked_files_via_git(repo_top: &Path, limit: u64) -> Result<Vec<String>> {
    let out = Command::new("git")
        .args([
            "-C",
            &repo_top.to_string_lossy(),
            "ls-files",
            "-z",
            "-o",
            "--exclude-standard",
        ])
        .output()?;
    let mut large = Vec::new();
    for rel in parse_nul_paths(&out.stdout) {
        let full = repo_top.join(&rel);
        let is_large_regular_file = fs::symlink_metadata(&full)
            .map(|m| m.file_type().is_file() && m.len() > limit)
            .unwrap_or(false);
        if is_large_regular_file {
            large.push(rel);
        }
    }
    Ok(large)
}

struct CaptureResult {
    tree_oid: String,
    built_tree: Option<BuiltMerkleTree>,
    attrs: Option<crate::git_index::AttributeEvaluator>,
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

/// Capture working-tree snapshot tree & blobs (pure-Rust fast path first, falling back to
/// shadow-index `git` only when filters/CRLF/submodules/conflict-stages/split-index are active).
fn capture_working_tree_snapshot(
    repo: &GitRepoPaths,
    max_untracked_bytes: Option<u64>,
) -> Result<CaptureResult> {
    if let PureScanOutcome::Captured(res) =
        scan_working_tree_pure(repo, max_untracked_bytes, true, true)?
    {
        return Ok(CaptureResult {
            tree_oid: res.tree_oid,
            built_tree: Some(res.built_tree),
            attrs: Some(res.attrs),
            changed: res.changed,
            untracked: res.untracked,
            skipped_large_untracked: res.skipped_large_untracked,
        });
    }
    capture_working_tree_via_git(&repo.repo_top, &repo.git_dir, max_untracked_bytes)
}

fn capture_working_tree_via_git(
    repo_top: &Path,
    git_dir: &Path,
    max_untracked_bytes: Option<u64>,
) -> Result<CaptureResult> {
    let state_dir = git_dir.join("muninn");
    fs::create_dir_all(&state_dir)?;
    let temp_index = next_unique_path(&state_dir, "temp.index");
    let _temp_guard = TempFileGuard(temp_index.clone());
    let real_index = git_dir.join("index");
    if real_index.is_file() {
        let _ = fs::copy(&real_index, &temp_index);
    }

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
    let (mut changed, all_untracked) = parse_porcelain_z_status(&status_out.stdout);

    let (mut staged_untracked, mut skipped_large_untracked) =
        if let Some(limit) = max_untracked_bytes {
            let mut small = Vec::new();
            let mut skipped = Vec::new();
            for rel in all_untracked {
                let full = repo_top.join(&rel);
                let is_large = fs::symlink_metadata(&full)
                    .map(|m| m.file_type().is_file() && m.len() > limit)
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

    if max_untracked_bytes.is_some() {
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

    changed.sort();
    changed.dedup();
    staged_untracked.sort();
    skipped_large_untracked.sort();

    Ok(CaptureResult {
        tree_oid,
        built_tree: None,
        attrs: None,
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
    let Some(repo) = discover_repo(cwd) else {
        return Ok(None);
    };
    let _lock = acquire_timeline_lock(&repo.git_dir)?;
    let mut state = load_state(&repo.git_dir);

    let captured = capture_working_tree_snapshot(&repo, max_untracked_bytes)?;

    if let Some(last) = state.checkpoints.last() {
        if last.tree_oid == captured.tree_oid
            && last.skipped_large_untracked == captured.skipped_large_untracked
        {
            return Ok(Some(last.clone()));
        }
    }

    state.next_seq += 1;
    let seq = state.next_seq;
    pin_checkpoint_commit_ref(&repo, seq, label, &captured.tree_oid)?;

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
    // Any new forward checkpoint clears stale redo history and its checkpoint refs
    for stale_redo in state.redo_stack.drain(..) {
        delete_checkpoint_ref(&repo, stale_redo.seq);
    }

    if state.checkpoints.len() > MAX_CHECKPOINTS {
        let drain_count = state.checkpoints.len() - MAX_CHECKPOINTS;
        for old in state.checkpoints.drain(..drain_count) {
            delete_checkpoint_ref(&repo, old.seq);
        }
    }

    save_state(&repo.git_dir, &state)?;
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
    let repo = discover_repo(cwd).context("Not inside a Git repository")?;
    let _lock = acquire_timeline_lock(&repo.git_dir)?;
    Ok(load_state(&repo.git_dir))
}

fn restore_working_tree_via_git(
    repo_top: &Path,
    git_dir: &Path,
    tree_oid: &str,
    preserve_untracked: &HashSet<String>,
) -> Result<()> {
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

    let state_dir = git_dir.join("muninn");
    fs::create_dir_all(&state_dir)?;
    let temp_restore_idx = next_unique_path(&state_dir, "restore.index");
    let _restore_guard = TempFileGuard(temp_restore_idx.clone());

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

    for extra in current_files.difference(&target_files) {
        if preserve_untracked.contains(extra) {
            continue;
        }
        let p = repo_top.join(extra);
        if let Ok(meta) = fs::symlink_metadata(&p) {
            let ft = meta.file_type();
            if (ft.is_file() || ft.is_symlink()) && fs::remove_file(&p).is_err() && ft.is_symlink()
            {
                let _ = fs::remove_dir(&p);
            }
        }
    }

    Ok(())
}

/// Revert working directory to a previous checkpoint while automatically saving current live edits onto `redo_stack`!
pub fn undo(cwd: &Path, target_id_or_steps: Option<&str>) -> Result<CheckpointEntry> {
    let repo = discover_repo(cwd).context("Not inside a Git repository")?;
    let _lock = acquire_timeline_lock(&repo.git_dir)?;
    let mut state = load_state(&repo.git_dir);
    if state.checkpoints.is_empty() {
        bail!("No checkpoints recorded yet in this repository.");
    }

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

    // Snapshot current live working tree first so `muninn redo` can ALWAYS recover 100% of hand-written code!
    state.next_seq += 1;
    let redo_seq = state.next_seq;
    let mut cur = capture_working_tree_snapshot(&repo, redo_limit)?;
    pin_checkpoint_commit_ref(&repo, redo_seq, "pre-undo-live-state", &cur.tree_oid)?;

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

    let cur_tree_oid = cur.tree_oid.clone();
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

    let cur_ref = match cur.built_tree.as_mut() {
        Some(built) => Some(CurTreeRef::InMemory(built, 0)),
        None => hex_to_sha1(&cur_tree_oid).map(CurTreeRef::Odb),
    };
    match restore_working_tree_merkle(&repo, cur_ref, &target.tree_oid, &preserve, cur.attrs)? {
        MerkleRestoreOutcome::Restored => {}
        MerkleRestoreOutcome::FallbackToGit => {
            restore_working_tree_via_git(
                &repo.repo_top,
                &repo.git_dir,
                &target.tree_oid,
                &preserve,
            )?;
        }
    }

    save_state(&repo.git_dir, &state)?;
    Ok(target)
}

pub fn redo(cwd: &Path) -> Result<CheckpointEntry> {
    let repo = discover_repo(cwd).context("Not inside a Git repository")?;
    let _lock = acquire_timeline_lock(&repo.git_dir)?;
    let mut state = load_state(&repo.git_dir);
    let entry = state
        .redo_stack
        .pop()
        .context("Nothing to redo (`redo` stack is empty).")?;
    let mut preserve: HashSet<String> = entry.skipped_large_untracked.iter().cloned().collect();

    // Fast read-only working-tree pre-scan: 0 `.git/objects` writes, 0 `git` subprocesses!
    let restored_pure = match scan_working_tree_pure(
        &repo,
        Some(AUTO_CHECKPOINT_MAX_UNTRACKED_BYTES),
        false,
        false,
    )? {
        PureScanOutcome::Captured(mut scan) => {
            for large_rel in scan.skipped_large_untracked {
                preserve.insert(large_rel);
            }
            matches!(
                restore_working_tree_merkle(
                    &repo,
                    Some(CurTreeRef::InMemory(&mut scan.built_tree, 0)),
                    &entry.tree_oid,
                    &preserve,
                    Some(scan.attrs),
                )?,
                MerkleRestoreOutcome::Restored
            )
        }
        PureScanOutcome::FallbackToGit => {
            for large_rel in find_large_untracked_files_via_git(
                &repo.repo_top,
                AUTO_CHECKPOINT_MAX_UNTRACKED_BYTES,
            )? {
                preserve.insert(large_rel);
            }
            false
        }
    };

    if !restored_pure {
        restore_working_tree_via_git(&repo.repo_top, &repo.git_dir, &entry.tree_oid, &preserve)?;
    }

    save_state(&repo.git_dir, &state)?;
    if !state.checkpoints.iter().any(|c| c.seq == entry.seq)
        && !state.redo_stack.iter().any(|c| c.seq == entry.seq)
    {
        delete_checkpoint_ref(&repo, entry.seq);
    }
    Ok(entry)
}
