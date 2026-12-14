#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{mpsc, LazyLock};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{ensure, Context, Result};
use chrono::Utc;
use muninn_polyglot::causal::{
    resolve_confined_workspace_file, AffectedVerifier, CausalWorkspaceGraph,
};
use muninn_polyglot::graph::EditCallerGraph;
use muninn_polyglot::languages::{parse_and_mask, BuiltinLang};
use muninn_protocol::CallerBreak;
use muninn_recorder::git_store::{read_head_and_branch, GitRepoPaths};
use muninn_rules::contract::{
    evaluate_contracts, redact_secrets, ContractFinding, PrivateImmunityStore,
    SharedContractManifest,
};
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::trace_audit::{
    attach_runtime_file_auditors, harvest_confined_reads, DynamicFootprintStore,
};

const DEFAULT_TIMEOUT_MS: u64 = 120_000;
const MAX_CACHED_PROOFS: usize = 128;
const MAX_GREEN_TEMPLATES: usize = 512;
const MAX_ANOMALY_LINES: usize = 45;
const MAX_RAW_LOG_BYTES: usize = 512 * 1024;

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
    pub raw_bytes: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifyReport {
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

    pub fn save(&self, git_dir: &Path) {
        let p = Self::path(git_dir);
        if let Some(parent) = p.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(bytes) = serde_json::to_vec_pretty(self) {
            let tmp = p.with_extension(format!("tmp.{}", std::process::id()));
            if fs::write(&tmp, bytes).is_ok() && fs::rename(&tmp, &p).is_err() {
                let _ = fs::remove_file(&p);
                let _ = fs::rename(&tmp, &p);
            }
        }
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

    pub fn save(&self, git_dir: &Path) {
        let p = Self::path(git_dir);
        if let Some(parent) = p.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(bytes) = serde_json::to_vec(self) {
            let tmp = p.with_extension(format!("tmp.{}", std::process::id()));
            if fs::write(&tmp, bytes).is_ok() && fs::rename(&tmp, &p).is_err() {
                let _ = fs::remove_file(&p);
                let _ = fs::rename(&tmp, &p);
            }
        }
    }

    pub fn record_green_output(&mut self, verifier_id: &str, raw_output: &str) {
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
        self.templates
            .insert(verifier_id.to_string(), hashes.into_iter().collect());
    }
}

pub fn strip_ansi(input: &str) -> String {
    static ANSI_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\x1b\[[0-9;:]*[A-Za-z]").unwrap());
    ANSI_RE.replace_all(input, "").into_owned()
}

pub fn template_hash(clean_line: &str) -> u64 {
    static VOLATILE_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"\b(?:0x[0-9a-fA-F]+|[0-9a-fA-F]{8,}|\d+(?:\.\d+)?(?:ms|s|ns|us|B|KB|MB)|\d+)\b",
        )
        .unwrap()
    });
    let normalized = VOLATILE_RE.replace_all(clean_line, "<N>");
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
        || (clean.starts_with("running 1 test"))
        || (clean.starts_with("test ") && clean.ends_with(" ... ok"))
        || (clean.starts_with("test result: ok."))
        || clean.starts_with("note: run with `RUST_BACKTRACE=1`")
        || clean == "failures:"
}

/// Extract novel high-surprise failure lines by subtracting the Passing Green Baseline + universal build chatter.
/// Preserves 100% of string/struct assertion operands and custom middle-of-log domain errors!
pub fn extract_differential_anomalies(
    raw_output: &str,
    green_hashes: Option<&[u64]>,
) -> Vec<String> {
    let baseline_set: BTreeSet<u64> = green_hashes
        .map(|s| s.iter().copied().collect())
        .unwrap_or_default();

    let mut anomalies: Vec<String> = Vec::new();
    let mut last_template: Option<u64> = None;
    let mut repeat_count = 0usize;

    for raw_line in raw_output.lines() {
        let clean = strip_ansi(raw_line).trim_end().to_string();
        let trimmed = clean.trim();
        if is_universal_build_chatter(trimmed) {
            continue;
        }
        let th = template_hash(trimmed);
        if baseline_set.contains(&th) {
            continue;
        }

        // Collapse identical runaway loop lines
        if last_template == Some(th) {
            repeat_count += 1;
            continue;
        }
        if repeat_count > 0 {
            anomalies.push(format!("  ... (repeated {repeat_count} more times)"));
            repeat_count = 0;
        }
        last_template = Some(th);

        let redacted = redact_secrets(&clean);
        if anomalies.len() < MAX_ANOMALY_LINES {
            anomalies.push(redacted);
        } else if anomalies.len() == MAX_ANOMALY_LINES {
            anomalies
                .push("  ... (additional failure lines saved in local log handle)".to_string());
        }
    }
    if repeat_count > 0 && anomalies.len() <= MAX_ANOMALY_LINES {
        anomalies.push(format!("  ... (repeated {repeat_count} more times)"));
    }
    anomalies
}

