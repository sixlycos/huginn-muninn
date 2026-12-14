#![forbid(unsafe_code)]

use std::env;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use chrono::Utc;
use muninn_polyglot::causal::{CausalSliceReport, CausalWorkspaceGraph};
use muninn_recorder::cochange::{load_or_update_cochange, CochangeCache};
use muninn_recorder::git_store::{discover_git_repo, read_head_and_branch, GitRepoPaths};
use muninn_rules::contract::{
    evaluate_contracts, redact_secrets, slice_context_for_files, ContractFinding,
    PrivateImmunityStore, SharedContractManifest,
};
use serde::{Deserialize, Serialize};

pub const DEFAULT_KERNEL_IDLE_MS: u64 = 600_000; // 10 minutes -> auto-exits to 0 MB resident RAM

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KernelEndpoint {
    pub pid: u32,
    pub port: u16,
    pub token: String,
    pub version: String,
    pub ws_root_canon: String,
    pub started_ms: i64,
    pub idle_timeout_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum KernelOp {
    Ping,
    Stop,
    Slice {
        target: Option<String>,
        dirty_files: Vec<String>,
        budget: usize,
    },
    ContractCheck {
        dirty_files: Vec<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct KernelRequest {
    token: String,
    #[serde(flatten)]
    op: KernelOp,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KernelStatusInfo {
    pub active: bool,
    pub pid: Option<u32>,
    pub port: Option<u16>,
    pub indexed_files: usize,
    pub indexed_symbols: usize,
    pub uptime_ms: u64,
    pub idle_timeout_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum KernelResponse {
    Pong(KernelStatusInfo),
    Stopped,
    Slice(Box<CausalSliceReport>),
    Contracts { findings: Vec<ContractFinding> },
    Error { message: String },
}

pub fn kernel_state_path(git_dir: &Path) -> PathBuf {
    git_dir.join("muninn").join("kernel.json")
}

fn kernel_lock_path(git_dir: &Path) -> PathBuf {
    git_dir.join("muninn").join("kernel.lock")
}

struct KernelLockGuard(PathBuf);

impl Drop for KernelLockGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn acquire_kernel_lock(git_dir: &Path, wait_ms: u64) -> Option<KernelLockGuard> {
    let lock_path = kernel_lock_path(git_dir);
    if let Some(parent) = lock_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let start = Instant::now();
    loop {
        if fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock_path)
            .is_ok()
        {
            return Some(KernelLockGuard(lock_path));
        }
        // Reclaim stale lock older than 5 seconds
        if let Ok(meta) = fs::metadata(&lock_path) {
            if let Ok(modified) = meta.modified() {
                if modified.elapsed().is_ok_and(|d| d > Duration::from_secs(5)) {
                    let _ = fs::remove_file(&lock_path);
                    continue;
                }
            }
        }
        if start.elapsed() >= Duration::from_millis(wait_ms) {
            return None;
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn canon_ws_string(ws_root: &Path) -> String {
    fs::canonicalize(ws_root)
        .unwrap_or_else(|_| ws_root.to_path_buf())
        .to_string_lossy()
        .replace('\\', "/")
}

fn read_endpoint_for_ws(git_dir: &Path, expected_ws_canon: &str) -> Option<KernelEndpoint> {
    let bytes = fs::read(kernel_state_path(git_dir)).ok()?;
    let ep: KernelEndpoint = serde_json::from_slice(&bytes).ok()?;
    (ep.ws_root_canon == expected_ws_canon).then_some(ep)
}

fn write_endpoint_private(git_dir: &Path, ep: &KernelEndpoint) -> Result<()> {
    let path = kernel_state_path(git_dir);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    let bytes = serde_json::to_vec_pretty(ep)?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(&bytes)?;
    }
    #[cfg(not(unix))]
    {
        fs::write(&tmp, &bytes)?;
    }

    if fs::rename(&tmp, &path).is_err() {
        let _ = fs::remove_file(&path);
        fs::rename(&tmp, &path)?;
    }
    Ok(())
}

fn remove_endpoint_if_token_matches(git_dir: &Path, token: &str) {
    let _guard = acquire_kernel_lock(git_dir, 200);
    if let Ok(bytes) = fs::read(kernel_state_path(git_dir)) {
        if let Ok(ep) = serde_json::from_slice::<KernelEndpoint>(&bytes) {
            if ep.token == token {
                let _ = fs::remove_file(kernel_state_path(git_dir));
            }
        }
    }
}

fn generate_ephemeral_token(ws_root: &Path) -> String {
    let mut hasher = blake3::Hasher::new();
    // Mix 32 bytes from OS CSPRNG (`/dev/urandom` on Unix)
    if let Ok(mut urandom) = fs::File::open("/dev/urandom") {
        let mut entropy = [0u8; 32];
        if urandom.read_exact(&mut entropy).is_ok() {
            hasher.update(&entropy);
        }
    }
    hasher.update(&std::process::id().to_le_bytes());
    hasher.update(&Utc::now().timestamp_nanos_opt().unwrap_or(0).to_le_bytes());
    hasher.update(ws_root.to_string_lossy().as_bytes());
    if let Ok(tmp) = tempfile::NamedTempFile::new() {
        hasher.update(tmp.path().to_string_lossy().as_bytes());
    }
    hasher.finalize().to_hex().to_string()
}

fn send_rpc(ep: &KernelEndpoint, op: KernelOp, timeout: Duration) -> Option<KernelResponse> {
    let addr = SocketAddr::from(([127, 0, 0, 1], ep.port));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(60)).ok()?;
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(250)));

    let req = KernelRequest {
        token: ep.token.clone(),
        op,
    };
    let mut line = serde_json::to_vec(&req).ok()?;
    line.push(b'\n');
    stream.write_all(&line).ok()?;
    stream.flush().ok()?;

    let mut reader = BufReader::new(stream);
    let mut resp_line = String::new();
    reader.read_line(&mut resp_line).ok()?;
    if resp_line.trim().is_empty() {
        return None;
    }
    serde_json::from_str(resp_line.trim()).ok()
}

pub fn configured_idle_ms() -> u64 {
    env::var("MUNINN_KERNEL_IDLE_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|&ms| ms >= 50)
        .unwrap_or(DEFAULT_KERNEL_IDLE_MS)
}

pub fn kernel_enabled() -> bool {
    !env::var("MUNINN_KERNEL")
        .ok()
        .is_some_and(|v| matches!(v.as_str(), "0" | "off" | "false"))
}

pub fn query_or_spawn_kernel(
    ws_root: &Path,
    repo: &GitRepoPaths,
    op: KernelOp,
) -> Option<KernelResponse> {
    if !kernel_enabled() {
        return None;
    }
    let expected_ws = canon_ws_string(ws_root);
    if let Some(ep) = read_endpoint_for_ws(&repo.git_dir, &expected_ws) {
        if ep.version == env!("CARGO_PKG_VERSION") {
            if let Some(resp) = send_rpc(&ep, op.clone(), Duration::from_millis(2500)) {
                return Some(resp);
            }
        }
    }

    // Serialize cold-start spawning with `kernel.lock` so concurrent batches never spawn duplicate kernels!
    let _lock = acquire_kernel_lock(&repo.git_dir, 400)?;
    if let Some(ep) = read_endpoint_for_ws(&repo.git_dir, &expected_ws) {
        if ep.version == env!("CARGO_PKG_VERSION") {
            if let Some(resp) = send_rpc(&ep, op.clone(), Duration::from_millis(2500)) {
                return Some(resp);
            }
        }
    }
    // Refuse hijacking another workspace's `kernel.json` if `.git` redirected elsewhere!
    if let Ok(existing_bytes) = fs::read(kernel_state_path(&repo.git_dir)) {
        if let Ok(existing_ep) = serde_json::from_slice::<KernelEndpoint>(&existing_bytes) {
            if existing_ep.ws_root_canon != expected_ws {
                return None;
            }
        }
    }

    // Spawn detached on-demand micro-kernel with closed stdio so parent pipes NEVER hang!
    let exe = env::current_exe().ok()?;
    let idle_ms = configured_idle_ms();
    let mut cmd = Command::new(exe);
    cmd.args([
        "kernel",
        "--serve",
        "--ws-root",
        &ws_root.to_string_lossy(),
        "--git-dir",
        &repo.git_dir.to_string_lossy(),
        "--idle-ms",
        &idle_ms.to_string(),
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null());

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    cmd.spawn().ok()?;

    let wait_start = Instant::now();
    while wait_start.elapsed() < Duration::from_millis(400) {
        if let Some(ep) = read_endpoint_for_ws(&repo.git_dir, &expected_ws) {
            if ep.version == env!("CARGO_PKG_VERSION") {
                if let Some(resp) = send_rpc(&ep, op.clone(), Duration::from_millis(2500)) {
                    return Some(resp);
                }
            }
        }
        thread::sleep(Duration::from_millis(10));
    }
    None
}

pub fn inspect_kernel_status(ws_root: &Path, repo: Option<&GitRepoPaths>) -> KernelStatusInfo {
    let expected_ws = canon_ws_string(ws_root);
    if let Some(r) = repo {
        if let Some(ep) = read_endpoint_for_ws(&r.git_dir, &expected_ws) {
            if let Some(KernelResponse::Pong(info)) =
                send_rpc(&ep, KernelOp::Ping, Duration::from_millis(1500))
            {
                return info;
            }
            // Only remove `kernel.json` if the TCP listening port actively refused connection (dead process),
            // never on a transient busy read timeout!
            let addr = SocketAddr::from(([127, 0, 0, 1], ep.port));
            if let Err(err) = TcpStream::connect_timeout(&addr, Duration::from_millis(60)) {
                if err.kind() == io::ErrorKind::ConnectionRefused {
                    remove_endpoint_if_token_matches(&r.git_dir, &ep.token);
                }
            }
        }
    }
    KernelStatusInfo {
        active: false,
        pid: None,
        port: None,
        indexed_files: 0,
        indexed_symbols: 0,
        uptime_ms: 0,
        idle_timeout_ms: configured_idle_ms(),
    }
}

pub fn stop_kernel(ws_root: &Path, repo: Option<&GitRepoPaths>) -> bool {
    let Some(r) = repo else {
        return false;
    };
    let expected_ws = canon_ws_string(ws_root);
    let Some(ep) = read_endpoint_for_ws(&r.git_dir, &expected_ws) else {
        return false;
    };
    let stopped = matches!(
        send_rpc(&ep, KernelOp::Stop, Duration::from_millis(500)),
        Some(KernelResponse::Stopped)
    );
    remove_endpoint_if_token_matches(&r.git_dir, &ep.token);
    stopped
}

pub fn compute_slice_in_memory(
    ws_root: &Path,
    repo: Option<&GitRepoPaths>,
    graph: &mut CausalWorkspaceGraph,
    cochange: Option<&CochangeCache>,
    target: Option<&str>,
    dirty_files: &[String],
    budget: usize,
) -> CausalSliceReport {
    if graph.refresh_incremental(ws_root) > 0 {
        if let Some(r) = repo {
            graph.save_cache(&r.git_dir);
        }
    }
    let shared = SharedContractManifest::load(ws_root).unwrap_or_default();
    let mut private = repo
        .map(|r| PrivateImmunityStore::load(&r.git_dir))
        .unwrap_or_default();
    let cur_head = repo.and_then(|r| read_head_and_branch(r).0);
    if private.reconcile_with_graph(graph, ws_root, cur_head.as_deref()) {
        if let Some(r) = repo {
            let _ = private.save(&r.git_dir);
        }
    }

    // Preliminary slice pass to identify focal files, then attach exact twins & antibodies!
    let prelim = graph.build_slice(ws_root, target, dirty_files, budget, &[], &[]);
    let focal_files: Vec<String> = prelim.focal.iter().map(|f| f.file.clone()).collect();

    let mut co_notes = Vec::new();
    if let Some(cc) = cochange {
        for ff in &focal_files {
            if let Some(partners) = cc.partners.get(ff) {
                for p in partners.iter().take(3) {
                    let count = cc.together(ff, p);
                    co_notes.push((p.clone(), format!("co-changed in {count} recent commits")));
                }
            }
        }
    }
    let (twins, antibodies) = slice_context_for_files(&focal_files, &co_notes, &shared, &private);
    let mut rep = if twins.is_empty() && antibodies.is_empty() {
        prelim
    } else {
        graph.build_slice(ws_root, target, dirty_files, budget, &twins, &antibodies)
    };
    for f in &mut rep.focal {
        if f.kind == "file" {
            f.code = redact_secrets(&f.code);
        }
    }
    rep
}

pub fn serve_forever_until_idle(ws_root: &Path, git_dir: &Path, idle_ms: u64) -> Result<()> {
    let listener =
        TcpListener::bind("127.0.0.1:0").context("failed binding ephemeral loopback port")?;
    let port = listener.local_addr()?.port();
    let token = generate_ephemeral_token(ws_root);
    let started_ms = Utc::now().timestamp_millis();

    let mut graph = CausalWorkspaceGraph::load_or_refresh(ws_root, Some(git_dir));
    let repo = discover_git_repo(ws_root);
    let mut cochange = repo.as_ref().map(load_or_update_cochange);

    let endpoint = KernelEndpoint {
        pid: std::process::id(),
        port,
        token: token.clone(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        ws_root_canon: canon_ws_string(ws_root),
        started_ms,
        idle_timeout_ms: idle_ms,
    };
    write_endpoint_private(git_dir, &endpoint)?;

    let shutdown = Arc::new(AtomicBool::new(false));
    let last_active_ms = Arc::new(AtomicI64::new(Utc::now().timestamp_millis()));

    let wd_shutdown = Arc::clone(&shutdown);
    let wd_last = Arc::clone(&last_active_ms);
    let tick = (idle_ms / 4).clamp(25, 1000);
    thread::spawn(move || {
        while !wd_shutdown.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(tick));
            let elapsed = Utc::now()
                .timestamp_millis()
                .saturating_sub(wd_last.load(Ordering::Relaxed));
            if elapsed >= idle_ms as i64 {
                wd_shutdown.store(true, Ordering::SeqCst);
                let _ = TcpStream::connect_timeout(
                    &SocketAddr::from(([127, 0, 0, 1], port)),
                    Duration::from_millis(50),
                );
                break;
            }
        }
    });

    for incoming in listener.incoming() {
        if shutdown.load(Ordering::SeqCst) {
            break;
        }
        let Ok(mut stream) = incoming else {
            continue;
        };
        if shutdown.load(Ordering::SeqCst) {
            break;
        }
        let _ = stream.set_nodelay(true);
        let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
        let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));

        let mut line = String::new();
        {
            // Pre-auth memory DoS cap: bound incoming JSON request line to 64 KiB!
            let mut reader = BufReader::new((&stream).take(64 * 1024));
            if reader.read_line(&mut line).is_err() || line.trim().is_empty() {
                continue;
            }
        }

        let Ok(req) = serde_json::from_str::<KernelRequest>(line.trim()) else {
            continue;
        };
        if req.token != token {
            let resp = KernelResponse::Error {
                message: "unauthorized kernel token".to_string(),
            };
            if let Ok(mut out) = serde_json::to_vec(&resp) {
                out.push(b'\n');
                let _ = stream.write_all(&out);
            }
            continue;
        }

        last_active_ms.store(Utc::now().timestamp_millis(), Ordering::Relaxed);

        let mut should_stop = false;
        let response = match req.op {
            KernelOp::Ping => {
                if graph.refresh_incremental(ws_root) > 0 {
                    graph.save_cache(git_dir);
                }
                let uptime_ms = Utc::now().timestamp_millis().saturating_sub(started_ms) as u64;
                KernelResponse::Pong(KernelStatusInfo {
                    active: true,
                    pid: Some(std::process::id()),
                    port: Some(port),
                    indexed_files: graph.files.len(),
                    indexed_symbols: graph.symbol_count(),
                    uptime_ms,
                    idle_timeout_ms: idle_ms,
                })
            }
            KernelOp::Stop => {
                should_stop = true;
                KernelResponse::Stopped
            }
            KernelOp::Slice {
                target,
                dirty_files,
                budget,
            } => {
                if let Some(r) = repo.as_ref() {
                    cochange = Some(load_or_update_cochange(r));
                }
                let rep = compute_slice_in_memory(
                    ws_root,
                    repo.as_ref(),
                    &mut graph,
                    cochange.as_ref(),
                    target.as_deref(),
                    &dirty_files,
                    budget,
                );
                KernelResponse::Slice(Box::new(rep))
            }
            KernelOp::ContractCheck { dirty_files } => {
                if graph.refresh_incremental(ws_root) > 0 {
                    graph.save_cache(git_dir);
                }
                let shared = SharedContractManifest::load(ws_root).unwrap_or_default();
                let private = repo
                    .as_ref()
                    .map(|r| PrivateImmunityStore::load(&r.git_dir))
                    .unwrap_or_default();
                let findings = evaluate_contracts(ws_root, &shared, &private, &dirty_files);
                KernelResponse::Contracts { findings }
            }
        };

        if let Ok(mut bytes) = serde_json::to_vec(&response) {
            bytes.push(b'\n');
            let _ = stream.write_all(&bytes);
            let _ = stream.flush();
        }

        if should_stop {
            shutdown.store(true, Ordering::SeqCst);
            break;
        }
    }

    remove_endpoint_if_token_matches(git_dir, &token);
    Ok(())
}
