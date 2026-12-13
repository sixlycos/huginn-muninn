#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::OnceLock;

use chrono::Utc;
use regex::Regex;

use crate::drift::{classify_drift, format_hunk_range, hunk_survives_in_source, Drift, Hunk};
use crate::git_store::{
    compute_blob_oid, discover_sibling_worktrees, read_head_and_branch, read_head_file_blob,
    read_loose_head_blob_oid, GitRepoPaths,
};
use crate::ledger::{
    repo_relative_path, DeliveredLedger, FailureRecord, FailuresLedger, RevertRecord,
    RevertsLedger, WritesLedger,
};

const DENY_REASON_MAX_CHARS: usize = 400;
const BLACKBOX_MAX_CHARS: usize = 600;
const PIN_MAX_CHARS: usize = 120;
const FAILURE_LINE_MAX_CHARS: usize = 200;
const FAILURE_TTL_SECS: i64 = 24 * 3600;
const WALL_HIT_WINDOW_SECS: i64 = 20 * 60;
const WALL_HIT_THRESHOLD: usize = 3;
const STALE_LEDGER_TTL_SECS: i64 = 72 * 3600;

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

fn normalize_lf(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\r' && i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
            out.push(b'\n');
            i += 2;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out
}

fn hunks_hash(hunks: &[Hunk]) -> String {
    let mut hasher = blake3::Hasher::new();
    for h in hunks {
        hasher.update(h.anchor.as_bytes());
        hasher.update(&[0]);
    }
    hasher.finalize().to_hex().to_string()
}

// ============================================================================
// 3.1 Pre-edit overwrite guard (deny once) + 3.3 reverted-approach hint
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreEditGuardOutcome {
    /// Deny once with reason <= 400 chars.
    Deny { reason: String },
    /// Proceed with edit; carries observed external hunks for 3.2 post-edit overwrite check
    /// and an optional 1-line revert reminder for the file.
    Allow {
        external_by_rel: BTreeMap<String, Vec<Hunk>>,
        revert_hint: Option<String>,
    },
}

pub fn evaluate_pre_edit_guard(
    repo: &GitRepoPaths,
    session_id: &str,
    target_paths: &[PathBuf],
    can_block: bool,
) -> PreEditGuardOutcome {
    let now = Utc::now().timestamp();
    let writes = WritesLedger::load(repo);
    let mut delivered = DeliveredLedger::load(repo);
    let mut delivered_dirty = false;
    let mut external_by_rel: BTreeMap<String, Vec<Hunk>> = BTreeMap::new();

    for path in target_paths {
        let rel = repo_relative_path(repo, path);
        let Some(entry) = writes.entries.get(&rel) else {
            continue;
        };
        let Ok(disk) = fs::read(path) else {
            continue;
        };

        if let Drift::External(hunks) = classify_drift(&rel, &disk, entry, repo) {
            if hunks.is_empty() {
                continue;
            }

            // If external edit deleted an AI-written block, record in `reverts.json` (3.3).
            if hunks.iter().any(|h| h.first_line.starts_with("- ")) {
                let mut reverts = RevertsLedger::load(repo);
                let anchor = hunks[0].anchor.clone();
                let already = reverts
                    .entries
                    .iter()
                    .any(|r| r.rel_path == rel && r.anchor == anchor);
                if !already {
                    reverts.entries.push(RevertRecord {
                        rel_path: rel.clone(),
                        reason: "external_reverted_ai_edit".to_string(),
                        anchor,
                        at: now,
                    });
                    let _ = reverts.save(repo);
                }
            }

            let hh = hunks_hash(&hunks);
            let deny_key = format!("{session_id}|{rel}|{hh}");
            if can_block && !delivered.denied_once.contains_key(&deny_key) {
                delivered.denied_once.insert(deny_key, now);
                let _ = delivered.save(repo);

                let first = &hunks[0];
                let range = format_hunk_range(first);
                let snippet = truncate_chars(&first.first_line, 120);
                let reason = format!(
                    "File changed outside any agent since the last AI write: {range} ({snippet}). Re-read the file and keep these lines unless the user asked otherwise. Retry the edit to proceed."
                );
                return PreEditGuardOutcome::Deny {
                    reason: truncate_chars(&reason, DENY_REASON_MAX_CHARS),
                };
            }

            external_by_rel.insert(rel, hunks);
        }
    }

    // Check `reverts.json` for a recent reverted AI approach on any target file (3.3)
    let mut revert_hint: Option<String> = None;
    let reverts = RevertsLedger::load(repo);
    if !reverts.entries.is_empty() {
        for path in target_paths {
            let rel = repo_relative_path(repo, path);
            if let Some(rec) = reverts
                .entries
                .iter()
                .rev()
                .find(|r| r.rel_path == rel && now - r.at <= FAILURE_TTL_SECS)
            {
                let rem_key = format!("{session_id}|{rel}|{}", rec.anchor);
                if let std::collections::btree_map::Entry::Vacant(e) =
                    delivered.revert_reminded.entry(rem_key)
                {
                    e.insert(now);
                    delivered_dirty = true;
                    revert_hint = Some(format!(
                        "Note: a prior AI change in `{rel}` was reverted ({}); avoid repeating that approach unless asked.",
                        rec.reason
                    ));
                    break;
                }
            }
        }
    }

    if delivered_dirty {
        let _ = delivered.save(repo);
    }

    PreEditGuardOutcome::Allow {
        external_by_rel,
        revert_hint,
    }
}

