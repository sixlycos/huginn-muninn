#![forbid(unsafe_code)]

pub mod autopilot;
mod causal_cmd;
pub mod cortex;
mod diagnostic;
mod handoff;
mod hook;
pub mod hugin_jit;
mod impact;
mod init;
mod kernel;
mod memory;
pub mod memory_hub;
mod replay;
mod runner;
pub mod shell_hook;
mod status;
mod trace_audit;
mod verify;

use std::env;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{self, Command};

use anyhow::{bail, ensure, Context, Result};
use muninn_polyglot::autosense::scan_workspace_topology;
use muninn_polyglot::graph::PolyglotGraph;
use muninn_polyglot::index_cache::build_or_refresh_full_index;
use muninn_polyglot::languages::BuiltinLang;
use muninn_protocol::{
    resolve_legacy_cm_home, resolve_muninn_home, resolve_user_home, CallerBreak, DiagSeverity,
    DiagnosticItem,
};
use muninn_recorder::git_store::discover_git_repo;
use muninn_recorder::ledger::{redo_file_edit, undo_file_edit, UndoLedger};
use muninn_rules::config::load_effective_rules;
use muninn_rules::matcher::check_file;
use muninn_timeline::checkpoints::{create_checkpoint, list_checkpoints, redo, undo};
use serde_json::json;

use crate::handoff::{clear_pin_note, current_git_branch, read_active_pin_note, write_pin_note};
use crate::hook::handle_hook_command_full;
use crate::init::{run_init, run_uninstall, InitOptions};
use crate::status::{build_worktree_status, format_worktree_status_human};

pub const CM_ALIAS_DEPRECATION_MSG: &str = "cm is now muninn. Please update your scripts.";

pub fn should_emit_cm_alias_warning(arg0: &str) -> bool {
    let base = arg0
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(arg0)
        .to_ascii_lowercase();
    matches!(base.as_str(), "cm" | "cm.exe")
}

