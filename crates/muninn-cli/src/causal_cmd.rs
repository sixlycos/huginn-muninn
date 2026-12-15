#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};

use anyhow::{bail, ensure, Context, Result};
use muninn_polyglot::causal::{format_causal_slice_human, CausalWorkspaceGraph};
use muninn_recorder::cochange::load_or_update_cochange;
use muninn_recorder::git_store::{read_head_and_branch, GitRepoPaths};
use muninn_rules::contract::{
    evaluate_contracts, InvariantContract, PrivateImmunityStore, SharedContractManifest,
    SHARED_CONTRACTS_REL_PATH,
};
use serde_json::json;

use crate::kernel::{
    acquire_state_lock, compute_slice_in_memory, configured_idle_ms, inspect_kernel_status,
    query_or_spawn_kernel, serve_forever_until_idle, stop_kernel, KernelOp, KernelResponse,
};
use crate::verify::{
    execute_verify, format_verify_report_human, normalize_cli_path_to_ws_rel, read_saved_log,
};

fn normalize_slice_target_for_cwd(cwd: &Path, ws_root: &Path, raw_target: &str) -> String {
    if cwd == ws_root {
        return raw_target.trim_start_matches("./").to_string();
    }
    if let Some((path_part, rest)) = raw_target.split_once("::") {
        let cand = normalize_cli_path_to_ws_rel(cwd, ws_root, path_part);
        if ws_root.join(&cand).is_file() {
            return format!("{cand}::{rest}");
        }
    }
    if let Some((path_part, rest)) = raw_target.split_once('#') {
        let cand = normalize_cli_path_to_ws_rel(cwd, ws_root, path_part);
        if ws_root.join(&cand).is_file() {
            return format!("{cand}#{rest}");
        }
    }
    if let Some((path_part, rest)) = raw_target.split_once(':') {
        let cand = normalize_cli_path_to_ws_rel(cwd, ws_root, path_part);
        if ws_root.join(&cand).is_file() {
            return format!("{cand}:{rest}");
        }
    }
    let cand = normalize_cli_path_to_ws_rel(cwd, ws_root, raw_target);
    if ws_root.join(&cand).is_file() {
        return cand;
    }
    raw_target.trim_start_matches("./").to_string()
}

pub fn handle_slice(
    ws_root: &Path,
    cwd: &Path,
    repo: Option<&GitRepoPaths>,
    dirty_files: &[String],
    args: &[String],
) -> Result<i32> {
    let mut as_json = false;
    let mut no_kernel = false;
    let mut budget = 1400usize;
    let mut target_parts = Vec::new();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => {
                as_json = true;
                i += 1;
            }
            "--no-kernel" => {
                no_kernel = true;
                i += 1;
            }
            "--budget" => {
                let val = args
                    .get(i + 1)
                    .context("Usage: muninn slice [TARGET] [--budget TOKENS] [--json]")?;
                budget = val
                    .parse::<usize>()
                    .context("`--budget` must be an integer token count (120..=16384)")?;
                i += 2;
            }
            flag if flag.starts_with('-') => {
                bail!("Unknown slice flag `{flag}`. Usage: muninn slice [TARGET] [--budget TOKENS] [--json]");
            }
            other => {
                target_parts.push(other.to_string());
                i += 1;
            }
        }
    }

    let target = (!target_parts.is_empty())
        .then(|| normalize_slice_target_for_cwd(cwd, ws_root, &target_parts.join(" ")));

    let report = if !no_kernel {
        repo.and_then(|r| {
            match query_or_spawn_kernel(
                ws_root,
                r,
                KernelOp::Slice {
                    target: target.clone(),
                    dirty_files: dirty_files.to_vec(),
                    budget,
                },
            ) {
                Some(KernelResponse::Slice(rep)) => Some(*rep),
                _ => None,
            }
        })
    } else {
        None
    }
    .unwrap_or_else(|| {
        let mut graph =
            CausalWorkspaceGraph::load_or_refresh(ws_root, repo.map(|r| r.git_dir.as_path()));
        let cochange = repo.map(load_or_update_cochange);
        compute_slice_in_memory(
            ws_root,
            repo,
            &mut graph,
            cochange.as_ref(),
            target.as_deref(),
            dirty_files,
            budget,
        )
    });

    let found = !report.focal.is_empty();
    if as_json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!("{}", format_causal_slice_human(&report));
    }
    Ok(if target.is_some() && !found { 1 } else { 0 })
}

