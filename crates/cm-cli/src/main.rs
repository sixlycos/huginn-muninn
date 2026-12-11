#![forbid(unsafe_code)]

mod handoff;
mod hook;
mod init;
mod privacy;
mod status;

use std::env;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{self, Command};

use anyhow::{bail, Context, Result};
use chrono::Utc;
use cm_polyglot::autosense::scan_workspace_topology;
use cm_polyglot::graph::PolyglotGraph;
use cm_polyglot::index_cache::build_or_refresh_full_index;
use cm_polyglot::languages::BuiltinLang;
use cm_protocol::{
    resolve_cm_home, resolve_user_home, CallerBreak, DeliveryReport, DiagSeverity, DiagnosticItem,
};
use cm_rules::candidates::{approve_candidate, dismiss_candidate, list_pending_candidates};
use cm_rules::config::load_effective_rules;
use cm_rules::matcher::check_file;
use cm_timeline::checkpoints::{create_checkpoint, list_checkpoints, redo, undo};
use cm_timeline::sandbox::{
    abort_sandbox, apply_sandbox, diff_sandbox, list_sandboxes, start_sandbox,
};
use cm_web::cdp_ui::{capture_ui_dual_viewport, discover_local_chromium};
use cm_web::server::{
    is_port_open, kill_process_tree, probe_http, spawn_dev_command, wait_server_ready_fast_fail,
};
use muninn_recorder::git_store::discover_git_repo;
use muninn_recorder::ledger::{redo_file_edit, undo_file_edit, UndoLedger};
use serde_json::json;

use crate::handoff::{
    add_note, clear_handoff, current_git_branch, find_notes, read_active_handoff,
    write_handoff_note,
};
use crate::hook::handle_hook_command_full;
use crate::init::{run_init, run_uninstall, InitOptions};
use crate::privacy::run_privacy_audit;
use crate::status::{build_worktree_status, format_worktree_status_human};

