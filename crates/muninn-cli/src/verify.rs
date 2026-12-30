#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, LazyLock};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{ensure, Context, Result};
use chrono::Utc;
use muninn_polyglot::causal::{
    current_epoch_nanos, file_stat_tuple, resolve_confined_workspace_file,
    stat_tuple_proves_unchanged, AffectedVerifier, CausalWorkspaceGraph, VerifierKind,
};
use muninn_polyglot::graph::EditCallerGraph;
use muninn_polyglot::languages::{is_ignored_workspace_dir, parse_and_mask, BuiltinLang};
use muninn_polyglot::resolver::normalize_lexically;
use muninn_protocol::{resolve_muninn_home, CallerBreak, DiagSeverity};
use muninn_recorder::git_store::{read_head_and_branch, GitRepoPaths};
use muninn_recorder::signals::{clear_shell_failure_on_success, record_shell_failure};
use muninn_rules::config::load_effective_rules;
use muninn_rules::contract::{
    evaluate_contracts, redact_secrets, ContractFinding, LearningSnapshot, PrivateImmunityStore,
};
use muninn_rules::matcher::check_file;
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::kernel::acquire_state_lock;
use crate::trace_audit::{
    attach_runtime_file_auditors, harvest_confined_reads, DynamicFootprintStore,
};

pub(crate) mod evidence;
pub(crate) mod git_odb;
pub(crate) mod locales;
mod mutation;
use evidence::{Evidence, Status};

