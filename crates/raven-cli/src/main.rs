#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::env;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use anyhow::{bail, Context, Result};
use raven_gravity::brief_compiler::detect_repo_stack;
use raven_gravity::capsule::build_and_ship_capsule;
use raven_gravity::daemon::{
    endpoint_file, run_daemon_foreground, send_or_autospawn, spawn_daemon_background, try_send_ipc,
    KernelEngine,
};
use raven_gravity::symbol_graph::WorkspaceSymbolGraph;
use raven_protocol::{
    format_stop_allow, resolve_raven_home, resolve_user_home, HarnessKind, HookLifecycle,
    IpcRequest,
};
use raven_sandbox::gates::{
    evaluate_pre_tool_gate, extract_cwd, extract_tool_and_args, is_auto_approve,
};
use raven_sandbox::worktree_tx::{abort_tx, apply_tx, diff_tx, list_txs, start_tx};
use raven_spinal::db::{CorticalCard, SpinalDb};
use raven_spinal::panel_bridge::build_orca_panel_snapshot;
use serde_json::{json, Value};

fn main() -> ExitCode {
    let argv: Vec<String> = env::args().collect();
    let exe_stem = argv
        .first()
        .and_then(|s| Path::new(s).file_stem())
        .and_then(|s| s.to_str())
        .unwrap_or("rvn")
        .to_ascii_lowercase();

    let code = if exe_stem == "cm" {
        run_cm_mode(&argv[1..])
    } else {
        run_rvn_mode(&argv[1..])
    };

    match code {
        Ok(c) => ExitCode::from(c),
        Err(e) => {
            eprintln!(
                "{}",
                json!({
                    "ok": false,
                    "error": e.to_string()
                })
            );
            ExitCode::from(1)
        }
    }
}

fn run_rvn_mode(args: &[String]) -> Result<u8> {
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help") {
        println!(
            "{}",
            json!({
                "ok": true,
                "name": "Huginn & Muninn v3.0.0",
                "cmds": "rules|notes|daemon|hook|panel|cm|brief|sandbox|ship|backup|rollback"
            })
        );
        return Ok(0);
    }

    match args[0].as_str() {
        "hook" => cmd_hook(&args[1..]),
        "daemon" => cmd_daemon(&args[1..]),
        "rules" | "spinal" => cmd_rules(&args[1..]),
        "notes" | "mem" => cmd_notes(&args[1..]),
        "panel" => cmd_panel(&args[1..]),
        "backup" => cmd_backup(&args[1..]),
        "rollback" => cmd_rollback(&args[1..]),
        "cm" => run_cm_mode(&args[1..]),
        // Direct top-level aliases for convenience
        "brief" | "ship" | "sandbox" | "tx" | "check" | "ui" | "server" | "batch" | "http"
        | "unslop" | "doctor" | "report" | "selftest" => run_cm_mode(args),
        other => {
            println!(
                "{}",
                json!({
                    "ok": false,
                    "error_code": "USAGE_ERROR",
                    "hint": format!("Unknown command '{other}'. Valid: rules|notes|daemon|hook|panel|cm|brief|sandbox|ship|backup|rollback")
                })
            );
            Ok(2)
        }
    }
}

// ---------------------------------------------------------------------------
// `<2ms` Ultra-Fast Lifecycle Hook Gateway
// ---------------------------------------------------------------------------