pub fn locate_first_workspace_frame(ws_root: &Path, lines: &[String]) -> Option<SourceFrame> {
    static LOC_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"([A-Za-z0-9_./\\-]+\.(?:rs|ts|tsx|mts|cts|js|jsx|mjs|cjs|vue|svelte|astro|py|go)):(\d+)",
        )
        .unwrap()
    });
    for line in lines {
        for cap in LOC_RE.captures_iter(line) {
            let Ok(line_no) = cap[2].parse::<usize>() else {
                continue;
            };
            if line_no == 0 {
                continue;
            }
            let Some((rel, full)) = resolve_confined_workspace_file(ws_root, &cap[1]) else {
                continue;
            };
            if let Ok(src) = fs::read_to_string(&full) {
                let src_lines: Vec<&str> = src.lines().collect();
                if line_no <= src_lines.len() {
                    let s = line_no.saturating_sub(3);
                    let e = (line_no + 2).min(src_lines.len());
                    let mut snippet = Vec::new();
                    for (idx, sl) in src_lines[s..e].iter().enumerate() {
                        let cur_ln = s + idx + 1;
                        let marker = if cur_ln == line_no { ">" } else { " " };
                        snippet.push(format!("  {marker} {:>4} | {}", cur_ln, redact_secrets(sl)));
                    }
                    return Some(SourceFrame {
                        file: rel,
                        line: line_no,
                        snippet: snippet.join("\n"),
                    });
                }
            }
        }
    }
    None
}