const DEFAULT_TIMEOUT_MS: u64 = 120_000;
const MAX_CACHED_PROOFS: usize = 128;
const MAX_GREEN_TEMPLATES: usize = 512;
const MAX_ANOMALY_LINES: usize = 45;
const MAX_RAW_LOG_BYTES: usize = 512 * 1024;
static VERIFY_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct VerifyProofCache {
    /// verifier_id -> ProofEntry
    pub proofs: BTreeMap<String, ProofEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProofEntry {
    pub merkle_hex: String,
    pub verified_at_ms: i64,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GreenBaselineStore {
    /// verifier_id -> sorted list of u64 normalized line template hashes
    pub templates: BTreeMap<String, Vec<u64>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceFrame {
    pub file: String,
    pub line: usize,
    pub snippet: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifierOutcome {
    pub id: String,
    pub command: String,
    pub passed: bool,
    pub cached: bool,
    pub exit_code: i32,
    pub elapsed_ms: u64,
    pub merkle_proof: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub anomaly_lines: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_frame: Option<SourceFrame>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_log_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_run: Option<String>,
    pub raw_bytes: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifyReport {
    pub status: Status,
    #[serde(flatten)]
    pub evidence: Evidence,
    pub ok: bool,
    pub elapsed_ms: u64,
    pub inspected_files: Vec<String>,
    pub total_workspace_verifiers_est: usize,
    pub selected_verifiers: usize,
    pub cached_hits: usize,
    pub executed_runs: usize,
    pub caller_breaks: Vec<CallerBreak>,
    pub contract_findings: Vec<ContractFinding>,
    pub learned_antibodies: Vec<String>,
    pub outcomes: Vec<VerifierOutcome>,
}

impl VerifyProofCache {
    fn path(git_dir: &Path) -> PathBuf {
        git_dir.join("muninn").join("verify-cache.json")
    }

    pub fn load(git_dir: &Path) -> Self {
        fs::read(Self::path(git_dir))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn load_shared(common_git_dir: &Path, worktree_git_dir: &Path) -> Self {
        if let Ok(bytes) = fs::read(Self::path(common_git_dir)) {
            if let Ok(parsed) = serde_json::from_slice(&bytes) {
                return parsed;
            }
        }
        Self::load(worktree_git_dir)
    }

    pub fn save(&self, git_dir: &Path) {
        let p = Self::path(git_dir);
        if let Some(parent) = p.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(bytes) = serde_json::to_vec_pretty(self) {
            let seq = VERIFY_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let tmp = p.with_extension(format!("tmp.{}.{seq}", std::process::id()));
            if fs::write(&tmp, bytes).is_ok() && fs::rename(&tmp, &p).is_err() {
                let _ = fs::remove_file(&tmp);
            }
        }
    }

    pub fn insert_proof(&mut self, verifier_id: String, entry: ProofEntry) {
        if self.proofs.len() >= MAX_CACHED_PROOFS && !self.proofs.contains_key(&verifier_id) {
            if let Some(oldest_key) = self
                .proofs
                .iter()
                .min_by_key(|(_, e)| e.verified_at_ms)
                .map(|(k, _)| k.clone())
            {
                self.proofs.remove(&oldest_key);
            }
        }
        self.proofs.insert(verifier_id, entry);
    }
}

impl GreenBaselineStore {
    fn path(git_dir: &Path) -> PathBuf {
        git_dir.join("muninn").join("green-baselines.json")
    }

    pub fn load(git_dir: &Path) -> Self {
        fs::read(Self::path(git_dir))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn load_shared(common_git_dir: &Path, worktree_git_dir: &Path) -> Self {
        if let Ok(bytes) = fs::read(Self::path(common_git_dir)) {
            if let Ok(parsed) = serde_json::from_slice(&bytes) {
                return parsed;
            }
        }
        Self::load(worktree_git_dir)
    }

    pub fn save(&self, git_dir: &Path) {
        let p = Self::path(git_dir);
        if let Some(parent) = p.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(bytes) = serde_json::to_vec(self) {
            let seq = VERIFY_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let tmp = p.with_extension(format!("tmp.{}.{seq}", std::process::id()));
            if fs::write(&tmp, bytes).is_ok() && fs::rename(&tmp, &p).is_err() {
                let _ = fs::remove_file(&tmp);
            }
        }
    }

    pub fn record_green_output(&mut self, verifier_id: &str, raw_output: &str) -> bool {
        let mut hashes = BTreeSet::new();
        for line in raw_output.lines() {
            let clean = strip_ansi(line).trim().to_string();
            if clean.is_empty() {
                continue;
            }
            hashes.insert(template_hash(&clean));
            if hashes.len() >= MAX_GREEN_TEMPLATES {
                break;
            }
        }
        let next: Vec<u64> = hashes.into_iter().collect();
        if self.templates.get(verifier_id) == Some(&next) {
            return false;
        }
        self.templates.insert(verifier_id.to_string(), next);
        true
    }
}

pub fn strip_ansi(input: &str) -> String {
    if memchr::memchr(0x1b, input.as_bytes()).is_none() {
        return input.to_string();
    }
    static ANSI_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\x1b\[[0-9;:]*[A-Za-z]").unwrap());
    ANSI_RE.replace_all(input, "").into_owned()
}

/// Baseline template hash: normalizes volatile IDs/counters/timings on normal progress lines
/// (`[worker-2] processed row 501 in 7ms: OK` matches `[worker-1] processed row 1 in 4ms: OK`),
/// while preserving exact numbers on failure/summary/HTTP-status lines so `3 failed` NEVER collides
/// with `0 failed` and `HTTP 500` NEVER collides with `HTTP 200`!
pub fn template_hash(clean_line: &str) -> u64 {
    let lower = clean_line.to_ascii_lowercase();
    let carries_outcome_numbers = lower.contains("failed")
        || lower.contains("failure")
        || lower.contains("errors")
        || lower.contains("http ")
        || lower.contains("status=")
        || lower.contains("status:")
        || lower.contains("exit ");
    let normalized = if carries_outcome_numbers {
        static TIMING_ONLY_RE: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(
                r"(?:\b0x[0-9a-fA-F]+\b|\b[0-9a-fA-F]{8,}\b|\b\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}(?:\.\d+)?Z?\b|\b\d+(?:\.\d+)?\s*(?:ms|s|ns|us|µs|B|KB|MB|GB|KiB|MiB)\b)",
            )
            .unwrap()
        });
        TIMING_ONLY_RE.replace_all(clean_line, "<V>")
    } else {
        static VOLATILE_RE: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(
                r"(?:0x[0-9a-fA-F]+|[0-9a-fA-F]{8,}|\d+(?:\.\d+)?\s*(?:ms|s|ns|us|µs|B|KB|MB|GB|KiB|MiB)|\d+)",
            )
            .unwrap()
        });
        VOLATILE_RE.replace_all(clean_line, "<N>")
    };
    let digest = blake3::hash(normalized.as_bytes());
    let b = digest.as_bytes();
    u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
}

/// Runaway loop template hash: collapses repetitive progress counters (`checking row 0..39`)
/// WITHOUT collapsing distinct source-file error lines (`src/a.ts:10` vs `src/a.ts:45`)!
fn loop_collapse_hash(clean_line: &str) -> u64 {
    static FRAME_GUARD_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"\.(?:rs|ts|tsx|mts|cts|js|jsx|mjs|cjs|vue|svelte|astro|py|go)(?::\d+|\(\d+,\s*\d+\))",
        )
        .unwrap()
    });
    if FRAME_GUARD_RE.is_match(clean_line) || clean_line.contains(", line ") {
        return template_hash(clean_line);
    }
    static LOOP_NUM_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b\d+\b").unwrap());
    let normalized = LOOP_NUM_RE.replace_all(clean_line, "<N>");
    let digest = blake3::hash(normalized.as_bytes());
    let b = digest.as_bytes();
    u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
}

fn is_universal_build_chatter(clean: &str) -> bool {
    clean.is_empty()
        || clean.starts_with("Compiling ")
        || clean.starts_with("Checking ")
        || clean.starts_with("Finished `")
        || clean.starts_with("Finished test ")
        || clean.starts_with("Finished dev ")
        || clean.starts_with("Running unittests ")
        || clean.starts_with("Running tests/")
        || clean.starts_with("Doc-tests ")
        || (clean.starts_with("running ") && clean.ends_with(" tests"))
        || clean.starts_with("running 1 test")
        || (clean.starts_with("test ") && clean.ends_with(" ... ok"))
        || clean.starts_with("test result: ok.")
        || clean.starts_with("note: run with `RUST_BACKTRACE=1`")
        || clean == "failures:"
        || clean.starts_with("TAP version ")
        || clean.starts_with("ok ")
        || clean.starts_with("✔ ")
        || clean.starts_with("✓ ")
        || clean.starts_with("PASS ")
        || (clean.starts_with("1..") && clean[3..].chars().all(|c| c.is_ascii_digit()))
}

fn looks_like_failure_anchor(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    lower.contains("error")
        || lower.contains("fail")
        || lower.contains("not ok")
        || lower.contains("panicked")
        || lower.contains("traceback")
        || lower.contains("assert")
        || lower.contains("[timeout]")
        || lower.contains("[spawn-error]")
}

/// Extract novel high-surprise failure lines by subtracting the Passing Green Baseline + universal build chatter.
/// Preserves 100% of string/struct assertion operands, failure counts, HTTP codes, and prioritizes the failure anchor!
pub fn extract_differential_anomalies(
    raw_output: &str,
    green_hashes: Option<&[u64]>,
) -> Vec<String> {
    let baseline_set: BTreeSet<u64> = green_hashes
        .map(|s| s.iter().copied().collect())
        .unwrap_or_default();

    let mut collapsed: Vec<String> = Vec::new();
    let mut last_loop_hash: Option<u64> = None;
    let mut repeat_count = 0usize;

    for raw_line in raw_output.lines() {
        let clean = strip_ansi(raw_line).trim_end().to_string();
        let trimmed = clean.trim();
        if is_universal_build_chatter(trimmed) {
            continue;
        }
        let base_h = template_hash(trimmed);
        if baseline_set.contains(&base_h) {
            continue;
        }

        let loop_h = loop_collapse_hash(trimmed);
        if last_loop_hash == Some(loop_h) {
            repeat_count += 1;
            continue;
        }
        if repeat_count > 0 {
            collapsed.push(format!("  ... (repeated {repeat_count} more times)"));
            repeat_count = 0;
        }
        last_loop_hash = Some(loop_h);
        collapsed.push(redact_secrets(&clean));
    }
    if repeat_count > 0 {
        collapsed.push(format!("  ... (repeated {repeat_count} more times)"));
    }

    if collapsed.len() <= MAX_ANOMALY_LINES {
        return collapsed;
    }

    // Prioritize around the first actual failure anchor so cold runs with >45 setup lines never cut off the crash!
    let anchor_idx = collapsed
        .iter()
        .position(|l| looks_like_failure_anchor(l))
        .unwrap_or(0);
    let mut windowed = Vec::with_capacity(MAX_ANOMALY_LINES + 2);
    if anchor_idx > 6 {
        windowed.extend(collapsed[..4].iter().cloned());
        windowed.push(format!(
            "  ... ({} earlier non-baseline lines omitted) ...",
            anchor_idx - 4
        ));
        let start = anchor_idx.saturating_sub(2);
        let take_n = MAX_ANOMALY_LINES.saturating_sub(windowed.len());
        let end = (start + take_n).min(collapsed.len());
        windowed.extend(collapsed[start..end].iter().cloned());
        if end < collapsed.len() {
            windowed.push("  ... (additional failure lines saved in local log handle)".to_string());
        }
    } else {
        windowed.extend(collapsed[..MAX_ANOMALY_LINES].iter().cloned());
        windowed.push("  ... (additional failure lines saved in local log handle)".to_string());
    }
    windowed
}

fn percent_decode_file_url_path(raw: &str) -> String {
    let mut bytes = Vec::with_capacity(raw.len());
    let b = raw.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(hex_str) = std::str::from_utf8(&b[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex_str, 16) {
                    bytes.push(val);
                    i += 3;
                    continue;
                }
            }
        }
        bytes.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn resolve_candidate_frame_path(
    ws_root: &Path,
    cwd_rel: &str,
    raw_candidate: &str,
) -> Option<(String, PathBuf)> {
    let mut cleaned = raw_candidate
        .trim()
        .trim_matches(['\'', '"', '`', '(', ')', ',', ';']);
    if let Some(after_scheme) = cleaned.strip_prefix("file://") {
        let decoded = percent_decode_file_url_path(after_scheme);
        // Handle Windows `file:///C:/...`
        let win_trimmed =
            if decoded.len() >= 3 && decoded.starts_with('/') && decoded.as_bytes()[2] == b':' {
                &decoded[1..]
            } else {
                &decoded
            };
        return resolve_abs_or_rel_in_ws(ws_root, cwd_rel, win_trimmed);
    }
    cleaned = cleaned.strip_prefix("./").unwrap_or(cleaned);
    resolve_abs_or_rel_in_ws(ws_root, cwd_rel, cleaned)
}

fn resolve_abs_or_rel_in_ws(
    ws_root: &Path,
    cwd_rel: &str,
    candidate: &str,
) -> Option<(String, PathBuf)> {
    let norm_slashes = candidate.replace('\\', "/");
    let cand_path = Path::new(&norm_slashes);
    let canon_ws = fs::canonicalize(ws_root).unwrap_or_else(|_| normalize_lexically(ws_root));

    // 1. Absolute Unix or Windows drive path -> strip workspace prefix safely!
    if cand_path.is_absolute() || (norm_slashes.len() >= 2 && norm_slashes.as_bytes()[1] == b':') {
        if let Ok(canon_cand) = fs::canonicalize(Path::new(candidate)) {
            if canon_cand.is_file() {
                if let Ok(rel_p) = canon_cand.strip_prefix(&canon_ws) {
                    let rel = rel_p.to_string_lossy().replace('\\', "/");
                    return Some((rel, canon_cand));
                }
            }
        }
        let lex_ws = normalize_lexically(ws_root);
        let lex_cand = normalize_lexically(Path::new(&norm_slashes));
        if let Ok(rel_p) = lex_cand.strip_prefix(&lex_ws) {
            let rel_str = rel_p.to_string_lossy().replace('\\', "/");
            return resolve_confined_workspace_file(ws_root, &rel_str);
        }
        return None;
    }

    // 2. Sub-project relative (`cwd_rel != "."`) first, then workspace-root relative!
    if !cwd_rel.is_empty() && cwd_rel != "." {
        let sub_joined = format!("{}/{}", cwd_rel.trim_end_matches('/'), norm_slashes);
        if let Some(hit) = resolve_confined_workspace_file(ws_root, &sub_joined) {
            return Some(hit);
        }
    }
    resolve_confined_workspace_file(ws_root, &norm_slashes)
}

#[cfg(test)]
pub fn locate_first_workspace_frame(ws_root: &Path, lines: &[String]) -> Option<SourceFrame> {
    locate_first_workspace_frame_with_cwd(ws_root, ".", lines)
}

pub fn locate_first_workspace_frame_with_cwd(
    ws_root: &Path,
    cwd_rel: &str,
    lines: &[String],
) -> Option<SourceFrame> {
    // Supports spaces (`Application Support`), Next.js `[locale]/(admin)`, SvelteKit `+page`,
    // Windows `C:\...`, `file://`, `tsc` `file.ts(42,13)`, and Python `File "...", line 42`!
    static COLON_FRAME_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"(?:file://[^\n'":]+?\.(?:rs|ts|tsx|mts|cts|js|jsx|mjs|cjs|vue|svelte|astro|py|go)|(?:[A-Za-z]:[\\/]|/)[^\n'":]*?\.(?:rs|ts|tsx|mts|cts|js|jsx|mjs|cjs|vue|svelte|astro|py|go)|[A-Za-z0-9_./\\+\[\]()@-]+\.(?:rs|ts|tsx|mts|cts|js|jsx|mjs|cjs|vue|svelte|astro|py|go)):(\d+)(?::(\d+))?"#,
        )
        .unwrap()
    });
    static TSC_PAREN_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"((?:[A-Za-z]:[\\/]|/)?[^\n'":]*?\.(?:ts|tsx|mts|cts|js|jsx|mjs|cjs|vue|svelte|astro))\((\d+),\s*(\d+)\)"#,
        )
        .unwrap()
    });
    static PY_FILE_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"File "([^"]+\.py)", line (\d+)"#).unwrap());

    let mut fallback_minified: Option<(String, PathBuf, usize)> = None;

    for raw_line in lines {
        let clean = strip_ansi(raw_line);
        // 1. Python `File "...", line N`
        for cap in PY_FILE_RE.captures_iter(&clean) {
            if let Ok(line_no) = cap[2].parse::<usize>() {
                if line_no > 0 {
                    if let Some((rel, full)) =
                        resolve_candidate_frame_path(ws_root, cwd_rel, &cap[1])
                    {
                        if let Some(sf) = build_source_frame(&rel, &full, line_no) {
                            return Some(sf);
                        }
                    }
                }
            }
        }
        // 2. TypeScript `file.ts(42,13)`
        for cap in TSC_PAREN_RE.captures_iter(&clean) {
            if let Ok(line_no) = cap[2].parse::<usize>() {
                if line_no > 0 {
                    if let Some((rel, full)) =
                        resolve_candidate_frame_path(ws_root, cwd_rel, &cap[1])
                    {
                        if let Some(sf) = build_source_frame(&rel, &full, line_no) {
                            return Some(sf);
                        }
                    }
                }
            }
        }
        // 3. Standard / V8 / Rust / Go `path:line[:col]`
        for cap in COLON_FRAME_RE.captures_iter(&clean) {
            let whole = cap.get(0).map(|m| m.as_str()).unwrap_or("");
            let Ok(line_no) = cap[1].parse::<usize>() else {
                continue;
            };
            if line_no == 0 {
                continue;
            };
            let col_no: usize = cap
                .get(2)
                .and_then(|m| m.as_str().parse::<usize>().ok())
                .unwrap_or(1);
            // Strip `:line` (and optional `:col`) from the end of `whole`
            let suffix_to_strip = if cap.get(2).is_some() {
                format!(":{}:{}", &cap[1], &cap[2])
            } else {
                format!(":{}", &cap[1])
            };
            let path_part = whole.strip_suffix(&suffix_to_strip).unwrap_or(whole);
            // If `path_part` had leading text like `location: '/Users/...`, trim up to `'`, `"`, `(`, `file://`, `/`, or drive letter
            let path_trimmed = extract_clean_path_tail(path_part);
            if let Some((rel, full)) = resolve_candidate_frame_path(ws_root, cwd_rel, path_trimmed)
            {
                // `tsx` TAP `location:` prints synthetic bundled `:2:2734` (`col > 400`) before the real `:67:12` frame
                if col_no > 400 && line_no <= 3 {
                    if fallback_minified.is_none() {
                        fallback_minified = Some((rel, full, line_no));
                    }
                    continue;
                }
                if let Some(sf) = build_source_frame(&rel, &full, line_no) {
                    return Some(sf);
                }
            }
        }
    }

    if let Some((rel, full, line_no)) = fallback_minified {
        return build_source_frame(&rel, &full, line_no);
    }
    None
}

fn extract_clean_path_tail(raw: &str) -> &str {
    if let Some(idx) = raw.rfind("file://") {
        return &raw[idx..];
    }
    for sep in ['\'', '"', '`'] {
        if let Some(idx) = raw.rfind(sep) {
            if idx + 1 < raw.len() {
                return &raw[idx + 1..];
            }
        }
    }
    // Check `at Func (/Users/...` vs Next.js `src/app/(admin)/page.tsx`:
    // Only split at ` (` (space before paren) or `at (`!
    if let Some(idx) = raw.find(" (") {
        let after = &raw[idx + 2..];
        if after.starts_with('/')
            || after.starts_with("file://")
            || (after.len() >= 2 && after.as_bytes()[1] == b':')
            || !after.contains(')')
        {
            return after;
        }
    }
    raw.trim()
}

fn build_source_frame(rel: &str, full: &Path, line_no: usize) -> Option<SourceFrame> {
    let src = fs::read_to_string(full).ok()?;
    let src_lines: Vec<&str> = src.lines().collect();
    if line_no == 0 || line_no > src_lines.len() {
        return None;
    }
    let s = line_no.saturating_sub(3);
    let e = (line_no + 2).min(src_lines.len());
    let mut snippet = Vec::new();
    for (idx, sl) in src_lines[s..e].iter().enumerate() {
        let cur_ln = s + idx + 1;
        let marker = if cur_ln == line_no { ">" } else { " " };
        snippet.push(format!("  {marker} {:>4} | {}", cur_ln, redact_secrets(sl)));
    }
    Some(SourceFrame {
        file: rel.to_string(),
        line: line_no,
        snippet: snippet.join("\n"),
    })
}

fn collect_confined_dir_files_recursive(
    dir: &Path,
    canon_ws: Option<&Path>,
    rel_prefix: &str,
    out: &mut Vec<(String, PathBuf)>,
    total_seen: &mut usize,
) {
    if let Some(cw) = canon_ws {
        let Ok(canon_dir) = fs::canonicalize(dir) else {
            return;
        };
        if !canon_dir.starts_with(cw) {
            return;
        }
    }
    collect_non_symlink_dir_files_inner(dir, rel_prefix, out, total_seen);
}

fn collect_non_symlink_dir_files_inner(
    dir: &Path,
    rel_prefix: &str,
    out: &mut Vec<(String, PathBuf)>,
    total_seen: &mut usize,
) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let Ok(ft) = e.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let fname = e.file_name().to_string_lossy().into_owned();
        if is_ignored_workspace_dir(&fname) {
            continue;
        }
        let ep = e.path();
        let sub_rel = if rel_prefix.is_empty() {
            fname
        } else {
            format!("{rel_prefix}/{fname}")
        };
        if ft.is_dir() {
            collect_non_symlink_dir_files_inner(&ep, &sub_rel, out, total_seen);
        } else if ft.is_file() {
            *total_seen += 1;
            if out.len() < 2048 {
                out.push((sub_rel, ep));
            }
        }
    }
}