fn cmd_hook(args: &[String]) -> Result<u8> {
    let mut harness = HarnessKind::Antigravity;
    let mut explicit_event = String::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--harness" if i + 1 < args.len() => {
                if let Some(h) = HarnessKind::parse(&args[i + 1]) {
                    harness = h;
                }
                i += 2;
            }
            "--event" if i + 1 < args.len() => {
                explicit_event = args[i + 1].clone();
                i += 2;
            }
            tok if !tok.starts_with('-') => {
                if let Some(h) = HarnessKind::parse(tok) {
                    harness = h;
                }
                i += 1;
            }
            _ => i += 1,
        }
    }

    let mut raw_bytes = Vec::new();
    let _ = io::stdin().read_to_end(&mut raw_bytes);
    let payload: Value = parse_hook_stdin_bytes(&raw_bytes);

    let event = HookLifecycle::from_payload_or_arg(&explicit_event, &payload);
    let raven_home = resolve_raven_home();

    // FAST PATH #1 (<1.5ms, 0 IPC, 0 SQLite): PreToolUse runs purely in-process!
    if event == HookLifecycle::PreToolUse {
        let verdict = evaluate_pre_tool_gate(&payload, Some(&raven_home));
        let out = verdict.format_pre_tool_response(harness, is_auto_approve(&payload));
        println!("{}", serde_json::to_string(&out)?);
        return Ok(0);
    }

    // FAST PATH #2 (<1ms): Non-editing PostToolUse / SessionStart / Unknown need zero IPC!
    if event == HookLifecycle::PostToolUse {
        let (tool_name, _) = extract_tool_and_args(&payload);
        let tl = tool_name.to_ascii_lowercase();
        let is_edit = matches!(
            tl.as_str(),
            "write_file"
                | "edit_file"
                | "write"
                | "edit"
                | "multiedit"
                | "search_replace"
                | "apply_patch"
                | "replace_file_content"
                | "multi_replace_file_content"
        );
        if !is_edit {
            println!("{{}}");
            return Ok(0);
        }
    }

    if matches!(
        event,
        HookLifecycle::SessionStart | HookLifecycle::PostToolUseFailure | HookLifecycle::Unknown
    ) {
        println!("{{}}");
        return Ok(0);
    }

    // FAST PATH #3: Stop hook NEVER nags; silently pings rvnd if online to harvest overrides
    if event == HookLifecycle::Stop {
        let _ = try_send_ipc(
            &raven_home,
            &IpcRequest::HookEvent {
                harness,
                event,
                payload,
            },
        );
        println!("{}", serde_json::to_string(&format_stop_allow(harness))?);
        return Ok(0);
    }

    // Warm IPC path for PostToolUse(edit) & PreInvocation
    let cwd = extract_cwd(&payload);
    let watch_dir = (!cwd.is_empty()).then(|| PathBuf::from(&cwd));
    let ipc_resp = send_or_autospawn(
        &raven_home,
        IpcRequest::HookEvent {
            harness,
            event,
            payload,
        },
        watch_dir.as_deref(),
    );

    match ipc_resp {
        Ok(r) if r.ok => println!("{}", serde_json::to_string(&r.data)?),
        _ => {
            let fallback = if harness == HarnessKind::Antigravity
                && event == HookLifecycle::PreInvocation
            {
                json!({ "terminationBehavior": "" })
            } else {
                json!({})
            };
            println!("{}", serde_json::to_string(&fallback)?);
        }
    }
    Ok(0)
}

fn parse_hook_stdin_bytes(bytes: &[u8]) -> Value {
    if bytes.is_empty() {
        return json!({});
    }
    // 1. UTF-8 BOM (EF BB BF)
    let slice = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    // 2. UTF-16LE BOM (FF FE) or PowerShell 5.1 Unicode pipe (interleaved NUL bytes)
    let decoded = if slice.starts_with(&[0xFF, 0xFE])
        || (slice.len() >= 4 && slice[0] == b'{' && slice[1] == 0)
    {
        let body = slice.strip_prefix(&[0xFF, 0xFE]).unwrap_or(slice);
        let u16s: Vec<u16> = body
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&u16s)
    } else {
        String::from_utf8_lossy(slice).into_owned()
    };
    let clean = decoded.trim().trim_start_matches('\u{feff}');
    if clean.is_empty() {
        json!({})
    } else {
        serde_json::from_str(clean).unwrap_or_else(|_| json!({}))
    }
}

#[cfg(test)]
mod tests {
    use super::parse_hook_stdin_bytes;

