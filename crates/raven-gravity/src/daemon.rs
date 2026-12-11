#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use chrono::Utc;
use notify::{Event, EventKind, RecursiveMode, Watcher};
use raven_protocol::{
    canon_path, format_post_tool_context, format_pre_invocation_context, format_stop_allow,
    DaemonEndpoint, HarnessKind, HookLifecycle, IpcEnvelope, IpcRequest, IpcResponse,
};
use raven_sandbox::gates::{
    evaluate_pre_tool_gate, extract_cwd, extract_file_path, extract_tool_and_args, is_auto_approve,
};
use raven_spinal::ast_engine::SourceLang;
use raven_spinal::db::SpinalDb;
use raven_spinal::implicit_collector::{
    compile_recurring_episodes, gc_deleted_path_memories, observe_disk_file_for_human_override,
};
use raven_spinal::panel_bridge::build_orca_panel_snapshot;
use serde_json::{json, Value};

use crate::brief_compiler::compile_tactical_brief;
use crate::inline_gravity::{check_files_batch, evaluate_edit_gravity, find_workspace_root, to_rel_path};
use crate::symbol_graph::WorkspaceSymbolGraph;

const IDLE_SHUTDOWN_SECS: u64 = 2700; // Auto-hibernate after 45m idle (0 zombie bloat)

pub fn endpoint_file(raven_home: &Path) -> PathBuf {
    raven_home.join(".config").join("rvnd.endpoint.json")
}

pub struct KernelEngine {
    pub raven_home: PathBuf,
    pub db: SpinalDb,
    pub graphs: HashMap<String, WorkspaceSymbolGraph>,
    pub last_activity: Instant,
}

impl KernelEngine {
    pub fn new(raven_home: PathBuf) -> Result<Self> {
        let mut db = SpinalDb::open(&raven_home)?;
        let _ = db.sync_from_markdown_projects(&raven_home);
        Ok(Self {
            raven_home,
            db,
            graphs: HashMap::new(),
            last_activity: Instant::now(),
        })
    }

    pub fn graph_for(&mut self, ws_root: &Path) -> &mut WorkspaceSymbolGraph {
        let key = canon_path(ws_root);
        self.graphs
            .entry(key.clone())
            .or_insert_with(|| WorkspaceSymbolGraph::new(key))
    }

