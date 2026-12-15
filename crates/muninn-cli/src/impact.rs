#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::fs;
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{bail, ensure, Context, Result};
use muninn_polyglot::causal::{estimate_tokens, CausalWorkspaceGraph};
use muninn_recorder::cochange::load_or_update_cochange;
use muninn_recorder::git_store::GitRepoPaths;
use muninn_rules::contract::{redact_secrets, SharedContractManifest};
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

const DEFAULT_COMMITS: usize = 12;
const MAX_COMMITS: usize = 40;
const MAX_FILES_IN_REPLAY_COMMIT: usize = 60;
const DEFAULT_SLICE_BUDGET: usize = 1400;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommitImpactRow {
    pub oid: String,
    pub subject: String,
    pub is_code_commit: bool,
    pub files_count: usize,
    pub files_sample: Vec<String>,
    pub primary_target: String,
    pub naive_files: usize,
    pub naive_tokens: usize,
    pub slice_tokens: usize,
    pub token_ratio: f64,
    pub total_verifiers: usize,
    pub affected_verifiers: usize,
    pub verifier_ids: Vec<String>,
    pub twins_guarded: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoImpactReport {
    pub version: String,
    pub repo_name: String,
    pub indexed_files: usize,
    pub indexed_symbols: usize,
    pub causal_edges: usize,
    pub twin_contracts: usize,
    pub code_commits_count: usize,
    pub total_naive_tokens: usize,
    pub total_slice_tokens: usize,
    pub overall_token_ratio: f64,
    pub total_full_suite_runs: usize,
    pub total_affected_runs: usize,
    pub skipped_suite_pct: f64,
    pub commits: Vec<CommitImpactRow>,
}

pub fn handle_impact(ws_root: &Path, repo: Option<&GitRepoPaths>, args: &[String]) -> Result<i32> {
    let mut commit_limit = DEFAULT_COMMITS;
    let mut html_out: Option<&Path> = None;
    let mut as_json = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                println!(
                    "Usage: muninn impact [--commits N] [--html NEW_FILE.html] [--json]\nReplay recent Git commits against the local causal graph to measure orientation token compression and skipped test targets."
                );
                return Ok(0);
            }
            "--json" => {
                as_json = true;
                i += 1;
            }
            "--commits" => {
                let raw = args
                    .get(i + 1)
                    .context("Usage: muninn impact --commits <1..40>")?;
                commit_limit = raw
                    .parse::<usize>()
                    .context("`--commits` must be between 1 and 40")?
                    .clamp(1, MAX_COMMITS);
                i += 2;
            }
            "--html" => {
                let raw = args
                    .get(i + 1)
                    .context("Usage: muninn impact --html <NEW_FILE.html>")?;
                html_out = Some(Path::new(raw));
                i += 2;
            }
            other => {
                bail!("Unknown impact option `{other}`. Usage: muninn impact [--commits N] [--html FILE.html] [--json]");
            }
        }
    }

    let report = build_repo_impact_report(ws_root, repo, commit_limit)?;

    if let Some(out_path) = html_out {
        write_impact_html(out_path, &report, as_json)?;
    }

    if as_json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else if html_out.is_none() {
        println!("{}", format_impact_terminal(&report));
    }
    Ok(0)
}

