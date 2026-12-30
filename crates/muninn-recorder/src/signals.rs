#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;
use std::time::UNIX_EPOCH;

use chrono::Utc;
use regex::Regex;

use crate::drift::{
    bytes_equal_exact_or_lf, classify_content, classify_drift, format_hunk_range, normalize_lf,
    Drift, Hunk, NormalizedSourceLines,
};
use crate::git_store::{
    compute_blob_oid, discover_sibling_worktrees, read_head_and_branch, read_head_blob_oid,
    read_head_file_blob, BlobReader, GitRepoPaths,
};
use crate::ledger::{
    repo_relative_path, DeliveredLedger, FailureKind, FailureLocation, FailureRecord,
    FailuresLedger, RevertRecord, RevertsLedger, WriteEntry, WritesLedger,
};

const DENY_REASON_MAX_CHARS: usize = 400;
pub const BLACKBOX_MAX_CHARS: usize = 600;
const PIN_MAX_CHARS: usize = 120;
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
        if let Ok(meta) = fs::symlink_metadata(path) {
            if entry.matches_disk_stat(&meta) {
                continue;
            }
        }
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
    let norm_source = NormalizedSourceLines::new(new_source);
    let now = Utc::now().timestamp();
    let mut warnings = Vec::new();
    let mut reverts: Option<RevertsLedger> = None;

    for hunk in pre_external_hunks {
        if !norm_source.hunk_survives(hunk) {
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
                Regex::new(r#"(?i)://(admin|root):[^\s/@,\)\]"';]{4,}@"#).unwrap(),
                "://$1:[REDACTED]@",
            ),
        ]
    });

    let mut out = input.to_string();
    for (re, repl) in patterns {
        out = re.replace_all(&out, *repl).into_owned();
    }
    out
}