    pub fn handle_request(&mut self, req: IpcRequest) -> IpcResponse {
        self.last_activity = Instant::now();
        match req {
            IpcRequest::Ping => IpcResponse::ok(json!({
                "status": "online",
                "version": "3.0.0",
                "cached_workspaces": self.graphs.len()
            })),
            IpcRequest::Shutdown => IpcResponse::ok(json!({ "shutting_down": true })),
            IpcRequest::HookEvent {
                harness,
                event,
                payload,
            } => {
                let resp = self.evaluate_hook(harness, event, &payload);
                IpcResponse::ok(resp)
            }
            IpcRequest::CompileBrief {
                cwd,
                targets,
                max_tokens: _,
            } => {
                let cwd_p = PathBuf::from(&cwd);
                let ws_root = find_workspace_root(&cwd_p);
                let key = canon_path(&ws_root);
                self.graphs
                    .entry(key.clone())
                    .or_insert_with(|| WorkspaceSymbolGraph::new(key.clone()));
                // Split borrows cleanly
                let mut g = self.graphs.remove(&key).unwrap();
                let res = compile_tactical_brief(&cwd_p, &targets, &mut g, &self.db, None);
                self.graphs.insert(key, g);
                match res {
                    Ok(v) => IpcResponse::ok(v),
                    Err(e) => IpcResponse::err(e.to_string()),
                }
            }
            IpcRequest::InlineCheck { cwd, files } => {
                let ws_root = find_workspace_root(Path::new(&cwd));
                let paths: Vec<PathBuf> = files
                    .iter()
                    .map(|f| {
                        let p = PathBuf::from(f);
                        if p.is_absolute() {
                            p
                        } else {
                            ws_root.join(p)
                        }
                    })
                    .collect();
                let (proofs, hits) = check_files_batch(&ws_root, &paths, &self.db, None);
                IpcResponse::ok(json!({
                    "ok": hits.iter().all(|h| h.severity != "block_ship") && proofs.iter().all(|p| p.syntax_ok),
                    "files": proofs,
                    "spinal_hits": hits,
                }))
            }
            IpcRequest::ScanHumanOverrides { cwd } => {
                let ws_root = find_workspace_root(Path::new(&cwd));
                let captured = self.scan_workspace_for_human_overrides(&ws_root, 1);
                let compiled = compile_recurring_episodes(&mut self.db, 2).unwrap_or_default();
                IpcResponse::ok(json!({
                    "captured_overrides": captured,
                    "newly_compiled_rules": compiled.len(),
                    "rules": compiled,
                }))
            }
            IpcRequest::SpinalCompile => {
                let _ = self.db.sync_from_markdown_projects(&self.raven_home);
                let compiled = compile_recurring_episodes(&mut self.db, 2).unwrap_or_default();
                let retired = self.db.retire_cards_covered_by_spinal().unwrap_or(0);
                let stats = self.db.stats().ok();
                IpcResponse::ok(json!({
                    "newly_compiled": compiled,
                    "newly_retired_cards": retired,
                    "stats": stats,
                }))
            }
            IpcRequest::SpinalStats => match self.db.stats() {
                Ok(s) => IpcResponse::ok(serde_json::to_value(s).unwrap_or(Value::Null)),
                Err(e) => IpcResponse::err(e.to_string()),
            },
            IpcRequest::SpinalList => match self.db.list_active_rules() {
                Ok(r) => IpcResponse::ok(serde_json::to_value(r).unwrap_or(Value::Null)),
                Err(e) => IpcResponse::err(e.to_string()),
            },
            IpcRequest::SpinalGc { cwd } => {
                let ws_root = find_workspace_root(Path::new(&cwd));
                let proj_name = ws_root
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("_global")
                    .to_ascii_lowercase();
                let gc_count = gc_deleted_path_memories(&self.db, &proj_name, &ws_root).unwrap_or(0);
                IpcResponse::ok(json!({ "retired_by_gc": gc_count }))
            }
            IpcRequest::PanelSnapshot { workspace_path } => {
                match build_orca_panel_snapshot(
                    &mut self.db,
                    &self.raven_home,
                    workspace_path.as_deref(),
                    true,
                ) {
                    Ok(snap) => IpcResponse::ok(snap),
                    Err(e) => IpcResponse::err(e.to_string()),
                }
            }
        }
    }