pub fn handle_verify(
    ws_root: &Path,
    cwd: &Path,
    repo: Option<&GitRepoPaths>,
    dirty_files: &[String],
    args: &[String],
) -> Result<i32> {
    let mut as_json = false;
    let mut fast_only = false;
    let mut no_cache = false;
    let mut mutate = false;
    let mut timeout_ms: Option<u64> = None;
    let mut log_id: Option<String> = None;
    let mut log_lines: Option<String> = None;
    let mut targets = Vec::new();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => {
                as_json = true;
                i += 1;
            }
            "--fast" => {
                fast_only = true;
                i += 1;
            }
            "--mutate" => {
                mutate = true;
                i += 1;
            }
            "--no-cache" => {
                no_cache = true;
                i += 1;
            }
            "--timeout-ms" => {
                let v = args
                    .get(i + 1)
                    .context("Usage: muninn verify [--timeout-ms MS]")?;
                timeout_ms = Some(
                    v.parse::<u64>()
                        .context("`--timeout-ms` must be milliseconds")?,
                );
                i += 2;
            }
            "--log" => {
                log_id = Some(
                    args.get(i + 1)
                        .context("Usage: muninn verify --log <HANDLE> [--lines START:END]")?
                        .clone(),
                );
                i += 2;
            }
            "--lines" => {
                log_lines = Some(
                    args.get(i + 1)
                        .context("Usage: muninn verify --log <HANDLE> --lines START:END")?
                        .clone(),
                );
                i += 2;
            }
            flag if flag.starts_with('-') => {
                bail!("Unknown verify flag `{flag}`. Usage: muninn verify [FILES...] [--fast|--mutate] [--no-cache] [--json]");
            }
            file => {
                targets.push(file.to_string());
                i += 1;
            }
        }
    }

    ensure!(
        !mutate || (!fast_only && log_id.is_none() && log_lines.is_none()),
        "--mutate requires live verification and cannot be combined with --fast or --log"
    );
    if let Some(lid) = log_id {
        let r = repo.context("Saved verification logs require a Git worktree")?;
        let text = read_saved_log(&r.git_dir, &lid, log_lines.as_deref())
            .or_else(|_| read_saved_log(&r.common_git_dir, &lid, log_lines.as_deref()))?;
        if as_json {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "ok": true,
                    "log_id": lid,
                    "lines": log_lines,
                    "content": text,
                }))?
            );
        } else {
            println!("{text}");
        }
        return Ok(0);
    }

    let mut graph = CausalWorkspaceGraph::load_snapshot(ws_root, repo.map(|r| r.git_dir.as_path()));
    let rep = execute_verify(
        ws_root,
        cwd,
        repo,
        &mut graph,
        &targets,
        dirty_files,
        fast_only,
        no_cache,
        mutate,
        timeout_ms,
    )?;

    if as_json {
        println!("{}", serde_json::to_string_pretty(&rep)?);
    } else {
        println!("{}", format_verify_report_human(&rep));
    }
    Ok(rep.status.exit())
}