fn compute_cone_merkle(
    ws_root: &Path,
    verifier: &AffectedVerifier,
    override_cone: Option<&[String]>,
) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(verifier.id.as_bytes());
    hasher.update(b"\0");
    hasher.update(verifier.program.as_bytes());
    for a in &verifier.args {
        hasher.update(b"\0");
        hasher.update(a.as_bytes());
    }
    let shared_path = SharedContractManifest::path(ws_root);
    if let Ok(bytes) = fs::read(&shared_path) {
        hasher.update(b"\0contracts:");
        hasher.update(blake3::hash(&bytes).as_bytes());
    }
    let canon_ws = fs::canonicalize(ws_root).ok();
    let files = override_cone.unwrap_or(&verifier.cone_files);
    for rel in files {
        if let Some(dir_rel) = rel.strip_prefix("dir:") {
            hasher.update(b"\0dir:");
            hasher.update(dir_rel.as_bytes());
            let dir_full = ws_root.join(dir_rel);
            if let Ok(rd) = fs::read_dir(&dir_full) {
                let mut entries: Vec<(String, PathBuf)> = rd
                    .flatten()
                    .filter_map(|e| {
                        let ft = e.file_type().ok()?;
                        if !ft.is_file() || ft.is_symlink() {
                            return None;
                        }
                        let ep = e.path();
                        if let Some(cw) = &canon_ws {
                            let ce = fs::canonicalize(&ep).ok()?;
                            if !ce.starts_with(cw) {
                                return None;
                            }
                        }
                        Some((e.file_name().to_string_lossy().into_owned(), ep))
                    })
                    .collect();
                entries.sort_by(|a, b| a.0.cmp(&b.0));
                for (fname, fpath) in entries.into_iter().take(64) {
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
    let logs_dir = git_dir.join("muninn").join("logs");
    fs::create_dir_all(&logs_dir).ok()?;
    let id = format!(
        "{}-{}",
        Utc::now().timestamp_millis() % 1_000_000,
        &blake3::hash(verifier_id.as_bytes()).to_hex().as_str()[..6]
    );
    let redacted = redact_secrets(raw_output);
    let capped = utf8_safe_prefix(&redacted, MAX_RAW_LOG_BYTES);
    fs::write(logs_dir.join(format!("{id}.log")), capped.as_bytes()).ok()?;

    // Prune ring buffer to latest 8 logs
    if let Ok(rd) = fs::read_dir(&logs_dir) {
        let mut entries: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "log"))
            .collect();
        entries.sort();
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

    let strict_sandbox = std::env::var("MUNINN_SANDBOX")
        .ok()
        .is_some_and(|v| v == "strict");

    let mut cmd = if cfg!(target_os = "macos")
        && strict_sandbox
        && Path::new("/usr/bin/sandbox-exec").is_file()
    {
        let profile = "(version 1)(allow default)(deny network-outbound (remote ip))";
        let mut c = Command::new("/usr/bin/sandbox-exec");
        c.args(["-p", profile, &verifier.program]);
        c.args(&verifier.args);
        c
    } else {
        let mut c = Command::new(&verifier.program);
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
                format!(
                    "[spawn-error] failed launching verifier `{}`: {err}",
                    verifier.program
                ),
                Vec::new(),
            ));
        }
    };

    let mut stdout_pipe = child.stdout.take().context("missing stdout pipe")?;
    let mut stderr_pipe = child.stderr.take().context("missing stderr pipe")?;

    let (out_tx, out_rx) = mpsc::channel();
    let (err_tx, err_rx) = mpsc::channel();

    thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = (&mut stdout_pipe)
            .take(2 * 1024 * 1024)
            .read_to_end(&mut buf);
        // Drain remaining bytes to EOF so chatty >2 MiB tests never receive SIGPIPE!
        let _ = io::copy(&mut stdout_pipe, &mut io::sink());
        let _ = out_tx.send(buf);
    });
    thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = (&mut stderr_pipe)
            .take(2 * 1024 * 1024)
            .read_to_end(&mut buf);
        let _ = io::copy(&mut stderr_pipe, &mut io::sink());
        let _ = err_tx.send(buf);
    });

    let deadline = Duration::from_millis(timeout_ms);
    let mut timed_out = false;
    let exit_code = loop {
        if let Some(status) = child.try_wait()? {
            break status.code().unwrap_or(1);
        }
        if start.elapsed() >= deadline {
            timed_out = true;
            #[cfg(unix)]
            {
                let neg_pgid = format!("-{}", child.id());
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
        thread::sleep(Duration::from_millis(15));
    };

    let elapsed_ms = start.elapsed().as_millis() as u64;
    // Bounded wait so leaked grandchild stdio descriptors can never deadlock `muninn verify`!
    let out_bytes = out_rx
        .recv_timeout(Duration::from_millis(150))
        .unwrap_or_default();
    let err_bytes = err_rx
        .recv_timeout(Duration::from_millis(150))
        .unwrap_or_default();

    let mut combined = if timed_out {
        format!(
            "[timeout] Verifier `{}` exceeded {} ms limit and was terminated.\n",
            verifier.id, timeout_ms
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

    let traced_reads = if exit_code == 0 {
        harvest_confined_reads(ws_root, audit_harness.as_ref())
    } else {
        Vec::new()
    };

    Ok((exit_code, elapsed_ms, combined, traced_reads))
}

#[allow(clippy::too_many_arguments)]
pub fn execute_verify(
    ws_root: &Path,
    repo: Option<&GitRepoPaths>,
    graph: &mut CausalWorkspaceGraph,
    explicit_targets: &[String],
    dirty_files: &[String],
    fast_in_memory_only: bool,
    no_cache: bool,
    timeout_ms: Option<u64>,
) -> Result<VerifyReport> {
    let start = Instant::now();

    let raw_inspected: Vec<String> = if !explicit_targets.is_empty() {
        explicit_targets
            .iter()
            .map(|f| {
                let pb = Path::new(f);
                if pb.is_absolute() {
                    pb.strip_prefix(ws_root)
                        .unwrap_or(pb)
                        .to_string_lossy()
                        .replace('\\', "/")
                } else {
                    f.replace('\\', "/")
                }
            })
            .collect()
    } else {
        dirty_files.to_vec()
    };

    // Capture importers of any deleted files BEFORE `refresh_incremental` prunes deleted nodes!
    let pre_refresh_cone = graph.transitive_affected_files(&raw_inspected);
    let changed = graph.refresh_incremental(ws_root);
    if changed > 0 {
        if let Some(r) = repo {
            graph.save_cache(&r.git_dir);
        }
    }
    let mut dynamic_footprints = repo
        .map(|r| DynamicFootprintStore::load(&r.git_dir))
        .unwrap_or_default();
    let mut footprints_dirty = false;

    let mut combined_seeds: BTreeSet<String> = raw_inspected.iter().cloned().collect();
    for item in pre_refresh_cone {
        combined_seeds.insert(item);
    }
    for dyn_seed in dynamic_footprints.seeds_for_dynamic_inputs(&raw_inspected) {
        combined_seeds.insert(dyn_seed);
    }
    let inspected = raw_inspected;
    let verifier_seeds: Vec<String> = combined_seeds.into_iter().collect();

    let shared_contracts = SharedContractManifest::load(ws_root).unwrap_or_default();
    let mut private_immunity = repo
        .map(|r| PrivateImmunityStore::load(&r.git_dir))
        .unwrap_or_default();
    let current_head = repo.and_then(|r| read_head_and_branch(r).0);
    if private_immunity.reconcile_with_graph(graph, ws_root, current_head.as_deref()) {
        if let Some(r) = repo {
            let _ = private_immunity.save(&r.git_dir);
        }
    }

    // 1. Millisecond In-Memory Pre-Flight: Tree-sitter Syntax + Contract Checks + AST Caller Signature Breaks
    let mut contract_findings =
        evaluate_contracts(ws_root, &shared_contracts, &private_immunity, &inspected);
    for rel in &inspected {
        let full = ws_root.join(rel);
        if BuiltinLang::from_path(&full).is_some() {
            if let Ok(raw) = fs::read_to_string(&full) {
                if !parse_and_mask(&full, &raw).syntax_ok {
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
            }
        }
    }
    let syntax_valid = !contract_findings.iter().any(|f| f.kind == "syntax_error");
    let has_blocking_contract = contract_findings.iter().any(|f| f.severity == "error");

    let mut caller_breaks = Vec::new();
    if !inspected.is_empty() {
        let existing_targets: Vec<&str> = inspected
            .iter()
            .map(String::as_str)
            .filter(|rel| BuiltinLang::from_path(&ws_root.join(rel)).is_some())
            .collect();
        if !existing_targets.is_empty() {
            let mut focused = EditCallerGraph::new(ws_root, existing_targets.iter().copied());
            for rel in existing_targets {
                if let Ok(src) = fs::read_to_string(ws_root.join(rel)) {
                    caller_breaks.extend(focused.check(ws_root, rel, &src, None));
                }
            }
        }
    }

    // Estimate total workspace verifier targets (so report shows honest causal cone reduction!)
    let total_ws_verifiers = graph.total_verifier_targets_count(ws_root);

    if fast_in_memory_only || inspected.is_empty() {
        let ok = !has_blocking_contract && caller_breaks.is_empty();
        return Ok(VerifyReport {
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

    let verifiers = graph.affected_verifiers(ws_root, &verifier_seeds);
    let mut proof_cache = repo
        .map(|r| VerifyProofCache::load(&r.git_dir))
        .unwrap_or_default();
    let mut baselines = repo
        .map(|r| GreenBaselineStore::load(&r.git_dir))
        .unwrap_or_default();

    let eff_timeout = timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS);

    let mut outcomes = Vec::new();
    let mut cached_hits = 0usize;
    let mut executed_runs = 0usize;
    let mut all_verifiers_ok = true;
    let mut learned_antibodies = Vec::new();
    let mut immunity_dirty = false;

    for v in &verifiers {
        let cmd_display = muninn_polyglot::causal::format_verifier_command_display(v);
        let refined = dynamic_footprints.refined_cone_files(ws_root, v, graph);
        let merkle = compute_cone_merkle(ws_root, v, refined.as_deref());

        if !no_cache {
            if let Some(hit) = proof_cache.proofs.get(&v.id) {
                if hit.merkle_hex == merkle {
                    cached_hits += 1;
                    if let Some(ab) = private_immunity.record_recovery(&v.id, &inspected, graph) {
                        learned_antibodies.push(ab.summary);
                        immunity_dirty = true;
                    }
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
                        raw_bytes: 0,
                    });
                    continue;
                }
            }
        }

        executed_runs += 1;
        let (exit_code, run_ms, raw_output, traced_reads) =
            run_isolated_verifier_process(ws_root, v, eff_timeout)?;
        let raw_bytes = raw_output.len();

        if exit_code == 0 {
            if dynamic_footprints.record_passing_trace(v, traced_reads, graph) {
                footprints_dirty = true;
            }
            let post_refined = dynamic_footprints.refined_cone_files(ws_root, v, graph);
            let post_merkle = compute_cone_merkle(ws_root, v, post_refined.as_deref());
            baselines.record_green_output(&v.id, &raw_output);
            if proof_cache.proofs.len() >= MAX_CACHED_PROOFS
                && !proof_cache.proofs.contains_key(&v.id)
            {
                if let Some(first_key) = proof_cache.proofs.keys().next().cloned() {
                    proof_cache.proofs.remove(&first_key);
                }
            }
            proof_cache.proofs.insert(
                v.id.clone(),
                ProofEntry {
                    merkle_hex: post_merkle.clone(),
                    verified_at_ms: Utc::now().timestamp_millis(),
                    elapsed_ms: run_ms,
                },
            );
            if let Some(ab) = private_immunity.record_recovery(&v.id, &inspected, graph) {
                learned_antibodies.push(ab.summary);
                immunity_dirty = true;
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
                raw_bytes,
            });
        } else {
            all_verifiers_ok = false;
            // Evict any stale green proof for this verifier immediately on failure!
            proof_cache.proofs.remove(&v.id);
            let green_hashes = baselines.templates.get(&v.id).map(Vec::as_slice);
            let anomalies = extract_differential_anomalies(&raw_output, green_hashes);
            let frame = locate_first_workspace_frame(ws_root, &anomalies);
            let headline = anomalies
                .first()
                .cloned()
                .unwrap_or_else(|| format!("exit {exit_code}"));
            private_immunity.record_failure(
                &v.id,
                &inspected,
                syntax_valid,
                &headline,
                Utc::now().timestamp_millis(),
            );
            immunity_dirty = true;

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
                raw_bytes,
            });
        }
    }

    if let Some(r) = repo {
        proof_cache.save(&r.git_dir);
        baselines.save(&r.git_dir);
        if footprints_dirty {
            dynamic_footprints.save(&r.git_dir);
        }
        if immunity_dirty {
            let _ = private_immunity.save(&r.git_dir);
        }
    }

    let ok = !has_blocking_contract && caller_breaks.is_empty() && all_verifiers_ok;
    Ok(VerifyReport {
        ok,
        elapsed_ms: start.elapsed().as_millis() as u64,
        inspected_files: inspected,
        total_workspace_verifiers_est: total_ws_verifiers,
        selected_verifiers: verifiers.len(),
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
    let skipped = rep
        .total_workspace_verifiers_est
        .saturating_sub(rep.selected_verifiers);

    if rep.ok {
        let proof_tag = rep
            .outcomes
            .first()
            .map(|o| format!(" [proof: {}]", o.merkle_proof))
            .unwrap_or_default();
        lines.push(format!(
            "PASS verify · {}ms · {}/{} affected targets green ({} cached, {} ran, {} untouched skipped){proof_tag}",
            rep.elapsed_ms,
            rep.selected_verifiers,
            rep.total_workspace_verifiers_est,
            rep.cached_hits,
            rep.executed_runs,
            skipped
        ));
    } else {
        lines.push(format!(
            "FAIL verify · {}ms · {} file(s) in causal cone",
            rep.elapsed_ms,
            rep.inspected_files.len()
        ));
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
        lines.push(format!("  + [Muninn Antibody Learned] {ab}"));
    }

    for out in &rep.outcomes {
        if out.passed {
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
    }
}