    pub fn evaluate_hook(
        &mut self,
        harness: HarnessKind,
        event: HookLifecycle,
        payload: &Value,
    ) -> Value {
        let session_id = payload
            .get("conversationId")
            .or_else(|| payload.get("session_id"))
            .or_else(|| payload.get("sessionId"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let cwd = extract_cwd(payload);

        match event {
            HookLifecycle::PreToolUse => {
                let verdict = evaluate_pre_tool_gate(payload, Some(&self.raven_home));
                verdict.format_pre_tool_response(harness, is_auto_approve(payload))
            }
            HookLifecycle::PreInvocation => {
                let mut whispers: Vec<String> = Vec::new();

                // 1. Flush any `<80ms` inline edit gravity queued from the preceding Antigravity tool turn
                if let Ok(Some(grav)) = self.db.flush_session_gravity(session_id) {
                    whispers.push(grav);
                }

                // 2. Whisper ONLY non-retired high-signal strategic decisions matching user prompt
                let prompt = payload
                    .get("lastUserInput")
                    .or_else(|| payload.get("prompt"))
                    .or_else(|| payload.get("user_prompt"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if prompt.chars().count() >= 4 {
                    if let Ok(cards) = self.db.query_active_cortical(prompt, None, 2) {
                        if !cards.is_empty() {
                            let refs: Vec<String> = cards
                                .into_iter()
                                .map(|c| format!("`{}` ({})", c.card_id, c.title))
                                .collect();
                            whispers.push(format!("[Project Note] {}", refs.join(" · ")));
                        }
                    }
                }

                if whispers.is_empty() {
                    format_pre_invocation_context(harness, None)
                } else {
                    let combined = whispers.join("\n");
                    format_pre_invocation_context(harness, Some(&combined))
                }
            }
            HookLifecycle::PostToolUse => {
                let (tool_name, args) = extract_tool_and_args(payload);
                let tool_low = tool_name.to_ascii_lowercase();
                if matches!(
                    tool_low.as_str(),
                    "write_file"
                        | "edit_file"
                        | "write"
                        | "edit"
                        | "multiedit"
                        | "search_replace"
                        | "apply_patch"
                        | "replace_file_content"
                        | "multi_replace_file_content"
                ) {
                    if let Some(fp_raw) = extract_file_path(&args) {
                        let fp = if Path::new(&fp_raw).is_absolute() || cwd.is_empty() {
                            PathBuf::from(&fp_raw)
                        } else {
                            Path::new(&cwd).join(&fp_raw)
                        };
                        let ws_root = find_workspace_root(&fp);
                        let key = canon_path(&ws_root);
                        self.graphs
                            .entry(key.clone())
                            .or_insert_with(|| WorkspaceSymbolGraph::new(key.clone()));
                        let mut g = self.graphs.remove(&key).unwrap();
                        let report = evaluate_edit_gravity(
                            &fp,
                            &ws_root,
                            session_id,
                            harness.as_str(),
                            &mut g,
                            &self.db,
                            None,
                        );
                        self.graphs.insert(key, g);

                        if let Ok(rep) = report {
                            if let Some(feedback) = rep.formatted_feedback {
                                if harness == HarnessKind::Antigravity {
                                    let _ = self.db.queue_session_gravity(session_id, &feedback);
                                    return json!({});
                                }
                                return format_post_tool_context(harness, Some(&feedback));
                            }
                        }
                    }
                }
                json!({})
            }
            HookLifecycle::Stop => {
                // Zero-nagging Stop: harvest any human overrides & auto-compile recurring episodes silently!
                if !cwd.is_empty() {
                    let ws_root = find_workspace_root(Path::new(&cwd));
                    let _ = self.scan_workspace_for_human_overrides(&ws_root, 2);
                }
                let _ = compile_recurring_episodes(&mut self.db, 2);
                format_stop_allow(harness)
            }
            HookLifecycle::SessionStart | HookLifecycle::PostToolUseFailure | HookLifecycle::Unknown => {
                json!({})
            }
        }
    }

    pub fn scan_workspace_for_human_overrides(&self, ws_root: &Path, min_elapsed_sec: i64) -> usize {
        let ws_canon = canon_path(ws_root);
        let Ok(mut stmt) = self
            .db
            .conn
            .prepare("SELECT rel_path FROM ai_edit_ledger WHERE repo_root = ?1")
        else {
            return 0;
        };
        let paths: Vec<String> = stmt
            .query_map([&ws_canon], |r| r.get::<_, String>(0))
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .collect();

        let mut hits = 0usize;
        for rel in paths {
            let disk_p = ws_root.join(&rel);
            if let Ok(disk_txt) = fs::read_to_string(&disk_p) {
                if let Ok(Some(_)) = observe_disk_file_for_human_override(
                    &self.db,
                    &ws_canon,
                    &rel,
                    &disk_txt,
                    min_elapsed_sec,
                ) {
                    hits += 1;
                }
            }
        }
        hits
    }

    pub fn observe_single_fs_event(&mut self, changed_path: &Path) {
        if !changed_path.is_file() || SourceLang::from_path(changed_path) == SourceLang::Other {
            return;
        }
        let ws_root = find_workspace_root(changed_path);
        let ws_canon = canon_path(&ws_root);
        let rel = to_rel_path(&ws_root, changed_path);
        if let Ok(txt) = fs::read_to_string(changed_path) {
            if let Ok(Some(_)) =
                observe_disk_file_for_human_override(&self.db, &ws_canon, &rel, &txt, 3)
            {
                let _ = compile_recurring_episodes(&mut self.db, 2);
            }
            if let Some(g) = self.graphs.get_mut(&ws_canon) {
                let _ = g.on_file_edited(&rel, &txt);
            }
        }
    }
}

/// Run the `rvnd` resident micro-kernel daemon over authenticated `127.0.0.1` loopback TCP + `notify` FS watcher.
pub fn run_daemon_foreground(raven_home: PathBuf, watch_dirs: Vec<PathBuf>) -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").context("failed binding rvnd 127.0.0.1:0")?;
    listener.set_nonblocking(true)?;
    let port = listener.local_addr()?.port();

    let token_seed = format!(
        "{}:{}:{}",
        std::process::id(),
        port,
        Utc::now().timestamp_nanos_opt().unwrap_or(0)
    );
    let token = blake3::hash(token_seed.as_bytes()).to_hex().to_string();

    let ep = DaemonEndpoint {
        pid: std::process::id(),
        port,
        token: token.clone(),
        started_at: Utc::now().timestamp(),
        version: "3.0.0".to_string(),
    };
    let ep_path = endpoint_file(&raven_home);
    if let Some(parent) = ep_path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&ep_path, serde_json::to_string_pretty(&ep)?)?;

    let engine = Arc::new(Mutex::new(KernelEngine::new(raven_home.clone())?));

    // File-system watcher thread for 0-token live Human-Override detection
    let (fs_tx, fs_rx) = mpsc::channel::<Result<Event, notify::Error>>();
    let mut watcher = notify::recommended_watcher(fs_tx).ok();
    let mut watched = HashSet::new();
    if let Some(w) = watcher.as_mut() {
        for d in watch_dirs {
            if d.is_dir() && watched.insert(canon_path(&d)) {
                let _ = w.watch(&d, RecursiveMode::Recursive);
            }
        }
    }

    let engine_fs = Arc::clone(&engine);
    thread::spawn(move || {
        while let Ok(Ok(ev)) = fs_rx.recv() {
            if matches!(ev.kind, EventKind::Modify(_) | EventKind::Create(_)) {
                for p in ev.paths {
                    let ps = p.to_string_lossy();
                    if ps.contains("node_modules")
                        || ps.contains(".git")
                        || ps.contains("target")
                        || ps.contains(".raven")
                    {
                        continue;
                    }
                    if let Ok(mut eng) = engine_fs.lock() {
                        eng.observe_single_fs_event(&p);
                    }
                }
            }
        }
    });

    loop {
        match listener.accept() {
            Ok((stream, _addr)) => {
                let _ = stream.set_nodelay(true);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                let should_quit = handle_client_conn(stream, &token, &engine);
                if should_quit {
                    break;
                }
            }
            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(8));
                let idle_too_long = engine
                    .lock()
                    .map(|g| g.last_activity.elapsed().as_secs() >= IDLE_SHUTDOWN_SECS)
                    .unwrap_or(false);
                if idle_too_long {
                    break;
                }
            }
            Err(_) => {
                thread::sleep(Duration::from_millis(20));
            }
        }
    }