fn is_relevant_merkle_env_key(key: &str) -> bool {
    matches!(
        key,
        "RUSTFLAGS"
            | "CARGO_ENCODED_RUSTFLAGS"
            | "NODE_ENV"
            | "NODE_OPTIONS"
            | "DATABASE_URL"
            | "TEST_DATABASE_URL"
            | "PYTHONPATH"
            | "GOFLAGS"
            | "CGO_ENABLED"
            | "TZ"
    ) || key.starts_with("NEXT_PUBLIC_")
        || key.starts_with("VITE_")
        || key.starts_with("FEATURE_")
        || key.starts_with("APP_ENV")
}

const MERKLE_STAT_MAGIC: [u8; 8] = *b"MUNMRK01";
const MERKLE_STAT_VERSION: u32 = 1;
const MERKLE_STAT_HEADER_LEN: usize = 16;
const MAX_PERSISTED_MERKLE_STATS: usize = 16_384;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct MerkleStatEntry {
    mtime_nanos: u64,
    ctime_nanos: u64,
    ino: u64,
    size: u64,
    digest: [u8; 32],
}

struct ConeMerkleContext<'a> {
    ws_root: &'a Path,
    canon_ws: Option<PathBuf>,
    env_bytes: Vec<u8>,
    cfg_bytes: Vec<u8>,
    now_ns: u64,
    persisted: HashMap<String, MerkleStatEntry>,
    persisted_dirty: bool,
    session_files: HashMap<String, Option<[u8; 32]>>,
    session_dirs: HashMap<String, Vec<u8>>,
}

impl<'a> ConeMerkleContext<'a> {
    fn new(ws_root: &'a Path, git_dir: Option<&Path>, canon_ws: Option<PathBuf>) -> Self {
        let mut env_bytes = Vec::new();
        let mut env_pairs: Vec<(String, String)> = std::env::vars()
            .filter(|(k, _)| is_relevant_merkle_env_key(k))
            .collect();
        env_pairs.sort_by(|a, b| a.0.cmp(&b.0));
        for (k, v) in env_pairs {
            env_bytes.extend_from_slice(b"\0env:");
            env_bytes.extend_from_slice(k.as_bytes());
            env_bytes.extend_from_slice(b"=");
            env_bytes.extend_from_slice(blake3::hash(v.as_bytes()).as_bytes());
        }

        let mut cfg_bytes = Vec::new();
        for cfg_rel in [
            ".muninn/contracts.toml",
            ".muninn/rules.toml",
            ".cm/rules.toml",
        ] {
            if let Ok(bytes) = fs::read(ws_root.join(cfg_rel)) {
                cfg_bytes.extend_from_slice(b"\0cfg:");
                cfg_bytes.extend_from_slice(cfg_rel.as_bytes());
                cfg_bytes.extend_from_slice(blake3::hash(&bytes).as_bytes());
            }
        }

        let persisted = git_dir.and_then(Self::load_persisted).unwrap_or_default();

        Self {
            ws_root,
            canon_ws,
            env_bytes,
            cfg_bytes,
            now_ns: current_epoch_nanos(),
            persisted,
            persisted_dirty: false,
            session_files: HashMap::new(),
            session_dirs: HashMap::new(),
        }
    }

    fn cache_path(git_dir: &Path) -> PathBuf {
        git_dir.join("muninn").join("merkle-stat.bin")
    }

    fn load_persisted(git_dir: &Path) -> Option<HashMap<String, MerkleStatEntry>> {
        let raw = fs::read(Self::cache_path(git_dir)).ok()?;
        if raw.len() < MERKLE_STAT_HEADER_LEN || raw[0..8] != MERKLE_STAT_MAGIC {
            return None;
        }
        let ver = u32::from_le_bytes([raw[8], raw[9], raw[10], raw[11]]);
        if ver != MERKLE_STAT_VERSION {
            return None;
        }
        let expected_crc = u32::from_le_bytes([raw[12], raw[13], raw[14], raw[15]]);
        let body = &raw[MERKLE_STAT_HEADER_LEN..];
        if crc32fast::hash(body) != expected_crc {
            return None;
        }
        postcard::from_bytes::<HashMap<String, MerkleStatEntry>>(body).ok()
    }

    fn save_if_dirty(&mut self, git_dir: Option<&Path>) {
        if !self.persisted_dirty {
            return;
        }
        let Some(gdir) = git_dir else {
            return;
        };
        if self.persisted.len() > MAX_PERSISTED_MERKLE_STATS {
            self.persisted
                .retain(|rel, _| self.session_files.contains_key(rel));
        }
        let Ok(body) = postcard::to_stdvec(&self.persisted) else {
            return;
        };
        let crc = crc32fast::hash(&body);
        let mut out = Vec::with_capacity(MERKLE_STAT_HEADER_LEN + body.len());
        out.extend_from_slice(&MERKLE_STAT_MAGIC);
        out.extend_from_slice(&MERKLE_STAT_VERSION.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&body);

        let p = Self::cache_path(gdir);
        if let Some(parent) = p.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let seq = VERIFY_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = p.with_extension(format!("tmp.{}.{seq}", std::process::id()));
        if fs::write(&tmp, out).is_ok() && fs::rename(&tmp, &p).is_err() {
            let _ = fs::remove_file(&p);
            let _ = fs::rename(&tmp, &p);
        }
        self.persisted_dirty = false;
    }

    fn invalidate_after_subprocess_run(&mut self) {
        self.session_files.clear();
        self.session_dirs.clear();
        self.now_ns = current_epoch_nanos();
    }

    fn file_digest(&mut self, rel: &str) -> Option<[u8; 32]> {
        if let Some(&cached) = self.session_files.get(rel) {
            return cached;
        }
        let full = self.ws_root.join(rel);
        let Ok(meta) = fs::metadata(&full) else {
            if self.persisted.remove(rel).is_some() {
                self.persisted_dirty = true;
            }
            self.session_files.insert(rel.to_string(), None);
            return None;
        };
        if !meta.is_file() {
            if self.persisted.remove(rel).is_some() {
                self.persisted_dirty = true;
            }
            self.session_files.insert(rel.to_string(), None);
            return None;
        }
        let (mtime_ns, ctime_ns, ino, size) = file_stat_tuple(&meta);
        if let Some(prev) = self.persisted.get(rel) {
            if stat_tuple_proves_unchanged(
                prev.mtime_nanos,
                prev.ctime_nanos,
                prev.ino,
                prev.size,
                mtime_ns,
                ctime_ns,
                ino,
                size,
                self.now_ns,
            ) {
                let d = prev.digest;
                self.session_files.insert(rel.to_string(), Some(d));
                return Some(d);
            }
        }
        match fs::read(&full) {
            Ok(bytes) => {
                let digest = *blake3::hash(&bytes).as_bytes();
                self.persisted.insert(
                    rel.to_string(),
                    MerkleStatEntry {
                        mtime_nanos: mtime_ns,
                        ctime_nanos: ctime_ns,
                        ino,
                        size,
                        digest,
                    },
                );
                self.persisted_dirty = true;
                self.session_files.insert(rel.to_string(), Some(digest));
                Some(digest)
            }
            Err(_) => {
                if self.persisted.remove(rel).is_some() {
                    self.persisted_dirty = true;
                }
                self.session_files.insert(rel.to_string(), None);
                None
            }
        }
    }

    fn dir_merkle_payload(&mut self, dir_rel: &str) -> Vec<u8> {
        if let Some(cached) = self.session_dirs.get(dir_rel) {
            return cached.clone();
        }
        let mut buf = Vec::new();
        let dir_full = self.ws_root.join(dir_rel);
        if dir_full.is_dir() {
            let mut entries = Vec::new();
            let mut total_seen = 0usize;
            collect_confined_dir_files_recursive(
                &dir_full,
                self.canon_ws.as_deref(),
                "",
                &mut entries,
                &mut total_seen,
            );
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            buf.extend_from_slice(&total_seen.to_le_bytes());
            for (fname, _) in entries {
                buf.extend_from_slice(b"\0dentry:");
                buf.extend_from_slice(fname.as_bytes());
                let ws_rel = if dir_rel.is_empty() || dir_rel == "." {
                    fname
                } else {
                    format!("{}/{fname}", dir_rel.trim_end_matches('/'))
                };
                if let Some(digest) = self.file_digest(&ws_rel) {
                    buf.extend_from_slice(&digest);
                }
            }
        } else {
            buf.extend_from_slice(b"<missing-dir>");
        }
        self.session_dirs.insert(dir_rel.to_string(), buf.clone());
        buf
    }

    fn compute(&mut self, verifier: &AffectedVerifier, override_cone: Option<&[String]>) -> String {
        let mut hasher = blake3::Hasher::new();
        // Older green records did not distinguish empty suites from real passes.
        hasher.update(b"verify-evidence-v2\0");
        hasher.update(verifier.id.as_bytes());
        hasher.update(b"\0");
        hasher.update(verifier.program.as_bytes());
        for a in &verifier.args {
            hasher.update(b"\0");
            hasher.update(a.as_bytes());
        }
        hasher.update(&self.env_bytes);
        hasher.update(&self.cfg_bytes);
        let files = override_cone.unwrap_or(&verifier.cone_files);
        for rel in files {
            if let Some(dir_rel) = rel.strip_prefix("dir:") {
                hasher.update(b"\0dir:");
                hasher.update(dir_rel.as_bytes());
                let dir_payload = self.dir_merkle_payload(dir_rel);
                hasher.update(&dir_payload);
                continue;
            }
            hasher.update(b"\0file:");
            hasher.update(rel.as_bytes());
            match self.file_digest(rel) {
                Some(digest) => {
                    hasher.update(&digest);
                }
                None => {
                    hasher.update(b"<missing>");
                }
            }
        }
        hasher.finalize().to_hex().as_str()[..16].to_string()
    }
}