fn print_help() {
    println!(
        "cm v{} — Universal polyglot code checks, instant undo, LSP diagnostics & zero-dependency dev tools

USAGE:
  cm <command> [options]

SETUP & UNIVERSAL EDITOR INTEGRATION:
  cm init                      Read-only repo & ADE auto-sensing preview (modifies 0 files)
  cm init [--claude|--codex|--antigravity|--zed-lsp|--vscode-lsp|--git-hook|--project-rules]
  cm uninstall [--all|...]     Cleanly restore backups and remove explicit hooks
  cm lsp                       Start host-bound STDIO Language Server (exits on editor close)
  cm doctor                    Verify local Git, browser (CDP), rules, and environment health

DAILY DEVELOPMENT & INSTANT UNDO:
  cm brief [paths...]          Polyglot sub-project map, exports, proven callers & branch handoff
  cm status [--json] [--path <worktree>]  Read-only worktree signals (external edits, failures, denials, siblings)
  cm check [files...] [--fast] Run rule checks, caller checks & sub-project checks
  cm undo [steps|cp-id]        Revert working tree via shadow Git index (auto-saves live edits onto redo stack)
  cm redo                      Restore working tree state saved before `cm undo`
  cm checkpoint [label]        Record an explicit zero-copy Git working-tree checkpoint
  cm timeline                  List recorded checkpoints and redo stack (`git log` stays clean)
  cm sandbox <start|list|diff|apply|abort> [name|id]

WEB, VISUAL & DELIVERY VERIFICATION (0 Python · 0 Playwright):
  cm server [/route] [--port N] [--cmd \"...\"] [--seo] [--ui]
  cm ui <url_or_route> [--before|--after] [--port N]
  cm http <url...> [--seo]
  cm ship [-m \"commit msg\"] [--dry-run] [--fast]   (Local commit only — NEVER touches `git push`)

RULES, LANGUAGES & CROSS-ADE HANDOFF:
  cm rules <list|candidates|approve|dismiss|stats>
  cm lang <list|detected>
  cm handoff [\"note\"|--show|--clear]
  cm notes <list|find|add>
  cm audit-privacy [--staged]  Scan repo for personal paths, hostnames & live secrets",
        env!("CARGO_PKG_VERSION")
    );
}

fn collect_git_dirty_files(repo_root: &Path) -> Vec<String> {
    let Ok(out) = Command::new("git")
        .args([
            "-C",
            &repo_root.to_string_lossy(),
            "status",
            "--porcelain",
            "-uall",
        ])
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let mut files = Vec::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        if line.len() < 4 {
            continue;
        }
        let code = &line[..2];
        if code.contains('D') {
            continue;
        }
        let raw_rel = line[3..].trim();
        let rel = raw_rel
            .rsplit_once(" -> ")
            .map(|(_, r)| r)
            .unwrap_or(raw_rel)
            .trim_matches('"')
            .replace('\\', "/");
        if !rel.starts_with(".cm/") && !rel.starts_with(".raven/") && !rel.is_empty() {
            files.push(rel);
        }
    }
    files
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
    git_dir: Option<&Path>,
    cm_home: &Path,
    explicit_files: &[String],
    fast_only: bool,
) -> CheckExecutionResult {
    let targets = if !explicit_files.is_empty() {
        explicit_files
            .iter()
            .map(|f| {
                let p = Path::new(f);
                if p.is_absolute() {
                    p.strip_prefix(ws_root)
                        .unwrap_or(p)
                        .to_string_lossy()
                        .replace('\\', "/")
                } else {
                    f.replace('\\', "/")
                }
            })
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
        let full = ws_root.join(rel);
        let Ok(src) = fs::read_to_string(&full) else {
            continue;
        };
        diagnostics.extend(check_file(&full, rel, &src, &rules));
        if BuiltinLang::from_path(&full).is_some() {
            caller_breaks.extend(graph.update_file_and_check_callers(ws_root, rel, &src, None));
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

fn run() -> Result<i32> {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help") {
        print_help();
        return Ok(0);
    }
    if matches!(args[0].as_str(), "-V" | "--version" | "version") {
        println!("cm {}", env!("CARGO_PKG_VERSION"));
        return Ok(0);
    }

    let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let git_repo = discover_git_repo(&cwd);
    let ws_root = git_repo
        .as_ref()
        .map(|r| r.repo_top.clone())
        .unwrap_or_else(|| cwd.clone());
    let cm_home = resolve_cm_home();
    let user_home = resolve_user_home();

    let sub = args[0].as_str();
    let rest = &args[1..];

    match sub {
        "init" => {
            let opts = InitOptions {
                claude: rest.iter().any(|a| a == "--claude"),
                codex: rest.iter().any(|a| a == "--codex"),
                antigravity: rest.iter().any(|a| a == "--antigravity"),
                zed_lsp: rest.iter().any(|a| a == "--zed-lsp"),
                vscode_lsp: rest.iter().any(|a| a == "--vscode-lsp"),
                git_hook: rest.iter().any(|a| a == "--git-hook"),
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

        "lsp" => {
            let stdin = io::stdin();
            let stdout = io::stdout();
            let mut reader = stdin.lock();
            let mut writer = stdout.lock();
            cm_lsp::serve_lsp(&mut reader, &mut writer, Some(&cm_home))?;
            Ok(0)
        }

        "hook" => {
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
            let resp = handle_hook_command_full(harness, &explicit_ev, &raw, &cwd, &cm_home);
            if let Some(err_msg) = resp.stderr {
                eprintln!("{err_msg}");
            }
            if !resp.stdout_json.is_null() {
                println!("{}", serde_json::to_string(&resp.stdout_json)?);
            }
            Ok(resp.exit_code)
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
                                "Restored {} ({}: {}) — live edits saved onto `cm redo` stack.",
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
                    "Restored {} ({}) — live uncommitted edits saved onto `cm redo` stack.",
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

        "sandbox" | "tx" => {
            let action = rest.first().map(String::as_str).unwrap_or("list");
            match action {
                "start" => {
                    let name = rest.get(1).map(String::as_str).unwrap_or("trial");
                    let mf = start_sandbox(&ws_root, name, &cm_home)?;
                    println!("Started sandbox `{}` at {}", mf.id, mf.sandbox_path);
                }
                "list" => {
                    let list = list_sandboxes(&cm_home)?;
                    if list.is_empty() {
                        println!("No active sandboxes.");
                    } else {
                        for m in list {
                            println!("  • {} -> {}", m.id, m.sandbox_path);
                        }
                    }
                }
                "diff" => {
                    let id = rest.get(1).context("Usage: cm sandbox diff <id>")?;
                    let d = diff_sandbox(id, &cm_home)?;
                    println!(
                        "Sandbox `{}`: +{} added, ~{} modified, -{} deleted",
                        d.id,
                        d.added.len(),
                        d.modified.len(),
                        d.deleted.len()
                    );
                    for f in &d.added {
                        println!("  + {f}");
                    }
                    for f in &d.modified {
                        println!("  ~ {f}");
                    }
                    for f in &d.deleted {
                        println!("  - {f}");
                    }
                }
                "apply" => {
                    let id = rest.get(1).context("Usage: cm sandbox apply <id>")?;
                    let d = apply_sandbox(id, &cm_home)?;
                    println!(
                        "Applied sandbox `{}` (+{}, ~{}, -{}) and cleaned up.",
                        d.id,
                        d.added.len(),
                        d.modified.len(),
                        d.deleted.len()
                    );
                }
                "abort" => {
                    let id = rest.get(1).context("Usage: cm sandbox abort <id>")?;
                    abort_sandbox(id, &cm_home)?;
                    println!("Aborted and removed sandbox `{id}`.");
                }
                other => bail!(
                    "Unknown sandbox subcommand `{other}` (expected start|list|diff|apply|abort)"
                ),
            }
            Ok(0)
        }

        "brief" => {
            let as_json = rest.iter().any(|a| a == "--json");
            let focus_paths: Vec<String> = rest
                .iter()
                .filter(|a| !a.starts_with('-'))
                .map(|p| {
                    let pb = Path::new(p);
                    if pb.is_absolute() {
                        pb.strip_prefix(&ws_root)
                            .unwrap_or(pb)
                            .to_string_lossy()
                            .replace('\\', "/")
                    } else {
                        p.replace('\\', "/")
                    }
                })
                .collect();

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
            let handoff = read_active_handoff(&ws_root);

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
                        "handoff": handoff,
                        "modules": module_summaries,
                    }))?
                );
                return Ok(0);
            }

            println!(
                "cm Brief · {} (branch `{branch}`)",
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
            if let Some(note) = handoff {
                println!("  Branch Handoff:\n    {}", note.replace('\n', "\n    "));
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
            let fast = rest.iter().any(|a| a == "--fast");
            let as_json = rest.iter().any(|a| a == "--json");
            let files: Vec<String> = rest
                .iter()
                .filter(|a| !a.starts_with('-'))
                .cloned()
                .collect();

            let res = execute_checks(
                &ws_root,
                git_repo.as_ref().map(|r| r.git_dir.as_path()),
                &cm_home,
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
                    "cm check: {} ({} file(s) inspected)",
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

        "handoff" => {
            if rest.is_empty() || rest.iter().any(|a| a == "--show") {
                match read_active_handoff(&ws_root) {
                    Some(note) => println!("{note}"),
                    None => println!("No active handoff note for current branch."),
                }
            } else if rest.iter().any(|a| a == "--clear") {
                let cleared = clear_handoff(&ws_root)?;
                println!(
                    "{}",
                    if cleared {
                        "Cleared branch handoff note."
                    } else {
                        "No handoff note to clear."
                    }
                );
            } else {
                let p = write_handoff_note(&ws_root, &rest.join(" "))?;
                println!(
                    "Saved branch handoff note to {} (untracked by Git).",
                    p.display()
                );
            }
            Ok(0)
        }

        "notes" | "mem" => {
            let act = rest.first().map(String::as_str).unwrap_or("list");
            match act {
                "add" => {
                    let title = rest.get(1).context("Usage: cm notes add <title> <body>")?;
                    let body = if rest.len() > 2 {
                        rest[2..].join(" ")
                    } else {
                        title.clone()
                    };
                    let n = add_note(&cm_home, &ws_root, title, &body)?;
                    println!("Saved note `{}`: {}", n.id, n.title);
                }
                "find" | "search" => {
                    let q = rest.get(1).map(String::as_str);
                    let hits = find_notes(&cm_home, q);
                    if hits.is_empty() {
                        println!("No matching notes.");
                    } else {
                        for n in hits {
                            println!("  • [{}] {} — {}", n.id, n.title, n.body);
                        }
                    }
                }
                _ => {
                    let hits = find_notes(&cm_home, None);
                    if hits.is_empty() {
                        println!("No notes recorded yet (`cm notes add \"title\" \"decision\"`).");
                    } else {
                        for n in hits {
                            println!("  • [{}] {} — {}", n.id, n.title, n.body);
                        }
                    }
                }
            }
            Ok(0)
        }

        "rules" | "spinal" => {
            let act = rest.first().map(String::as_str).unwrap_or("list");
            match act {
                "list" => {
                    let rules = load_effective_rules(&cm_home, Some(&ws_root));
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
                "candidates" => {
                    let min_occ = if rest.iter().any(|a| a == "--all") {
                        1
                    } else {
                        2
                    };
                    let cands = list_pending_candidates(&cm_home, min_occ);
                    if cands.is_empty() {
                        println!("No pending rule candidates (patterns appear after 2x manual fixes; pass `--all` to view 1x).");
                    } else {
                        println!("Pending candidates ({}) — nothing is active until you run `cm rules approve <id>`:", cands.len());
                        for c in cands {
                            println!(
                                "  • {} [{} · {}x] pattern `{}` -> hint: {}",
                                c.id,
                                c.language,
                                c.occurrences,
                                c.suggested_pattern,
                                c.replacement_hint
                            );
                        }
                    }
                }
                "approve" => {
                    let id = rest
                        .get(1)
                        .context("Usage: cm rules approve <cand-id> [--project]")?;
                    let to_proj = rest.iter().any(|a| a == "--project");
                    let r = approve_candidate(&cm_home, Some(&ws_root), id, to_proj)?;
                    println!(
                        "Approved `{id}` as active rule `{}` in {}.",
                        r.id,
                        if to_proj {
                            ".cm/rules.toml"
                        } else {
                            "~/.cm/rules.toml"
                        }
                    );
                }
                "dismiss" => {
                    let id = rest.get(1).context("Usage: cm rules dismiss <cand-id>")?;
                    dismiss_candidate(&cm_home, id)?;
                    println!("Dismissed candidate `{id}`.");
                }
                "sync" => {
                    if !rest.iter().any(|a| a == "--quiet") {
                        let rules = load_effective_rules(&cm_home, Some(&ws_root));
                        println!("Rules synced ({} active).", rules.len());
                    }
                }
                "stats" => {
                    let rules = load_effective_rules(&cm_home, Some(&ws_root));
                    let cands = list_pending_candidates(&cm_home, 1);
                    println!(
                        "cm Rules: {} active | {} pending candidate(s) | global: {} | project: {}",
                        rules.len(),
                        cands.len(),
                        cm_home.join("rules.toml").display(),
                        ws_root.join(".cm/rules.toml").display()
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
                        "Extended languages detected: {}",
                        if scan.extended_languages_found.is_empty() {
                            "none".to_string()
                        } else {
                            scan.extended_languages_found.join(", ")
                        }
                    );
                }
                "add" => {
                    let name = rest.get(1).context("Usage: cm lang add <language>")?;
                    let gdir = cm_home.join("grammars");
                    fs::create_dir_all(&gdir)?;
                    println!(
                        "Prepared local grammar plugin directory `{}` for `{name}`.\nNote: `cm` hooks and `cm lsp` never make background network calls; place prebuilt `tree-sitter-{name}` shared library in `{}` or use `.cm/rules.toml` regex rules immediately.",
                        gdir.display(),
                        gdir.display()
                    );
                }
                _ => {
                    println!(
                        "Built-in static Tree-sitter languages (100% zero-config, zero-download):"
                    );
                    println!("  typescript, tsx, javascript, vue/svelte/astro (<script>), python, rust, go, java, c, cpp, csharp");
                    println!("\nAuto-sensed extended languages (30+):");
                    println!("  kotlin, swift, dart, ruby, php, zig, solidity, lua, elixir, scala, haskell, ocaml, gleam, nim, clojure, erlang, r, julia, sql, graphql, protobuf, toml, yaml, dockerfile, terraform, nix, powershell, shell, css, scss, html");
                }
            }
            Ok(0)
        }

        "http" => {
            let with_seo = rest.iter().any(|a| a == "--seo");
            let urls: Vec<&String> = rest.iter().filter(|a| !a.starts_with('-')).collect();
            if urls.is_empty() {
                bail!("Usage: cm http <url...> [--seo]");
            }
            let mut all_ok = true;
            let mut reports = Vec::new();
            for u in urls {
                let rep = probe_http(u, with_seo);
                if !rep.ok {
                    all_ok = false;
                }
                reports.push(rep);
            }
            println!("{}", serde_json::to_string_pretty(&reports)?);
            Ok(if all_ok { 0 } else { 1 })
        }

        "ui" => {
            let allow_err = rest.iter().any(|a| a == "--allow-http-errors");
            let mode = if rest.iter().any(|a| a == "--before") {
                "before"
            } else if rest.iter().any(|a| a == "--after") {
                "after"
            } else {
                "single"
            };
            let mut port = 3000u16;
            let mut target_arg: Option<String> = None;
            let mut i = 0;
            while i < rest.len() {
                if rest[i] == "--port" && i + 1 < rest.len() {
                    port = rest[i + 1].parse().unwrap_or(3000);
                    i += 2;
                } else if !rest[i].starts_with('-') && target_arg.is_none() {
                    target_arg = Some(rest[i].clone());
                    i += 1;
                } else {
                    i += 1;
                }
            }
            let raw_target = target_arg.unwrap_or_else(|| "/".to_string());
            let url = if raw_target.starts_with("http://") || raw_target.starts_with("https://") {
                raw_target
            } else {
                let r = if raw_target.starts_with('/') {
                    raw_target
                } else {
                    format!("/{raw_target}")
                };
                format!("http://127.0.0.1:{port}{r}")
            };

            let rep = capture_ui_dual_viewport(&url, mode, &ws_root, allow_err)?;
            println!("{}", serde_json::to_string_pretty(&rep)?);
            Ok(if rep.ok { 0 } else { 1 })
        }

        "server" => {
            let mut port = 3000u16;
            let mut route = "/".to_string();
            let mut custom_cmd: Option<String> = None;
            let mut with_seo = false;
            let mut with_ui = false;
            let mut ui_mode = "single";

            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--port" if i + 1 < rest.len() => {
                        port = rest[i + 1].parse().unwrap_or(3000);
                        i += 2;
                    }
                    "--cmd" if i + 1 < rest.len() => {
                        custom_cmd = Some(rest[i + 1].clone());
                        i += 2;
                    }
                    "--seo" => {
                        with_seo = true;
                        i += 1;
                    }
                    "--ui" => {
                        with_ui = true;
                        i += 1;
                    }
                    "--before" => {
                        ui_mode = "before";
                        i += 1;
                    }
                    "--after" => {
                        ui_mode = "after";
                        i += 1;
                    }
                    arg if !arg.starts_with('-') => {
                        route = arg.to_string();
                        i += 1;
                    }
                    _ => i += 1,
                }
            }

            let reused = is_port_open(port);
            let mut spawned = if reused {
                None
            } else {
                let dev_cmd = custom_cmd
                    .or_else(|| {
                        scan_workspace_topology(&ws_root)
                            .zones
                            .into_iter()
                            .find_map(|z| z.dev_cmd)
                    })
                    .context(
                        "Port is closed and no `--cmd` or auto-sensed dev script was found.",
                    )?;
                Some(spawn_dev_command(&ws_root, &dev_cmd)?)
            };

            let ready = wait_server_ready_fast_fail(port, &route, spawned.as_mut(), 45);
            let ok = ready.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
            let url = format!(
                "http://127.0.0.1:{port}{}",
                if route.starts_with('/') {
                    route.clone()
                } else {
                    format!("/{route}")
                }
            );

            let seo_rep = (ok && with_seo).then(|| probe_http(&url, true));
            let ui_rep = if ok && with_ui {
                Some(capture_ui_dual_viewport(&url, ui_mode, &ws_root, false)?)
            } else {
                None
            };

            if let Some(child) = spawned {
                kill_process_tree(child.id());
            }

            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "reused_existing_port": reused,
                    "ready": ready,
                    "http": seo_rep,
                    "ui": ui_rep,
                }))?
            );
            Ok(if ok { 0 } else { 1 })
        }

        "ship" => {
            let dry_run = rest.iter().any(|a| a == "--dry-run");
            let fast = rest.iter().any(|a| a == "--fast");
            let mut commit_msg: Option<String> = None;
            let mut i = 0;
            while i < rest.len() {
                if (rest[i] == "-m" || rest[i] == "--message") && i + 1 < rest.len() {
                    commit_msg = Some(rest[i + 1].clone());
                    i += 2;
                } else {
                    i += 1;
                }
            }

            let chk = execute_checks(
                &ws_root,
                git_repo.as_ref().map(|r| r.git_dir.as_path()),
                &cm_home,
                &[],
                fast,
            );
            let head_before = Command::new("git")
                .args([
                    "-C",
                    &ws_root.to_string_lossy(),
                    "rev-parse",
                    "--short",
                    "HEAD",
                ])
                .output()
                .ok()
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .unwrap_or_default();

            let mut commit_after: Option<String> = None;
            if chk.ok && !dry_run {
                if let Some(msg) = &commit_msg {
                    if !chk.touched_files.is_empty() {
                        let mut add_cmd = Command::new("git");
                        add_cmd.args(["-C", &ws_root.to_string_lossy(), "add", "--"]);
                        for f in &chk.touched_files {
                            add_cmd.arg(f);
                        }
                        let add_out = add_cmd.output()?;
                        if !add_out.status.success() {
                            bail!(
                                "git add failed: {}",
                                String::from_utf8_lossy(&add_out.stderr)
                            );
                        }
                        let c_out = Command::new("git")
                            .args(["-C", &ws_root.to_string_lossy(), "commit", "-m", msg])
                            .output()?;
                        if !c_out.status.success() {
                            bail!(
                                "git commit failed: {}",
                                String::from_utf8_lossy(&c_out.stderr)
                            );
                        }
                        commit_after = Command::new("git")
                            .args([
                                "-C",
                                &ws_root.to_string_lossy(),
                                "rev-parse",
                                "--short",
                                "HEAD",
                            ])
                            .output()
                            .ok()
                            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
                    }
                }
            }

            let now = Utc::now().timestamp();
            let rep_id = format!(
                "ship-{}",
                &blake3::hash(format!("{}:{now}", ws_root.display()).as_bytes()).to_hex()[..10]
            );
            let visual_html = ws_root
                .join(".cm/ui/compare.html")
                .is_file()
                .then(|| ".cm/ui/compare.html".to_string());

            let report = DeliveryReport {
                report_id: rep_id.clone(),
                created_at: now,
                repo_root: ws_root.to_string_lossy().replace('\\', "/"),
                git_head_before: head_before,
                git_commit_after: commit_after.clone(),
                touched_files: chk.touched_files.clone(),
                diagnostics_count: chk.diagnostics.len(),
                caller_breaks: chk.caller_breaks.clone(),
                checks_passed: chk.ok,
                check_summary: if chk.zone_summaries.is_empty() {
                    format!("{} file(s) verified", chk.touched_files.len())
                } else {
                    chk.zone_summaries.join("; ")
                },
                visual_html,
            };

            let rep_dir = ws_root.join(".cm").join("reports");
            fs::create_dir_all(&rep_dir)?;
            let rep_file = rep_dir.join(format!("{rep_id}.json"));
            fs::write(&rep_file, serde_json::to_string_pretty(&report)?)?;

            println!(
                "cm ship: {} | report: {}{}",
                if chk.ok { "READY" } else { "BLOCKED" },
                rep_file.display(),
                commit_after
                    .as_deref()
                    .map(|c| format!(" | local commit: {c} (push stays yours)"))
                    .unwrap_or_default()
            );
            Ok(if chk.ok { 0 } else { 1 })
        }

        "audit-privacy" => {
            let staged = rest.iter().any(|a| a == "--staged");
            let as_json = rest.iter().any(|a| a == "--json");
            let rep = run_privacy_audit(&ws_root, staged)?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&rep)?);
            } else if rep.ok {
                println!(
                    "cm audit-privacy: CLEAN ({} file(s) scanned, 0 personal paths or secrets)",
                    rep.scanned_files
                );
            } else {
                eprintln!(
                    "cm audit-privacy: FAILED — {} leak(s) detected across {} scanned file(s):",
                    rep.findings.len(),
                    rep.scanned_files
                );
                for f in &rep.findings {
                    eprintln!("  • {}:{} [{}] {}", f.file, f.line, f.rule, f.snippet);
                }
            }
            Ok(if rep.ok { 0 } else { 1 })
        }

        "status" => {
            let as_json = rest.iter().any(|a| a == "--json");
            let mut target_path: Option<PathBuf> = None;
            let mut i = 0;
            while i < rest.len() {
                if rest[i] == "--path" && i + 1 < rest.len() {
                    let p = rest[i + 1].trim();
                    if !p.is_empty() {
                        target_path = Some(PathBuf::from(p));
                    }
                    i += 2;
                } else {
                    i += 1;
                }
            }
            let effective_path = target_path.unwrap_or_else(|| cwd.clone());
            let rep = build_worktree_status(&effective_path);
            if as_json {
                println!("{}", serde_json::to_string_pretty(&rep)?);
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
            let browser = discover_local_chromium();
            let rules = load_effective_rules(&cm_home, Some(&ws_root));
            println!("cm doctor v{}:", env!("CARGO_PKG_VERSION"));
            println!("  • Binary        : single pure-Rust executable (0 Python, 0 Playwright, 0 resident daemon)");
            println!(
                "  • Git CLI       : {}",
                if git_ok { "OK" } else { "MISSING" }
            );
            println!(
                "  • CDP Browser   : {}",
                browser
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "Not found (set CM_BROWSER_BIN for `cm ui`)".to_string())
            );
            println!("  • Global Home   : {}", cm_home.display());
            println!("  • Active Rules  : {}", rules.len());
            Ok(if git_ok { 0 } else { 1 })
        }

        "daemon" => {
            println!("cm v3.1 runs 100% daemonless (zero background resident processes; `cm lsp` exits with your editor).");
            Ok(0)
        }

        other => {
            eprintln!("Unknown command `{other}`. Run `cm --help` for usage.");
            Ok(1)
        }
    }
}

fn main() {
    match run() {
        Ok(code) => process::exit(code),
        Err(err) => {
            eprintln!("cm error: {err:#}");
            process::exit(1);
        }
    }
}