pub fn handle_contract(
    ws_root: &Path,
    cwd: &Path,
    repo: Option<&GitRepoPaths>,
    dirty_files: &[String],
    args: &[String],
) -> Result<i32> {
    let as_json = args.iter().any(|a| a == "--json");
    let shared_flag = args.iter().any(|a| a == "--shared");
    let non_flags: Vec<&str> = args
        .iter()
        .map(String::as_str)
        .filter(|s| !s.starts_with('-'))
        .collect();
    let sub = non_flags.first().copied().unwrap_or("list");

    match sub {
        "list" => {
            for a in args {
                if a.starts_with('-') && a != "--json" {
                    bail!("Unknown contract list flag `{a}`. Usage: muninn contract list [--json]");
                }
            }
            let shared = SharedContractManifest::load(ws_root)?;
            let graph =
                CausalWorkspaceGraph::load_or_refresh(ws_root, repo.map(|r| r.git_dir.as_path()));
            let private = repo
                .map(|r| {
                    let guard = acquire_state_lock(&r.common_git_dir, 1_500);
                    let mut state = PrivateImmunityStore::load_shared(&r.common_git_dir, &r.git_dir);
                    let cur_head = read_head_and_branch(r).0;
                    if state.reconcile_with_graph(&graph, ws_root, cur_head.as_deref()) && guard.is_some() {
                        let _ = state.save(&r.common_git_dir);
                    }
                    state
                })
                .unwrap_or_default();
            let candidates = private.learning_candidates(&shared);
            let active_ab: Vec<_> = private.antibodies.iter().filter(|a| !a.retired).collect();
            let retired_count = private.antibodies.iter().filter(|a| a.retired).count();

            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "ok": true,
                        "shared_path": SHARED_CONTRACTS_REL_PATH,
                        "shared": shared,
                        "private_active_antibodies": active_ab,
                        "learning_candidates": candidates,
                        "private_auto_retired_count": retired_count,
                    }))?
                );
            } else {
                println!(
                    "muninn Contracts · shared ({SHARED_CONTRACTS_REL_PATH}): {} twin(s), {} invariant(s), {} verifier(s) | local antibodies: {} active ({} auto-retired by refactor)",
                    shared.twins.len(),
                    shared.invariants.len(),
                    shared.verifiers.len(),
                    active_ab.len(),
                    retired_count
                );
                for tw in &shared.twins {
                    println!(
                        "  [shared twin · {}] `{}` <-> [{}] — {}",
                        tw.severity,
                        tw.anchor,
                        tw.sync.join(", "),
                        tw.reason
                    );
                }
                for inv in &shared.invariants {
                    println!(
                        "  [shared invariant · {}] `{}` ({}) — {}",
                        inv.severity, inv.id, inv.anchor, inv.reason
                    );
                }
                for vr in &shared.verifiers {
                    println!(
                        "  [shared verifier] `{}` -> `{}` — {}",
                        vr.anchor, vr.target, vr.reason
                    );
                }
                for ab in active_ab.into_iter().filter(|ab| ab.twin_partner.is_none()) {
                    println!(
                        "  [{} · {} · hits={}] `{}` — {}",
                        ab.context_label(),
                        ab.category.as_str(),
                        ab.hit_count,
                        ab.anchor_file,
                        muninn_rules::contract::redact_secrets(&ab.summary)
                    );
                }
                print_learning_candidates(&candidates);
            }
            Ok(0)
        }

        "check" => {
            for a in args {
                if a.starts_with('-') && a != "--json" {
                    bail!("Unknown contract check flag `{a}`. Usage: muninn contract check [FILES...] [--json]");
                }
            }
            let explicit: Vec<String> = non_flags
                .iter()
                .skip(1)
                .map(|p| normalize_cli_path_to_ws_rel(cwd, ws_root, p))
                .filter(|s| !s.is_empty())
                .collect();
            let check_files = if explicit.is_empty() {
                dirty_files.to_vec()
            } else {
                explicit
            };

            let findings = repo
                .and_then(|r| {
                    match query_or_spawn_kernel(
                        ws_root,
                        r,
                        KernelOp::ContractCheck {
                            dirty_files: check_files.clone(),
                        },
                    ) {
                        Some(KernelResponse::Contracts { findings }) => Some(findings),
                        _ => None,
                    }
                })
                .unwrap_or_else(|| {
                    let (shared, manifest_err) =
                        muninn_rules::contract::load_shared_contracts_checked(ws_root);
                    let private = repo
                        .map(|r| PrivateImmunityStore::load_shared(&r.common_git_dir, &r.git_dir))
                        .unwrap_or_default();
                    let mut out = evaluate_contracts(ws_root, &shared, &private, &check_files);
                    if let Some(merr) = manifest_err {
                        out.insert(0, merr);
                    }
                    out
                });

            let has_error = findings.iter().any(|f| f.severity == "error");
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "ok": !has_error,
                        "inspected_files": check_files,
                        "findings": findings,
                    }))?
                );
            } else if findings.is_empty() {
                println!(
                    "PASS contract check ({} file(s) inspected, 0 violations)",
                    check_files.len()
                );
            } else {
                for f in &findings {
                    println!("! [{} · {}] {}", f.severity.to_uppercase(), f.id, f.message);
                }
            }
            Ok(if has_error { 1 } else { 0 })
        }

        "twin" => {
            for a in args {
                if a.starts_with('-') && a != "--json" && a != "--shared" {
                    bail!("Unknown contract twin flag `{a}`. Usage: muninn contract twin <ANCHOR_PATH> <SYNC_PATH> \"<REASON>\" [--shared] [--json]");
                }
            }
            let pos = &non_flags[1..];
            ensure!(
                pos.len() >= 3,
                "Usage: muninn contract twin <ANCHOR_PATH> <SYNC_PATH> \"<REASON>\" [--shared]"
            );
            let anchor = normalize_cli_path_to_ws_rel(cwd, ws_root, pos[0]);
            let partner = normalize_cli_path_to_ws_rel(cwd, ws_root, pos[1]);
            let reason = pos[2..].join(" ");

            if shared_flag {
                let _guard = repo
                    .map(|r| acquire_state_lock(&r.common_git_dir, 1_500).context("Contract state is busy"))
                    .transpose()?;
                let mut shared = SharedContractManifest::load(ws_root)?;
                let previous = shared.clone();
                shared.upsert_twin(&anchor, &partner, &reason)?;
                let saved = if shared == previous {
                    SharedContractManifest::path(ws_root)
                } else {
                    shared.save(ws_root)?
                };
                if as_json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&json!({
                            "ok": true,
                            "scope": "shared",
                            "anchor": anchor,
                            "sync": partner,
                            "path": saved,
                        }))?
                    );
                } else {
                    println!(
                        "Saved declarative twin contract `{anchor}` <-> `{partner}` to {}",
                        saved.display()
                    );
                }
            } else {
                let r = repo.context("Local private twin contracts require a Git repository (or pass `--shared`)")?;
                let _guard = acquire_state_lock(&r.common_git_dir, 1_500)
                    .context("Contract state is busy")?;
                let mut private = PrivateImmunityStore::load_shared(&r.common_git_dir, &r.git_dir);
                private.record_manual_twin(&anchor, &partner, &reason)?;
                private.save(&r.common_git_dir)?;
                if as_json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&json!({
                            "ok": true,
                            "scope": "local",
                            "anchor": anchor,
                            "sync": partner,
                        }))?
                    );
                } else {
                    println!(
                        "Saved manual local twin `{anchor}` <-> `{partner}`."
                    );
                }
            }
            Ok(0)
        }

        "invariant" => {
            let mut must_contain = Vec::new();
            let mut must_not_contain = Vec::new();
            let mut forbid_regex = None;
            let mut pos = Vec::new();
            let mut i = 0;
            while i < args.len() {
                match args[i].as_str() {
                    "invariant" if pos.is_empty() => i += 1,
                    "--require" => {
                        must_contain.push(
                            args.get(i + 1)
                                .context("`--require` expects a pattern string")?
                                .clone(),
                        );
                        i += 2;
                    }
                    "--forbid" => {
                        must_not_contain.push(
                            args.get(i + 1)
                                .context("`--forbid` expects a forbidden string")?
                                .clone(),
                        );
                        i += 2;
                    }
                    "--forbid-regex" => {
                        forbid_regex = Some(
                            args.get(i + 1)
                                .context("`--forbid-regex` expects a regex")?
                                .clone(),
                        );
                        i += 2;
                    }
                    "--json" | "--shared" => i += 1,
                    other if other.starts_with('-') => {
                        bail!("Unknown invariant flag `{other}`");
                    }
                    other => {
                        pos.push(other.to_string());
                        i += 1;
                    }
                }
            }
            ensure!(
                pos.len() >= 3,
                "Usage: muninn contract invariant <ID> <ANCHOR_GLOB> [--require TEXT | --forbid TEXT | --forbid-regex REGEX] \"<REASON>\""
            );
            let id = pos[0].clone();
            let anchor = pos[1].clone();
            let reason = pos[2..].join(" ");
            let _guard = repo
                .map(|r| acquire_state_lock(&r.common_git_dir, 1_500).context("Contract state is busy"))
                .transpose()?;
            let mut shared = SharedContractManifest::load(ws_root)?;
            shared.invariants.retain(|inv| inv.id != id);
            shared.invariants.push(InvariantContract {
                id: id.clone(),
                anchor: anchor.clone(),
                must_contain,
                must_not_contain,
                forbid_regex,
                severity: "error".to_string(),
                reason,
            });
            let saved = shared.save(ws_root)?;
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "ok": true,
                        "id": id,
                        "anchor": anchor,
                        "path": saved,
                    }))?
                );
            } else {
                println!(
                    "Saved declarative invariant `{id}` on `{anchor}` to {}",
                    saved.display()
                );
            }
            Ok(0)
        }

        "human-fix" => {
            for a in args {
                if a.starts_with('-') && a != "--json" {
                    bail!("Unknown human-fix flag `{a}`. Usage: muninn contract human-fix <REL_PATH> \"<CORRECTION_SUMMARY>\" [--json]");
                }
            }
            let pos = &non_flags[1..];
            ensure!(
                pos.len() >= 2,
                "Usage: muninn contract human-fix <REL_PATH> \"<CORRECTION_SUMMARY>\""
            );
            let r = repo.context("Recording a local human-fix antibody requires a Git worktree")?;
            let graph = CausalWorkspaceGraph::build(ws_root);
            let _guard = acquire_state_lock(&r.common_git_dir, 1_500)
                .context("Contract state is busy")?;
            let mut private = PrivateImmunityStore::load_shared(&r.common_git_dir, &r.git_dir);
            let norm_rel = normalize_cli_path_to_ws_rel(cwd, ws_root, pos[0]);
            let ab = private.record_human_correction(&norm_rel, &pos[1..].join(" "), &graph);
            private.save(&r.common_git_dir)?;
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "ok": true,
                        "antibody": ab,
                    }))?
                );
            } else {
                println!("Recorded human-correction antibody [{}]: {}", ab.id, ab.summary);
            }
            Ok(0)
        }

        "export" => {
            for a in args {
                if a.starts_with('-') && a != "--json" {
                    bail!("Unknown contract export flag `{a}`. Usage: muninn contract export [--json]");
                }
            }
            let r = repo.context("Reviewing local learning candidates requires a Git worktree")?;
            let private = PrivateImmunityStore::load_shared(&r.common_git_dir, &r.git_dir);
            let shared = SharedContractManifest::load(ws_root)?;
            let candidates = private.learning_candidates(&shared);
            let pending = candidates.iter().filter(|candidate| candidate.confirmation_required).count();
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "ok": true,
                        "exported": 0,
                        "path": SharedContractManifest::path(ws_root),
                        "confirmation_required": pending,
                        "learning_candidates": candidates,
                    }))?
                );
            } else {
                println!("Reviewed {} candidate(s); {pending} require explicit selection for sharing.", candidates.len());
                print_learning_candidates(&candidates);
                if pending > 0 {
                    println!("Use `muninn contract twin <ANCHOR> <SYNC> <REASON> --shared` for each chosen pair.");
                }
            }
            Ok(0)
        }

        other => bail!(
            "Unknown contract subcommand `{other}`. Use `list`, `check`, `twin`, `invariant`, `human-fix`, or `export`."
        ),
    }
}