#[cfg(test)]
fn compute_cone_merkle_uncached_reference(
    ws_root: &Path,
    verifier: &AffectedVerifier,
    override_cone: Option<&[String]>,
) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"verify-evidence-v2\0");
    hasher.update(verifier.id.as_bytes());
    hasher.update(b"\0");
    hasher.update(verifier.program.as_bytes());
    for a in &verifier.args {
        hasher.update(b"\0");
        hasher.update(a.as_bytes());
    }
    let mut env_pairs: Vec<(String, String)> = std::env::vars()
        .filter(|(k, _)| is_relevant_merkle_env_key(k))
        .collect();
    env_pairs.sort_by(|a, b| a.0.cmp(&b.0));
    for (k, v) in env_pairs {
        hasher.update(b"\0env:");
        hasher.update(k.as_bytes());
        hasher.update(b"=");
        hasher.update(blake3::hash(v.as_bytes()).as_bytes());
    }
    for cfg_rel in [
        ".muninn/contracts.toml",
        ".muninn/rules.toml",
        ".cm/rules.toml",
    ] {
        if let Ok(bytes) = fs::read(ws_root.join(cfg_rel)) {
            hasher.update(b"\0cfg:");
            hasher.update(cfg_rel.as_bytes());
            hasher.update(blake3::hash(&bytes).as_bytes());
        }
    }
    let canon_ws = fs::canonicalize(ws_root).ok();
    let files = override_cone.unwrap_or(&verifier.cone_files);
    for rel in files {
        if let Some(dir_rel) = rel.strip_prefix("dir:") {
            hasher.update(b"\0dir:");
            hasher.update(dir_rel.as_bytes());
            let dir_full = ws_root.join(dir_rel);
            if dir_full.is_dir() {
                let mut entries = Vec::new();
                let mut total_seen = 0usize;
                collect_confined_dir_files_recursive(
                    &dir_full,
                    canon_ws.as_deref(),
                    "",
                    &mut entries,
                    &mut total_seen,
                );
                entries.sort_by(|a, b| a.0.cmp(&b.0));
                hasher.update(&total_seen.to_le_bytes());
                for (fname, fpath) in entries {
                    hasher.update(b"\0dentry:");
                    hasher.update(fname.as_bytes());
                    if let Ok(bytes) = fs::read(&fpath) {
                        hasher.update(blake3::hash(&bytes).as_bytes());
                    }
                }
            } else {
                hasher.update(b"<missing-dir>");
            }
            continue;
        }
        hasher.update(b"\0file:");
        hasher.update(rel.as_bytes());
        match fs::read(ws_root.join(rel)) {
            Ok(bytes) => {
                hasher.update(blake3::hash(&bytes).as_bytes());
            }
            Err(_) => {
                hasher.update(b"<missing>");
            }
        }
    }
    hasher.finalize().to_hex().as_str()[..16].to_string()
}

fn utf8_safe_prefix(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn save_raw_failure_log(git_dir: &Path, verifier_id: &str, raw_output: &str) -> Option<String> {
    save_raw_failure_log_at(
        git_dir,
        verifier_id,
        raw_output,
        Utc::now().timestamp_millis(),
    )
}

fn save_raw_failure_log_at(
    git_dir: &Path,
    verifier_id: &str,
    raw_output: &str,
    timestamp_ms: i64,
) -> Option<String> {
    let logs_dir = git_dir.join("muninn").join("logs");
    fs::create_dir_all(&logs_dir).ok()?;
    let ts = timestamp_ms.max(0) as u64;
    let digest = blake3::hash(verifier_id.as_bytes()).to_hex();
    let safe_id = &digest.as_str()[..6];
    let id = format!("{ts:013}-{safe_id}");
    let redacted = redact_secrets(raw_output);
    let capped = utf8_safe_prefix(&redacted, MAX_RAW_LOG_BYTES);
    fs::write(logs_dir.join(format!("{id}.log")), capped.as_bytes()).ok()?;

    // Prune ring buffer to latest 8 logs (13-digit zero-padded timestamps make lexical == chronological)
    if let Ok(rd) = fs::read_dir(&logs_dir) {
        let mut entries: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "log"))
            .collect();
        entries.sort_by_key(|p| {
            let name = p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            (name.len(), name)
        });
        while entries.len() > 8 {
            let old = entries.remove(0);
            let _ = fs::remove_file(old);
        }
    }
    Some(id)
}

pub fn read_saved_log(git_dir: &Path, log_id: &str, range: Option<&str>) -> Result<String> {
    ensure!(
        log_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
        "Invalid log handle `{log_id}`"
    );
    let p = git_dir
        .join("muninn")
        .join("logs")
        .join(format!("{log_id}.log"));
    let raw = fs::read_to_string(&p)
        .with_context(|| format!("No saved verification log `{log_id}` found"))?;
    let lines: Vec<&str> = raw.lines().collect();
    let (start, end) = if let Some(r) = range {
        let (a, b) = r
            .split_once(':')
            .context("Use `--lines START:END` (1-based)")?;
        let s: usize = a.parse().unwrap_or(1).max(1);
        let e: usize = b.parse().unwrap_or(s + 40).max(s);
        (s, e.min(lines.len()))
    } else {
        (1, lines.len().min(80))
    };
    if lines.is_empty() || start > lines.len() {
        return Ok(String::new());
    }
    let mut out = Vec::new();
    for (idx, l) in lines[start - 1..end].iter().enumerate() {
        out.push(format!("{:>5} | {l}", start + idx));
    }
    Ok(out.join("\n"))
}

pub(crate) fn resolve_windows_cmd_program(program: &str) -> String {
    #[cfg(windows)]
    {
        if !program.contains('/')
            && !program.contains('\\')
            && matches!(
                program.to_ascii_lowercase().as_str(),
                "npm" | "pnpm" | "yarn" | "npx"
            )
        {
            return format!("{program}.cmd");
        }
    }
    program.to_string()
}