// ============================================================================
// 3.2 Post-edit overwrite detection
// ============================================================================

pub fn detect_post_edit_overwrites(
    repo: &GitRepoPaths,
    rel_path: &str,
    new_source: &str,
    pre_external_hunks: &[Hunk],
) -> Vec<String> {
    if pre_external_hunks.is_empty() {
        return Vec::new();
    }
    let now = Utc::now().timestamp();
    let mut warnings = Vec::new();
    let mut reverts: Option<RevertsLedger> = None;

    for hunk in pre_external_hunks {
        if !hunk_survives_in_source(hunk, new_source) {
            let range = format_hunk_range(hunk);
            warnings.push(format!(
                "You just removed externally-written lines {range}; restore them unless intentional (undo: muninn undo)."
            ));
            let ledger = reverts.get_or_insert_with(|| RevertsLedger::load(repo));
            ledger.entries.push(RevertRecord {
                rel_path: rel_path.to_string(),
                reason: "ai_overwrote_external".to_string(),
                anchor: hunk.anchor.clone(),
                at: now,
            });
        }
    }

    if let Some(mut ledger) = reverts {
        let _ = ledger.save(repo);
    }
    warnings
}

// ============================================================================
// 3.3 Shell command failures & repeated wall-hitting
// ============================================================================