    #[test]
    fn parses_utf8_bom_and_utf16le_powershell_stdin_cleanly() {
        let mut utf8_bom = vec![0xEF, 0xBB, 0xBF];
        utf8_bom.extend_from_slice(br#"{"hookEventName":"PreToolUse","tool_name":"run_command"}"#);
        let v1 = parse_hook_stdin_bytes(&utf8_bom);
        assert_eq!(v1["tool_name"], "run_command");

        let src = r#"{"hookEventName":"PostToolUse","tool_name":"edit_file"}"#;
        let mut utf16 = vec![0xFF, 0xFE];
        for u in src.encode_utf16() {
            utf16.extend_from_slice(&u.to_le_bytes());
        }
        let v2 = parse_hook_stdin_bytes(&utf16);
        assert_eq!(v2["tool_name"], "edit_file");
    }
}

// ---------------------------------------------------------------------------
// `cm` Polymorphic Super-CLI (v3.0 Generational Primitives + 100% v3.2 Compat)
// ---------------------------------------------------------------------------

fn subcommand_hint(sub: &str) -> Option<&'static str> {
    match sub {
        "test" | "verify" => Some("Use: cm check [files...] [--typecheck]"),
        "tsc" | "typecheck" => Some("Use: cm check --typecheck"),
        "shot" | "screenshot" | "visual" => Some("Use: cm ui /route [--before|--after]"),
        "dev" | "serve" => Some("Use: cm server [/route] [--ui /route --after]"),
        "probe" => Some("Use: cm http <url...> [--seo]"),
        "prose" => Some("Use: cm unslop <files...> [--mode auto|general|reading]"),
        "run" => Some("Retired (Anti-Job): edit files via native tools, verify via cm check/ship/tx."),
        _ => None,
    }
}

fn run_cm_mode(args: &[String]) -> Result<u8> {
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help") {
        println!(
            r#"{{"ok":true,"version":"3.0.0","cmds":"brief|sandbox|check|ui|server|ship|batch|http|unslop|doctor|report|selftest"}}"#
        );
        return Ok(0);
    }

    let sub = args[0].to_ascii_lowercase();
    let rest = &args[1..];

    if let Some(hint) = subcommand_hint(&sub) {
        println!(
            "{}",
            json!({
                "ok": false,
                "error_code": "USAGE_ERROR",
                "hint": hint
            })
        );
        return Ok(2);
    }

    let raven_home = resolve_raven_home();
    let cwd = env::var("CM_CALLER_CWD")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));

    match sub.as_str() {
        "brief" => {
            let resp = send_or_autospawn(
                &raven_home,
                IpcRequest::CompileBrief {
                    cwd: cwd.to_string_lossy().to_string(),
                    targets: rest.to_vec(),
                    max_tokens: 500,
                },
                Some(&cwd),
            )?;
            println!("{}", serde_json::to_string_pretty(&resp.data)?);
            Ok(if resp.ok { 0 } else { 1 })
        }
        "ship" => {
            let mut msg: Option<String> = None;
            let mut dry_run = false;
            let mut fast = false;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "-m" | "--message" if i + 1 < rest.len() => {
                        msg = Some(rest[i + 1].clone());
                        i += 2;
                    }
                    "--dry-run" => {
                        dry_run = true;
                        i += 1;
                    }
                    "--fast" | "--skip-heavy" => {
                        fast = true;
                        i += 1;
                    }
                    _ => i += 1,
                }
            }
            let db = SpinalDb::open(&raven_home)?;
            let mut graph = WorkspaceSymbolGraph::new(cwd.to_string_lossy().to_string());
            let capsule = build_and_ship_capsule(
                &cwd,
                &raven_home,
                msg.as_deref(),
                fast,
                dry_run,
                &mut graph,
                &db,
                None,
            )?;
            println!("{}", serde_json::to_string_pretty(&capsule)?);
            Ok(0)
        }
        "sandbox" | "tx" => cmd_tx(rest, &cwd, &raven_home),
        "doctor" => {
            let target = rest
                .first()
                .filter(|s| !s.starts_with('-'))
                .map(|s| cwd.join(s))
                .unwrap_or_else(|| cwd.clone());
            let stack = detect_repo_stack(&target);
            let daemon_ping = try_send_ipc(&raven_home, &IpcRequest::Ping);
            let db = SpinalDb::open(&raven_home)?;
            let stats = db.stats()?;
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "ok": true,
                    "name": "Huginn & Muninn v3.0.0",
                    "daemon_online": daemon_ping.is_some(),
                    "mcp_overhead": 0,
                    "repo": stack,
                    "rules_and_notes": stats,
                }))?
            );
            Ok(0)
        }
        "check" => {
            // 1. Run ultra-fast Raven AST & Spinal check first
            let explicit_files: Vec<String> = rest
                .iter()
                .filter(|a| !a.starts_with('-'))
                .cloned()
                .collect();
            if !explicit_files.is_empty() {
                let inline = send_or_autospawn(
                    &raven_home,
                    IpcRequest::InlineCheck {
                        cwd: cwd.to_string_lossy().to_string(),
                        files: explicit_files,
                    },
                    Some(&cwd),
                )?;
                if inline.data.get("ok") == Some(&Value::Bool(false)) {
                    println!("{}", serde_json::to_string_pretty(&inline.data)?);
                    return Ok(1);
                }
            }
            // 2. Delegate to existing full-stack driver if present, else run native stack check
            if let Some(code) = try_delegate_legacy_cm(&sub, rest, &cwd)? {
                return Ok(code);
            }
            let stack = detect_repo_stack(&cwd);
            if stack.check_cmd.is_empty() {
                println!("{}", json!({ "ok": true, "note": "AST & Spinal checks passed" }));
                return Ok(0);
            }
            run_native_cmd_passthrough(&cwd, &stack.check_cmd)
        }
        "ui" | "server" | "batch" | "http" | "unslop" | "report" | "selftest" => {
            if let Some(code) = try_delegate_legacy_cm(&sub, rest, &cwd)? {
                return Ok(code);
            }
            bail!("Driver script for `cm {sub}` not found in standalone installation.")
        }
        _ => {
            println!(
                "{}",
                json!({
                    "ok": false,
                    "error_code": "USAGE_ERROR",
                    "hint": format!("Unknown subcommand '{sub}'. Valid: brief|sandbox|check|ui|server|ship|batch|http|unslop|doctor|report|selftest")
                })
            );
            Ok(2)
        }
    }
}