pub fn build_repo_impact_report(
    ws_root: &Path,
    repo: Option<&GitRepoPaths>,
    commit_limit: usize,
) -> Result<RepoImpactReport> {
    let git_repo = repo.context("Run `muninn impact` inside a Git worktree")?;
    let graph = CausalWorkspaceGraph::load_or_refresh(ws_root, Some(git_repo.git_dir.as_path()));
    let cochange = Some(load_or_update_cochange(git_repo));
    let shared = SharedContractManifest::load(ws_root).unwrap_or_default();

    let repo_name = ws_root
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("repository")
        .to_string();

    let causal_edges: usize = graph.files.values().map(|f| f.imports.len()).sum();
    let mut unique_twin_pairs = BTreeSet::<(String, String)>::new();
    for tw in &shared.twins {
        for s in &tw.sync {
            let pair = if tw.anchor <= *s {
                (tw.anchor.clone(), s.clone())
            } else {
                (s.clone(), tw.anchor.clone())
            };
            unique_twin_pairs.insert(pair);
        }
    }
    if let Some(cc) = &cochange {
        for (a, partners) in &cc.partners {
            for b in partners {
                if a != b {
                    let pair = if a <= b {
                        (a.clone(), b.clone())
                    } else {
                        (b.clone(), a.clone())
                    };
                    unique_twin_pairs.insert(pair);
                }
            }
        }
    }
    let twin_contracts = unique_twin_pairs.len();

    let total_verifiers = graph.total_verifier_targets_count(ws_root);

    let raw_commits = read_recent_commits(ws_root, commit_limit)?;
    let mut rows = Vec::new();
    let mut code_commits_count = 0usize;
    let mut sum_naive_tokens = 0usize;
    let mut sum_slice_tokens = 0usize;
    let mut sum_full_runs = 0usize;
    let mut sum_affected_runs = 0usize;

    for (oid, subject, files) in raw_commits {
        let code_files: Vec<&String> = files
            .iter()
            .filter(|f| graph.files.contains_key(*f))
            .collect();
        let is_code_commit = !code_files.is_empty();
        let primary_target = if let Some(&cf) = code_files.first() {
            pick_commit_primary_target(ws_root, &graph, &oid, cf)
        } else {
            files.first().cloned().unwrap_or_else(|| "workspace".into())
        };

        let (naive_files, naive_tokens, slice_tokens, token_ratio) = if is_code_commit {
            let sl = graph.build_slice(
                ws_root,
                Some(&primary_target),
                &files,
                DEFAULT_SLICE_BUDGET,
                &[],
                &[],
            );
            let s_tok = sl.slice_tokens_est.max(60);
            let n_tok = sl.naive_full_read_tokens_est.max(s_tok);
            let ratio = ((n_tok as f64 / s_tok as f64) * 10.0).round() / 10.0;
            code_commits_count += 1;
            sum_naive_tokens += n_tok;
            sum_slice_tokens += s_tok;
            (sl.naive_files_involved.max(1), n_tok, s_tok, ratio)
        } else {
            // Pure static/config/content commits do not touch current AST source nodes:
            // exclude from BOTH code-slice compression and test-skip ratios!
            (files.len().max(1), 0, 0, 1.0)
        };

        let affected = graph.affected_verifiers(ws_root, &files);
        let aff_count = affected
            .iter()
            .map(|v| v.target_unit_count())
            .sum::<usize>()
            .min(total_verifiers);
        let all_labels: Vec<String> = affected
            .iter()
            .flat_map(|v| v.display_target_labels())
            .collect();
        let mut verifier_ids: Vec<String> = all_labels.iter().take(4).cloned().collect();
        if all_labels.len() > 4 {
            verifier_ids.push(format!("+{} more", all_labels.len() - 4));
        }

        let touched_set: BTreeSet<&str> = files.iter().map(String::as_str).collect();
        let mut twins_guarded = BTreeSet::new();
        if let Some(cc) = &cochange {
            for f in &files {
                if let Some(partners) = cc.partners.get(f) {
                    for p in partners
                        .iter()
                        .filter(|p| !touched_set.contains(p.as_str()) && ws_root.join(p).is_file())
                        .take(2)
                    {
                        twins_guarded.insert(p.clone());
                    }
                }
            }
        }
        for tw in &shared.twins {
            if muninn_rules::contract::anchor_matches_any_path(&tw.anchor, &files) {
                for p in &tw.sync {
                    if !touched_set.contains(p.as_str()) {
                        twins_guarded.insert(p.clone());
                    }
                }
            }
        }

        if is_code_commit {
            sum_full_runs += total_verifiers;
            sum_affected_runs += aff_count;
        }

        rows.push(CommitImpactRow {
            oid,
            subject,
            is_code_commit,
            files_count: files.len(),
            files_sample: files.into_iter().take(5).collect(),
            primary_target,
            naive_files,
            naive_tokens,
            slice_tokens,
            token_ratio,
            total_verifiers,
            affected_verifiers: aff_count,
            verifier_ids,
            twins_guarded: twins_guarded.into_iter().take(4).collect(),
        });
    }

    // ONLY synthesize 1 live workspace baseline row when the Git repository genuinely has ZERO commits (`!repo_has_head_commit`),
    // NEVER when commits were filtered out by `--no-merges` or file caps!
    if rows.is_empty() && !repo_has_head_commit(ws_root) && !graph.files.is_empty() {
        let first_file = graph.files.keys().next().cloned().unwrap_or_default();
        let sl = graph.build_slice(
            ws_root,
            Some(&first_file),
            &[],
            DEFAULT_SLICE_BUDGET,
            &[],
            &[],
        );
        let s_tok = sl.slice_tokens_est.max(1);
        let n_tok = sl.naive_full_read_tokens_est.max(s_tok);
        let aff = graph.affected_verifiers(ws_root, std::slice::from_ref(&first_file));
        let aff_count = aff
            .iter()
            .map(|v| v.target_unit_count())
            .sum::<usize>()
            .min(total_verifiers);
        code_commits_count = 1;
        sum_naive_tokens = estimate_tokens(&first_file).max(n_tok);
        sum_slice_tokens = s_tok;
        sum_full_runs = total_verifiers;
        sum_affected_runs = aff_count;
        rows.push(CommitImpactRow {
            oid: "working".to_string(),
            subject: "Live working tree causal baseline".to_string(),
            is_code_commit: true,
            files_count: 1,
            files_sample: vec![first_file.clone()],
            primary_target: first_file,
            naive_files: sl.naive_files_involved.max(1),
            naive_tokens: sum_naive_tokens,
            slice_tokens: sum_slice_tokens,
            token_ratio: ((sum_naive_tokens as f64 / sum_slice_tokens as f64) * 10.0).round()
                / 10.0,
            total_verifiers,
            affected_verifiers: aff_count,
            verifier_ids: aff
                .iter()
                .flat_map(|v| v.display_target_labels())
                .take(4)
                .collect(),
            twins_guarded: Vec::new(),
        });
    }

    let overall_token_ratio = if sum_slice_tokens > 0 && sum_naive_tokens > 0 {
        ((sum_naive_tokens as f64 / sum_slice_tokens as f64) * 10.0).round() / 10.0
    } else {
        1.0
    };
    let skipped_suite_pct = if sum_full_runs > 0 {
        (((sum_full_runs.saturating_sub(sum_affected_runs)) as f64 / sum_full_runs as f64) * 1000.0)
            .round()
            / 10.0
    } else {
        0.0
    };

    Ok(RepoImpactReport {
        version: env!("CARGO_PKG_VERSION").to_string(),
        repo_name,
        indexed_files: graph.files.len(),
        indexed_symbols: graph.symbol_count(),
        causal_edges,
        twin_contracts,
        code_commits_count,
        total_naive_tokens: sum_naive_tokens,
        total_slice_tokens: sum_slice_tokens,
        overall_token_ratio,
        total_full_suite_runs: sum_full_runs,
        total_affected_runs: sum_affected_runs,
        skipped_suite_pct,
        commits: rows,
    })
}