/// Parse exit code from Claude `PostToolUseFailure` `error` first line (`Exit code N`), if present.
pub fn parse_claude_exit_code(error_text: &str) -> Option<i32> {
    static EXIT_RE: OnceLock<Regex> = OnceLock::new();
    let re = EXIT_RE.get_or_init(|| Regex::new(r"(?i)^exit\s+code\s+(-?\d+)$").unwrap());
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

/// Reserved for an unfulfilled explicit test request (not a failing test).
pub const VERIFY_INCOMPLETE: i32 = 4;
pub fn is_incomplete_verify(program: &str, subcommand: &str, exit: i32) -> bool {
    exit == VERIFY_INCOMPLETE
        && subcommand == "verify"
        && matches!(
            program.rsplit(['/', '\\']).next(),
            Some("muninn" | "muninn.exe" | "cm" | "cm.exe")
        )
}

fn has_unquoted_compound_operator(cmd: &str) -> bool {
    let mut quote: Option<char> = None;
    let mut chars = cmd.chars();
    while let Some(ch) = chars.next() {
        match quote {
            Some('\'') => {
                if ch == '\'' {
                    quote = None;
                }
            }
            Some('"') => {
                if ch == '"' {
                    quote = None;
                } else if ch == '\\' {
                    let _ = chars.next();
                } else if ch == '`' {
                    return true;
                }
            }
            Some(_) => {}
            None => match ch {
                '\'' | '"' => quote = Some(ch),
                '\\' => {
                    let _ = chars.next();
                }
                ';' | '|' | '&' | '\n' | '\r' | '`' | '>' | '<' => return true,
                _ => {}
            },
        }
    }
    false
}

pub fn classify_check(command: &str) -> FailureKind {
    let trimmed = command.trim();
    if trimmed.is_empty() || has_unquoted_compound_operator(trimmed) {
        return FailureKind::Shell;
    }
    let words = muninn_protocol::cortex::shell_words_split(trimmed);
    let mut idx = 0usize;
    while idx < words.len() {
        let tok = words[idx].as_str();
        if matches!(tok, "env" | "corepack") {
            idx += 1;
            continue;
        }
        if let Some((k, _)) = tok.split_once('=') {
            if !k.is_empty()
                && !k.starts_with('-')
                && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            {
                idx += 1;
                continue;
            }
        }
        break;
    }
    let Some(raw_prog) = words.get(idx) else {
        return FailureKind::Shell;
    };
    let base = raw_prog
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(raw_prog.as_str());
    let base_no_ver = base.split('@').next().unwrap_or(base);
    let prog = base_no_ver
        .strip_suffix(".exe")
        .or_else(|| base_no_ver.strip_suffix(".cmd"))
        .unwrap_or(base_no_ver)
        .to_ascii_lowercase();

    let rest = &words[idx + 1..];
    match prog.as_str() {
        "cargo" => {
            let mut sub_idx = 0usize;
            while sub_idx < rest.len() {
                let w = rest[sub_idx].as_str();
                if w.starts_with('+') {
                    sub_idx += 1;
                    continue;
                }
                if matches!(w, "--color" | "--config" | "-Z" | "-C") {
                    sub_idx += 2;
                    continue;
                }
                if w.starts_with('-') {
                    sub_idx += 1;
                    continue;
                }
                break;
            }
            match rest.get(sub_idx).map(String::as_str) {
                Some("check" | "c" | "clippy") => FailureKind::CargoCheck,
                Some("build" | "b") => FailureKind::CargoBuild,
                Some("test" | "t" | "nextest") => {
                    let tail = &rest[sub_idx + 1..];
                    let mut i = 0usize;
                    let mut after_sep = false;
                    while i < tail.len() {
                        let a = tail[i].as_str();
                        if a == "--" {
                            after_sep = true;
                            i += 1;
                            continue;
                        }
                        if !after_sep
                            && matches!(
                                a,
                                "-p" | "--package"
                                    | "--manifest-path"
                                    | "--target"
                                    | "--target-dir"
                                    | "--color"
                                    | "--features"
                                    | "-F"
                                    | "--profile"
                                    | "--jobs"
                                    | "-j"
                            )
                        {
                            i += 2;
                            continue;
                        }
                        if !after_sep && matches!(a, "--test" | "--bin" | "--example" | "--bench") {
                            return FailureKind::Shell;
                        }
                        if after_sep
                            && matches!(a, "--skip" | "--test-threads" | "--color" | "--format")
                        {
                            i += 2;
                            continue;
                        }
                        if a == "--exact" || !a.starts_with('-') {
                            // Positional test-name filter narrows execution; never treat as full suite.
                            return FailureKind::Shell;
                        }
                        i += 1;
                    }
                    FailureKind::CargoTest
                }
                _ => FailureKind::Shell,
            }
        }
        "npm" | "pnpm" | "yarn" => {
            let mut sub_idx = 0usize;
            while sub_idx < rest.len() {
                let w = rest[sub_idx].as_str();
                if matches!(w, "--prefix" | "-C" | "--dir" | "--cwd" | "--filter" | "-F") {
                    sub_idx += 2;
                    continue;
                }
                if w.starts_with('-') {
                    sub_idx += 1;
                    continue;
                }
                break;
            }
            match rest.get(sub_idx).map(String::as_str) {
                Some("test" | "t" | "tst") => FailureKind::JavaScriptTest,
                Some("build") => FailureKind::JavaScriptBuild,
                Some("run" | "run-script") => {
                    let mut script_idx = sub_idx + 1;
                    while script_idx < rest.len() && rest[script_idx].starts_with('-') {
                        script_idx += 1;
                    }
                    match rest.get(script_idx).map(String::as_str) {
                        Some(s) if s == "build" || s.starts_with("build:") => {
                            FailureKind::JavaScriptBuild
                        }
                        Some(s) if s == "test" || s.starts_with("test:") => {
                            FailureKind::JavaScriptTest
                        }
                        _ => FailureKind::Shell,
                    }
                }
                _ => FailureKind::Shell,
            }
        }
        _ => FailureKind::Shell,
    }
}

fn source_modified_ns(repo: &GitRepoPaths, path: &str) -> Option<u64> {
    let candidate = Path::new(path);
    if candidate
        .components()
        .any(|part| !matches!(part, Component::Normal(_)))
    {
        return None;
    }
    let root = repo.repo_top.canonicalize().ok()?;
    let expected = root.join(candidate);
    if expected.canonicalize().ok()? != expected {
        return None;
    }
    let metadata = fs::metadata(expected).ok()?;
    if !metadata.is_file() {
        return None;
    }
    metadata
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_nanos()
        .try_into()
        .ok()
}

fn tracked_source_location(
    repo: &GitRepoPaths,
    path: &str,
    line: usize,
    column: usize,
) -> Option<(FailureLocation, u64)> {
    let path = path.strip_prefix("./").unwrap_or(path);
    let candidate = Path::new(path);
    if line == 0
        || column == 0
        || path.len() > 240
        || !path.split('/').all(|part| {
            !part.is_empty()
                && !part.starts_with('.')
                && part
                    .chars()
                    .all(|c| c.is_alphanumeric() || "-_.".contains(c))
        })
        || candidate
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
        || !matches!(candidate.extension()?.to_str(), Some("rs" | "ts" | "tsx"))
    {
        return None;
    }
    // Only retain locations proven by the process-free HEAD lookup.
    // Staged-only paths may still contribute a code/count.
    read_head_blob_oid(repo, path)?;
    Some((
        FailureLocation {
            path: path.to_owned(),
            line,
            column,
        },
        source_modified_ns(repo, path)?,
    ))
}

fn compiler_code(code: &str) -> Option<String> {
    let digits = code.strip_prefix("TS").or_else(|| code.strip_prefix('E'))?;
    (digits.len() == 4 && digits.bytes().all(|b| b.is_ascii_digit())).then(|| code.to_owned())
}

/// Drop expired failures and observations whose recorded source file has changed.
pub fn prune_stale_failures(repo: &GitRepoPaths, ledger: &mut FailuresLedger, now_ts: i64) -> bool {
    let before = ledger.entries.len();
    ledger.entries.retain(|_, rec| {
        now_ts.saturating_sub(rec.at) <= FAILURE_TTL_SECS
            && rec.location.as_ref().is_none_or(|location| {
                rec.source_modified_ns.is_some()
                    && source_modified_ns(repo, &location.path) == rec.source_modified_ns
            })
    });
    ledger.entries.len() != before
}

fn failure_detail(
    kind: FailureKind,
    exit_code: i32,
    diagnostic_code: Option<&str>,
    location: Option<&FailureLocation>,
) -> String {
    let mut detail = format!("{} (exit {exit_code})", kind.label());
    if let Some(code) = diagnostic_code {
        detail.push(' ');
        detail.push_str(code);
    }
    if let Some(loc) = location {
        detail.push_str(&format!(" {}:{}:{}", loc.path, loc.line, loc.column));
    }
    detail
}

fn failure_summary(record: &FailureRecord) -> String {
    failure_detail(
        record.kind,
        record.exit_code,
        record.diagnostic_code.as_deref(),
        record.location.as_ref(),
    )
}

/// Record typed evidence from a confirmed shell failure. The caller may supply
/// a compiler code and location parsed from a single diagnostic.
pub fn record_shell_failure(
    repo: &GitRepoPaths,
    harness: &str,
    session_id: &str,
    command: &str,
    exit_code: i32,
    diagnostic: Option<(&str, &str, usize, usize)>,
    now_ts: i64,
) -> Option<String> {
    let mut words = command.split_whitespace();
    if exit_code == 0
        || (!command.contains([';', '|', '&', '\n'])
            && is_incomplete_verify(
                words.next().unwrap_or_default(),
                words.next().unwrap_or_default(),
                exit_code,
            ))
    {
        return None;
    }

    let kind = classify_check(command);
    let diagnostic_code = diagnostic.and_then(|(code, _, _, _)| compiler_code(code));
    let (location, source_modified_ns) = diagnostic
        .filter(|_| diagnostic_code.is_some())
        .and_then(|(_, path, line, column)| tracked_source_location(repo, path, line, column))
        .map_or((None, None), |(location, modified)| {
            (Some(location), Some(modified))
        });
    // The key is derived entirely from the same structured fields as the record.
    let key = serde_json::to_string(&(kind, exit_code, &diagnostic_code, &location)).ok()?;
    FailuresLedger::update(repo, |ledger| {
        prune_stale_failures(repo, ledger, now_ts);
        let rec = ledger.entries.entry(key).or_insert_with(|| FailureRecord {
            kind,
            exit_code,
            diagnostic_code,
            location,
            occurrences: 0,
            recent_ats: Vec::new(),
            source_modified_ns,
            harness: String::new(),
            session_hash: String::new(),
            at: now_ts,
        });
        rec.harness = match harness.trim().to_ascii_lowercase().as_str() {
            "claude" | "claude-code" => "claude",
            "antigravity" | "agy" => "antigravity",
            "codex" => "codex",
            _ => "unknown",
        }
        .into();
        rec.session_hash = blake3::hash(session_id.as_bytes()).to_hex().to_string();
        rec.at = now_ts;
        // An exit code alone cannot establish that two arbitrary commands
        // are the same failure. Retain only the most recent observation.
        if kind == FailureKind::Shell && rec.location.is_none() {
            rec.occurrences = 1;
            rec.recent_ats.clear();
            return (None, true);
        }
        rec.occurrences = rec.occurrences.saturating_add(1);
        rec.recent_ats
            .retain(|&ts| now_ts.saturating_sub(ts) <= WALL_HIT_WINDOW_SECS);
        rec.recent_ats.push(now_ts);
        let count = rec.recent_ats.len();
        let warning = (count >= WALL_HIT_THRESHOLD).then(|| {
            let detail = truncate_chars(&failure_summary(rec), 140);
            format!("Same failure {count}x in 20 min: {detail}. Change approach before retrying.")
        });
        (warning, true)
    })
    .ok()
    .flatten()
}

/// An unambiguous, complete check can clear observations for the same check.
/// Generic or parameterized shell commands have no safe success identity.
pub fn clear_shell_failure_on_success(repo: &GitRepoPaths, command: &str) {
    let kind = classify_check(command);
    if kind == FailureKind::Shell || !FailuresLedger::path(repo).is_file() {
        return;
    }
    let _ = FailuresLedger::update(repo, |ledger| {
        let before = ledger.entries.len();
        ledger.entries.retain(|_, rec| rec.kind != kind);
        ((), ledger.entries.len() != before)
    });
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
    let Ok(meta) = fs::symlink_metadata(&full) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }

    let head_blob_oid_opt = read_head_blob_oid(sibling_repo, rel_path)
        .or_else(|| read_head_file_blob(sibling_repo, rel_path).map(|b| compute_blob_oid(&b)));

    let Some(head_blob_oid) = head_blob_oid_opt else {
        // File does not exist in sibling's HEAD (new untracked file still present on disk).
        return true;
    };
    if head_blob_oid == entry.agent_blob_oid {
        return false;
    }
    if entry.matches_disk_stat(&meta) {
        let lf_oid = entry
            .disk_lf_blob_oid
            .as_deref()
            .unwrap_or(&entry.agent_blob_oid);
        return lf_oid != head_blob_oid;
    }

    let Ok(disk) = fs::read(&full) else {
        return false;
    };
    let disk_oid = compute_blob_oid(&disk);
    if disk_oid == head_blob_oid {
        return false;
    }
    let lf_oid = compute_blob_oid(&normalize_lf(&disk));
    lf_oid != head_blob_oid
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

/// Missing or committed paths are no longer active. Unlike the pre-edit guard,
/// a status scan must never change the ledger as a side effect of classification.
fn inspect_write(
    repo: &GitRepoPaths,
    blobs: &mut BlobReader<'_>,
    rel: &str,
    entry: &WriteEntry,
    session_id: Option<&str>,
) -> Option<Drift> {
    let full = repo.repo_top.join(rel);
    if let Ok(meta) = fs::symlink_metadata(&full) {
        if !meta.is_file() {
            return None;
        }
        if entry.matches_disk_stat(&meta) {
            // Disk bytes are guaranteed identical to `entry.agent_blob_oid` via single stat!
            if let Some(head_oid) = read_head_blob_oid(repo, rel) {
                let disk_lf_oid = entry
                    .disk_lf_blob_oid
                    .as_deref()
                    .unwrap_or(&entry.agent_blob_oid);
                if head_oid == entry.agent_blob_oid || head_oid == disk_lf_oid {
                    return None;
                }
                // Check rare case where HEAD itself was committed with CRLF while disk has LF
                if let Some(head_bytes) = blobs.head(rel) {
                    if memchr::memchr(b'\r', &head_bytes).is_some()
                        && compute_blob_oid(&normalize_lf(&head_bytes)) == disk_lf_oid
                    {
                        return None;
                    }
                }
                return Some(Drift::None);
            }
            // If local ODB knows HEAD has no such file, return `Drift::None` without reading disk!
            if blobs.head(rel).is_none() {
                return Some(Drift::None);
            }
        }
    }

    let disk = fs::read(full).ok()?;
    if blobs
        .head(rel)
        .is_some_and(|head| bytes_equal_exact_or_lf(&disk, &head))
    {
        return None;
    }
    if session_id == Some(&entry.session_id) {
        return Some(Drift::None);
    }
    Some(match blobs.blob(&entry.agent_blob_oid) {
        Some(agent) => classify_content(rel, &disk, &agent),
        None => Drift::None,
    })
}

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

    let mut ext_items: Vec<(i64, String)> = Vec::new();
    let mut recent_files: Vec<(i64, String, String)> = Vec::new(); // (at, harness, rel)

    let mut blobs = BlobReader::new(repo);
    writes.entries.retain(|rel, entry| {
        let Some(drift) = inspect_write(repo, &mut blobs, rel, entry, Some(session_id)) else {
            writes_dirty = true;
            return false;
        };
        if entry.session_id == session_id {
            return true;
        }
        match drift {
            Drift::External(hunks) if !hunks.is_empty() => {
                let first = &hunks[0];
                let range = format_hunk_range(first);
                let snippet = truncate_chars(&first.first_line, 60);
                ext_items.push((entry.at, format!("- Ext `{rel}` {range}: {snippet}")));
            }
            _ => {
                recent_files.push((entry.at, entry.harness.clone(), rel.clone()));
            }
        }
        true
    });
    if writes_dirty {
        let _ = writes.save(repo);
    }

    let mut failures = FailuresLedger::load(repo);
    prune_stale_failures(repo, &mut failures, now_ts);

    // Priority 1: External hunks <= 3 (most recent first)
    ext_items.sort_by_key(|item| std::cmp::Reverse(item.0));
    let top_ext: Vec<String> = ext_items.into_iter().take(3).map(|(_, s)| s).collect();

    // Priority 2: Active shell failure <= 1 (from another session)
    let session_hash = blake3::hash(session_id.as_bytes()).to_hex();
    let top_fail: Option<String> = failures
        .entries
        .values()
        .filter(|f| f.session_hash != session_hash.as_str())
        .max_by_key(|f| f.at)
        .map(|f| format!("- Fail({}x) {}", f.occurrences, failure_summary(f)));

    // Priority 3: Uncommitted AI-edited files <= 5 (most recent first)
    recent_files.sort_by_key(|item| std::cmp::Reverse(item.0));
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
    pub kind: FailureKind,
    pub diagnostic_code: Option<String>,
    pub location: Option<FailureLocation>,
    pub command: String,
    pub exit_code: i32,
    pub occurrences: u32,
    pub stderr_tail: Vec<String>,
    pub harness: String,
    pub at: i64,
}