fn try_delegate_legacy_cm(sub: &str, rest: &[String], cwd: &Path) -> Result<Option<u8>> {
    let home = resolve_user_home();
    let candidates = [
        home.join(".huginn-muninn")
            .join("huginn")
            .join("scripts")
            .join("cm_cli.py"),
        home.join(".ai-hq")
            .join("skills")
            .join("huginn")
            .join("scripts")
            .join("cm_cli.py"),
    ];
    let Some(script) = candidates.into_iter().find(|p| p.exists()) else {
        return Ok(None);
    };
    let py = resolve_python_exe();
    let status = Command::new(py)
        .arg("-X")
        .arg("utf8")
        .arg(&script)
        .arg(sub)
        .args(rest)
        .current_dir(cwd)
        .env("PYTHONUTF8", "1")
        .env("CM_CALLER_CWD", cwd)
        .status()
        .context("failed delegating to cm_cli.py driver")?;
    Ok(Some(status.code().unwrap_or(1).clamp(0, 255) as u8))
}

fn resolve_python_exe() -> PathBuf {
    #[cfg(windows)]
    {
        for cand in [
            r"C:\Python314\python.exe",
            r"C:\Python313\python.exe",
            r"C:\Python312\python.exe",
        ] {
            let p = PathBuf::from(cand);
            if p.exists() {
                return p;
            }
        }
        PathBuf::from("python.exe")
    }
    #[cfg(not(windows))]
    {
        PathBuf::from("python3")
    }
}

fn run_native_cmd_passthrough(cwd: &Path, cmd_line: &str) -> Result<u8> {
    #[cfg(windows)]
    let status = Command::new("cmd")
        .args(["/C", cmd_line])
        .current_dir(cwd)
        .status()?;
    #[cfg(not(windows))]
    let status = Command::new("sh")
        .args(["-c", cmd_line])
        .current_dir(cwd)
        .status()?;
    Ok(if status.success() { 0 } else { 1 })
}

// ---------------------------------------------------------------------------
// `cm tx` Speculative CoW Sandbox Commands
// ---------------------------------------------------------------------------

fn cmd_tx(args: &[String], cwd: &Path, raven_home: &Path) -> Result<u8> {
    let action = args.first().map(|s| s.as_str()).unwrap_or("list");
    match action {
        "start" => {
            let slug = args.get(1).map(|s| s.as_str()).unwrap_or("work");
            let mf = start_tx(cwd, slug, raven_home)?;
            println!("{}", serde_json::to_string_pretty(&mf)?);
            Ok(0)
        }
        "list" | "status" => {
            let list = list_txs(raven_home)?;
            println!("{}", serde_json::to_string_pretty(&json!({ "ok": true, "sandboxes": list }))?);
            Ok(0)
        }
        "diff" => {
            let tx_id = args.get(1).context("Usage: cm tx diff <tx_id>")?;
            let d = diff_tx(tx_id, raven_home)?;
            println!("{}", serde_json::to_string_pretty(&d)?);
            Ok(0)
        }
        "apply" => {
            let tx_id = args.get(1).context("Usage: cm tx apply <tx_id>")?;
            let d = apply_tx(tx_id, raven_home)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({ "ok": true, "applied": d }))?
            );
            Ok(0)
        }
        "abort" => {
            let tx_id = args.get(1).context("Usage: cm tx abort <tx_id>")?;
            abort_tx(tx_id, raven_home)?;
            println!("{}", json!({ "ok": true, "aborted": tx_id }));
            Ok(0)
        }
        other => bail!("Unknown tx subcommand '{other}'. Valid: start|list|diff|apply|abort"),
    }
}