pub fn scrub_secrets(input: &str) -> String {
    static SECRET_PATTERNS: OnceLock<Vec<(Regex, &'static str)>> = OnceLock::new();
    let patterns = SECRET_PATTERNS.get_or_init(|| {
        vec![
            (
                Regex::new(r"\bsk-(?:proj-|ant-api\d+-|live_|test_)?[A-Za-z0-9_\-]{16,}\b")
                    .unwrap(),
                "[REDACTED_KEY]",
            ),
            (
                Regex::new(r"\b(?:ghp|gho|ghu|ghs|github_pat)_[A-Za-z0-9_]{16,}\b").unwrap(),
                "[REDACTED_GH_TOKEN]",
            ),
            (
                Regex::new(r"\bAKIA[0-9A-Z]{16}\b").unwrap(),
                "[REDACTED_AWS_KEY]",
            ),
            (
                Regex::new(r"(?i)\bBearer\s+[A-Za-z0-9._\-]{12,}").unwrap(),
                "Bearer [REDACTED]",
            ),
            (
                Regex::new(
                    r"(?i)\b(password|passwd|pwd|secret|token|api[_-]?key)\s*[:=]\s*[^\s'\x22;,\)]+",
                )
                .unwrap(),
                "$1=[REDACTED]",
            ),
            (
                Regex::new(r#"(?i)\b(admin|root)/[^\s,\)\]"';]{4,}"#).unwrap(),
                "$1/[REDACTED]",
            ),
        ]
    });

    let mut out = input.to_string();
    for (re, repl) in patterns {
        out = re.replace_all(&out, *repl).into_owned();
    }
    out
}

pub fn normalize_shell_command(cmd: &str) -> String {
    static WIN_ABS: OnceLock<Regex> = OnceLock::new();
    static POSIX_ABS: OnceLock<Regex> = OnceLock::new();
    static TIMESTAMP: OnceLock<Regex> = OnceLock::new();

    let win_re = WIN_ABS.get_or_init(|| Regex::new(r"[A-Za-z]:\\[^\s'\x22]+").unwrap());
    let posix_re = POSIX_ABS.get_or_init(|| {
        Regex::new(r"(?:^|[\s=])(/(?:Users|home|tmp|var|opt|etc|mnt|private)/[^\s'\x22]+)").unwrap()
    });
    let ts_re = TIMESTAMP.get_or_init(|| {
        Regex::new(
            r"\b\d{4}-\d{2}-\d{2}(?:[T ]\d{2}:\d{2}:\d{2}(?:\.\d+)?Z?)?\b|\b\d{2}:\d{2}:\d{2}\b",
        )
        .unwrap()
    });

    let s = scrub_secrets(cmd);
    let s = win_re.replace_all(&s, "<PATH>");
    let s = posix_re.replace_all(&s, " <PATH>");
    let s = ts_re.replace_all(&s, "<TS>");
    let collapsed = s.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_chars(&collapsed, 160)
}

fn extract_error_tail(raw_error: &str) -> Vec<String> {
    static ERR_RE: OnceLock<Regex> = OnceLock::new();
    let re = ERR_RE.get_or_init(|| Regex::new(r"error|Error|FAILED|panic").unwrap());

    let matched: Vec<String> = raw_error
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && re.is_match(l))
        .map(|l| truncate_chars(&scrub_secrets(l), FAILURE_LINE_MAX_CHARS))
        .collect();

    if !matched.is_empty() {
        let start = matched.len().saturating_sub(3);
        return matched[start..].to_vec();
    }

    raw_error
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(|l| vec![truncate_chars(&scrub_secrets(l), FAILURE_LINE_MAX_CHARS)])
        .unwrap_or_default()
}

fn extract_mentioned_file_hashes(repo: &GitRepoPaths, raw_error: &str) -> BTreeMap<String, String> {
    static FILE_RE: OnceLock<Regex> = OnceLock::new();
    let re = FILE_RE.get_or_init(|| {
        Regex::new(r"([A-Za-z0-9_./\\-]+\.(?:rs|ts|tsx|js|jsx|py|go|toml|json|yaml|yml|vue|svelte|astro))\b")
            .unwrap()
    });

    let mut out = BTreeMap::new();
    for cap in re.captures_iter(raw_error) {
        let cand = cap[1].replace('\\', "/");
        let trimmed = cand.trim_start_matches("./");
        let full = repo.repo_top.join(trimmed);
        if full.is_file() {
            if let Ok(bytes) = fs::read(&full) {
                let rel = repo_relative_path(repo, &full);
                out.insert(rel, blake3::hash(&bytes).to_hex().to_string());
                if out.len() >= 8 {
                    break;
                }
            }
        }
    }
    out
}

/// Parse exit code from Claude `PostToolUseFailure` `error` first line (`Exit code N`), if present.
pub fn parse_claude_exit_code(error_text: &str) -> Option<i32> {
    static EXIT_RE: OnceLock<Regex> = OnceLock::new();
    let re = EXIT_RE.get_or_init(|| Regex::new(r"(?i)^exit\s+code\s+(-?\d+)").unwrap());
    let first_line = error_text.lines().next()?.trim();
    let cap = re.captures(first_line)?;
    cap[1].parse::<i32>().ok()
}

/// Parse deterministic exit code + output tail from AGY CLI `PostToolUse(run_command)` `result`
/// field (live capture v1.5.28 format: `"Command exited with code N.\n\n..."`).
pub fn parse_agy_command_result(result_text: &str) -> Option<(i32, &str)> {
    static AGY_EXIT_RE: OnceLock<Regex> = OnceLock::new();
    let re = AGY_EXIT_RE
        .get_or_init(|| Regex::new(r"(?i)^command\s+exited\s+with\s+code\s+(-?\d+)\.?$").unwrap());
    let (first_line, rest) = match result_text.split_once('\n') {
        Some((l, r)) => (l.trim(), r.trim()),
        None => (result_text.trim(), ""),
    };
    let cap = re.captures(first_line)?;
    let code = cap[1].parse::<i32>().ok()?;
    Some((code, rest))
}

/// Remove failures older than 24 h or whose mentioned source files changed on disk.
pub fn prune_stale_failures(repo: &GitRepoPaths, ledger: &mut FailuresLedger, now_ts: i64) -> bool {
    let before = ledger.entries.len();
    ledger.entries.retain(|_, rec| {
        if now_ts - rec.at > FAILURE_TTL_SECS {
            return false;
        }
        for (rel, recorded_hash) in &rec.mentioned_file_hashes {
            let full = repo.repo_top.join(rel);
            let Ok(bytes) = fs::read(&full) else {
                return false;
            };
            let cur_hash = blake3::hash(&bytes).to_hex().to_string();
            if &cur_hash != recorded_hash {
                return false;
            }
        }
        true
    });
    ledger.entries.len() != before
}

/// Record a confirmed shell failure (only called on harnesses with deterministic exit/error signals).
/// Returns a wall-hit warning line if the same `(normalized_cmd, signature_hash)` occurred >= 3x in 20 min.
#[allow(clippy::too_many_arguments)]
pub fn record_shell_failure(
    repo: &GitRepoPaths,
    harness: &str,
    session_id: &str,
    raw_command: &str,
    exit_code: i32,
    raw_error: &str,
    now_ts: i64,
) -> Option<String> {
    let norm_cmd = normalize_shell_command(raw_command);
    if norm_cmd.is_empty() {
        return None;
    }
    let tail = extract_error_tail(raw_error);
    let sig_input = format!("{norm_cmd}\n{}", tail.join("\n"));
    let sig_hash = blake3::hash(sig_input.as_bytes()).to_hex().to_string();
    let key = format!("{norm_cmd}|{}", &sig_hash[..16]);
    let mentioned = extract_mentioned_file_hashes(repo, raw_error);

    let mut ledger = FailuresLedger::load(repo);
    prune_stale_failures(repo, &mut ledger, now_ts);

    let rec = ledger.entries.entry(key).or_insert_with(|| FailureRecord {
        command: norm_cmd.clone(),
        exit_code,
        signature_hash: sig_hash.clone(),
        stderr_tail: tail.clone(),
        occurrences: 0,
        recent_ats: Vec::new(),
        mentioned_file_hashes: mentioned.clone(),
        harness: harness.to_string(),
        session_id: session_id.to_string(),
        first_at: now_ts,
        at: now_ts,
    });

    rec.exit_code = exit_code;
    rec.stderr_tail = tail;
    rec.mentioned_file_hashes = mentioned;
    rec.harness = harness.to_string();
    rec.session_id = session_id.to_string();
    rec.at = now_ts;
    rec.occurrences = rec.occurrences.saturating_add(1);
    rec.recent_ats
        .retain(|&ts| now_ts - ts <= WALL_HIT_WINDOW_SECS);
    rec.recent_ats.push(now_ts);

    let count_20m = rec.recent_ats.len();
    let sig_summary = rec
        .stderr_tail
        .last()
        .cloned()
        .unwrap_or_else(|| format!("exit {exit_code}"));
    let warning = if count_20m >= WALL_HIT_THRESHOLD {
        let sig_short = truncate_chars(&format!("{norm_cmd} ({sig_summary})"), 140);
        Some(format!(
            "Same failure {count_20m}x in 20 min: {sig_short}. Change approach before retrying."
        ))
    } else {
        None
    };

    let _ = ledger.save(repo);
    warning
}

/// Clear all recorded failures matching the same normalized command after an exit-0 success.
pub fn clear_shell_failure_on_success(repo: &GitRepoPaths, raw_command: &str) {
    let norm_cmd = normalize_shell_command(raw_command);
    if norm_cmd.is_empty() {
        return;
    }
    let mut ledger = FailuresLedger::load(repo);
    let before = ledger.entries.len();
    ledger.entries.retain(|_, rec| rec.command != norm_cmd);
    if ledger.entries.len() != before {
        let _ = ledger.save(repo);
    }
}

// ============================================================================
// 4.2b Sibling worktree parallel-edit detection (pure Rust, 0 git spawns, <5 ms)
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SiblingWorktreeEdit {
    pub worktree_name: String,
    pub branch: String,
    pub path: String,
    pub harness: String,
    pub at: i64,
}

fn is_sibling_write_still_uncommitted(
    sibling_repo: &GitRepoPaths,
    rel_path: &str,
    entry: &crate::ledger::WriteEntry,
) -> bool {
    let full = sibling_repo.repo_top.join(rel_path);
    let disk_opt = fs::read(&full).ok();

    if let Some(head_blob_oid) = read_loose_head_blob_oid(sibling_repo, rel_path) {
        if head_blob_oid == entry.agent_blob_oid {
            return false;
        }
        if let Some(disk) = disk_opt.as_ref() {
            let disk_oid = compute_blob_oid(disk);
            if disk_oid == head_blob_oid {
                return false;
            }
            let lf_oid = compute_blob_oid(&normalize_lf(disk));
            if lf_oid == head_blob_oid {
                return false;
            }
        }
        return true;
    }

    // If loose object lookup couldn't inspect HEAD (e.g. packed objects or new untracked file),
    // check whether the file still exists in the sibling worktree and HEAD didn't replace it.
    let Some(disk) = disk_opt else {
        return false;
    };
    let (cur_head, _) = read_head_and_branch(sibling_repo);
    if let Some(ch) = cur_head.as_deref() {
        if !entry.head_oid.is_empty() && ch != entry.head_oid {
            // HEAD moved and objects are packed: treat as committed only if disk matches agent blob
            // isn't possible to confirm without git; conservatively assume committed if HEAD moved
            // and loose lookup couldn't prove dirty, unless disk still matches recorded agent blob.
            let disk_oid = compute_blob_oid(&disk);
            if disk_oid != entry.agent_blob_oid {
                return false;
            }
        }
    }
    true
}

/// Read-only list of all uncommitted AI writes (<24 h) in sibling worktrees sharing `common_git_dir`.
/// Used both by `cm status --json` (4.2a) and PreToolUse reminders (4.2b). Spawns 0 git processes.
pub fn list_sibling_worktree_edits(repo: &GitRepoPaths, now_ts: i64) -> Vec<SiblingWorktreeEdit> {
    let siblings = discover_sibling_worktrees(repo);
    let mut results = Vec::new();
    for sib in siblings {
        let writes = WritesLedger::load(&sib.repo);
        if writes.entries.is_empty() {
            continue;
        }
        let (_, cur_branch) = read_head_and_branch(&sib.repo);
        for (rel, entry) in &writes.entries {
            if now_ts - entry.at > FAILURE_TTL_SECS {
                continue;
            }
            if !is_sibling_write_still_uncommitted(&sib.repo, rel, entry) {
                continue;
            }
            let branch = if !cur_branch.is_empty() {
                cur_branch.clone()
            } else if !entry.branch.is_empty() {
                entry.branch.clone()
            } else {
                "HEAD".to_string()
            };
            results.push(SiblingWorktreeEdit {
                worktree_name: sib.name.clone(),
                branch,
                path: rel.clone(),
                harness: entry.harness.clone(),
                at: entry.at,
            });
        }
    }
    results.sort_by(|a, b| b.at.cmp(&a.at).then_with(|| a.path.cmp(&b.path)));
    results
}

/// PreToolUse sibling-worktree parallel-edit reminder (4.2b).
/// - Pure JSON + loose git object read (0 git spawns, < 5 ms).
/// - Never denies; reminds once per `(session_id, rel_path)`; ignores records > 24 h or committed.
pub fn check_sibling_worktree_reminder(
    repo: &GitRepoPaths,
    session_id: &str,
    target_paths: &[PathBuf],
    now_ts: i64,
) -> Option<String> {
    if target_paths.is_empty() {
        return None;
    }
    let siblings = discover_sibling_worktrees(repo);
    if siblings.is_empty() {
        return None;
    }

    let target_rels: Vec<String> = target_paths
        .iter()
        .map(|p| repo_relative_path(repo, p))
        .collect();
    let mut delivered = DeliveredLedger::load(repo);

    for sib in siblings {
        let writes = WritesLedger::load(&sib.repo);
        if writes.entries.is_empty() {
            continue;
        }
        let (_, cur_branch) = read_head_and_branch(&sib.repo);
        for rel in &target_rels {
            let Some(entry) = writes.entries.get(rel) else {
                continue;
            };
            if now_ts - entry.at > FAILURE_TTL_SECS {
                continue;
            }
            if !is_sibling_write_still_uncommitted(&sib.repo, rel, entry) {
                continue;
            }
            let rem_key = format!("{session_id}|{rel}");
            if delivered.sibling_reminded.contains_key(&rem_key) {
                continue;
            }
            delivered.sibling_reminded.insert(rem_key, now_ts);
            let _ = delivered.save(repo);
            let branch = if !cur_branch.is_empty() {
                cur_branch
            } else if !entry.branch.is_empty() {
                entry.branch.clone()
            } else {
                "HEAD".to_string()
            };
            return Some(format!(
                "Another agent (worktree {}, branch {branch}) has uncommitted edits to this file; expect a merge conflict.",
                sib.name
            ));
        }
    }
    None
}

// ============================================================================
// 5.1 Branch-scoped one-liner pin (`muninn pin "<one-liner>"`, <= 120 chars)
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PinRecord {
    pub branch: String,
    pub text: String,
    pub at: i64,
}

fn pin_file_path(repo: &GitRepoPaths) -> PathBuf {
    crate::ledger::muninn_dir(repo).join("pin.json")
}

/// Write a single-line branch-scoped pin (<= 120 chars) into `<git-dir>/muninn/pin.json`.
pub fn write_branch_pin(repo: &GitRepoPaths, raw_text: &str) -> anyhow::Result<(PathBuf, String)> {
    let collapsed = scrub_secrets(&raw_text.split_whitespace().collect::<Vec<_>>().join(" "));
    if collapsed.is_empty() {
        anyhow::bail!("Pin note cannot be empty (use `muninn pin --clear` to clear).");
    }
    let text = truncate_chars(&collapsed, PIN_MAX_CHARS);
    let (_, branch_raw) = read_head_and_branch(repo);
    let branch = if branch_raw.is_empty() {
        "HEAD".to_string()
    } else {
        branch_raw
    };
    let rec = PinRecord {
        branch,
        text: text.clone(),
        at: Utc::now().timestamp(),
    };
    let path = pin_file_path(repo);
    crate::ledger::atomic_write_bytes(&path, &serde_json::to_vec(&rec)?)?;
    Ok((path, text))
}

/// Read the active branch pin ONLY when it matches the current Git branch (<= 120 chars).
pub fn read_active_pin(repo: &GitRepoPaths) -> Option<String> {
    let raw = fs::read_to_string(pin_file_path(repo)).ok()?;
    let rec: PinRecord = serde_json::from_str(&raw).ok()?;
    let (_, cur_branch_raw) = read_head_and_branch(repo);
    let cur_branch = if cur_branch_raw.is_empty() {
        "HEAD"
    } else {
        cur_branch_raw.as_str()
    };
    if rec.branch != cur_branch {
        return None;
    }
    let clean = rec.text.trim();
    (!clean.is_empty()).then(|| truncate_chars(clean, PIN_MAX_CHARS))
}

/// Clear the active branch pin file if present.
pub fn clear_branch_pin(repo: &GitRepoPaths) -> anyhow::Result<bool> {
    let path = pin_file_path(repo);
    if path.is_file() {
        fs::remove_file(&path)?;
        return Ok(true);
    }
    Ok(false)
}

// ============================================================================
// 3.4 New-session blackbox (<= 600 chars, clean branch = None / `{}`)
// ============================================================================

/// Build the first-appearance session blackbox for `session_id`.
/// - Returns `None` if `session_id` was already initialized or if no cross-session signals exist.
/// - Evicts committed files (`disk == HEAD:path`) and wipes ledger if untouched >= 72h & HEAD moved.
/// - Excludes entries written by `session_id` itself.
/// - Priority order & caps: External hunks (<= 3) -> Active failures (<= 1) -> Recent AI-edited files (<= 5),
///   strictly capped at `<= 600` characters.
pub fn build_session_blackbox(
    repo: &GitRepoPaths,
    session_id: &str,
    now_ts: i64,
) -> Option<String> {
    let mut delivered = DeliveredLedger::load(repo);
    if delivered.blackbox_sessions.contains_key(session_id) {
        return None;
    }
    delivered
        .blackbox_sessions
        .insert(session_id.to_string(), now_ts);
    let _ = delivered.save(repo);

    // 1. Load & evict stale entries from `writes.json`
    let mut writes = WritesLedger::load(repo);
    let mut writes_dirty = false;
    let (cur_head_opt, _) = read_head_and_branch(repo);

    if let Some(latest_entry) = writes.entries.values().max_by_key(|e| e.at) {
        let stale_72h = now_ts - latest_entry.at >= STALE_LEDGER_TTL_SECS;
        let head_moved = cur_head_opt
            .as_deref()
            .is_some_and(|h| !latest_entry.head_oid.is_empty() && h != latest_entry.head_oid);
        if stale_72h && head_moved {
            writes.entries.clear();
            writes_dirty = true;
        }
    }

    let mut to_remove = Vec::new();
    let mut ext_items: Vec<(i64, String)> = Vec::new();
    let mut recent_files: Vec<(i64, String, String)> = Vec::new(); // (at, harness, rel)

    let snapshot_entries: Vec<(String, crate::ledger::WriteEntry)> = writes
        .entries
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();

    for (rel, entry) in snapshot_entries {
        let full = repo.repo_top.join(&rel);
        let Ok(disk) = fs::read(&full) else {
            to_remove.push(rel);
            continue;
        };

        // Committed check: disk == HEAD:path -> delete ledger entry!
        if let Some(head_bytes) = read_head_file_blob(repo, &rel) {
            if disk == head_bytes || normalize_lf(&disk) == normalize_lf(&head_bytes) {
                to_remove.push(rel);
                continue;
            }
        }

        // Never echo back entries written by the same session
        if entry.session_id == session_id {
            continue;
        }

        match classify_drift(&rel, &disk, &entry, repo) {
            Drift::GitOp => {
                to_remove.push(rel);
            }
            Drift::External(hunks) if !hunks.is_empty() => {
                let first = &hunks[0];
                let range = format_hunk_range(first);
                let snippet = truncate_chars(&first.first_line, 60);
                ext_items.push((entry.at, format!("- Ext `{rel}` {range}: {snippet}")));
            }
            _ => {
                recent_files.push((entry.at, entry.harness.clone(), rel));
            }
        }
    }

    if !to_remove.is_empty() {
        for k in to_remove {
            writes.entries.remove(&k);
        }
        writes_dirty = true;
    }
    if writes_dirty {
        let _ = writes.save(repo);
    }

    // 2. Load & prune `failures.json`
    let mut failures = FailuresLedger::load(repo);
    if prune_stale_failures(repo, &mut failures, now_ts) {
        let _ = failures.save(repo);
    }

    // Priority 1: External hunks <= 3 (most recent first)
    ext_items.sort_by(|a, b| b.0.cmp(&a.0));
    let top_ext: Vec<String> = ext_items.into_iter().take(3).map(|(_, s)| s).collect();

    // Priority 2: Active shell failure <= 1 (from another session)
    let top_fail: Option<String> = failures
        .entries
        .values()
        .filter(|f| f.session_id != session_id)
        .max_by_key(|f| f.at)
        .map(|f| {
            let err_line = f
                .stderr_tail
                .last()
                .map(|s| truncate_chars(s, 80))
                .unwrap_or_else(|| format!("exit {}", f.exit_code));
            let cmd_short = truncate_chars(&f.command, 60);
            format!("- Fail({}x) `{cmd_short}`: {err_line}", f.occurrences)
        });

    // Priority 3: Uncommitted AI-edited files <= 5 (most recent first)
    recent_files.sort_by(|a, b| b.0.cmp(&a.0));
    let top_recent: Vec<String> = recent_files
        .into_iter()
        .take(5)
        .map(|(_, harness, rel)| format!("{rel} ({harness})"))
        .collect();

    let active_pin = read_active_pin(repo);
    assemble_blackbox(active_pin, top_ext, top_fail, top_recent)
}

fn assemble_blackbox(
    active_pin: Option<String>,
    top_ext: Vec<String>,
    top_fail: Option<String>,
    top_recent: Vec<String>,
) -> Option<String> {
    if active_pin.is_none() && top_ext.is_empty() && top_fail.is_none() && top_recent.is_empty() {
        return None;
    }

    // Assemble in strict priority order within BLACKBOX_MAX_CHARS (<= 600 chars):
    // Pin (highest) -> External hunks (<= 3) -> Active failure (<= 1) -> Uncommitted AI edits (<= 5)
    let header = "[Muninn Workspace State]";
    let mut lines: Vec<String> = vec![header.to_string()];
    let mut current_len = header.chars().count();

    let mut push_line = |line: String, min_avail: usize| -> bool {
        let add = 1 + line.chars().count();
        if current_len + add <= BLACKBOX_MAX_CHARS {
            current_len += add;
            lines.push(line);
            return true;
        }
        let avail = BLACKBOX_MAX_CHARS.saturating_sub(current_len + 1);
        if avail >= min_avail {
            let trunc = truncate_chars(&line, avail);
            current_len += 1 + trunc.chars().count();
            lines.push(trunc);
        }
        false
    };

    if let Some(pin) = active_pin {
        let _ = push_line(format!("- Pin: {pin}"), 16);
    }

    for ext in top_ext {
        if !push_line(ext, 24) {
            break;
        }
    }

    if let Some(fail) = top_fail {
        let _ = push_line(fail, 24);
    }

    if !top_recent.is_empty() {
        let recent_line = format!("- Uncommitted AI edits: {}", top_recent.join(", "));
        let _ = push_line(recent_line, 28);
    }

    if lines.len() <= 1 {
        return None;
    }
    let out = lines.join("\n");
    Some(truncate_chars(&out, BLACKBOX_MAX_CHARS))
}

// ============================================================================
// 4.2a Read-only worktree status collector (`cm status --json [--path <wt>]`)
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ExternalChangeStatus {
    pub path: String,
    pub ranges: Vec<String>,
    pub snippet: String,
    pub last_ai_harness: String,
    pub last_ai_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct OpenFailureStatus {
    pub command: String,
    pub exit_code: i32,
    pub occurrences: u32,
    pub stderr_tail: Vec<String>,
    pub harness: String,
    pub at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RecentDenialStatus {
    pub session_id: String,
    pub path: String,
    pub at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct CochangeStatsStatus {
    pub tracked_pairs: usize,
    pub reminded_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct UncommittedWriteStatus {
    pub path: String,
    pub harness: String,
    pub branch: String,
    pub at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WorktreeStatusReport {
    pub schema_version: u32,
    pub version: String,
    pub updated_at: i64,
    pub workspace_path: String,
    pub is_git_repo: bool,
    pub branch: Option<String>,
    pub worktree_name: Option<String>,
    pub blackbox_preview: Option<String>,
    pub external_changes: Vec<ExternalChangeStatus>,
    pub open_failures: Vec<OpenFailureStatus>,
    pub recent_denials: Vec<RecentDenialStatus>,
    pub cochange_stats: CochangeStatsStatus,
    pub uncommitted_ai_writes: Vec<UncommittedWriteStatus>,
    pub sibling_worktrees: Vec<SiblingWorktreeEdit>,
}

/// Strictly read-only worktree status snapshot for `cm status --json` and Orca sidebar.
/// Never mutates `writes.json`, `delivered.json`, `failures.json`, or `cochange.bin`.
pub fn collect_worktree_status(
    repo: &GitRepoPaths,
    version: &str,
    now_ts: i64,
) -> WorktreeStatusReport {
    let (cur_head_opt, branch_raw) = read_head_and_branch(repo);
    let branch = (!branch_raw.is_empty()).then_some(branch_raw);
    let worktree_name = repo
        .repo_top
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .filter(|s| !s.is_empty());

    let writes = WritesLedger::load(repo);
    let stale_wiped = writes
        .entries
        .values()
        .max_by_key(|e| e.at)
        .is_some_and(|latest| {
            let stale_72h = now_ts - latest.at >= STALE_LEDGER_TTL_SECS;
            let head_moved = cur_head_opt
                .as_deref()
                .is_some_and(|h| !latest.head_oid.is_empty() && h != latest.head_oid);
            stale_72h && head_moved
        });

    let mut external_changes = Vec::new();
    let mut uncommitted_ai_writes = Vec::new();
    let mut ext_preview_items: Vec<(i64, String)> = Vec::new();
    let mut recent_preview_items: Vec<(i64, String, String)> = Vec::new();

    if !stale_wiped {
        for (rel, entry) in &writes.entries {
            let full = repo.repo_top.join(rel);
            let Ok(disk) = fs::read(&full) else {
                continue;
            };
            if let Some(head_bytes) = read_head_file_blob(repo, rel) {
                if disk == head_bytes || normalize_lf(&disk) == normalize_lf(&head_bytes) {
                    continue;
                }
            }
            match classify_drift(rel, &disk, entry, repo) {
                Drift::GitOp => continue,
                Drift::External(hunks) if !hunks.is_empty() => {
                    let ranges: Vec<String> = hunks.iter().map(format_hunk_range).collect();
                    let snippet = truncate_chars(&hunks[0].first_line, 100);
                    ext_preview_items.push((
                        entry.at,
                        format!(
                            "- Ext `{rel}` {}: {}",
                            ranges[0],
                            truncate_chars(&hunks[0].first_line, 60)
                        ),
                    ));
                    external_changes.push(ExternalChangeStatus {
                        path: rel.clone(),
                        ranges,
                        snippet,
                        last_ai_harness: entry.harness.clone(),
                        last_ai_at: entry.at,
                    });
                }
                _ => {
                    recent_preview_items.push((entry.at, entry.harness.clone(), rel.clone()));
                }
            }
            uncommitted_ai_writes.push(UncommittedWriteStatus {
                path: rel.clone(),
                harness: entry.harness.clone(),
                branch: entry.branch.clone(),
                at: entry.at,
            });
        }
    }

    external_changes.sort_by(|a, b| {
        b.last_ai_at
            .cmp(&a.last_ai_at)
            .then_with(|| a.path.cmp(&b.path))
    });
    uncommitted_ai_writes.sort_by(|a, b| b.at.cmp(&a.at).then_with(|| a.path.cmp(&b.path)));

    let mut failures = FailuresLedger::load(repo);
    let _ = prune_stale_failures(repo, &mut failures, now_ts);
    let mut open_failures: Vec<OpenFailureStatus> = failures
        .entries
        .values()
        .map(|f| OpenFailureStatus {
            command: f.command.clone(),
            exit_code: f.exit_code,
            occurrences: f.occurrences,
            stderr_tail: f.stderr_tail.clone(),
            harness: f.harness.clone(),
            at: f.at,
        })
        .collect();
    open_failures.sort_by(|a, b| b.at.cmp(&a.at).then_with(|| a.command.cmp(&b.command)));

    let delivered = DeliveredLedger::load(repo);
    let mut recent_denials: Vec<RecentDenialStatus> = delivered
        .denied_once
        .iter()
        .filter_map(|(k, &at)| {
            let mut parts = k.splitn(3, '|');
            let session_id = parts.next()?.to_string();
            let path = parts.next()?.to_string();
            Some(RecentDenialStatus {
                session_id,
                path,
                at,
            })
        })
        .collect();
    recent_denials.sort_by(|a, b| b.at.cmp(&a.at).then_with(|| a.path.cmp(&b.path)));
    recent_denials.truncate(10);

    let tracked_pairs = crate::cochange::CochangeCache::load(repo)
        .map(|c| c.partners.values().map(Vec::len).sum::<usize>() / 2)
        .unwrap_or(0);
    let cochange_stats = CochangeStatsStatus {
        tracked_pairs,
        reminded_count: delivered.cochange_reminded.len(),
    };

    let sibling_worktrees = list_sibling_worktree_edits(repo, now_ts);

    ext_preview_items.sort_by(|a, b| b.0.cmp(&a.0));
    let top_ext: Vec<String> = ext_preview_items
        .into_iter()
        .take(3)
        .map(|(_, s)| s)
        .collect();
    let top_fail: Option<String> = open_failures.first().map(|f| {
        let err_line = f
            .stderr_tail
            .last()
            .map(|s| truncate_chars(s, 80))
            .unwrap_or_else(|| format!("exit {}", f.exit_code));
        let cmd_short = truncate_chars(&f.command, 60);
        format!("- Fail({}x) `{cmd_short}`: {err_line}", f.occurrences)
    });
    recent_preview_items.sort_by(|a, b| b.0.cmp(&a.0));
    let top_recent: Vec<String> = recent_preview_items
        .into_iter()
        .take(5)
        .map(|(_, harness, rel)| format!("{rel} ({harness})"))
        .collect();
    let active_pin = read_active_pin(repo);
    let blackbox_preview = assemble_blackbox(active_pin, top_ext, top_fail, top_recent);

    WorktreeStatusReport {
        schema_version: 1,
        version: version.to_string(),
        updated_at: now_ts,
        workspace_path: repo.repo_top.to_string_lossy().replace('\\', "/"),
        is_git_repo: true,
        branch,
        worktree_name,
        blackbox_preview,
        external_changes,
        open_failures,
        recent_denials,
        cochange_stats,
        uncommitted_ai_writes,
        sibling_worktrees,
    }
}

#[cfg(test)]
mod tests {
    use super::scrub_secrets;

    #[test]
    fn scrub_secrets_redacts_inline_credentials_and_passwords() {
        let raw = "Router (admin/MySecretPass99), pwd=SuperSecret123, api_key:TopSecret456";
        let scrubbed = scrub_secrets(raw);
        assert!(!scrubbed.contains("MySecretPass99"));
        assert!(!scrubbed.contains("SuperSecret123"));
        assert!(!scrubbed.contains("TopSecret456"));
        assert!(scrubbed.contains("admin/[REDACTED]"));
        assert!(scrubbed.contains("pwd=[REDACTED]"));
        assert!(scrubbed.contains("api_key=[REDACTED]"));
    }
}