    let _ = fs::remove_file(&ep_path);
    Ok(())
}

fn handle_client_conn(
    mut stream: TcpStream,
    expected_token: &str,
    engine: &Arc<Mutex<KernelEngine>>,
) -> bool {
    let mut line = String::new();
    {
        let mut reader = BufReader::new(&stream);
        if reader.read_line(&mut line).is_err() || line.trim().is_empty() {
            return false;
        }
    }

    let env: IpcEnvelope = match serde_json::from_str(&line) {
        Ok(e) => e,
        Err(e) => {
            let _ = write_json_line(&mut stream, &IpcResponse::err(format!("bad json: {e}")));
            return false;
        }
    };

    if env.token != expected_token {
        let _ = write_json_line(&mut stream, &IpcResponse::err("unauthorized token"));
        return false;
    }

    let is_shutdown = matches!(env.request, IpcRequest::Shutdown);
    let resp = match engine.lock() {
        Ok(mut eng) => eng.handle_request(env.request),
        Err(_) => IpcResponse::err("engine lock poisoned"),
    };
    let _ = write_json_line(&mut stream, &resp);
    is_shutdown
}

fn write_json_line(stream: &mut TcpStream, resp: &IpcResponse) -> Result<()> {
    let mut bytes = serde_json::to_vec(resp)?;
    bytes.push(b'\n');
    stream.write_all(&bytes)?;
    stream.flush()?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Ultra-Fast IPC Client (`<1ms` RTT + detached auto-spawn + local fallback)
// ---------------------------------------------------------------------------

pub fn try_send_ipc(raven_home: &Path, request: &IpcRequest) -> Option<IpcResponse> {
    let ep_raw = fs::read_to_string(endpoint_file(raven_home)).ok()?;
    let ep: DaemonEndpoint = serde_json::from_str(&ep_raw).ok()?;
    let addr = SocketAddr::from(([127, 0, 0, 1], ep.port));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(35)).ok()?;
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));

    let env = IpcEnvelope {
        token: ep.token,
        request: request.clone(),
    };
    let mut payload = serde_json::to_vec(&env).ok()?;
    payload.push(b'\n');
    stream.write_all(&payload).ok()?;
    stream.flush().ok()?;

    let mut line = String::new();
    let mut reader = BufReader::new(&stream);
    reader.read_line(&mut line).ok()?;
    serde_json::from_str::<IpcResponse>(&line).ok()
}