fn print_help() {
    println!(
        "muninn v{} — Fast local commands and lasting memory for coding agents

USAGE:
  muninn <command> [options]

CAUSAL NERVOUS SYSTEM (3 INTUITIVE ACTIONS + REPO IMPACT REPLAY):
  muninn h [check|test|build|preview|ship] [--dry-run] Zero-config adaptive pipeline & cross-project memory runner
  muninn slice [TARGET] [--budget TOKENS] [--json]   5-layer causal slice (focal + types + callers + twins + verifiers)
  muninn verify [FILES...] [--fast|--mutate] [--json]   Verify affected work or probe one Node test with --mutate
  muninn contract [list|check|twin|invariant|export] Dual-layer declarative repo contracts & counterfactual immunity
  muninn impact [--commits N] [--html FILE.html]     Replay your repo's real commits to measure token & test savings
  muninn eval [--json]                               Run offline Markdown memory vault corpus evaluation
  muninn kernel [status|stop] [--json]               On-demand workspace micro-kernel (auto-exits to 0 MB after idle)

COMMANDS & MEMORY (NO HOOKS REQUIRED):
  muninn guide                             Print the portable agent skill
  muninn replay PACK.json [BASELINE [CANDIDATE]] [--json]   Compare project hooks offline using trusted absolute binary paths
  muninn demo                              Measure parallel command batching offline (read-only)
  muninn run [--jobs N] [--limit BYTES] [--json] -- git status -sb ::: git log -1 --oneline
  muninn run --focus -- cargo check        Keep diagnostics and short verification summaries
  muninn run --receipt -- cargo test       Add a human-readable summary of command outcomes
  muninn run --flow --focus -- cargo fmt --check ::: git diff --check :then: cargo test
  muninn remember [--global] KEY \"FACT\"    Save a project fact or explicitly share across projects
  muninn memory [status|search|show|upsert|brief-set|todo-done|pending|validate|migrate|eval]
                                           Unified pure-Rust Markdown memory vault & invariant gates
  muninn recall [--global] [--archived] [--limit N] [--json] [WORDS...]
  muninn cortex [list|search|pin|drop|prune|dashboard] Recall, audit & curate cross-project memories
  muninn archive [--global] KEY            Retire a manual fact and keep its history
  Declarative memories live as Markdown cards in muninn-vault. MUNINN_LEARN=project limits
  automatic pattern reuse to this repo; MUNINN_LEARN=off disables it.

SETUP & AGENT HOOK INTEGRATION (CLAUDE CODE / CODEX / ANTIGRAVITY / ORCA):
  muninn auto list|status          Discover related tests or inspect this worktree's approvals
  muninn auto receipt [--json]     Show actual runs, merged changes and reused passes
  muninn receipt [--json]          Read the last recorded Codex turn in this worktree
  muninn auto try|enable|revoke SOURCE     Trial, approve or revoke one after-edit test
  muninn init                      Read-only repo & agent auto-sensing preview (modifies 0 files)
  muninn init [--claude|--codex|--codex-workflow|--antigravity|--project-rules]
  muninn shell-init [zsh|bash]     Emit zero-overhead terminal hook for automatic fix learning
  muninn uninstall [--all|...]     Cleanly restore backups and remove explicit hooks
  muninn doctor                    Verify local Git, rules, legacy ~/.cm hints & environment health

DAILY DEVELOPMENT & INSTANT UNDO:
  muninn brief [paths...]          Polyglot sub-project map, exports, proven callers & pinned note
  muninn status [--short|--json] [--path <worktree>]  Read-only worktree signals
  muninn check [files...] [--fast] Run rule checks, caller checks & sub-project checks
  muninn undo [steps|cp-id]        Revert working tree / per-file blob ledger (auto-saves live edits onto redo stack)
  muninn redo                      Restore working tree state saved before `muninn undo`
  muninn checkpoint [label]        Record an explicit zero-copy Git working-tree checkpoint
  muninn timeline                  List recorded checkpoints and redo stack (`git log` stays clean)

RULES, LANGUAGES & BRANCH PIN:
  muninn rules <list|stats>
  muninn lang <list|detected>
  muninn pin [\"<one-liner>\"|--show|--clear]  Pin <=120-char branch note at top of session blackbox",
        env!("CARGO_PKG_VERSION")
    );
}

fn collect_git_dirty_files_internal(repo_root: &Path, include_deleted: bool) -> Vec<String> {
    let Ok(out) = Command::new("git")
        .args([
            "-C",
            &repo_root.to_string_lossy(),
            "status",
            "--porcelain",
            "-z",
            "-uall",
        ])
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    // Porcelain -z emits literal paths (including Unicode and " -> ") and
    // puts the destination before the source in rename records.
    let mut files = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut entries = out.stdout.split(|b| *b == 0);
    while let Some(row) = entries.next() {
        if row.len() < 4 {
            continue;
        }
        let code = &row[..2];
        let old = if code.contains(&b'R') || code.contains(&b'C') {
            entries.next()
        } else {
            None
        };
        if !include_deleted && code.contains(&b'D') {
            continue;
        }
        for path in old
            .filter(|_| include_deleted && code.contains(&b'R'))
            .into_iter()
            .chain(std::iter::once(&row[3..]))
        {
            let rel = String::from_utf8_lossy(path).replace('\\', "/");
            if !rel.starts_with(".muninn/")
                && !rel.starts_with(".cm/")
                && !rel.starts_with(".raven/")
                && !rel.is_empty()
                && seen.insert(rel.clone())
            {
                files.push(rel);
            }
        }
    }
    files
}

fn collect_git_dirty_files(repo_root: &Path) -> Vec<String> {
    collect_git_dirty_files_internal(repo_root, false)
}

pub(crate) fn collect_git_dirty_files_including_deleted(repo_root: &Path) -> Vec<String> {
    collect_git_dirty_files_internal(repo_root, true)
}

struct CheckExecutionResult {
    ok: bool,
    touched_files: Vec<String>,
    diagnostics: Vec<DiagnosticItem>,
    caller_breaks: Vec<CallerBreak>,
    zone_summaries: Vec<String>,
}

fn execute_checks(
    ws_root: &Path,
    cwd: &Path,
    git_dir: Option<&Path>,
    cm_home: &Path,
    explicit_files: &[String],
    fast_only: bool,
) -> CheckExecutionResult {
    let targets = if !explicit_files.is_empty() {
        explicit_files
            .iter()
            .map(|f| verify::normalize_cli_path_to_ws_rel(cwd, ws_root, f))
            .filter(|s| !s.is_empty())
            .collect()
    } else {
        collect_git_dirty_files(ws_root)
    };

    let rules = load_effective_rules(cm_home, Some(ws_root));
    let mut graph = match git_dir.and_then(|gd| build_or_refresh_full_index(ws_root, gd).ok()) {
        Some(persisted) => persisted.into_graph(),
        None => {
            let mut g = PolyglotGraph::new(ws_root);
            g.ensure_indexed(ws_root);
            g
        }
    };

    let mut diagnostics = Vec::new();
    let mut caller_breaks = Vec::new();

    for rel in &targets {
        let Some((clean_rel, full)) =
            muninn_polyglot::causal::resolve_confined_workspace_file(ws_root, rel)
        else {
            continue;
        };
        let Ok(src) = fs::read_to_string(&full) else {
            continue;
        };
        diagnostics.extend(check_file(&full, &clean_rel, &src, &rules));
        if BuiltinLang::from_path(&full).is_some() {
            let old_head_src = verify::git_show_head_file(ws_root, &clean_rel);
            caller_breaks.extend(graph.update_file_and_check_callers(
                ws_root,
                &clean_rel,
                &src,
                old_head_src.as_deref(),
            ));
        }
    }

    let mut zone_summaries = Vec::new();
    let mut zones_ok = true;

    if !fast_only && !targets.is_empty() {
        for zone in &graph.report.zones {
            let zone_touched = if zone.rel_root == "." {
                true
            } else {
                let prefix = format!("{}/", zone.rel_root);
                targets.iter().any(|t| t.starts_with(&prefix))
            };
            if !zone_touched {
                continue;
            }
            let Some(cmd_str) = &zone.check_cmd else {
                continue;
            };
            let zone_dir = if zone.rel_root == "." {
                ws_root.to_path_buf()
            } else {
                ws_root.join(&zone.rel_root)
            };

            #[cfg(windows)]
            let status = Command::new("cmd")
                .args(["/C", cmd_str])
                .current_dir(&zone_dir)
                .status();
            #[cfg(not(windows))]
            let status = Command::new("sh")
                .args(["-c", cmd_str])
                .current_dir(&zone_dir)
                .status();

            match status {
                Ok(st) if st.success() => {
                    zone_summaries.push(format!("PASS [{}] `{cmd_str}`", zone.rel_root));
                }
                Ok(st) => {
                    zones_ok = false;
                    zone_summaries.push(format!(
                        "FAIL [{}] `{cmd_str}` (exit {})",
                        zone.rel_root,
                        st.code().unwrap_or(1)
                    ));
                }
                Err(e) => {
                    zones_ok = false;
                    zone_summaries.push(format!("FAIL [{}] `{cmd_str}` ({e})", zone.rel_root));
                }
            }
        }
    }

    let has_err_diag = diagnostics
        .iter()
        .any(|d| d.severity == DiagSeverity::Error);
    let ok = !has_err_diag && caller_breaks.is_empty() && zones_ok;

    CheckExecutionResult {
        ok,
        touched_files: targets,
        diagnostics,
        caller_breaks,
        zone_summaries,
    }
}

fn measure_commands() -> Result<()> {
    let exe = env::current_exe()?.to_string_lossy().into_owned();
    let start = std::time::Instant::now();
    let results = runner::execute(
        &[&[exe.clone(), "--help".into()], &[exe, "--version".into()]],
        2,
        160,
        false,
    )?;
    if let Some(failure) = results.iter().find(|r| r.exit != 0) {
        bail!("Demo command {} failed: {}", failure.index, failure.stderr);
    }
    let raw: usize = results.iter().map(|r| r.bytes).sum();
    let kept: usize = results
        .iter()
        .map(|r| r.stdout.len() + r.stderr.len())
        .sum();
    println!(
        "2 commands in {} ms (help + version) | {raw} bytes read, {kept} bytes kept",
        start.elapsed().as_millis()
    );
    Ok(())
}

fn run() -> Result<i32> {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help") {
        print_help();
        return Ok(0);
    }
    if matches!(args[0].as_str(), "-V" | "--version" | "version") {
        println!("muninn {}", env!("CARGO_PKG_VERSION"));
        return Ok(0);
    }
    if args[0] == "replay" {
        return replay::run(&args[1..]);
    }
    if args[0] == "run" {
        return runner::run(&args[1..]);
    }
    if args[0] == "hook" {
        let rest = &args[1..];
        let harness = rest.first().map(String::as_str).unwrap_or("claude");
        let mut explicit_ev = String::new();
        let mut i = 1;
        while i < rest.len() {
            if rest[i] == "--event" && i + 1 < rest.len() {
                explicit_ev = rest[i + 1].clone();
                i += 2;
            } else {
                i += 1;
            }
        }
        let mut raw = Vec::new();
        let _ = io::stdin().read_to_end(&mut raw);
        let muninn_home = resolve_muninn_home();
        let resp =
            handle_hook_command_full(harness, &explicit_ev, &raw, Path::new("."), &muninn_home);
        if let Some(err_msg) = resp.stderr {
            eprintln!("{err_msg}");
        }
        if !resp.stdout_json.is_null() {
            println!("{}", serde_json::to_string(&resp.stdout_json)?);
        }
        return Ok(resp.exit_code);
    }
    if args[0] == "guide" {
        ensure!(args.len() == 1, "Usage: muninn guide");
        print!("{}", include_str!("../../../skills/muninn/SKILL.md"));
        return Ok(0);
    }
    if args[0] == "demo" {
        if args
            .get(1)
            .is_some_and(|a| matches!(a.as_str(), "-h" | "--help"))
            && args.len() == 2
        {
            println!("Usage: muninn demo");
            return Ok(0);
        }
        ensure!(args.len() == 1, "Usage: muninn demo");
        measure_commands()?;
        println!(
            "Markdown vault memory: `muninn remember KEY \"FACT\"` / `muninn recall [WORDS...]`\nBatch commands: `muninn run --focus -- <cmd1> ::: <cmd2>`"
        );
        return Ok(0);
    }

    let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let git_repo = discover_git_repo(&cwd);
    let ws_root = git_repo
        .as_ref()
        .map(|r| r.repo_top.clone())
        .unwrap_or_else(|| cwd.clone());
    let muninn_home = resolve_muninn_home();
    let legacy_cm_home = resolve_legacy_cm_home();
    let user_home = resolve_user_home();

    let sub = args[0].as_str();
    let rest = &args[1..];

    match sub {
        "h" => {
            if rest.first().is_some_and(|a| a == "shell-init") {
                let sh = rest.get(1).map(String::as_str).unwrap_or("zsh");
                print!("{}", shell_hook::render_shell_init_script(sh)?);
                return Ok(0);
            }
            if rest.first().is_some_and(|a| a == "memory") {
                return muninn_vault::cli::handle_memory_cli(&cwd, &rest[1..]);
            }
            if rest.first().is_some_and(|a| a == "cortex") {
                return memory_hub::handle_cortex_cli(&ws_root, &muninn_home, &rest[1..]);
            }
            if rest.iter().any(|a| matches!(a.as_str(), "--help" | "-h"))
                || !h_args_need_git_dirty(rest)
            {
                return hugin_jit::handle_h_cli(&ws_root, &cwd, &muninn_home, &[], rest);
            }
            let dirty = collect_git_dirty_files(&ws_root);
            hugin_jit::handle_h_cli(&ws_root, &cwd, &muninn_home, &dirty, rest)
        }
        "memory" => muninn_vault::cli::handle_memory_cli(&cwd, rest),
        "cortex" | "memory-hub" => memory_hub::handle_cortex_cli(&ws_root, &muninn_home, rest),
        "autopilot" => {
            let msg = autopilot::install_git_precommit_scaffold(&ws_root)?;
            println!("{msg}");
            Ok(0)
        }
        "shell-init" => {
            let sh = rest.first().map(String::as_str).unwrap_or("zsh");
            print!("{}", shell_hook::render_shell_init_script(sh)?);
            Ok(0)
        }
        "shell-observe" => shell_hook::handle_shell_observe(&ws_root, &muninn_home, rest),
        "slice" => {
            let dirty = collect_git_dirty_files_including_deleted(&ws_root);
            causal_cmd::handle_slice(&ws_root, &cwd, git_repo.as_ref(), &dirty, rest)
        }
        "verify" => {
            let dirty = collect_git_dirty_files_including_deleted(&ws_root);
            causal_cmd::handle_verify(&ws_root, &cwd, git_repo.as_ref(), &dirty, rest)
        }
        "contract" => {
            let dirty = collect_git_dirty_files_including_deleted(&ws_root);
            causal_cmd::handle_contract(&ws_root, &cwd, git_repo.as_ref(), &dirty, rest)
        }
        "impact" => impact::handle_impact(&ws_root, git_repo.as_ref(), rest),
        "eval" => {
            let as_json = rest.iter().any(|a| a == "--json");
            let root = muninn_vault::resolve_vault_root().context(
                "未找到雾尼 Markdown 记忆库根目录（请设置 MUNINN_MEMORY_ROOT、在 ~/.muninn/vault.path 中指定路径，或初始化 ~/.muninn/vault）",
            )?;
            let rep = muninn_vault::eval::run_vault_corpus_eval(&root)?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&rep)?);
            } else {
                println!("{}", muninn_vault::eval::format_vault_eval_human(&rep));
            }
            Ok(0)
        }
        "kernel" => causal_cmd::handle_kernel(&ws_root, git_repo.as_ref(), rest),
        "receipt" => {
            ensure!(
                rest.is_empty() || rest == ["--json"],
                "Usage: muninn receipt [--json]"
            );
            memory::auto::turn::show(
                git_repo
                    .as_ref()
                    .context("Run muninn receipt in a Git worktree")?,
                &muninn_home,
                !rest.is_empty(),
            )?;
            Ok(0)
        }
        "codex-hook" => {
            ensure!(rest.is_empty(), "Usage: muninn codex-hook");
            let mut raw = Vec::new();
            io::stdin().read_to_end(&mut raw)?;
            let payload = hook::parse_hook_stdin_bytes(&raw);
            println!("{}", hook::codex::handle(&payload, &cwd, &muninn_home));
            Ok(0)
        }
        "auto" => memory::auto::command(git_repo.as_ref(), &muninn_home, rest),
        "remember" | "recall" | "archive" => {
            memory::Memory::new(git_repo.as_ref(), &muninn_home).command(sub, rest)
        }
        "init" => {
            for a in rest {
                ensure!(
                    matches!(
                        a.as_str(),
                        "--claude"
                            | "--codex"
                            | "--codex-workflow"
                            | "--antigravity"
                            | "--project-rules"
                    ),
                    "Unknown init flag `{a}`. Usage: muninn init [--claude|--codex|--codex-workflow|--antigravity|--project-rules]"
                );
            }
            let opts = InitOptions {
                claude: rest.iter().any(|a| a == "--claude"),
                codex: rest.iter().any(|a| a == "--codex"),
                codex_workflow: rest.iter().any(|a| a == "--codex-workflow"),
                antigravity: rest.iter().any(|a| a == "--antigravity"),
                project_rules: rest.iter().any(|a| a == "--project-rules"),
            };
            let msg = run_init(&ws_root, &user_home, &opts)?;
            println!("{msg}");
            Ok(0)
        }

        "uninstall" => {
            let msg = run_uninstall(&ws_root, Some(&user_home), rest)?;
            println!("{msg}");
            Ok(0)
        }

        "undo" => {
            let target = rest.first().map(String::as_str);
            let explicit_cp = target.is_some_and(|t| t.starts_with("cp-"));
            let mut handled_per_file = false;
            if !explicit_cp {
                if let Some(repo) = git_repo.as_ref() {
                    let per_file = UndoLedger::load(repo);
                    let timeline_latest = list_checkpoints(&ws_root)
                        .ok()
                        .and_then(|st| st.checkpoints.last().map(|c| c.created_at))
                        .unwrap_or(i64::MIN);
                    if let Some(last_edit) = per_file.undo_stack.last() {
                        if last_edit.created_at >= timeline_latest {
                            let steps = target
                                .and_then(|s| s.parse::<usize>().ok())
                                .unwrap_or(1)
                                .max(1);
                            let batch = undo_file_edit(repo, steps)?;
                            let paths: Vec<&str> =
                                batch.files.iter().map(|f| f.rel_path.as_str()).collect();
                            println!(
                                "Restored {} ({}: {}) — live edits saved onto `muninn redo` stack.",
                                batch.id,
                                batch.label,
                                paths.join(", ")
                            );
                            handled_per_file = true;
                        }
                    }
                }
            }
            if !handled_per_file {
                let cp = undo(&ws_root, target)?;
                println!(
                    "Restored {} ({}) — live uncommitted edits saved onto `muninn redo` stack.",
                    cp.id, cp.label
                );
                if !cp.skipped_large_untracked.is_empty() {
                    println!(
                        "Note: {} untracked file(s) (>1 MB) were not in this snapshot and were left untouched:",
                        cp.skipped_large_untracked.len()
                    );
                    for f in cp.skipped_large_untracked.iter().take(10) {
                        println!("  • {f}");
                    }
                    if cp.skipped_large_untracked.len() > 10 {
                        println!("  … and {} more", cp.skipped_large_untracked.len() - 10);
                    }
                }
            }
            Ok(0)
        }

        "redo" => {
            let mut handled_per_file = false;
            if let Some(repo) = git_repo.as_ref() {
                let per_file = UndoLedger::load(repo);
                let timeline_latest = list_checkpoints(&ws_root)
                    .ok()
                    .and_then(|st| st.redo_stack.last().map(|c| c.created_at))
                    .unwrap_or(i64::MIN);
                if let Some(last_redo) = per_file.redo_stack.last() {
                    if last_redo.created_at >= timeline_latest {
                        let batch = redo_file_edit(repo)?;
                        println!("Redone to {} ({}).", batch.id, batch.label);
                        handled_per_file = true;
                    }
                }
            }
            if !handled_per_file {
                let entry = redo(&ws_root)?;
                println!("Redone to {} ({}).", entry.id, entry.label);
            }
            Ok(0)
        }

        "checkpoint" => {
            let label = if rest.is_empty() {
                "manual checkpoint".to_string()
            } else {
                rest.join(" ")
            };
            match create_checkpoint(&ws_root, "cli", &label)? {
                Some(cp) => println!(
                    "Recorded {} ({}) [tree {}]",
                    cp.id,
                    cp.label,
                    &cp.tree_oid[..8]
                ),
                None => bail!("Not inside a Git repository."),
            }
            Ok(0)
        }

        "timeline" | "history" => {
            if let Some(repo) = git_repo.as_ref() {
                let per_file = UndoLedger::load(repo);
                if !per_file.undo_stack.is_empty() || !per_file.redo_stack.is_empty() {
                    println!(
                        "Per-file edit snapshots — {} undo, {} redo:",
                        per_file.undo_stack.len(),
                        per_file.redo_stack.len()
                    );
                    for b in per_file.undo_stack.iter().rev().take(15) {
                        let files: Vec<&str> =
                            b.files.iter().map(|f| f.rel_path.as_str()).collect();
                        println!(
                            "  • {:<8} {:<12} {} ({})",
                            b.id,
                            b.source,
                            b.label,
                            files.join(", ")
                        );
                    }
                }
            }
            let st = list_checkpoints(&ws_root)?;
            println!(
                "Whole-tree checkpoints — {} checkpoint(s), {} redo state(s):",
                st.checkpoints.len(),
                st.redo_stack.len()
            );
            for cp in st.checkpoints.iter().rev().take(15) {
                println!(
                    "  • {:<6} [{}] {:<12} {} (dirty: {}, untracked: {})",
                    cp.id,
                    &cp.tree_oid[..8.min(cp.tree_oid.len())],
                    cp.source,
                    cp.label,
                    cp.changed_files.len(),
                    cp.untracked_files.len()
                );
            }
            Ok(0)
        }

        "brief" => {
            let mut as_json = false;
            let mut focus_paths = Vec::new();
            for a in rest {
                if a == "--json" {
                    as_json = true;
                } else if a.starts_with('-') {
                    bail!("Unknown brief flag `{a}`. Usage: muninn brief [PATHS...] [--json]");
                } else {
                    let norm = verify::normalize_cli_path_to_ws_rel(&cwd, &ws_root, a);
                    if !norm.is_empty() {
                        focus_paths.push(norm);
                    }
                }
            }

            let graph = match git_repo
                .as_ref()
                .and_then(|repo| build_or_refresh_full_index(&ws_root, &repo.git_dir).ok())
            {
                Some(persisted) => persisted.into_graph(),
                None => {
                    let mut g = PolyglotGraph::new(&ws_root);
                    g.ensure_indexed(&ws_root);
                    g
                }
            };

            let branch = current_git_branch(&ws_root).unwrap_or_else(|| "none".to_string());
            let dirty = collect_git_dirty_files(&ws_root);
            let pin = read_active_pin_note(&ws_root);

            let inspect_list = if !focus_paths.is_empty() {
                focus_paths
            } else {
                dirty.iter().take(6).cloned().collect()
            };

            let mut module_summaries = Vec::new();
            for rel in &inspect_list {
                if let Some(fidx) = graph.files.get(rel) {
                    let mut exps: Vec<String> = fidx.exports.keys().cloned().collect();
                    exps.sort();
                    let callers = graph.proven_importers_of(rel);
                    module_summaries.push(json!({
                        "file": rel,
                        "exports": exps,
                        "proven_callers": callers,
                    }));
                }
            }

            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "workspace": graph.report,
                        "branch": branch,
                        "dirty_files": dirty,
                        "pin": pin,
                        "modules": module_summaries,
                    }))?
                );
                return Ok(0);
            }

            println!(
                "muninn Brief · {} (branch `{branch}`)",
                graph.report.workspace_root
            );
            println!(
                "  Languages: {}{}",
                if graph.report.builtin_languages_found.is_empty() {
                    "none".to_string()
                } else {
                    graph.report.builtin_languages_found.join(", ")
                },
                if graph.report.extended_languages_found.is_empty() {
                    String::new()
                } else {
                    format!(
                        " (+ extended: {})",
                        graph.report.extended_languages_found.join(", ")
                    )
                }
            );
            for z in &graph.report.zones {
                println!(
                    "  Zone [{}] {} ({}) | check: {}",
                    z.ecosystem,
                    z.rel_root,
                    z.manifest,
                    z.check_cmd.as_deref().unwrap_or("-")
                );
            }
            if !dirty.is_empty() {
                println!(
                    "  Dirty files ({}): {}",
                    dirty.len(),
                    dirty.iter().take(8).cloned().collect::<Vec<_>>().join(", ")
                );
            }
            if let Some(note) = pin {
                println!("  Pinned note: {note}");
            }
            for m in &module_summaries {
                let f = m["file"].as_str().unwrap_or("");
                let exps: Vec<&str> = m["exports"]
                    .as_array()
                    .map(|a| a.iter().filter_map(|v| v.as_str()).take(8).collect())
                    .unwrap_or_default();
                let callers: Vec<&str> = m["proven_callers"]
                    .as_array()
                    .map(|a| a.iter().filter_map(|v| v.as_str()).take(8).collect())
                    .unwrap_or_default();
                println!(
                    "  • {f} -> exports [{}] | imported by [{}]",
                    exps.join(", "),
                    if callers.is_empty() {
                        "none".to_string()
                    } else {
                        callers.join(", ")
                    }
                );
            }
            Ok(0)
        }

        "check" => {
            let mut fast = false;
            let mut as_json = false;
            let mut files = Vec::new();
            for a in rest {
                match a.as_str() {
                    "--fast" => fast = true,
                    "--json" => as_json = true,
                    flag if flag.starts_with('-') => {
                        bail!("Unknown check flag `{flag}`. Usage: muninn check [FILES...] [--fast] [--json]");
                    }
                    f => files.push(f.to_string()),
                }
            }

            let res = execute_checks(
                &ws_root,
                &cwd,
                git_repo.as_ref().map(|r| r.git_dir.as_path()),
                &muninn_home,
                &files,
                fast,
            );
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "ok": res.ok,
                        "touched_files": res.touched_files,
                        "diagnostics": res.diagnostics,
                        "caller_breaks": res.caller_breaks,
                        "zones": res.zone_summaries,
                    }))?
                );
            } else {
                println!(
                    "muninn check: {} ({} file(s) inspected)",
                    if res.ok { "PASS" } else { "FAIL" },
                    res.touched_files.len()
                );
                for d in &res.diagnostics {
                    println!("  • {}:{} [{}] {}", d.file, d.line, d.code, d.message);
                }
                for b in &res.caller_breaks {
                    println!(
                        "  • Caller break {}:{} (from {}) — {}",
                        b.caller_file, b.caller_line, b.target_file, b.reason
                    );
                }
                for z in &res.zone_summaries {
                    println!("  • {z}");
                }
            }
            Ok(if res.ok { 0 } else { 1 })
        }

        "pin" => {
            if rest.is_empty() || rest.iter().any(|a| a == "--show") {
                match read_active_pin_note(&ws_root) {
                    Some(note) => println!("{note}"),
                    None => println!("No active pin for current branch."),
                }
            } else if rest.iter().any(|a| a == "--clear") {
                let cleared = clear_pin_note(&ws_root)?;
                println!(
                    "{}",
                    if cleared {
                        "Cleared branch pin."
                    } else {
                        "No branch pin to clear."
                    }
                );
            } else {
                let (p, text) = write_pin_note(&ws_root, &rest.join(" "))?;
                println!("Pinned `{text}` to {} (untracked by Git).", p.display());
            }
            Ok(0)
        }

        "rules" | "spinal" => {
            let act = rest.first().map(String::as_str).unwrap_or("list");
            match act {
                "list" => {
                    let rules = load_effective_rules(&muninn_home, Some(&ws_root));
                    println!("Active rules ({}):", rules.len());
                    for r in rules {
                        let langs = if r.languages.is_empty() {
                            "*".to_string()
                        } else {
                            r.languages.join(",")
                        };
                        println!(
                            "  • {:<28} [{} · {}] {}",
                            r.id, r.severity, langs, r.message
                        );
                    }
                }
                "stats" => {
                    let rules = load_effective_rules(&muninn_home, Some(&ws_root));
                    println!(
                        "muninn Rules: {} active | global: {} | project: {}",
                        rules.len(),
                        muninn_home.join("rules.toml").display(),
                        ws_root.join(".muninn/rules.toml").display()
                    );
                }
                other => bail!("Unknown rules subcommand `{other}`"),
            }
            Ok(0)
        }

        "lang" => {
            let act = rest.first().map(String::as_str).unwrap_or("list");
            match act {
                "detected" => {
                    let scan = scan_workspace_topology(&ws_root);
                    println!(
                        "Built-in AST languages in repo: {}",
                        scan.builtin_languages_found.join(", ")
                    );
                    println!(
                        "Additional languages detected: {}",
                        if scan.extended_languages_found.is_empty() {
                            "none".to_string()
                        } else {
                            scan.extended_languages_found.join(", ")
                        }
                    );
                }
                "list" => {
                    println!("Built-in static Tree-sitter languages (zero-config, zero-download):");
                    println!("  typescript, tsx, javascript, vue/svelte/astro (<script>), python, go, rust");
                }
                other => {
                    bail!("Unknown lang subcommand `{other}`. Usage: muninn lang [list|detected]")
                }
            }
            Ok(0)
        }

        "status" => {
            let mut as_json = false;
            let mut short = false;
            let mut target_path: Option<PathBuf> = None;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--json" => {
                        as_json = true;
                        i += 1;
                    }
                    "--short" => {
                        short = true;
                        i += 1;
                    }
                    "--path" => {
                        let p = rest
                            .get(i + 1)
                            .context("Usage: muninn status [--short|--json] [--path <worktree>]")?
                            .trim();
                        if !p.is_empty() {
                            target_path = Some(PathBuf::from(p));
                        }
                        i += 2;
                    }
                    other => {
                        bail!("Unknown status argument `{other}`. Usage: muninn status [--short|--json] [--path <worktree>]");
                    }
                }
            }
            let effective_path = target_path.unwrap_or_else(|| cwd.clone());
            let rep = build_worktree_status(&effective_path);
            if as_json {
                println!("{}", serde_json::to_string_pretty(&rep)?);
            } else if short {
                if let Some(preview) = rep.blackbox_preview {
                    println!("{preview}");
                }
            } else {
                println!("{}", format_worktree_status_human(&rep));
            }
            Ok(0)
        }

        "doctor" => {
            let git_ok = Command::new("git")
                .arg("--version")
                .output()
                .is_ok_and(|o| o.status.success());
            println!(
                "{}",
                format_doctor_report(&ws_root, &muninn_home, &legacy_cm_home, git_ok)
            );
            Ok(if git_ok { 0 } else { 1 })
        }

        other => {
            eprintln!("Unknown command `{other}`. Run `muninn --help` for usage.");
            Ok(1)
        }
    }
}