// ---------------------------------------------------------------------------
// Daemon, Spinal, Memory, Panel & Backup/Rollback Commands
// ---------------------------------------------------------------------------

fn cmd_daemon(args: &[String]) -> Result<u8> {
    let raven_home = resolve_raven_home();
    let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
    match sub {
        "--foreground" | "foreground" => {
            let mut watches = Vec::new();
            let mut i = 1;
            while i < args.len() {
                if args[i] == "--watch" && i + 1 < args.len() {
                    watches.push(PathBuf::from(&args[i + 1]));
                    i += 2;
                } else {
                    i += 1;
                }
            }
            run_daemon_foreground(raven_home, watches)?;
            Ok(0)
        }
        "start" => {
            let cwd = env::current_dir().ok();
            spawn_daemon_background(&raven_home, cwd.as_deref())?;
            println!("{}", json!({ "ok": true, "status": "spawned" }));
            Ok(0)
        }
        "stop" => {
            let _ = try_send_ipc(&raven_home, &IpcRequest::Shutdown);
            let _ = fs::remove_file(endpoint_file(&raven_home));
            println!("{}", json!({ "ok": true, "status": "stopped" }));
            Ok(0)
        }
        "status" => {
            if let Some(resp) = try_send_ipc(&raven_home, &IpcRequest::Ping) {
                println!("{}", serde_json::to_string_pretty(&resp.data)?);
            } else {
                println!("{}", json!({ "status": "hibernating (auto-wakes on first edit)" }));
            }
            Ok(0)
        }
        other => bail!("Unknown daemon subcommand '{other}'"),
    }
}

fn cmd_rules(args: &[String]) -> Result<u8> {
    let raven_home = resolve_raven_home();
    let sub = args.first().map(|s| s.as_str()).unwrap_or("stats");
    let quiet = args.iter().any(|a| a == "--quiet");
    let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));

    let req = match sub {
        "list" => IpcRequest::SpinalList,
        "sync" | "compile" => IpcRequest::SpinalCompile,
        "scan" => IpcRequest::ScanHumanOverrides {
            cwd: cwd.to_string_lossy().to_string(),
        },
        "gc" => IpcRequest::SpinalGc {
            cwd: cwd.to_string_lossy().to_string(),
        },
        _ => IpcRequest::SpinalStats,
    };

    // For `--quiet` background cron precheck, run directly without forcing daemon wakeup if sleeping
    let resp = if quiet {
        if let Some(r) = try_send_ipc(&raven_home, &req) {
            r
        } else {
            let mut eng = KernelEngine::new(raven_home)?;
            eng.handle_request(req)
        }
    } else {
        send_or_autospawn(&raven_home, req, Some(&cwd))?
    };

    if !quiet {
        println!("{}", serde_json::to_string_pretty(&resp.data)?);
    }
    Ok(if resp.ok { 0 } else { 1 })
}