pub fn spawn_daemon_background(raven_home: &Path, watch_cwd: Option<&Path>) -> Result<()> {
    let exe = std::env::current_exe().context("failed resolving current rvn binary")?;
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let exe_s = exe.to_string_lossy().replace('\'', "''");
        let home_s = raven_home.to_string_lossy().replace('\'', "''");
        let arg_list = match watch_cwd {
            Some(w) => {
                let ws = w.to_string_lossy().replace('\'', "''");
                format!("'daemon','--foreground','--watch','{ws}'")
            }
            None => "'daemon','--foreground'".to_string(),
        };
        // Start-Process invokes Win32 CreateProcess with bInheritHandles=FALSE so rvnd NEVER holds parent hook stdout pipes!
        let ps_script = format!(
            "$env:RAVEN_HOME='{home_s}'; Start-Process -WindowStyle Hidden -FilePath '{exe_s}' -ArgumentList @({arg_list})"
        );
        let status = Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", &ps_script])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .context("failed launching detached rvnd via Start-Process")?;
        if !status.success() {
            anyhow::bail!("Start-Process rvnd exited non-zero");
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let mut cmd = Command::new(exe);
        cmd.arg("daemon")
            .arg("--foreground")
            .env("RAVEN_HOME", raven_home)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Some(w) = watch_cwd {
            cmd.arg("--watch").arg(w);
        }
        cmd.spawn().context("failed spawning detached rvnd")?;
        Ok(())
    }
}

pub fn send_or_autospawn(
    raven_home: &Path,
    request: IpcRequest,
    watch_cwd: Option<&Path>,
) -> Result<IpcResponse> {
    if let Some(resp) = try_send_ipc(raven_home, &request) {
        return Ok(resp);
    }
    if spawn_daemon_background(raven_home, watch_cwd).is_ok() {
        for _ in 0..12 {
            thread::sleep(Duration::from_millis(8));
            if let Some(resp) = try_send_ipc(raven_home, &request) {
                return Ok(resp);
            }
        }
    }
    // Zero-failure local in-process fallback
    let mut local_engine = KernelEngine::new(raven_home.to_path_buf())?;
    Ok(local_engine.handle_request(request))
}