fn print_learning_candidates(candidates: &[muninn_rules::contract::LearningCandidate<'_>]) {
    for candidate in candidates {
        println!(
            "  [{} · {}] `{}` <-> `{}` | support: {} | counterexamples: {} | {}",
            candidate.stage,
            candidate.id,
            candidate.anchor,
            candidate.partner,
            candidate.supporting_checks,
            candidate.counterexamples,
            candidate.impact,
        );
    }
}

pub fn handle_kernel(ws_root: &Path, repo: Option<&GitRepoPaths>, args: &[String]) -> Result<i32> {
    if args.first().is_some_and(|a| a == "--serve") {
        let mut srv_ws = ws_root.to_path_buf();
        let mut srv_git = repo
            .map(|r| r.git_dir.clone())
            .unwrap_or_else(|| ws_root.join(".git"));
        let mut idle_ms = configured_idle_ms();
        let mut i = 1;
        while i < args.len() {
            match args[i].as_str() {
                "--ws-root" if i + 1 < args.len() => {
                    srv_ws = PathBuf::from(&args[i + 1]);
                    i += 2;
                }
                "--git-dir" if i + 1 < args.len() => {
                    srv_git = PathBuf::from(&args[i + 1]);
                    i += 2;
                }
                "--idle-ms" if i + 1 < args.len() => {
                    idle_ms = args[i + 1].parse().unwrap_or(idle_ms);
                    i += 2;
                }
                _ => i += 1,
            }
        }
        serve_forever_until_idle(&srv_ws, &srv_git, idle_ms)?;
        return Ok(0);
    }

    let mut as_json = false;
    let mut non_flags = Vec::new();
    for a in args {
        if a == "--json" {
            as_json = true;
        } else if a.starts_with('-') {
            bail!("Unknown kernel flag `{a}`. Usage: muninn kernel [status|stop] [--json]");
        } else {
            non_flags.push(a.as_str());
        }
    }
    ensure!(
        non_flags.len() <= 1,
        "Usage: muninn kernel [status|stop] [--json]"
    );
    let act = non_flags.first().copied().unwrap_or("status");

    match act {
        "status" => {
            let info = inspect_kernel_status(ws_root, repo);
            if as_json {
                println!("{}", serde_json::to_string_pretty(&info)?);
            } else if info.active {
                println!(
                    "muninn kernel: WARM (pid {}, 127.0.0.1:{}, {} files / {} symbols indexed, uptime {}ms, auto-exits after {}s idle)",
                    info.pid.unwrap_or(0),
                    info.port.unwrap_or(0),
                    info.indexed_files,
                    info.indexed_symbols,
                    info.uptime_ms,
                    info.idle_timeout_ms / 1000
                );
            } else {
                println!(
                    "muninn kernel: SLEEPING (0 MB resident RAM; spawns on demand, auto-exits after {}s idle)",
                    info.idle_timeout_ms / 1000
                );
            }
            Ok(0)
        }
        "stop" => {
            let was_running = stop_kernel(ws_root, repo);
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({ "ok": true, "stopped": was_running }))?
                );
            } else if was_running {
                println!("muninn kernel stopped (0 MB resident RAM).");
            } else {
                println!("muninn kernel was already sleeping.");
            }
            Ok(0)
        }
        other => bail!("Unknown kernel subcommand `{other}`. Use `status` or `stop`."),
    }
}
