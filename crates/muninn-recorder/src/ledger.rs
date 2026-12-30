#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{bail, Context, Result};
use chrono::Utc;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::drift::{normalize_lf, Hunk};
use crate::git_store::{
    compute_blob_oid, keep_blobs_alive, read_blob, read_head_and_branch, write_loose_blob,
    GitRepoPaths,
};

pub const MAX_LEDGER_BYTES: usize = 256 * 1024;
pub const KEEP_ALIVE_WRITE_INTERVAL: u64 = 50;
pub const DEDUPE_WINDOW_MS: i64 = 2_000;
const DEDUPE_TTL_MS: i64 = 3_600_000; // 1 hour
const MAX_UNDO_BATCHES: usize = 100;

static ATOMIC_SEQ: AtomicU64 = AtomicU64::new(0);

pub fn muninn_dir(repo: &GitRepoPaths) -> PathBuf {
    repo.git_dir.join("muninn")
}

pub fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let seq = ATOMIC_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("ledger");
    let tmp = path.with_file_name(format!("{file_name}.tmp.{}.{seq}", std::process::id()));
    fs::write(&tmp, bytes)?;
    if let Err(err) = fs::rename(&tmp, path) {
        // Windows fallback when destination is momentarily held or exists
        let _ = fs::remove_file(path);
        if let Err(err2) = fs::rename(&tmp, path) {
            let _ = fs::remove_file(&tmp);
            return Err(err2).with_context(|| {
                format!(
                    "atomic rename failed for {} (initial error: {err})",
                    path.display()
                )
            });
        }
    }
    Ok(())
}

fn backup_corrupt_json(path: &Path) {
    let ts = Utc::now().timestamp_millis();
    let fname = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("ledger.json");
    let mut backup = path.with_file_name(format!("{fname}.corrupt.{ts}"));
    if backup.exists() {
        let seq = ATOMIC_SEQ.fetch_add(1, Ordering::Relaxed);
        backup = path.with_file_name(format!("{fname}.corrupt.{ts}.{seq}"));
    }
    if fs::rename(path, &backup).is_err() {
        let _ = fs::copy(path, &backup);
    }
}

fn load_json_or_default<T: DeserializeOwned + Default>(path: &Path) -> T {
    let Ok(bytes) = fs::read(path) else {
        return T::default();
    };
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return T::default();
    }
    match serde_json::from_slice::<T>(&bytes) {
        Ok(parsed) => parsed,
        Err(_) => {
            backup_corrupt_json(path);
            T::default()
        }
    }
}

fn save_json_evicted<T: Serialize>(
    path: &Path,
    value: &mut T,
    mut evict_oldest: impl FnMut(&mut T, usize) -> usize,
) -> Result<()> {
    loop {
        let bytes = serde_json::to_vec(value)?;
        if bytes.len() <= MAX_LEDGER_BYTES {
            return atomic_write_bytes(path, &bytes);
        }
        let excess = bytes.len() - MAX_LEDGER_BYTES;
        // Estimate entries to drop proportionally (conservative 512 B/entry) so eviction finishes in 1-3 passes.
        let batch = (excess / 512).max(1);
        if evict_oldest(value, batch) == 0 {
            return atomic_write_bytes(path, &bytes);
        }
    }
}

fn evict_oldest_from_map<V>(
    map: &mut BTreeMap<String, V>,
    count: usize,
    ts: impl Fn(&V) -> i64,
) -> usize {
    if map.is_empty() || count == 0 {
        return 0;
    }
    let mut keys: Vec<(i64, String)> = map.iter().map(|(k, v)| (ts(v), k.clone())).collect();
    keys.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let take = count.min(keys.len());
    for (_, k) in keys.into_iter().take(take) {
        map.remove(&k);
    }
    take
}