impl OpenFailureStatus {
    pub fn summary(&self) -> String {
        failure_detail(
            self.kind,
            self.exit_code,
            self.diagnostic_code.as_deref(),
            self.location.as_ref(),
        )
    }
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
/// Never mutates any worktree ledger.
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
        let mut blobs = BlobReader::new(repo);
        for (rel, entry) in &writes.entries {
            let Some(drift) = inspect_write(repo, &mut blobs, rel, entry, None) else {
                continue;
            };
            match drift {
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
            kind: f.kind,
            diagnostic_code: f.diagnostic_code.clone(),
            location: f.location.clone(),
            command: f.kind.label().to_owned(),
            exit_code: f.exit_code,
            occurrences: f.occurrences,
            stderr_tail: Vec::new(),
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

    let tracked_pairs = crate::cochange::CochangeCache::load_hot_section(repo)
        .map(|(_, partners)| partners.values().map(Vec::len).sum::<usize>() / 2)
        .unwrap_or(0);
    let cochange_stats = CochangeStatsStatus {
        tracked_pairs,
        reminded_count: delivered.cochange_reminded.len(),
    };

    let sibling_worktrees = list_sibling_worktree_edits(repo, now_ts);

    ext_preview_items.sort_by_key(|item| std::cmp::Reverse(item.0));
    let top_ext: Vec<String> = ext_preview_items
        .into_iter()
        .take(3)
        .map(|(_, s)| s)
        .collect();
    let top_fail: Option<String> = open_failures
        .first()
        .map(|f| format!("- Fail({}x) {}", f.occurrences, f.summary()));
    recent_preview_items.sort_by_key(|item| std::cmp::Reverse(item.0));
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
    fn scrub_secrets_redacts_inline_credentials_and_passwords_without_mangling_paths() {
        let raw = "DB https://admin:MySecretPass99@internal.local/api, pwd=SuperSecret123, api_key:TopSecret456, path=src/admin/dashboard.tsx, route=/api/admin/users, doc=docs/root/index.md";
        let scrubbed = scrub_secrets(raw);
        assert!(!scrubbed.contains("MySecretPass99"));
        assert!(!scrubbed.contains("SuperSecret123"));
        assert!(!scrubbed.contains("TopSecret456"));
        assert!(scrubbed.contains("://admin:[REDACTED]@"));
        assert!(scrubbed.contains("pwd=[REDACTED]"));
        assert!(scrubbed.contains("api_key=[REDACTED]"));
        assert!(scrubbed.contains("src/admin/dashboard.tsx"));
        assert!(scrubbed.contains("/api/admin/users"));
        assert!(scrubbed.contains("docs/root/index.md"));
    }
}