fn run_isolated_verifier_process(
    ws_root: &Path,
    verifier: &AffectedVerifier,
    timeout_ms: u64,
) -> Result<(i32, u64, String, Vec<String>)> {
    let work_dir = if verifier.cwd_rel.is_empty() || verifier.cwd_rel == "." {
        ws_root.to_path_buf()
    } else {
        ws_root.join(&verifier.cwd_rel)
    };

    let scratch_tmp = tempfile::tempdir().context("failed creating isolated temp scratch dir")?;
    let start = Instant::now();
    let effective_prog = resolve_windows_cmd_program(&verifier.program);

    let strict_sandbox = std::env::var("MUNINN_SANDBOX")
        .ok()
        .is_some_and(|v| v == "strict");

    let mut cmd = if cfg!(target_os = "macos")
        && strict_sandbox
        && Path::new("/usr/bin/sandbox-exec").is_file()
    {
        let profile = "(version 1)(allow default)(deny network-outbound (remote ip))";
        let mut c = Command::new("/usr/bin/sandbox-exec");
        c.args(["-p", profile, &effective_prog]);
        c.args(&verifier.args);
        c
    } else {
        let mut c = Command::new(&effective_prog);
        c.args(&verifier.args);
        c
    };

    cmd.current_dir(&work_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("TMPDIR", scratch_tmp.path())
        .env("TEMP", scratch_tmp.path())
        .env("TMP", scratch_tmp.path())
        .env("CI", "1")
        .env("NO_COLOR", "1")
        .env("CARGO_TERM_COLOR", "never")
        .env("CARGO_NET_OFFLINE", "true")
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .env("NEXT_TELEMETRY_DISABLED", "1")
        .env("MUNINN_AUTO", "off");

    // GUI IDE / agent hosts (LaunchServices on macOS, systemd user sessions on Linux) often inherit
    // a minimal PATH missing standard user package-manager bin dirs (`~/Library/pnpm`, `~/.local/share/pnpm`, etc.).
    // Append existing standard bin directories as low-priority fallbacks so user PATH entries always take precedence.
    if !cfg!(windows) {
        let cur_path = std::env::var("PATH").unwrap_or_default();
        let existing_entries: Vec<&str> = cur_path.split(':').collect();
        let mut fallback_dirs: Vec<String> = Vec::new();
        if let Ok(home) = std::env::var("HOME") {
            let h = Path::new(&home);
            for sub in [
                "Library/pnpm",
                ".local/share/pnpm",
                ".volta/bin",
                ".bun/bin",
                ".cargo/bin",
            ] {
                let candidate = h.join(sub);
                if candidate.is_dir() {
                    let s = candidate.to_string_lossy().into_owned();
                    if !existing_entries.contains(&s.as_str()) && !fallback_dirs.contains(&s) {
                        fallback_dirs.push(s);
                    }
                }
            }
        }
        for sys_dir in ["/opt/homebrew/bin", "/usr/local/bin"] {
            if Path::new(sys_dir).is_dir()
                && !existing_entries.contains(&sys_dir)
                && !fallback_dirs.iter().any(|d| d == sys_dir)
            {
                fallback_dirs.push(sys_dir.to_string());
            }
        }
        if !fallback_dirs.is_empty() {
            let merged_path = if cur_path.is_empty() {
                fallback_dirs.join(":")
            } else {
                format!("{cur_path}:{}", fallback_dirs.join(":"))
            };
            cmd.env("PATH", merged_path);
        }
    }

    let audit_harness =
        attach_runtime_file_auditors(&mut cmd, ws_root, scratch_tmp.path(), verifier);

    // Ensure large TypeScript monolith `tsc --noEmit` / `npm run typecheck` runs have 6 GiB V8 heap,
    // merging with any `NODE_OPTIONS` already set on `cmd` by `attach_runtime_file_auditors`!
    let runs_tsc = verifier.program.ends_with("tsc")
        || verifier.program.ends_with("tsc.cmd")
        || verifier.args.iter().any(|a| {
            a == "tsc" || a.ends_with("/tsc") || a.contains("typecheck") || a.contains("type-check")
        });
    if runs_tsc {
        let prev_opts = cmd
            .get_envs()
            .find(|(k, _)| *k == "NODE_OPTIONS")
            .and_then(|(_, v)| v)
            .map(|v| v.to_string_lossy().into_owned())
            .or_else(|| std::env::var("NODE_OPTIONS").ok())
            .unwrap_or_default();
        if !prev_opts.contains("--max-old-space-size") {
            let next_opts = if prev_opts.trim().is_empty() {
                "--max-old-space-size=6144".to_string()
            } else {
                format!("{prev_opts} --max-old-space-size=6144")
            };
            cmd.env("NODE_OPTIONS", next_opts);
        }
    }

    let (exit_code, elapsed_ms, combined) =
        run_bounded(cmd, start, timeout_ms, &effective_prog, &verifier.id)?;
    let traced_reads = if exit_code == 0 {
        harvest_confined_reads(ws_root, audit_harness.as_ref())
    } else {
        Vec::new()
    };

    Ok((exit_code, elapsed_ms, combined, traced_reads))
}

// Only process capture and time limits are shared. A diagnostic replay
// must never update normal test proofs, traces or failure logs.
fn run_bounded(
    mut cmd: Command,
    start: Instant,
    timeout_ms: u64,
    effective_prog: &str,
    verifier_id: &str,
) -> Result<(i32, u64, String)> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(err) => {
            return Ok((
                127,
                start.elapsed().as_millis() as u64,
                format!("[spawn-error] failed launching verifier `{effective_prog}`: {err}"),
            ));
        }
    };

    let mut stdout_pipe = child.stdout.take().context("missing stdout pipe")?;
    let mut stderr_pipe = child.stderr.take().context("missing stderr pipe")?;

    let (out_tx, out_rx) = mpsc::channel();
    let (err_tx, err_rx) = mpsc::channel();
    let (wake_tx, wake_rx) = mpsc::channel::<()>();

    {
        let wake = wake_tx.clone();
        thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = (&mut stdout_pipe)
                .take(2 * 1024 * 1024)
                .read_to_end(&mut buf);
            let _ = out_tx.send(buf);
            let _ = wake.send(());
            // Drain remaining bytes to EOF in background so chatty >2 MiB tests never receive SIGPIPE!
            let _ = io::copy(&mut stdout_pipe, &mut io::sink());
        });
    }
    thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = (&mut stderr_pipe)
            .take(2 * 1024 * 1024)
            .read_to_end(&mut buf);
        let _ = err_tx.send(buf);
        let _ = wake_tx.send(());
        let _ = io::copy(&mut stderr_pipe, &mut io::sink());
    });

    let child_pid = child.id();
    let deadline = Duration::from_millis(timeout_ms);
    let mut timed_out = false;
    let mut poll_ms = 1u64;
    let exit_code = loop {
        if let Some(status) = child.try_wait()? {
            break status.code().unwrap_or(1);
        }
        let elapsed = start.elapsed();
        if elapsed >= deadline {
            timed_out = true;
            #[cfg(unix)]
            {
                let neg_pgid = format!("-{child_pid}");
                let _ = Command::new("kill")
                    .args(["-9", "--", &neg_pgid])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
            let _ = child.kill();
            let _ = child.wait();
            break 124;
        }
        let rem = deadline.saturating_sub(elapsed);
        let wait_dur = Duration::from_millis(poll_ms).min(rem);
        if wake_rx.recv_timeout(wait_dur).is_ok() {
            poll_ms = 1;
        } else {
            poll_ms = (poll_ms * 2).min(15);
        }
    };

    let elapsed_ms = start.elapsed().as_millis() as u64;
    // Bounded wait: if a background grandchild leaked stdio pipes open after `child` exited,
    // clean up the process group so captured failure output is never lost!
    let out_bytes = match out_rx.recv_timeout(Duration::from_millis(150)) {
        Ok(b) => b,
        Err(_) => {
            #[cfg(unix)]
            {
                let neg_pgid = format!("-{child_pid}");
                let _ = Command::new("kill")
                    .args(["-9", "--", &neg_pgid])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
            out_rx
                .recv_timeout(Duration::from_millis(150))
                .unwrap_or_default()
        }
    };
    let err_bytes = err_rx
        .recv_timeout(Duration::from_millis(150))
        .unwrap_or_default();

    let mut combined = if timed_out {
        format!(
            "[timeout] Verifier `{}` exceeded {} ms limit and was terminated.\n",
            verifier_id, timeout_ms
        )
    } else {
        String::new()
    };
    combined.push_str(&String::from_utf8_lossy(&out_bytes));
    if !err_bytes.is_empty() {
        if !combined.ends_with('\n') && !combined.is_empty() {
            combined.push('\n');
        }
        combined.push_str(&String::from_utf8_lossy(&err_bytes));
    }

    Ok((exit_code, elapsed_ms, combined))
}

pub fn normalize_cli_path_to_ws_rel(cwd: &Path, ws_root: &Path, raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let pb = Path::new(trimmed);
    let joined = if pb.is_absolute() {
        pb.to_path_buf()
    } else {
        cwd.join(pb)
    };
    let lex_ws = normalize_lexically(ws_root);
    let lex_j = normalize_lexically(&joined);
    if let Ok(rel) = lex_j.strip_prefix(&lex_ws) {
        let s = rel.to_string_lossy().replace('\\', "/");
        return s.strip_prefix("./").unwrap_or(&s).to_string();
    }
    if let (Ok(cws), Ok(cj)) = (fs::canonicalize(ws_root), fs::canonicalize(&joined)) {
        if let Ok(rel) = cj.strip_prefix(&cws) {
            let s = rel.to_string_lossy().replace('\\', "/");
            return s.strip_prefix("./").unwrap_or(&s).to_string();
        }
    }
    let fallback = trimmed.replace('\\', "/");
    fallback.strip_prefix("./").unwrap_or(&fallback).to_string()
}

pub fn git_show_head_file(ws_root: &Path, rel_path: &str) -> Option<String> {
    let clean = rel_path.trim_start_matches("./");
    match git_odb::lookup_head_blob_bytes(ws_root, clean, 16 * 1024 * 1024) {
        git_odb::OdbHeadLookup::Found((_, bytes)) => {
            return std::str::from_utf8(&bytes).ok().map(str::to_string);
        }
        git_odb::OdbHeadLookup::NotInHead => return None,
        git_odb::OdbHeadLookup::UnsupportedFallback => {}
    }
    let out = Command::new("git")
        .args([
            "-C",
            &ws_root.to_string_lossy(),
            "show",
            &format!("HEAD:{clean}"),
        ])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8(out.stdout).ok()
}

fn git_file_existed_in_head(ws_root: &Path, rel_path: &str) -> bool {
    let clean = rel_path.trim_start_matches("./");
    match git_odb::lookup_head_entry_exists(ws_root, clean) {
        git_odb::OdbHeadLookup::Found(exists) => return exists,
        git_odb::OdbHeadLookup::NotInHead => return false,
        git_odb::OdbHeadLookup::UnsupportedFallback => {}
    }
    Command::new("git")
        .args([
            "-C",
            &ws_root.to_string_lossy(),
            "cat-file",
            "-e",
            &format!("HEAD:{clean}"),
        ])
        .status()
        .is_ok_and(|s| s.success())
}

fn git_head_changed_files(ws_root: &Path) -> Vec<String> {
    let Ok(out) = Command::new("git")
        .args([
            "-C",
            &ws_root.to_string_lossy(),
            "diff-tree",
            "--no-commit-id",
            "--name-only",
            "-r",
            "--root",
            "HEAD",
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
        .map(|l| l.trim().replace('\\', "/"))
        .filter(|l| {
            !l.is_empty()
                && !l.starts_with(".muninn/")
                && !l.starts_with(".cm/")
                && !l.starts_with(".raven/")
        })
        .collect()
}

fn sync_signals_ledger_for_outcome(
    repo: Option<&GitRepoPaths>,
    v: &AffectedVerifier,
    passed: bool,
    exit_code: i32,
) {
    let Some(r) = repo else {
        return;
    };
    if crate::trace_audit::is_typecheck_verifier(v) && v.kind == VerifierKind::ZoneCommand {
        return;
    }
    let canonical_check = match v.kind {
        VerifierKind::CargoLibUnit | VerifierKind::CargoIntegrationTest => Some("cargo test"),
        VerifierKind::NodeTestFiles => Some("npm test"),
        VerifierKind::ZoneCommand if v.id.contains("rust") => Some("cargo check"),
        VerifierKind::ZoneCommand if v.args.first().is_some_and(|a| a == "test") => {
            Some("npm test")
        }
        _ => None,
    };
    if let Some(cmd_key) = canonical_check {
        if passed {
            clear_shell_failure_on_success(r, cmd_key);
        } else {
            let _ = record_shell_failure(
                r,
                "verify",
                "muninn-verify",
                cmd_key,
                exit_code.max(1),
                None,
                Utc::now().timestamp(),
            );
        }
    }
}

// Learn conservatively from test failures with evidence that the test body ran.
fn verifier_failure_can_teach(exit_code: i32, output: &str) -> bool {
    if !matches!(exit_code, 1 | 101) {
        return false;
    }
    let lower = output.to_ascii_lowercase();
    if [
        "[spawn-error]",
        "[timeout]",
        "[empty-test-guard]",
        "command not found",
        "error: no matching package named",
        "error: failed to download",
        "failed to resolve",
        "could not resolve",
        "cannot find module",
        "modulenotfounderror",
        "no module named",
        "permission denied",
        "operation not permitted",
        "no such file or directory",
        "could not compile",
        "no tests found",
        "connection refused",
        "network is unreachable",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
    {
        return false;
    }
    output.lines().any(|line| {
        let line = line.trim_start();
        line.starts_with("test result: FAILED.")
            || line.starts_with("--- FAIL:")
            || line.starts_with("AssertionError")
            || line.starts_with("E   AssertionError")
            || (line.starts_with("FAILED ") && line.contains("::"))
            || (line.starts_with("Tests:") && line.contains(" failed"))
    })
}

#[allow(clippy::too_many_arguments)]
pub fn execute_verify(
    ws_root: &Path,
    cwd: &Path,
    repo: Option<&GitRepoPaths>,
    graph: &mut CausalWorkspaceGraph,
    explicit_targets: &[String],
    dirty_files: &[String],
    fast_in_memory_only: bool,
    no_cache: bool,
    mutate: bool,
    timeout_ms: Option<u64>,
) -> Result<VerifyReport> {
    let start = Instant::now();
    let mut clean_tree_fallback_all = false;

    let canon_ws_opt = fs::canonicalize(ws_root).ok();
    let mut explicit_target_errors = Vec::new();
    let mut evidence = Evidence::default();
    let raw_inspected: Vec<String> = if !explicit_targets.is_empty() {
        let mut expanded = BTreeSet::new();
        for raw_arg in explicit_targets {
            if raw_arg.trim().is_empty() {
                continue;
            }
            let mut norm = normalize_cli_path_to_ws_rel(cwd, ws_root, raw_arg);
            if norm.is_empty() {
                // `muninn verify .` or `muninn verify "$PWD"` normalized to workspace root!
                norm = ".".to_string();
            }
            if let Some((clean_rel, _)) = resolve_confined_workspace_file(ws_root, &norm) {
                if evidence::named_test(&clean_rel) {
                    evidence.requested_tests.insert(clean_rel.clone());
                }
                expanded.insert(clean_rel);
            } else if let Some((dir_rel, dir_full)) =
                muninn_polyglot::causal::resolve_confined_workspace_dir(ws_root, &norm)
            {
                let mut entries = Vec::new();
                let mut total_seen = 0usize;
                collect_confined_dir_files_recursive(
                    &dir_full,
                    canon_ws_opt.as_deref(),
                    &dir_rel,
                    &mut entries,
                    &mut total_seen,
                );
                if entries.is_empty() {
                    explicit_target_errors.push(ContractFinding {
                        kind: "target_not_found".to_string(),
                        severity: "error".to_string(),
                        id: "verify.target".to_string(),
                        file: norm,
                        message: "Explicit target directory contains no verifiable files"
                            .to_string(),
                    });
                } else {
                    for (sub_rel, _) in entries {
                        expanded.insert(sub_rel);
                    }
                }
            } else if !norm.starts_with('/')
                && !norm.contains("..")
                && !norm.contains(':')
                && git_file_existed_in_head(ws_root, &norm)
            {
                // Deleted tracked workspace file
                if evidence::named_test(&norm) {
                    evidence.requested_tests.insert(norm.clone());
                }
                expanded.insert(norm);
            } else {
                explicit_target_errors.push(ContractFinding {
                    kind: "target_not_found".to_string(),
                    severity: "error".to_string(),
                    id: "verify.target".to_string(),
                    file: norm.clone(),
                    message: format!(
                        "Explicit verification target `{norm}` does not exist as a confined file inside workspace or HEAD"
                    ),
                });
            }
        }
        expanded.into_iter().collect()
    } else if !dirty_files.is_empty() {
        dirty_files
            .iter()
            .map(|f| {
                let s = f.replace('\\', "/");
                s.strip_prefix("./").unwrap_or(&s).to_string()
            })
            .collect()
    } else {
        // Clean working tree (e.g. immediately after `git commit` or in CI):
        // verify the files modified in `HEAD`, or fall back to all workspace verifiers!
        let head_files = git_head_changed_files(ws_root);
        if !head_files.is_empty() {
            head_files
        } else {
            clean_tree_fallback_all = true;
            Vec::new()
        }
    };

    // Capture importers of any deleted files BEFORE `refresh_incremental` prunes deleted nodes!
    let pre_refresh_cone = graph.transitive_affected_files(&raw_inspected);
    let changed = graph.refresh_incremental(ws_root);
    if changed > 0 {
        if let Some(r) = repo {
            let _guard = acquire_state_lock(&r.git_dir, 2_000);
            graph.save_cache(&r.git_dir);
        }
    }
    let mut dynamic_footprints = repo
        .map(|r| DynamicFootprintStore::load_shared(&r.common_git_dir, &r.git_dir))
        .unwrap_or_default();
    let mut footprints_dirty = false;

    let mut inherited = pre_refresh_cone;
    inherited.extend(dynamic_footprints.seeds_for_dynamic_inputs(&raw_inspected));
    let cone = graph.extend_affected_files(&raw_inspected, inherited);
    let inspected = raw_inspected;
    if let Some(repo) = repo {
        evidence.locale_reviews = locales::review(repo, &inspected, dirty_files);
    }

    let (shared_contracts, manifest_err) =
        muninn_rules::contract::load_shared_contracts_checked(ws_root);
    let private_immunity = repo
        .map(|r| PrivateImmunityStore::load_shared(&r.common_git_dir, &r.git_dir))
        .unwrap_or_default();

    // 1. Millisecond In-Memory Pre-Flight: Explicit Target Existence + Tree-sitter Syntax + Contracts + `.muninn/rules.toml` + AST Caller Signature Breaks
    let mut contract_findings = if !explicit_targets.is_empty() {
        let inspected_set: BTreeSet<&str> = inspected.iter().map(String::as_str).collect();
        let mut cf = Vec::new();
        // Change-set obligations (`[[twins]]` & `ForgottenTwin` antibodies) MUST be evaluated against real workspace `dirty_files`,
        // so running `muninn verify <single_file_or_dir>` on a clean tree or synced worktree never triggers false-red `twin_missing`!
        if repo.is_some() && !dirty_files.is_empty() {
            for f in evaluate_contracts(ws_root, &shared_contracts, &private_immunity, dirty_files)
            {
                if matches!(f.kind.as_str(), "twin_missing" | "antibody_twin")
                    && inspected_set.contains(f.file.as_str())
                {
                    cf.push(f);
                }
            }
        }
        // Static content obligations (`[[invariants]]`) evaluate directly against `&inspected`!
        for f in evaluate_contracts(
            ws_root,
            &shared_contracts,
            &PrivateImmunityStore::default(),
            &inspected,
        ) {
            if !matches!(f.kind.as_str(), "twin_missing" | "antibody_twin") {
                cf.push(f);
            }
        }
        cf
    } else {
        evaluate_contracts(ws_root, &shared_contracts, &private_immunity, &inspected)
    };
    if let Some(merr) = manifest_err {
        contract_findings.insert(0, merr);
    }
    contract_findings.extend(explicit_target_errors);

    let muninn_home = resolve_muninn_home();
    let effective_rules = load_effective_rules(&muninn_home, Some(ws_root));

    for rel in &inspected {
        let Some((_, full)) = resolve_confined_workspace_file(ws_root, rel) else {
            continue;
        };
        if let Ok(raw) = fs::read_to_string(&full) {
            if BuiltinLang::from_path(&full).is_some() && !parse_and_mask(&full, &raw).syntax_ok {
                contract_findings.push(ContractFinding {
                    kind: "syntax_error".to_string(),
                    severity: "error".to_string(),
                    id: "syntax.parse".to_string(),
                    file: rel.clone(),
                    message: format!(
                        "Tree-sitter syntax parse error detected in `{rel}` (unclosed delimiter or invalid grammar)"
                    ),
                });
            }
            for diag in check_file(&full, rel, &raw, &effective_rules) {
                let sev = match diag.severity {
                    DiagSeverity::Error => "error",
                    DiagSeverity::Warning => "warning",
                    DiagSeverity::Info => "info",
                };
                contract_findings.push(ContractFinding {
                    kind: "rule_violation".to_string(),
                    severity: sev.to_string(),
                    id: diag.code,
                    file: rel.clone(),
                    message: format!("L{}: {}", diag.line, diag.message),
                });
            }
        }
    }
    let syntax_valid = !contract_findings.iter().any(|f| f.kind == "syntax_error");

    // Keep reconciliation and observation updates serialized across processes.
    let current_head = repo.and_then(|r| read_head_and_branch(r).0);
    if let Some(r) = repo.filter(|_| syntax_valid) {
        if let Some(_guard) = acquire_state_lock(&r.common_git_dir, 2_000) {
            let mut state = PrivateImmunityStore::load_shared(&r.common_git_dir, &r.git_dir);
            if state.reconcile_with_graph(graph, ws_root, current_head.as_deref()) {
                let _ = state.save(&r.common_git_dir);
            }
        }
    }

    let mut caller_breaks = Vec::new();
    if !inspected.is_empty() {
        let existing_targets: Vec<&str> = inspected
            .iter()
            .map(String::as_str)
            .filter(|rel| BuiltinLang::from_path(&ws_root.join(rel)).is_some())
            .collect();
        if !existing_targets.is_empty() {
            let mut focused =
                EditCallerGraph::from_snapshot(ws_root, graph, existing_targets.iter().copied());
            for rel in existing_targets {
                if let Some((_, safe_full)) = resolve_confined_workspace_file(ws_root, rel) {
                    if let Ok(src) = fs::read_to_string(safe_full) {
                        let old_head_src = git_show_head_file(ws_root, rel);
                        caller_breaks.extend(focused.check(
                            ws_root,
                            rel,
                            &src,
                            old_head_src.as_deref(),
                        ));
                    }
                }
            }
        }
    }

    // Estimate total workspace verifier targets (so report shows honest causal cone reduction!)
    let total_ws_verifiers = graph.total_verifier_targets_count(ws_root);

    let mut verifiers = if clean_tree_fallback_all {
        graph.all_workspace_verifiers(ws_root)
    } else {
        graph.verifiers_for_cone(ws_root, &cone)
    };

    let mut declared_links = BTreeMap::<String, BTreeSet<String>>::new();
    // Wire declarative `[[verifiers]]` from `.muninn/contracts.toml`!
    for vr in &shared_contracts.verifiers {
        if muninn_rules::contract::anchor_matches_any_path(&vr.anchor, &inspected) {
            let resolved = graph.resolve_declared_verifier_target(ws_root, &vr.target, &vr.reason);
            if resolved.is_empty() {
                contract_findings.push(ContractFinding {
                    kind: "verifier_contract_unresolved".to_string(),
                    severity: "error".to_string(),
                    id: format!("verifier:{}", vr.target),
                    file: vr.anchor.clone(),
                    message: format!(
                        "Declared contract verifier `{}` did not match any workspace test or check target — {}",
                        vr.target, vr.reason
                    ),
                });
            } else {
                for rv in resolved {
                    for path in &inspected {
                        if muninn_rules::contract::anchor_matches_any_path(
                            &vr.anchor,
                            std::slice::from_ref(path),
                        ) {
                            declared_links
                                .entry(path.clone())
                                .or_default()
                                .insert(rv.id.clone());
                        }
                    }
                    if !verifiers.iter().any(|existing| existing.id == rv.id) {
                        verifiers.push(rv);
                    }
                }
            }
        }
    }

    let has_blocking_contract = contract_findings.iter().any(|f| f.severity == "error");

    // Resolve per-file provenance before execution, using the *previous* traces.
    evidence.project_gaps = graph.node_gaps_for_cone(ws_root, &cone);
    let no_links = BTreeSet::new();
    let link_index = evidence::VerifierLinkIndex::build(graph, &verifiers);
    for path in &inspected {
        let traced = dynamic_footprints.seeds_for_dynamic_inputs(std::slice::from_ref(path));
        evidence.link_indexed(
            graph,
            path,
            traced,
            &link_index,
            declared_links.get(path).unwrap_or(&no_links),
        );
    }
    if let Some(repo) = repo {
        evidence.transition_reviews = crate::hook::advice::regression::verification(
            repo,
            &inspected,
            dirty_files,
            &mut evidence,
            fast_in_memory_only,
        );
    }
    // The two modes share splitting and deduplication. Only execution needs
    // proof inputs, which may be a whole workspace for each named test.
    if fast_in_memory_only && !evidence.requested_tests.is_empty() {
        for v in &mut verifiers {
            v.cone_files = Vec::new();
        }
    }
    let verifiers = evidence::isolate_named(verifiers, &evidence.requested_tests);
    if fast_in_memory_only {
        evidence.preview = Some(evidence::PreflightPreview::from_plan(
            graph, &verifiers, &inspected,
        ));
        evidence.finish(graph, &[], &[], true);
        let status = evidence.status(has_blocking_contract || !caller_breaks.is_empty(), true);
        let ok = status.exit() == 0;
        return Ok(VerifyReport {
            status,
            evidence,
            ok,
            elapsed_ms: start.elapsed().as_millis() as u64,
            inspected_files: inspected,
            total_workspace_verifiers_est: total_ws_verifiers,
            selected_verifiers: 0,
            cached_hits: 0,
            executed_runs: 0,
            caller_breaks,
            contract_findings,
            learned_antibodies: Vec::new(),
            outcomes: Vec::new(),
        });
    }

    let mut proof_cache = repo
        .map(|r| VerifyProofCache::load_shared(&r.common_git_dir, &r.git_dir))
        .unwrap_or_default();
    let mut baselines = repo
        .map(|r| GreenBaselineStore::load_shared(&r.common_git_dir, &r.git_dir))
        .unwrap_or_default();
    let mut proof_cache_dirty = false;
    let mut baselines_dirty = false;

    let eff_timeout = timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS);

    let mut outcomes = Vec::new();
    let mut cached_hits = 0usize;
    let mut executed_runs = 0usize;
    let mut all_verifiers_ok = true;
    let mut learned_antibodies = Vec::new();
    let learning_scope_matches = explicit_targets.is_empty()
        || inspected.iter().collect::<BTreeSet<_>>() == dirty_files.iter().collect::<BTreeSet<_>>();
    let learning_head = current_head.as_deref().filter(|_| {
        syntax_valid && learning_scope_matches && !has_blocking_contract && caller_breaks.is_empty()
    });

    let mut merkle_ctx = ConeMerkleContext::new(
        ws_root,
        repo.map(|r| r.git_dir.as_path()),
        canon_ws_opt.clone(),
    );
    let mut diagnostic =
        mutate.then(|| mutation::Plan::select(&verifiers, &evidence.requested_tests));
    let mut stopped_groups = BTreeSet::new();
    for v in &verifiers {
        let cmd_display = muninn_polyglot::causal::format_verifier_command_display(v);
        if evidence::chain(v).is_some_and(|key| stopped_groups.contains(key)) {
            outcomes.push(VerifierOutcome {
                id: v.id.clone(),
                command: cmd_display,
                passed: false,
                cached: false,
                exit_code: 0,
                elapsed_ms: 0,
                merkle_proof: String::new(),
                anomaly_lines: Vec::new(),
                failure_frame: None,
                raw_log_id: None,
                not_run: Some("earlier project test group did not pass".to_string()),
                raw_bytes: 0,
            });
            continue;
        }
        let refined = dynamic_footprints.refined_cone_files(ws_root, v, graph);
        let merkle = merkle_ctx.compute(v, refined.as_deref());

        // A database is mutable even if the source tree and connection string are unchanged.
        let stateful = v.id.contains(".integration.test.")
            || v.id.contains(":db:")
            || v.args.iter().any(|a| a.ends_with(":db"));
        if !no_cache && !stateful && !diagnostic.as_ref().is_some_and(|p| p.selects(v)) {
            if let Some(hit) = proof_cache.proofs.get(&v.id) {
                if hit.merkle_hex == merkle {
                    cached_hits += 1;
                    outcomes.push(VerifierOutcome {
                        id: v.id.clone(),
                        command: cmd_display,
                        passed: true,
                        cached: true,
                        exit_code: 0,
                        elapsed_ms: 0,
                        merkle_proof: merkle,
                        anomaly_lines: Vec::new(),
                        failure_frame: None,
                        raw_log_id: None,
                        not_run: None,
                        raw_bytes: 0,
                    });
                    continue;
                }
            }
        }

        let learning_snapshot =
            learning_head.and_then(|head| LearningSnapshot::capture(ws_root, head, dirty_files));
        executed_runs += 1;
        let (exit_code, run_ms, raw_output, traced_reads) =
            run_isolated_verifier_process(ws_root, v, eff_timeout)?;
        merkle_ctx.invalidate_after_subprocess_run();
        if let Some(plan) = diagnostic.as_mut() {
            plan.baseline(v, exit_code, &raw_output, &traced_reads);
        }
        let raw_bytes = raw_output.len();
        let missing = evidence::not_run(ws_root, v, exit_code, &raw_output);
        if exit_code != 0 || missing.is_some() {
            if let Some(key) = evidence::chain(v) {
                stopped_groups.insert(key);
            }
        }
        if let Some(reason) = missing {
            if proof_cache.proofs.remove(&v.id).is_some() {
                proof_cache_dirty = true;
            }
            if reason.starts_with("[spawn-error]")
                || reason.starts_with("[timeout]")
                || evidence.requested_tests.is_empty()
            {
                all_verifiers_ok = false;
            }
            outcomes.push(VerifierOutcome {
                id: v.id.clone(),
                command: cmd_display,
                passed: false,
                cached: false,
                exit_code,
                elapsed_ms: run_ms,
                merkle_proof: merkle,
                anomaly_lines: vec![reason.clone()],
                failure_frame: None,
                raw_log_id: None,
                not_run: Some(reason),
                raw_bytes,
            });
            continue;
        }

        if let Some(r) = repo.filter(|_| {
            evidence::test_kind(v)
                && (exit_code == 0 || verifier_failure_can_teach(exit_code, &raw_output))
        }) {
            let stable_snapshot = learning_snapshot.filter(|snapshot| {
                let current_paths = crate::collect_git_dirty_files_including_deleted(ws_root);
                read_head_and_branch(r)
                    .0
                    .as_deref()
                    .and_then(|head| LearningSnapshot::capture(ws_root, head, &current_paths))
                    .as_ref()
                    == Some(snapshot)
            });
            if let Some(_guard) = acquire_state_lock(&r.common_git_dir, 2_500) {
                let mut state = PrivateImmunityStore::load_shared(&r.common_git_dir, &r.git_dir);
                let worktree_id = blake3::hash(r.git_dir.to_string_lossy().as_bytes());
                if let Some(change) = state.observe_verifier(
                    &v.id,
                    worktree_id.to_hex().as_str(),
                    stable_snapshot.as_ref(),
                    exit_code == 0,
                ) {
                    if state.save(&r.common_git_dir).is_ok() {
                        if let Some(reminder) = change.reminder {
                            learned_antibodies.push(reminder);
                        }
                        contract_findings.retain(|finding| {
                            !change
                                .demoted_ids
                                .iter()
                                .any(|id| finding.id.strip_prefix("antibody:") == Some(id))
                        });
                    }
                }
            }
        }

        if exit_code == 0 {
            if dynamic_footprints.record_passing_trace(v, traced_reads, graph) {
                footprints_dirty = true;
            }
            let post_refined = dynamic_footprints.refined_cone_files(ws_root, v, graph);
            let post_merkle = merkle_ctx.compute(v, post_refined.as_deref());
            if baselines.record_green_output(&v.id, &raw_output) {
                baselines_dirty = true;
            }
            if !stateful {
                proof_cache.insert_proof(
                    v.id.clone(),
                    ProofEntry {
                        merkle_hex: post_merkle.clone(),
                        verified_at_ms: Utc::now().timestamp_millis(),
                        elapsed_ms: run_ms,
                    },
                );
                proof_cache_dirty = true;
            }
            outcomes.push(VerifierOutcome {
                id: v.id.clone(),
                command: cmd_display,
                passed: true,
                cached: false,
                exit_code: 0,
                elapsed_ms: run_ms,
                merkle_proof: post_merkle,
                anomaly_lines: Vec::new(),
                failure_frame: None,
                raw_log_id: None,
                not_run: None,
                raw_bytes,
            });
        } else {
            all_verifiers_ok = false;
            sync_signals_ledger_for_outcome(repo, v, false, exit_code);
            // Evict any stale green proof for this verifier immediately on failure!
            if proof_cache.proofs.remove(&v.id).is_some() {
                proof_cache_dirty = true;
            }
            let green_hashes = baselines.templates.get(&v.id).map(Vec::as_slice);
            let anomalies = extract_differential_anomalies(&raw_output, green_hashes);
            let frame = locate_first_workspace_frame_with_cwd(ws_root, &v.cwd_rel, &anomalies)
                .or_else(|| {
                    let tail: Vec<String> = raw_output
                        .lines()
                        .rev()
                        .take(120)
                        .map(str::to_string)
                        .collect::<Vec<_>>()
                        .into_iter()
                        .rev()
                        .collect();
                    locate_first_workspace_frame_with_cwd(ws_root, &v.cwd_rel, &tail)
                });
            let log_id = repo.and_then(|r| save_raw_failure_log(&r.git_dir, &v.id, &raw_output));

            outcomes.push(VerifierOutcome {
                id: v.id.clone(),
                command: cmd_display,
                passed: false,
                cached: false,
                exit_code,
                elapsed_ms: run_ms,
                merkle_proof: merkle,
                anomaly_lines: anomalies,
                failure_frame: frame,
                raw_log_id: log_id,
                not_run: None,
                raw_bytes,
            });
        }
    }

    merkle_ctx.save_if_dirty(repo.map(|r| r.git_dir.as_path()));
    if proof_cache_dirty || baselines_dirty || footprints_dirty {
        if let Some(r) = repo {
            let _guard = acquire_state_lock(&r.common_git_dir, 2_500);
            if proof_cache_dirty {
                proof_cache.save(&r.common_git_dir);
            }
            if baselines_dirty {
                baselines.save(&r.common_git_dir);
            }
            if footprints_dirty {
                dynamic_footprints.save(&r.common_git_dir);
            }
        }
    }

    if let Some(repo) = repo {
        crate::hook::advice::regression::revalidate(repo, &mut evidence);
    }
    evidence.finish(graph, &verifiers, &outcomes, false);
    if all_verifiers_ok && evidence.incomplete_tests.is_empty() {
        for (v, out) in verifiers.iter().zip(&outcomes) {
            if out.passed && !out.cached {
                sync_signals_ledger_for_outcome(repo, v, true, 0);
            }
        }
    }
    let selected_units: usize = verifiers.iter().map(|v| v.target_unit_count()).sum();
    let status = evidence.status(
        has_blocking_contract || !caller_breaks.is_empty() || !all_verifiers_ok,
        false,
    );
    let ok = status.exit() == 0;
    if let Some(plan) = diagnostic {
        evidence.mutation = Some(plan.run(ws_root, &inspected, status, eff_timeout));
    }
    Ok(VerifyReport {
        status,
        evidence,
        ok,
        elapsed_ms: start.elapsed().as_millis() as u64,
        inspected_files: inspected,
        total_workspace_verifiers_est: total_ws_verifiers.max(selected_units),
        selected_verifiers: selected_units,
        cached_hits,
        executed_runs,
        caller_breaks,
        contract_findings,
        learned_antibodies,
        outcomes,
    })
}

pub fn format_verify_report_human(rep: &VerifyReport) -> String {
    let mut lines = Vec::new();
    let e = &rep.evidence;
    let title = match rep.status {
        Status::Failed => "FAIL verify",
        Status::Incomplete => "INCOMPLETE verify",
        Status::Passed => "PASS verify",
        Status::PreflightOnly => "Preflight only",
        Status::NotApplicable => "No applicable tests",
        Status::NoTests => "No linked tests",
        Status::ChecksOnly => "Checks only",
    };
    if let Some(preview) = &e.preview {
        lines.push(format!(
            "{title} · {}ms · no tests run (--fast) · {}",
            rep.elapsed_ms,
            preview.summary(&rep.inspected_files)
        ));
    } else {
        lines.push(format!("{title} · {}ms · {} test target(s), {} typecheck(s), {} other check(s) · {} ran, {} cached",rep.elapsed_ms,e.test_targets,e.typecheck_targets,e.other_checks,rep.executed_runs,rep.cached_hits));
    }
    if let Some(m) = &e.mutation {
        lines.push(m.summary());
    }
    if let Some(note) = e.observation_gap() {
        lines.push(format!("  {note}"));
    }
    for review in e.transition_reviews.iter().take(3) {
        lines.push(format!("  {review}"));
    }
    if e.transition_reviews.len() > 3 {
        lines.push("  ? More changed relationships in --json".into());
    }
    for review in e.locale_reviews.iter().take(3) {
        lines.push(review.summary());
    }
    if e.locale_reviews.len() > 3 {
        lines.push("  ? More locale suggestions in --json".into());
    }
    for item in &e.incomplete_tests {
        lines.push(format!("  ! incomplete: {} — {}", item.path, item.reason));
    }
    if let Some((name, _)) = e.test_evidence.iter().find(|(name, state)| {
        **state == evidence::Receipt::NotRun && !e.requested_tests.contains(*name)
    }) {
        lines.push(format!("  ? Linked test lacks an execution result: {name}"));
    }
    if !e.unmapped_files.is_empty() {
        let shown = e.unmapped_files.len().min(6);
        let rest = e.unmapped_files.len() - shown;
        let more = if rest > 0 {
            format!(" (+{rest} more)")
        } else {
            String::new()
        };
        lines.push(format!(
            "  ? No test link: {}{more}. Review project checks or add a focused test.",
            e.unmapped_files[..shown].join(", ")
        ));
    }
    if e.project_gaps.len() > 6 {
        lines.push(format!(
            "  ? {} project gaps (first 6 below, use --json for all)",
            e.project_gaps.len()
        ));
    }
    for gap in e.project_gaps.iter().take(6) {
        lines.push(format!("  ? {gap}"));
    }
    for cf in &rep.contract_findings {
        lines.push(format!(
            "  ! [{} · {}] {}",
            cf.severity.to_uppercase(),
            cf.id,
            cf.message
        ));
    }
    for cb in &rep.caller_breaks {
        lines.push(format!(
            "  ! [CALLER BREAK] {}:{} (from {}) — {}",
            cb.caller_file, cb.caller_line, cb.target_file, cb.reason
        ));
    }
    for ab in &rep.learned_antibodies {
        lines.push(format!("  + [Local learning reminder] {ab}"));
    }

    for out in &rep.outcomes {
        if out.passed {
            continue;
        }
        if let Some(reason) = &out.not_run {
            lines.push(format!("  ! {} — {}", out.id, reason));
            continue;
        }
        lines.push(format!(
            "\n  ✗ {} (`{}`) exited {} in {}ms (raw {}B -> {} anomaly line(s)):",
            out.id,
            out.command,
            out.exit_code,
            out.elapsed_ms,
            out.raw_bytes,
            out.anomaly_lines.len()
        ));
        for al in &out.anomaly_lines {
            lines.push(format!("    {al}"));
        }
        if let Some(frame) = &out.failure_frame {
            lines.push(format!(
                "\n  [Failure Frame · {}:{}]",
                frame.file, frame.line
            ));
            lines.push(frame.snippet.clone());
        }
        if let Some(lid) = &out.raw_log_id {
            lines.push(format!(
                "  [Full Log Handle] `muninn verify --log {lid} --lines 1:80`"
            ));
        }
    }

    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn baseline_differential_catches_buried_custom_domain_errors_and_string_assertions() {
        let mut green = String::new();
        for i in 1..=300 {
            green.push_str(&format!(
                "[worker-1] processed reconciliation row {i} in 4ms: OK\n"
            ));
        }
        green.push_str("reconciliation completed: 300 rows verified\n");

        let mut store = GreenBaselineStore::default();
        store.record_green_output("reconcile", &green);

        // Now inject a custom domain error + string assertion right in the middle of 1,000 noisy lines!
        let mut red = String::new();
        for i in 1..=500 {
            red.push_str(&format!(
                "[worker-2] processed reconciliation row {i} in 7ms: OK\n"
            ));
        }
        red.push_str("ERROR row 47 | invalid currency EURR (expected ISO-4217 code)\n");
        red.push_str("assertion `left == right` failed: left: \"EURR\", right: \"EUR\"\n");
        for i in 501..=1000 {
            red.push_str(&format!(
                "[worker-2] processed reconciliation row {i} in 5ms: OK\n"
            ));
        }

        let anomalies = extract_differential_anomalies(
            &red,
            store.templates.get("reconcile").map(Vec::as_slice),
        );
        assert_eq!(
            anomalies.len(),
            2,
            "only the 2 novel anomaly lines should survive: {anomalies:?}"
        );
        assert!(anomalies[0].contains("row 47 | invalid currency EURR"));
        assert!(anomalies[1].contains("left: \"EURR\", right: \"EUR\""));

        // `0 failed` in green baseline must NOT mask `2 failed` in failing output!
        store.record_green_output("suite", "Tests: 18 passed, 0 failed\n");
        let suite_anoms = extract_differential_anomalies(
            "Tests: 16 passed, 2 failed\n",
            store.templates.get("suite").map(Vec::as_slice),
        );
        assert_eq!(suite_anoms.len(), 1);
    }

    #[test]
    fn locate_workspace_frame_handles_nextjs_routes_file_urls_tsc_python_and_skips_tsx_bundle_columns(
    ) {
        let dir = tempfile::TempDir::new().unwrap();
        let next_page = dir.path().join("src/app/[locale]/(admin)/page.tsx");
        fs::create_dir_all(next_page.parent().unwrap()).unwrap();
        fs::write(&next_page, "l1\nl2\nl3\nl4\nl5\nl6\n").unwrap();

        let py_file = dir.path().join("services/billing.py");
        fs::create_dir_all(py_file.parent().unwrap()).unwrap();
        fs::write(&py_file, "a\nb\nc\nd\n").unwrap();

        let lines = vec![
            format!("    at Object.<anonymous> ({}:2:2734)", next_page.display()),
            format!("    at Page (file://{}:4:9)", next_page.display()),
        ];
        let frame = locate_first_workspace_frame(dir.path(), &lines).expect("next.js frame");
        assert_eq!(frame.file, "src/app/[locale]/(admin)/page.tsx");
        assert_eq!(frame.line, 4);

        let tsc_lines =
            vec!["src/app/[locale]/(admin)/page.tsx(5,3): error TS2322: Type mismatch".to_string()];
        let tsc_frame = locate_first_workspace_frame(dir.path(), &tsc_lines).expect("tsc frame");
        assert_eq!(tsc_frame.line, 5);

        let py_lines = vec![format!(
            "  File \"{}\", line 3, in charge",
            py_file.display()
        )];
        let py_frame = locate_first_workspace_frame(dir.path(), &py_lines).expect("python frame");
        assert_eq!(py_frame.file, "services/billing.py");
        assert_eq!(py_frame.line, 3);
    }

    #[test]
    fn proof_cache_evicts_oldest_verified_at_ms_instead_of_alphabetical_first_key() {
        let mut cache = VerifyProofCache::default();
        // Insert alphabetically first key `"aaa"` as the NEWEST proof
        cache.insert_proof(
            "aaa".to_string(),
            ProofEntry {
                merkle_hex: "m-newest".to_string(),
                verified_at_ms: 9_000_000,
                elapsed_ms: 10,
            },
        );
        // Insert `"zzz"` as the OLDEST proof (`verified_at_ms = 1_000`)
        cache.insert_proof(
            "zzz".to_string(),
            ProofEntry {
                merkle_hex: "m-oldest".to_string(),
                verified_at_ms: 1_000,
                elapsed_ms: 10,
            },
        );
        for i in 0..(MAX_CACHED_PROOFS - 2) {
            cache.insert_proof(
                format!("mid-{i:04}"),
                ProofEntry {
                    merkle_hex: "m".to_string(),
                    verified_at_ms: 50_000 + i as i64,
                    elapsed_ms: 5,
                },
            );
        }
        assert_eq!(cache.proofs.len(), MAX_CACHED_PROOFS);

        // Inserting one more key must evict `"zzz"` (oldest timestamp), NOT `"aaa"` (alphabetically first)!
        cache.insert_proof(
            "incoming".to_string(),
            ProofEntry {
                merkle_hex: "m-in".to_string(),
                verified_at_ms: 9_500_000,
                elapsed_ms: 5,
            },
        );
        assert_eq!(cache.proofs.len(), MAX_CACHED_PROOFS);
        assert!(
            cache.proofs.contains_key("aaa"),
            "newest alphabetically-first entry `aaa` must survive eviction"
        );
        assert!(
            !cache.proofs.contains_key("zzz"),
            "oldest entry `zzz` must be evicted"
        );
    }

    #[test]
    fn save_raw_failure_log_preserves_newest_log_across_16_minute_millisecond_wraparound() {
        let dir = tempfile::TempDir::new().unwrap();
        let git_dir = dir.path();

        // Simulate 8 older logs just before a `% 1_000_000` wraparound boundary (e.g. ...999_991..=999_998)
        let base_ts = 1_700_000_999_990i64;
        for i in 1..=8 {
            let id = save_raw_failure_log_at(git_dir, "suite", &format!("old-{i}"), base_ts + i)
                .unwrap();
            assert_eq!(id.split('-').next().unwrap().len(), 13);
        }

        // Now record the 9th (newest!) log right AFTER crossing the `...1_000_000` boundary!
        // Under the old `% 1_000_000` scheme this got prefix `5-...` and immediately deleted itself!
        let newest_ts = 1_700_001_000_005i64;
        let newest_id =
            save_raw_failure_log_at(git_dir, "suite", "newest-failure-payload", newest_ts).unwrap();
        let loaded = read_saved_log(git_dir, &newest_id, None).unwrap();
        assert!(
            loaded.contains("newest-failure-payload"),
            "newest log across 1_000_000ms boundary must never self-delete: {loaded}"
        );
    }

    #[test]
    fn stat_cached_cone_merkle_is_bit_for_bit_identical_to_uncached_across_same_length_mtime_resets(
    ) {
        use std::fs::{File, FileTimes};
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path();
        let git_dir = root.join(".git");
        fs::create_dir_all(&git_dir).unwrap();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join("migrations")).unwrap();
        fs::create_dir_all(root.join(".muninn")).unwrap();
        fs::write(root.join(".muninn/contracts.toml"), "").unwrap();
        fs::write(root.join("src/a.ts"), "export const a = 111;\n").unwrap();
        fs::write(root.join("migrations/01.sql"), "SELECT 1;\n").unwrap();

        let v = AffectedVerifier {
            id: "node.node_test:.:tests/a.test.ts".to_string(),
            kind: VerifierKind::NodeTestFiles,
            cwd_rel: ".".to_string(),
            program: "node".to_string(),
            args: vec!["--test".to_string(), "tests/a.test.ts".to_string()],
            reason: "test".to_string(),
            cone_files: vec![
                "src/a.ts".to_string(),
                "dir:migrations".to_string(),
                "src/missing.ts".to_string(),
            ],
        };

        let canon = fs::canonicalize(root).ok();
        let mut ctx1 = ConeMerkleContext::new(root, Some(&git_dir), canon.clone());
        let d1 = ctx1.compute(&v, None);
        let ref1 = compute_cone_merkle_uncached_reference(root, &v, None);
        assert_eq!(d1, ref1);
        ctx1.save_if_dirty(Some(&git_dir));

        // Warm session reload from `merkle-stat.bin`
        let mut ctx2 = ConeMerkleContext::new(root, Some(&git_dir), canon.clone());
        assert_eq!(ctx2.compute(&v, None), ref1);

        // Same-length overwrite with `mtime` rolled back (kernel advances `ctime`) -> must invalidate!
        let old_mtime = fs::metadata(root.join("src/a.ts"))
            .unwrap()
            .modified()
            .unwrap();
        fs::write(root.join("src/a.ts"), "export const a = 222;\n").unwrap();
        File::options()
            .write(true)
            .open(root.join("src/a.ts"))
            .unwrap()
            .set_times(FileTimes::new().set_modified(old_mtime))
            .unwrap();

        let mut ctx3 = ConeMerkleContext::new(root, Some(&git_dir), canon);
        let d3 = ctx3.compute(&v, None);
        let ref3 = compute_cone_merkle_uncached_reference(root, &v, None);
        assert_ne!(ref1, ref3);
        assert_eq!(d3, ref3);
    }
}