pub fn format_doctor_report(
    ws_root: &Path,
    muninn_home: &Path,
    legacy_cm_home: &Path,
    git_ok: bool,
) -> String {
    let rules = load_effective_rules(muninn_home, Some(ws_root));
    let shared_contracts = muninn_rules::contract::SharedContractManifest::load(ws_root);
    let contracts_summary = match &shared_contracts {
        Ok(c) => format!(
            "{} twin(s), {} invariant(s), {} verifier(s)",
            c.twins.len(),
            c.invariants.len(),
            c.verifiers.len()
        ),
        Err(e) => format!("INVALID ({e})"),
    };
    let repo_opt = discover_git_repo(ws_root);
    let kernel_info = kernel::inspect_kernel_status(ws_root, repo_opt.as_ref());
    let kernel_summary = if kernel_info.active {
        format!(
            "WARM (pid {}, 127.0.0.1:{}, auto-exits to 0 MB after {}s idle)",
            kernel_info.pid.unwrap_or(0),
            kernel_info.port.unwrap_or(0),
            kernel_info.idle_timeout_ms / 1000
        )
    } else {
        format!(
            "SLEEPING (0 MB resident RAM; on-demand 127.0.0.1 micro-kernel auto-exits after {}s idle)",
            kernel_info.idle_timeout_ms / 1000
        )
    };
    let mut lines = vec![
        format!("muninn doctor v{}:", env!("CARGO_PKG_VERSION")),
        "  • Binary        : single pure-Rust executable (0 Python daemon, 0 permanent daemon, 100% offline)"
            .to_string(),
        format!(
            "  • Git CLI       : {}",
            if git_ok { "OK" } else { "MISSING" }
        ),
        format!("  • Global Home   : {}", muninn_home.display()),
        format!("  • Active Rules  : {}", rules.len()),
        format!("  • Contracts     : {contracts_summary}"),
        format!("  • Micro-Kernel  : {kernel_summary}"),
    ];
    if legacy_cm_home != muninn_home && legacy_cm_home.exists() {
        lines.push(format!(
            "  • Legacy Home   : {} detected (read-compatible, not auto-migrated; move rules/grammars to {} when ready)",
            legacy_cm_home.display(),
            muninn_home.display()
        ));
    }
    let legacy_proj = ws_root.join(".cm").join("rules.toml");
    let new_proj = ws_root.join(".muninn").join("rules.toml");
    if legacy_proj.is_file() && !new_proj.is_file() {
        lines.push(format!(
            "  • Legacy Rules  : {} detected (read-compatible; move to {} when ready)",
            legacy_proj.display(),
            new_proj.display()
        ));
    }
    lines.join("\n")
}