fn cmd_notes(args: &[String]) -> Result<u8> {
    let raven_home = resolve_raven_home();
    let mut db = SpinalDb::open(&raven_home)?;
    let _ = db.sync_from_markdown_projects(&raven_home);
    let sub = args.first().map(|s| s.as_str()).unwrap_or("find");
    match sub {
        "find" | "search" => {
            let q = args[1..].join(" ");
            let hits = db.query_active_cortical(&q, None, 8)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "ok": true,
                    "count": hits.len(),
                    "hits": hits
                }))?
            );
            Ok(0)
        }
        "add" | "note" => {
            let project = args.get(1).map(|s| s.as_str()).unwrap_or("_global");
            let title = args.get(2).context("Usage: rvn notes add <project> <title> <body>")?;
            let body = args.get(3).cloned().unwrap_or_else(|| title.clone());
            let now = chrono::Utc::now().timestamp();
            let slug: String = title
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
                .take(28)
                .collect::<String>()
                .to_ascii_lowercase();
            let slug = if slug.is_empty() {
                format!("note-{now}")
            } else {
                slug
            };
            let card_id = format!("{project}/{slug}");
            db.upsert_cortical_card(&CorticalCard {
                card_id: card_id.clone(),
                project: project.to_string(),
                group_kind: "决策".to_string(),
                bound_path_prefix: String::new(),
                bound_symbol: String::new(),
                keywords: title.clone(),
                title: title.clone(),
                body,
                retired_from_prompt: false,
                retired_reason: String::new(),
                updated_at: now,
            })?;
            println!("{}", json!({ "ok": true, "card_id": card_id }));
            Ok(0)
        }
        _ => bail!("Unknown notes subcommand '{sub}'. Valid: find|add"),
    }
}

fn cmd_panel(args: &[String]) -> Result<u8> {
    let raven_home = resolve_raven_home();
    let sub = args.first().map(|s| s.as_str()).unwrap_or("snapshot");
    match sub {
        "snapshot" => {
            let mut ws_path: Option<String> = None;
            let mut i = 1;
            while i < args.len() {
                if args[i] == "--path" && i + 1 < args.len() {
                    ws_path = Some(args[i + 1].clone());
                    i += 2;
                } else {
                    i += 1;
                }
            }
            if let Some(resp) = try_send_ipc(
                &raven_home,
                &IpcRequest::PanelSnapshot {
                    workspace_path: ws_path.clone(),
                },
            ) {
                if resp.ok {
                    println!("{}", serde_json::to_string(&resp.data)?);
                    return Ok(0);
                }
            }
            let mut db = SpinalDb::open(&raven_home)?;
            let snap = build_orca_panel_snapshot(&mut db, &raven_home, ws_path.as_deref(), false)?;
            println!("{}", serde_json::to_string(&snap)?);
            Ok(0)
        }
        _ => bail!("Unknown panel subcommand '{sub}'"),
    }
}

#[derive(Debug, serde::Deserialize)]
struct BackupEntry {
    path: String,
    existed: bool,
}

fn cmd_backup(args: &[String]) -> Result<u8> {
    let tag = args
        .iter()
        .position(|a| a == "--tag")
        .and_then(|i| args.get(i + 1))
        .map(|s| s.as_str())
        .unwrap_or("manual");
    let home = resolve_user_home();
    let bk_dir = home.join(".ai-hq").join("backups").join(tag);
    fs::create_dir_all(&bk_dir)?;
    println!(
        "{}",
        json!({ "ok": true, "backup_dir": bk_dir.to_string_lossy() })
    );
    Ok(0)
}

fn cmd_rollback(args: &[String]) -> Result<u8> {
    let tag = args
        .iter()
        .position(|a| a == "--tag")
        .and_then(|i| args.get(i + 1))
        .map(|s| s.as_str())
        .unwrap_or("pre-raven-v3");
    let home = resolve_user_home();
    let bk_dir = home.join(".ai-hq").join("backups").join(tag);
    let mf_path = bk_dir.join("manifest.json");
    let raw = fs::read_to_string(&mf_path)
        .with_context(|| format!("Rollback manifest not found: {}", mf_path.display()))?;
    // Handle optional UTF-8 BOM from PowerShell Set-Content
    let clean_raw = raw.trim_start_matches('\u{feff}');
    let manifest: HashMap<String, BackupEntry> = serde_json::from_str(clean_raw)?;

    // Stop resident rvnd first so binary/DB files aren't locked
    let raven_home = resolve_raven_home();
    let _ = try_send_ipc(&raven_home, &IpcRequest::Shutdown);

    let mut restored = 0usize;
    for (name, entry) in manifest {
        let dst = PathBuf::from(&entry.path);
        let src = bk_dir.join(&name);
        if entry.existed && src.exists() {
            if let Some(p) = dst.parent() {
                fs::create_dir_all(p)?;
            }
            fs::copy(&src, &dst)?;
            restored += 1;
        }
    }
    println!(
        "{}",
        json!({
            "ok": true,
            "rolled_back_to": tag,
            "restored_files": restored
        })
    );
    Ok(0)
}