fn repo_has_head_commit(ws_root: &Path) -> bool {
    Command::new("git")
        .current_dir(ws_root)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(["rev-parse", "--verify", "-q", "HEAD"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Inspect the actual modified hunk of `code_file` in `oid` (`git show --unified=0 <oid> -- <code_file>`)
/// so `muninn impact` slices the real edited symbol/function rather than the 1st constant at line 1!
fn pick_commit_primary_target(
    ws_root: &Path,
    graph: &CausalWorkspaceGraph,
    oid: &str,
    code_file: &str,
) -> String {
    let Some(fnode) = graph.files.get(code_file) else {
        return code_file.to_string();
    };
    if let Ok(out) = Command::new("git")
        .current_dir(ws_root)
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args([
            "show",
            "--no-show-signature",
            "--no-ext-diff",
            "--unified=0",
            "--format=",
            oid,
            "--",
            code_file,
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    {
        let diff_txt = String::from_utf8_lossy(&out.stdout);
        for line in diff_txt.lines() {
            if let Some(after_plus) = line.strip_prefix("@@ ").and_then(|l| l.split(" +").nth(1)) {
                let line_str = after_plus.split([',', ' ']).next().unwrap_or("").trim();
                if let Ok(hunk_ln) = line_str.parse::<usize>() {
                    if hunk_ln > 0 {
                        if let Some(sym) = fnode
                            .symbols
                            .iter()
                            .filter(|s| {
                                !s.is_test && hunk_ln >= s.start_line && hunk_ln <= s.end_line
                            })
                            .min_by_key(|s| s.end_line.saturating_sub(s.start_line))
                        {
                            return format!("{code_file}::{}", sym.name);
                        }
                    }
                }
            }
        }
    }
    fnode
        .symbols
        .iter()
        .find(|s| {
            s.exported
                && !s.is_test
                && (s.kind != muninn_polyglot::causal::CausalSymbolKind::Const
                    || s.end_line > s.start_line)
        })
        .or_else(|| fnode.symbols.iter().find(|s| s.exported && !s.is_test))
        .or_else(|| fnode.symbols.iter().find(|s| !s.is_test))
        .map(|s| format!("{code_file}::{}", s.name))
        .unwrap_or_else(|| code_file.to_string())
}

fn read_recent_commits(ws_root: &Path, limit: usize) -> Result<Vec<(String, String, Vec<String>)>> {
    const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;
    let fetch_cap = (limit * 2 + 6).min(100).to_string();
    let Ok(mut child) = Command::new("git")
        .current_dir(ws_root)
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args([
            "log",
            "--no-show-signature",
            "--no-ext-diff",
            "--no-textconv",
            "--no-merges",
            "-n",
            &fetch_cap,
            "--format=COMMIT:%h%x09%s",
            "--name-only",
            "HEAD",
            "--",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
    else {
        return Ok(Vec::new());
    };

    let mut raw = String::new();
    if let Some(out) = child.stdout.take() {
        let _ = out.take(MAX_LOG_BYTES).read_to_string(&mut raw);
    }
    let _ = child.wait();
    if raw.trim().is_empty() {
        return Ok(Vec::new());
    }

    let mut parsed = Vec::new();
    let mut cur_oid = String::new();
    let mut cur_subj = String::new();
    let mut cur_files: Vec<String> = Vec::new();

    let flush = |oid: &mut String,
                 subj: &mut String,
                 files: &mut Vec<String>,
                 dest: &mut Vec<(String, String, Vec<String>)>| {
        if !oid.is_empty() && !files.is_empty() && files.len() <= MAX_FILES_IN_REPLAY_COMMIT {
            dest.push((
                std::mem::take(oid),
                std::mem::take(subj),
                std::mem::take(files),
            ));
        } else {
            oid.clear();
            subj.clear();
            files.clear();
        }
    };

    for line in raw.lines() {
        if let Some(header) = line.strip_prefix("COMMIT:") {
            flush(&mut cur_oid, &mut cur_subj, &mut cur_files, &mut parsed);
            if parsed.len() >= limit {
                break;
            }
            let (oid, subj) = header.split_once('\t').unwrap_or((header, ""));
            cur_oid = oid.trim().to_string();
            cur_subj = redact_secrets(subj.trim());
        } else {
            let f = line.trim().replace('\\', "/");
            if !f.is_empty() && !cur_files.contains(&f) {
                cur_files.push(f);
            }
        }
    }
    if parsed.len() < limit {
        flush(&mut cur_oid, &mut cur_subj, &mut cur_files, &mut parsed);
    }

    Ok(parsed)
}

fn write_impact_html(path: &Path, report: &RepoImpactReport, quiet_stdout: bool) -> Result<()> {
    ensure!(
        path.extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("html")),
        "Choose a new .html filename (for example `muninn impact --html impact.html`)"
    );
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            bail!("Refusing to overwrite symlinked path {}", path.display());
        }
        bail!(
            "Refusing to overwrite existing file {}. Choose an unused .html filename.",
            path.display()
        );
    }

    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    // Reject symlinks on EVERY existing ancestor directory along `parent`!
    for anc in parent.ancestors() {
        if anc.as_os_str().is_empty() {
            break;
        }
        if let Ok(pm) = fs::symlink_metadata(anc) {
            ensure!(
                !pm.file_type().is_symlink(),
                "Refusing symlinked output ancestor directory {}",
                anc.display()
            );
        }
    }

    // Escape `&`, `<`, `>` so arbitrary Git commit subjects can NEVER break out of `<script id="impact-data">`!
    let safe_json = serde_json::to_string(report)?
        .replace('&', r"\u0026")
        .replace('<', r"\u003c")
        .replace('>', r"\u003e");
    let html = include_str!("impact.html").replace("__IMPACT_DATA__", &safe_json);

    let mut tmp = NamedTempFile::new_in(parent)?;
    tmp.write_all(html.as_bytes())?;
    tmp.persist_noclobber(path).context(
        "Cannot create HTML report. Choose an unused .html filename in an existing directory",
    )?;

    if !quiet_stdout {
        println!(
            "muninn impact · {} commit(s) replayed · {:.1}x leaner context · {:.1}% redundant test runs skipped -> {}",
            report.commits.len(),
            report.overall_token_ratio,
            report.skipped_suite_pct,
            path.display()
        );
    }
    Ok(())
}

pub fn format_impact_terminal(rep: &RepoImpactReport) -> String {
    let mut out = Vec::new();
    out.push(format!(
        "muninn Impact Replay · `{}` ({} files · {} symbols · {} causal edges · {} twin rules)",
        rep.repo_name, rep.indexed_files, rep.indexed_symbols, rep.causal_edges, rep.twin_contracts
    ));
    out.push(format!(
        "  • Context Tokens : {} full-read -> {} causal-slice ({:.1}x leaner across {} code commit(s); static commits excluded)",
        rep.total_naive_tokens,
        rep.total_slice_tokens,
        rep.overall_token_ratio,
        rep.code_commits_count
    ));
    out.push(format!(
        "  • Test Targets   : {} affected runs vs {} full-suite runs ({:.1}% redundant runs skipped)",
        rep.total_affected_runs, rep.total_full_suite_runs, rep.skipped_suite_pct
    ));
    if !rep.commits.is_empty() {
        out.push("\n  Recent Commits:".to_string());
        for c in rep.commits.iter().take(8) {
            let tok_col = if c.is_code_commit {
                format!(
                    "{:>5.1}x tok ({:>5} -> {:>4})",
                    c.token_ratio, c.naive_tokens, c.slice_tokens
                )
            } else {
                "     static (non-code)   ".to_string()
            };
            out.push(format!(
                "    {}  {} | {:>2}/{:<2} verifiers | {}",
                c.oid, tok_col, c.affected_verifiers, c.total_verifiers, c.subject
            ));
        }
        out.push(
            "\n  Export offline interactive battle report: `muninn impact --html impact.html`"
                .to_string(),
        );
    }
    out.join("\n")
}