/// Normalize a path relative to `repo_top` with forward slashes.
pub fn repo_relative_path(repo: &GitRepoPaths, file_path: &Path) -> String {
    if let Ok(rel) = file_path.strip_prefix(&repo.repo_top) {
        return rel.to_string_lossy().replace('\\', "/");
    }
    let c_top = fs::canonicalize(&repo.repo_top).unwrap_or_else(|_| repo.repo_top.clone());
    let c_file = fs::canonicalize(file_path).unwrap_or_else(|_| file_path.to_path_buf());
    if let Ok(rel) = c_file.strip_prefix(&c_top) {
        return rel.to_string_lossy().replace('\\', "/");
    }
    file_path.to_string_lossy().replace('\\', "/")
}

// ============================================================================
// 1. writes.json — per-worktree AI write ledger + pending pre-edit blobs
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WriteEntry {
    pub agent_blob_oid: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_blob_oid: Option<String>,
    pub head_oid: String,
    pub branch: String,
    pub harness: String,
    pub session_id: String,
    pub at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_mtime_sec: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_mtime_nsec: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_ino: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_lf_blob_oid: Option<String>,
}

impl WriteEntry {
    pub(crate) fn extract_stat(
        meta: &fs::Metadata,
    ) -> (Option<i64>, Option<u32>, Option<u64>, Option<u64>) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let nsec = u32::try_from(meta.mtime_nsec()).ok();
            (
                Some(meta.mtime()),
                nsec,
                Some(meta.size()),
                Some(meta.ino()),
            )
        }
        #[cfg(not(unix))]
        {
            use std::time::UNIX_EPOCH;
            let (sec, nsec) = match meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            {
                Some(d) => (i64::try_from(d.as_secs()).ok(), Some(d.subsec_nanos())),
                None => (None, None),
            };
            (sec, nsec, Some(meta.len()), None)
        }
    }

    /// Returns `true` when `meta` proves the regular file on disk is byte-for-byte unchanged
    /// since `record_after_edit` wrote `self.agent_blob_oid` (guarded against racy-clean windows).
    pub fn matches_disk_stat(&self, meta: &fs::Metadata) -> bool {
        if !meta.is_file() || meta.file_type().is_symlink() {
            return false;
        }
        let (Some(exp_sec), Some(exp_nsec), Some(exp_size)) =
            (self.disk_mtime_sec, self.disk_mtime_nsec, self.disk_size)
        else {
            return false;
        };
        let (cur_sec, cur_nsec, cur_size, cur_ino) = Self::extract_stat(meta);
        if cur_sec != Some(exp_sec) || cur_nsec != Some(exp_nsec) || cur_size != Some(exp_size) {
            return false;
        }
        if self.disk_ino.is_some() && cur_ino != self.disk_ino {
            return false;
        }

        // Guard against racy-clean same-tick mutations: require >= 10 ms elapsed when sub-second
        // nanoseconds are non-zero (past Linux 1-4 ms coarse timer ticks), or > 2 s when nsec == 0.
        let Ok(now_dur) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) else {
            return false;
        };
        if exp_nsec != 0 {
            if exp_sec < 0 {
                return false;
            }
            let file_ns = (exp_sec as u128) * 1_000_000_000 + (exp_nsec as u128);
            now_dur.as_nanos() >= file_ns.saturating_add(10_000_000)
        } else {
            let now_sec = i64::try_from(now_dur.as_secs()).unwrap_or(0);
            now_sec >= exp_sec.saturating_add(2)
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PendingPreEdit {
    pub pre_blob_oid: Option<String>,
    pub existed: bool,
    pub at: i64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub external_hunks: Vec<Hunk>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WritesLedger {
    #[serde(default)]
    pub write_count: u64,
    #[serde(default)]
    pub entries: BTreeMap<String, WriteEntry>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub pending_pre: BTreeMap<String, PendingPreEdit>,
}

impl WritesLedger {
    pub fn path(repo: &GitRepoPaths) -> PathBuf {
        muninn_dir(repo).join("writes.json")
    }

    pub fn load(repo: &GitRepoPaths) -> Self {
        load_json_or_default(&Self::path(repo))
    }

    pub fn save(&mut self, repo: &GitRepoPaths) -> Result<()> {
        let p = Self::path(repo);
        save_json_evicted(&p, self, |ledger, count| {
            let n = evict_oldest_from_map(&mut ledger.entries, count, |v| v.at);
            if n > 0 {
                return n;
            }
            evict_oldest_from_map(&mut ledger.pending_pre, count, |v| v.at)
        })
    }
}

// ============================================================================
// 2. undo.json — per-file blob undo/redo timeline (replaces whole-tree snapshots)
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UndoFileRecord {
    pub rel_path: String,
    /// Blob OID of file content BEFORE the edit (`None` means the file did not exist).
    pub blob_oid: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UndoBatch {
    pub id: String,
    pub seq: u64,
    pub created_at: i64,
    pub source: String,
    pub label: String,
    pub files: Vec<UndoFileRecord>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UndoLedger {
    #[serde(default)]
    pub next_seq: u64,
    #[serde(default)]
    pub undo_stack: Vec<UndoBatch>,
    #[serde(default)]
    pub redo_stack: Vec<UndoBatch>,
}

impl UndoLedger {
    pub fn path(repo: &GitRepoPaths) -> PathBuf {
        muninn_dir(repo).join("undo.json")
    }

    pub fn load(repo: &GitRepoPaths) -> Self {
        load_json_or_default(&Self::path(repo))
    }

    pub fn save(&mut self, repo: &GitRepoPaths) -> Result<()> {
        let p = Self::path(repo);
        save_json_evicted(&p, self, |ledger, count| {
            if !ledger.undo_stack.is_empty() {
                let take = count.min(ledger.undo_stack.len());
                ledger.undo_stack.drain(..take);
                return take;
            }
            if !ledger.redo_stack.is_empty() {
                let take = count.min(ledger.redo_stack.len());
                ledger.redo_stack.drain(..take);
                return take;
            }
            0
        })
    }

    pub fn referenced_blobs(&self) -> Vec<String> {
        let mut out = Vec::new();
        for batch in self.undo_stack.iter().chain(self.redo_stack.iter()) {
            for f in &batch.files {
                if let Some(oid) = &f.blob_oid {
                    out.push(oid.clone());
                }
            }
        }
        out
    }
}

/// Record pre-edit file blobs in `<common-git-dir>/objects` (0 git spawns) and push a per-file
/// undo batch onto `<git-dir>/muninn/undo.json`.
pub fn record_before_edit(
    repo: &GitRepoPaths,
    target_paths: &[PathBuf],
    source: &str,
    label: &str,
) -> Result<Option<UndoBatch>> {
    record_before_edit_with_external(repo, target_paths, source, label, &BTreeMap::new())
}

/// Same as `record_before_edit`, attaching any external hunks observed before the AI edit so
/// `record_after_edit` can detect whether the AI overwrote externally-written lines (3.2).
pub fn record_before_edit_with_external(
    repo: &GitRepoPaths,
    target_paths: &[PathBuf],
    source: &str,
    label: &str,
    external_by_rel: &BTreeMap<String, Vec<Hunk>>,
) -> Result<Option<UndoBatch>> {
    if target_paths.is_empty() {
        return Ok(None);
    }
    let now = Utc::now().timestamp();
    let mut writes = WritesLedger::load(repo);
    let mut undo_records = Vec::with_capacity(target_paths.len());

    for path in target_paths {
        let rel = repo_relative_path(repo, path);
        let (existed, pre_blob_oid) = if path.is_file() {
            let bytes = fs::read(path)
                .with_context(|| format!("failed reading pre-edit file {}", path.display()))?;
            let oid = write_loose_blob(repo, &bytes)?;
            (true, Some(oid))
        } else {
            (false, None)
        };

        let ext_hunks = external_by_rel.get(&rel).cloned().unwrap_or_default();
        writes.pending_pre.insert(
            rel.clone(),
            PendingPreEdit {
                pre_blob_oid: pre_blob_oid.clone(),
                existed,
                at: now,
                external_hunks: ext_hunks,
            },
        );
        undo_records.push(UndoFileRecord {
            rel_path: rel,
            blob_oid: pre_blob_oid,
        });
    }

    writes.save(repo)?;

    let mut undo_ledger = UndoLedger::load(repo);
    undo_ledger.next_seq += 1;
    let seq = undo_ledger.next_seq;
    let batch = UndoBatch {
        id: format!("edit-{seq}"),
        seq,
        created_at: now,
        source: source.to_string(),
        label: label.to_string(),
        files: undo_records,
    };
    undo_ledger.undo_stack.push(batch.clone());
    undo_ledger.redo_stack.clear();
    if undo_ledger.undo_stack.len() > MAX_UNDO_BATCHES {
        let excess = undo_ledger.undo_stack.len() - MAX_UNDO_BATCHES;
        undo_ledger.undo_stack.drain(..excess);
    }
    undo_ledger.save(repo)?;

    Ok(Some(batch))
}

#[derive(Debug, Clone)]
pub struct AfterEditResult {
    pub rel_path: String,
    pub pre_blob_oid: Option<String>,
    pub agent_blob_oid: Option<String>,
    pub old_bytes: Option<Vec<u8>>,
    pub pre_external_hunks: Vec<Hunk>,
}

/// Record post-edit file blobs in `<common-git-dir>/objects` (0 git spawns), update `writes.json`,
/// return pre-edit bytes for caller-break / overwrite detection, and periodically keep blobs alive.
pub fn record_after_edit(
    repo: &GitRepoPaths,
    target_paths: &[PathBuf],
    harness: &str,
    session_id: &str,
) -> Result<Vec<AfterEditResult>> {
    if target_paths.is_empty() {
        return Ok(Vec::new());
    }
    let now = Utc::now().timestamp();
    let (head_oid_opt, branch) = read_head_and_branch(repo);
    let head_oid = head_oid_opt.unwrap_or_default();

    let mut writes = WritesLedger::load(repo);
    let prev_write_count = writes.write_count;
    let mut results = Vec::with_capacity(target_paths.len());
    let mut recorded_any = false;

    for path in target_paths {
        let rel = repo_relative_path(repo, path);
        let pending = writes.pending_pre.remove(&rel);
        let pre_blob_oid = pending.as_ref().and_then(|p| p.pre_blob_oid.clone());
        let pre_external_hunks = pending
            .as_ref()
            .map(|p| p.external_hunks.clone())
            .unwrap_or_default();
        let old_bytes = match &pre_blob_oid {
            Some(oid) => read_blob(repo, oid).ok().flatten(),
            None => None,
        };

        let agent_blob_oid = if path.is_file() {
            let bytes = fs::read(path)
                .with_context(|| format!("failed reading post-edit file {}", path.display()))?;
            let stat_tuple = fs::symlink_metadata(path)
                .ok()
                .filter(|m| {
                    m.is_file() && !m.file_type().is_symlink() && m.len() == bytes.len() as u64
                })
                .map(|m| WriteEntry::extract_stat(&m))
                .unwrap_or((None, None, None, None));
            let disk_lf_blob_oid = if memchr::memchr(b'\r', &bytes).is_some() {
                let lf = normalize_lf(&bytes);
                (lf.len() != bytes.len()).then(|| compute_blob_oid(&lf))
            } else {
                None
            };
            let oid = write_loose_blob(repo, &bytes)?;
            writes.entries.insert(
                rel.clone(),
                WriteEntry {
                    agent_blob_oid: oid.clone(),
                    pre_blob_oid: pre_blob_oid.clone(),
                    head_oid: head_oid.clone(),
                    branch: branch.clone(),
                    harness: harness.to_string(),
                    session_id: session_id.to_string(),
                    at: now,
                    disk_mtime_sec: stat_tuple.0,
                    disk_mtime_nsec: stat_tuple.1,
                    disk_size: stat_tuple.2,
                    disk_ino: stat_tuple.3,
                    disk_lf_blob_oid,
                },
            );
            writes.write_count += 1;
            recorded_any = true;
            Some(oid)
        } else {
            // File was deleted by the edit; remove from active write entries
            writes.entries.remove(&rel);
            None
        };

        results.push(AfterEditResult {
            rel_path: rel,
            pre_blob_oid,
            agent_blob_oid,
            old_bytes,
            pre_external_hunks,
        });
    }

    writes.save(repo)?;

    // Whenever `write_count` crosses a 50-write boundary (even across multi-file edit batches),
    // pin all active blobs in `refs/muninn/keep/<wt_key>` so `git gc` preserves them.
    let crossed_keep_interval = (prev_write_count / KEEP_ALIVE_WRITE_INTERVAL)
        < (writes.write_count / KEEP_ALIVE_WRITE_INTERVAL);
    if recorded_any && crossed_keep_interval {
        let undo_ledger = UndoLedger::load(repo);
        let mut blobs = BTreeSet::new();
        for e in writes.entries.values() {
            blobs.insert(e.agent_blob_oid.clone());
            if let Some(pre) = &e.pre_blob_oid {
                blobs.insert(pre.clone());
            }
        }
        for b in undo_ledger.referenced_blobs() {
            blobs.insert(b);
        }
        let vec_blobs: Vec<String> = blobs.into_iter().collect();
        let _ = keep_blobs_alive(repo, &vec_blobs);
    }

    Ok(results)
}

/// Undo the most recent per-file edit batch(es), pushing current live bytes onto `redo_stack`
/// before restoring so `redo_file_edit` recovers 100% byte-for-byte.
pub fn undo_file_edit(repo: &GitRepoPaths, steps: usize) -> Result<UndoBatch> {
    let mut ledger = UndoLedger::load(repo);
    if ledger.undo_stack.is_empty() {
        bail!("No per-file edit snapshots recorded yet in this worktree.");
    }
    let steps = steps.max(1).min(ledger.undo_stack.len());
    let mut last_applied: Option<UndoBatch> = None;

    for _ in 0..steps {
        let batch = ledger
            .undo_stack
            .pop()
            .context("undo stack unexpectedly empty")?;

        // 1. Capture live disk state of the affected files onto `redo_stack` before reverting
        let mut redo_files = Vec::with_capacity(batch.files.len());
        for f in &batch.files {
            let full = repo.repo_top.join(&f.rel_path);
            let live_oid = if full.is_file() {
                let bytes = fs::read(&full)?;
                Some(write_loose_blob(repo, &bytes)?)
            } else {
                None
            };
            redo_files.push(UndoFileRecord {
                rel_path: f.rel_path.clone(),
                blob_oid: live_oid,
            });
        }

        // 2. Restore each file to its pre-edit blob (or delete if it didn't exist before edit)
        for f in &batch.files {
            let full = repo.repo_top.join(&f.rel_path);
            match &f.blob_oid {
                Some(oid) => {
                    let bytes = read_blob(repo, oid)?.with_context(|| {
                        format!("blob {oid} for `{}` not found in git objects", f.rel_path)
                    })?;
                    if let Some(parent) = full.parent() {
                        fs::create_dir_all(parent)?;
                    }
                    fs::write(&full, &bytes)?;
                }
                None => {
                    if full.is_file() {
                        let _ = fs::remove_file(&full);
                    }
                }
            }
        }

        ledger.next_seq += 1;
        let redo_seq = ledger.next_seq;
        let now_ts = Utc::now().timestamp();
        ledger.redo_stack.push(UndoBatch {
            id: format!("redo-{redo_seq}"),
            seq: redo_seq,
            created_at: now_ts,
            source: "auto-redo-guard".to_string(),
            label: format!("Live state before undoing {}", batch.id),
            files: redo_files,
        });

        // Record in `reverts.json` that this AI write was undone (3.3 revert signal)
        let mut reverts = RevertsLedger::load(repo);
        for f in &batch.files {
            reverts.entries.push(RevertRecord {
                rel_path: f.rel_path.clone(),
                reason: "undo_reverted_ai_edit".to_string(),
                anchor: f.blob_oid.clone().unwrap_or_else(|| batch.id.clone()),
                at: now_ts,
            });
        }
        let _ = reverts.save(repo);

        last_applied = Some(batch);
    }

    ledger.save(repo)?;
    Ok(last_applied.expect("steps >= 1"))
}

/// Restore the working-tree files saved on `redo_stack` before `undo_file_edit`.
pub fn redo_file_edit(repo: &GitRepoPaths) -> Result<UndoBatch> {
    let mut ledger = UndoLedger::load(repo);
    let batch = ledger
        .redo_stack
        .pop()
        .context("Nothing to redo (`redo` stack is empty).")?;

    // Save current disk state back onto `undo_stack` so repeated undo/redo stays lossless
    let mut undo_files = Vec::with_capacity(batch.files.len());
    for f in &batch.files {
        let full = repo.repo_top.join(&f.rel_path);
        let cur_oid = if full.is_file() {
            let bytes = fs::read(&full)?;
            Some(write_loose_blob(repo, &bytes)?)
        } else {
            None
        };
        undo_files.push(UndoFileRecord {
            rel_path: f.rel_path.clone(),
            blob_oid: cur_oid,
        });
    }

    for f in &batch.files {
        let full = repo.repo_top.join(&f.rel_path);
        match &f.blob_oid {
            Some(oid) => {
                let bytes = read_blob(repo, oid)?.with_context(|| {
                    format!(
                        "redo blob {oid} for `{}` not found in git objects",
                        f.rel_path
                    )
                })?;
                if let Some(parent) = full.parent() {
                    fs::create_dir_all(parent)?;
                }
                fs::write(&full, &bytes)?;
            }
            None => {
                if full.is_file() {
                    let _ = fs::remove_file(&full);
                }
            }
        }
    }

    ledger.next_seq += 1;
    let seq = ledger.next_seq;
    ledger.undo_stack.push(UndoBatch {
        id: format!("edit-{seq}"),
        seq,
        created_at: Utc::now().timestamp(),
        source: "redo-restore".to_string(),
        label: format!("State before {}", batch.id),
        files: undo_files,
    });

    ledger.save(repo)?;
    Ok(batch)
}

// ============================================================================
// 3. dedupe.json — idempotency guard for duplicate hook fires (e.g. Devin + Claude)
// ============================================================================

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DedupeLedger {
    /// Key -> last seen timestamp in Unix milliseconds.
    #[serde(default)]
    pub seen: BTreeMap<String, i64>,
}

impl DedupeLedger {
    pub fn path(repo: &GitRepoPaths) -> PathBuf {
        muninn_dir(repo).join("dedupe.json")
    }

    pub fn load(repo: &GitRepoPaths) -> Self {
        load_json_or_default(&Self::path(repo))
    }

    pub fn save(&mut self, repo: &GitRepoPaths) -> Result<()> {
        let p = Self::path(repo);
        save_json_evicted(&p, self, |ledger, count| {
            evict_oldest_from_map(&mut ledger.seen, count, |&ts| ts)
        })
    }
}

/// Compute a deterministic deduplication key and check/record atomically.
/// Returns `Ok(true)` if this event is a **duplicate** (already processed), `Ok(false)` if new.
///
/// Key rules:
/// - With `tool_use_id`: `(harness, session_id, event, tool_use_id)` (exact match within TTL)
/// - Without `tool_use_id`: `(session_id, event, args_hash)` within a 2-second window
pub fn check_and_record_dedupe(
    repo: &GitRepoPaths,
    harness: &str,
    session_id: &str,
    event: &str,
    tool_use_id: Option<&str>,
    args_hash: &str,
    now_ms: i64,
) -> Result<bool> {
    let mut ledger = DedupeLedger::load(repo);
    // Prune expired keys (>1h old)
    let cutoff = now_ms - DEDUPE_TTL_MS;
    ledger.seen.retain(|_, ts| *ts >= cutoff);

    let tid = tool_use_id.map(str::trim).filter(|s| !s.is_empty());
    let (key, window_ms) = if let Some(id) = tid {
        (
            format!("id:{harness}|{session_id}|{event}|{id}"),
            DEDUPE_TTL_MS,
        )
    } else {
        (
            format!("win:{session_id}|{event}|{args_hash}"),
            DEDUPE_WINDOW_MS,
        )
    };

    if let Some(&prev_ms) = ledger.seen.get(&key) {
        if now_ms - prev_ms <= window_ms {
            return Ok(true);
        }
    }

    ledger.seen.insert(key, now_ms);
    ledger.save(repo)?;
    Ok(false)
}

// ============================================================================
// 4. Worktree failure, delivery and revert ledgers
// ============================================================================

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialOrd, Ord, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    CargoCheck,
    CargoBuild,
    CargoTest,
    #[serde(rename = "javascript_build")]
    JavaScriptBuild,
    #[serde(rename = "javascript_test")]
    JavaScriptTest,
    Shell,
}

impl FailureKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::CargoCheck => "Rust check",
            Self::CargoBuild => "Rust build",
            Self::CargoTest => "Rust tests",
            Self::JavaScriptBuild => "JavaScript build",
            Self::JavaScriptTest => "JavaScript tests",
            Self::Shell => "Shell failure",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialOrd, Ord, PartialEq, Eq)]
pub struct FailureLocation {
    pub path: String,
    pub line: usize,
    pub column: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FailureRecord {
    pub kind: FailureKind,
    pub exit_code: i32,
    pub diagnostic_code: Option<String>,
    pub location: Option<FailureLocation>,
    pub occurrences: u32,
    pub(crate) recent_ats: Vec<i64>,
    pub(crate) source_modified_ns: Option<u64>,
    pub(crate) harness: String,
    pub(crate) session_hash: String,
    pub(crate) at: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FailuresLedger {
    #[serde(default)]
    pub entries: BTreeMap<String, FailureRecord>,
}

impl FailuresLedger {
    pub fn path(repo: &GitRepoPaths) -> PathBuf {
        // Keep legacy failures.json outside all reads, writes, and migration.
        muninn_dir(repo).join("failure-signals-v1.json")
    }

    pub fn load(repo: &GitRepoPaths) -> Self {
        load_json_or_default(&Self::path(repo))
    }

    pub(crate) fn update<T>(
        repo: &GitRepoPaths,
        edit: impl FnOnce(&mut Self) -> (T, bool),
    ) -> Result<T> {
        let path = Self::path(repo);
        fs::create_dir_all(muninn_dir(repo))?;
        let lock = File::options()
            .write(true)
            .create(true)
            .truncate(false)
            .open(path.with_extension("lock"))?;
        lock.lock()?;
        let mut ledger = Self::load(repo);
        let (output, changed) = edit(&mut ledger);
        if changed {
            save_json_evicted(&path, &mut ledger, |ledger, count| {
                evict_oldest_from_map(&mut ledger.entries, count, |v| v.at)
            })?;
        }
        Ok(output)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeliveredEntry {
    pub hash: String,
    pub at: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DeliveredLedger {
    #[serde(default)]
    pub sessions: BTreeMap<String, DeliveredEntry>,
    /// Tracks deny-once keys `(session_id, path, hunks_hash)` already shown.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub denied_once: BTreeMap<String, i64>,
    /// Tracks which sessions have already received their initial blackbox (3.4).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub blackbox_sessions: BTreeMap<String, i64>,
    /// Tracks repo-relative files edited per session (for 3.5 co-change suppression).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub session_touched: BTreeMap<String, Vec<String>>,
    /// Tracks `(session_id, src, partner)` co-change reminders already emitted (3.5).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub cochange_reminded: BTreeMap<String, i64>,
    /// Tracks `(session_id, rel_path, anchor)` revert notices already injected (3.3).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub revert_reminded: BTreeMap<String, i64>,
    /// Tracks `(session_id, rel_path)` sibling-worktree parallel-edit reminders already emitted (4.2b).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub sibling_reminded: BTreeMap<String, i64>,
}

impl DeliveredLedger {
    pub fn path(repo: &GitRepoPaths) -> PathBuf {
        muninn_dir(repo).join("delivered.json")
    }

    pub fn load(repo: &GitRepoPaths) -> Self {
        load_json_or_default(&Self::path(repo))
    }

    pub fn save(&mut self, repo: &GitRepoPaths) -> Result<()> {
        let p = Self::path(repo);
        save_json_evicted(&p, self, |ledger, count| {
            let n = evict_oldest_from_map(&mut ledger.sessions, count, |v| v.at);
            if n > 0 {
                return n;
            }
            let n2 = evict_oldest_from_map(&mut ledger.denied_once, count, |&ts| ts);
            if n2 > 0 {
                return n2;
            }
            let n3 = evict_oldest_from_map(&mut ledger.blackbox_sessions, count, |&ts| ts);
            if n3 > 0 {
                return n3;
            }
            let n4 = evict_oldest_from_map(&mut ledger.cochange_reminded, count, |&ts| ts);
            if n4 > 0 {
                return n4;
            }
            let n5 = evict_oldest_from_map(&mut ledger.revert_reminded, count, |&ts| ts);
            if n5 > 0 {
                return n5;
            }
            let n6 = evict_oldest_from_map(&mut ledger.sibling_reminded, count, |&ts| ts);
            if n6 > 0 {
                return n6;
            }
            if !ledger.session_touched.is_empty() {
                if let Some(first_k) = ledger.session_touched.keys().next().cloned() {
                    ledger.session_touched.remove(&first_k);
                    return 1;
                }
            }
            0
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RevertRecord {
    pub rel_path: String,
    pub reason: String,
    pub anchor: String,
    pub at: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RevertsLedger {
    #[serde(default)]
    pub entries: Vec<RevertRecord>,
}

impl RevertsLedger {
    pub fn path(repo: &GitRepoPaths) -> PathBuf {
        muninn_dir(repo).join("reverts.json")
    }

    pub fn load(repo: &GitRepoPaths) -> Self {
        load_json_or_default(&Self::path(repo))
    }

    pub fn save(&mut self, repo: &GitRepoPaths) -> Result<()> {
        let p = Self::path(repo);
        save_json_evicted(&p, self, |ledger, count| {
            if ledger.entries.is_empty() {
                return 0;
            }
            let mut indexed: Vec<(i64, usize)> = ledger
                .entries
                .iter()
                .enumerate()
                .map(|(i, r)| (r.at, i))
                .collect();
            indexed.sort_by_key(|&(at, idx)| (at, idx));
            let take = count.min(indexed.len());
            let mut drop_indices: Vec<usize> =
                indexed.into_iter().take(take).map(|(_, i)| i).collect();
            drop_indices.sort_unstable_by(|a, b| b.cmp(a));
            for i in drop_indices {
                ledger.entries.remove(i);
            }
            take
        })
    }
}