fn h_args_need_git_dirty(args: &[String]) -> bool {
    let mut saw_intent = false;
    for arg in args {
        match arg.as_str() {
            "-h" | "--help" | "--staged" => return false,
            "--dry-run" | "--plan" | "--quiet-on-pass" | "--json" => {}
            tok if !saw_intent && muninn_protocol::cortex::IntentKind::parse(tok).is_some() => {
                saw_intent = true;
                if matches!(tok, "build" | "preview") {
                    return false;
                }
            }
            tok if !tok.starts_with('-') => {
                // Explicit target file(s) supplied -> `handle_h_cli` uses explicit files, not `dirty_files`.
                return false;
            }
            _ => {}
        }
    }
    true
}

pub fn h_bin_main() -> ! {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "shell-init") {
        let sh = args.get(1).map(String::as_str).unwrap_or("zsh");
        match shell_hook::render_shell_init_script(sh) {
            Ok(s) => {
                print!("{s}");
                process::exit(0);
            }
            Err(e) => {
                eprintln!("h error: {e:#}");
                process::exit(2);
            }
        }
    }
    let first = args.first().map(String::as_str);
    let is_memory = first == Some("memory");
    let is_cortex = first == Some("cortex");
    if !is_memory && !is_cortex && args.iter().any(|a| matches!(a.as_str(), "--help" | "-h")) {
        let dummy = PathBuf::from(".");
        let _ = hugin_jit::handle_h_cli(&dummy, &dummy, &dummy, &[], &args);
        process::exit(0);
    }

    let wants_json = args.iter().any(|a| a == "--json");
    let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let action_res = if is_memory {
        muninn_vault::cli::handle_memory_cli(&cwd, &args[1..])
    } else {
        let git_repo = discover_git_repo(&cwd);
        let ws_root = git_repo
            .as_ref()
            .map(|r| r.repo_top.clone())
            .unwrap_or_else(|| cwd.clone());
        let muninn_home = resolve_muninn_home();
        if is_cortex {
            memory_hub::handle_cortex_cli(&ws_root, &muninn_home, &args[1..])
        } else if !h_args_need_git_dirty(&args) {
            hugin_jit::handle_h_cli(&ws_root, &cwd, &muninn_home, &[], &args)
        } else {
            let dirty = collect_git_dirty_files(&ws_root);
            hugin_jit::handle_h_cli(&ws_root, &cwd, &muninn_home, &dirty, &args)
        }
    };

    let code = match action_res {
        Ok(c) => c,
        Err(err) => {
            let msg = format!("{err:#}");
            if wants_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "ok": false,
                        "exit_code": 2,
                        "error": msg,
                    }))
                    .unwrap_or_else(|_| "{\"ok\":false,\"exit_code\":2}".to_string())
                );
            } else {
                eprintln!("h error: {msg}");
            }
            2
        }
    };
    process::exit(code)
}

pub fn cli_main() -> ! {
    let wants_json = env::args().skip(1).any(|a| a == "--json");
    if !wants_json {
        if let Some(arg0) = env::args().next() {
            if should_emit_cm_alias_warning(&arg0) {
                eprintln!("{CM_ALIAS_DEPRECATION_MSG}");
            }
        }
    }
    // Drop errors (including any temporary files they own) before exiting.
    // Exit code 2 signals CLI usage / invalid config / runtime invocation errors (distinct from exit 1 verification failure).
    let code = match run() {
        Ok(code) => code,
        Err(err) => {
            let msg = format!("{err:#}");
            if wants_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "ok": false,
                        "exit_code": 2,
                        "error": msg,
                    }))
                    .unwrap_or_else(|_| "{\"ok\":false,\"exit_code\":2}".to_string())
                );
            }
            eprintln!("muninn error: {msg}");
            2
        }
    };
    process::exit(code)
}
