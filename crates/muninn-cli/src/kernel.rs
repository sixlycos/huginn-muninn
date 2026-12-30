#![forbid(unsafe_code)]

use std::env;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use chrono::Utc;
use muninn_polyglot::causal::{CausalSliceReport, CausalWorkspaceGraph, CAUSAL_RULES_VERSION};
use muninn_recorder::cochange::{load_or_update_cochange, naming_mapped_partners, CochangeCache};
use muninn_recorder::git_store::{discover_git_repo, read_head_and_branch, GitRepoPaths};
use muninn_rules::contract::{
    evaluate_contracts, redact_secrets, slice_context_for_files, ContractFinding,
    PrivateImmunityStore, SharedContractManifest,
};
use serde::{Deserialize, Serialize};

pub const DEFAULT_KERNEL_IDLE_MS: u64 = 600_000; // 10 minutes -> auto-exits to 0 MB resident RAM
static KERNEL_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KernelEndpoint {
    pub pid: u32,
    pub port: u16,
    pub token: String,
    pub version: String,
    #[serde(default)]
    pub causal_rules_version: String,
    pub ws_root_canon: String,
    pub started_ms: i64,
    pub idle_timeout_ms: u64,
}

impl KernelEndpoint {
    fn matches_current_binary(&self) -> bool {
        self.version == env!("CARGO_PKG_VERSION")
            && self.causal_rules_version == CAUSAL_RULES_VERSION
    }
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

fn state_lock_path(git_dir: &Path) -> PathBuf {
    git_dir.join("muninn").join("state.lock")
}

pub struct KernelLockGuard(#[allow(dead_code)] File);

fn acquire_file_lock(lock_path: PathBuf) -> Option<KernelLockGuard> {
    if let Some(parent) = lock_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path)
        .ok()?;
    file.lock().ok()?;
    Some(KernelLockGuard(file))
}

fn acquire_kernel_lock(git_dir: &Path) -> Option<KernelLockGuard> {
    acquire_file_lock(kernel_lock_path(git_dir))
}

pub fn acquire_state_lock(git_dir: &Path, _wait_ms: u64) -> Option<KernelLockGuard> {
    acquire_file_lock(state_lock_path(git_dir))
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
    let seq = KERNEL_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("tmp.{}.{seq}", std::process::id()));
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

    if let Err(err) = fs::rename(&tmp, &path) {
        let _ = fs::remove_file(&tmp);
        return Err(err.into());
    }
    Ok(())
}

fn remove_endpoint_if_token_matches(git_dir: &Path, token: &str) {
    let _guard = acquire_kernel_lock(git_dir);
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
    if let Ok(mut urandom) = File::open("/dev/urandom") {
        let mut entropy = [0u8; 32];
        if urandom.read_exact(&mut entropy).is_ok() {
            hasher.update(&entropy);
        }
    }
    hasher.update(&std::process::id().to_le_bytes());
    hasher.update(&Utc::now().timestamp_nanos_opt().unwrap_or(0).to_le_bytes());
    hasher.update(&KERNEL_SEQ.fetch_add(1, Ordering::Relaxed).to_le_bytes());
    hasher.update(ws_root.to_string_lossy().as_bytes());
    hasher.finalize().to_hex().to_string()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RpcError {
    Unreachable,
    IoOrProtocol,
}

fn send_rpc(
    ep: &KernelEndpoint,
    op: KernelOp,
    timeout: Duration,
) -> std::result::Result<KernelResponse, RpcError> {
    let addr = SocketAddr::from(([127, 0, 0, 1], ep.port));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(60)).map_err(|e| {
        if matches!(
            e.kind(),
            io::ErrorKind::ConnectionRefused
                | io::ErrorKind::AddrNotAvailable
                | io::ErrorKind::InvalidInput
        ) {
            RpcError::Unreachable
        } else {
            RpcError::IoOrProtocol
        }
    })?;
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(250)));

    let req = KernelRequest {
        token: ep.token.clone(),
        op,
    };
    let mut line = serde_json::to_vec(&req).map_err(|_| RpcError::IoOrProtocol)?;
    line.push(b'\n');
    stream
        .write_all(&line)
        .map_err(|_| RpcError::IoOrProtocol)?;
    stream.flush().map_err(|_| RpcError::IoOrProtocol)?;

    let mut reader = BufReader::new(stream);
    let mut resp_line = String::new();
    reader
        .read_line(&mut resp_line)
        .map_err(|_| RpcError::IoOrProtocol)?;
    if resp_line.trim().is_empty() {
        return Err(RpcError::IoOrProtocol);
    }
    serde_json::from_str(resp_line.trim()).map_err(|_| RpcError::IoOrProtocol)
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

fn bound_op_payload(op: KernelOp) -> KernelOp {
    match op {
        KernelOp::Slice {
            target,
            mut dirty_files,
            budget,
        } => {
            if dirty_files.len() > 512 {
                dirty_files.truncate(512);
            }
            KernelOp::Slice {
                target,
                dirty_files,
                budget,
            }
        }
        KernelOp::ContractCheck { mut dirty_files } => {
            if dirty_files.len() > 512 {
                dirty_files.truncate(512);
            }
            KernelOp::ContractCheck { dirty_files }
        }
        other => other,
    }
}

pub fn query_or_spawn_kernel(
    ws_root: &Path,
    repo: &GitRepoPaths,
    op: KernelOp,
) -> Option<KernelResponse> {
    if !kernel_enabled() {
        return None;
    }
    let op = bound_op_payload(op);
    let expected_ws = canon_ws_string(ws_root);
    if let Some(ep) = read_endpoint_for_ws(&repo.git_dir, &expected_ws) {
        if ep.matches_current_binary() {
            match send_rpc(&ep, op.clone(), Duration::from_millis(6_000)) {
                Ok(resp) => return Some(resp),
                Err(RpcError::Unreachable) => {}
                // TCP port is open (busy serving another request): do NOT spawn a duplicate kernel!
                Err(RpcError::IoOrProtocol) => return None,
            }
        }
    }

    // Serialize cold-start spawning with `kernel.lock` so concurrent batches never spawn duplicate kernels!
    let _lock = acquire_kernel_lock(&repo.git_dir)?;
    if let Some(ep) = read_endpoint_for_ws(&repo.git_dir, &expected_ws) {
        if ep.matches_current_binary() {
            match send_rpc(&ep, op.clone(), Duration::from_millis(6_000)) {
                Ok(resp) => return Some(resp),
                Err(RpcError::Unreachable) => {}
                Err(RpcError::IoOrProtocol) => return None,
            }
        } else {
            match send_rpc(&ep, KernelOp::Stop, Duration::from_millis(500)) {
                Ok(KernelResponse::Stopped) | Err(RpcError::Unreachable) => {}
                Ok(_) | Err(RpcError::IoOrProtocol) => return None,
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

    // The server discovers the per-worktree Git directory from its cwd and
    // reads the same idle setting from the inherited environment.
    crate::runner::BackgroundTask::Kernel.spawn(ws_root).ok()?;

    // Because `serve_forever_until_idle` binds `TcpListener` and writes `kernel.json` immediately
    // BEFORE indexing, the endpoint appears in <20ms and the client waits cleanly on the single cold build!
    let wait_start = Instant::now();
    while wait_start.elapsed() < Duration::from_millis(800) {
        if let Some(ep) = read_endpoint_for_ws(&repo.git_dir, &expected_ws) {
            if ep.matches_current_binary() {
                return send_rpc(&ep, op, Duration::from_millis(15_000)).ok();
            }
        }
        thread::sleep(Duration::from_millis(10));
    }
    None
}

pub fn inspect_kernel_status(ws_root: &Path, repo: Option<&GitRepoPaths>) -> KernelStatusInfo {
    let expected_ws = canon_ws_string(ws_root);
    if let Some(r) = repo {
        if let Some(ep) = read_endpoint_for_ws(&r.git_dir, &expected_ws)
            .filter(KernelEndpoint::matches_current_binary)
        {
            match send_rpc(&ep, KernelOp::Ping, Duration::from_millis(1500)) {
                Ok(KernelResponse::Pong(info)) => return info,
                // Only remove `kernel.json` if the TCP listening port actively refused connection (dead process),
                // never on a transient busy read timeout!
                Err(RpcError::Unreachable) => {
                    remove_endpoint_if_token_matches(&r.git_dir, &ep.token);
                }
                Ok(_) | Err(RpcError::IoOrProtocol) => {}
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
        Ok(KernelResponse::Stopped)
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
            let _guard = acquire_state_lock(&r.git_dir, 1_500);
            graph.save_cache(&r.git_dir);
        }
    }
    let shared = SharedContractManifest::load(ws_root).unwrap_or_default();
    let private = repo
        .map(|r| {
            let guard = acquire_state_lock(&r.common_git_dir, 1_500);
            let mut state = PrivateImmunityStore::load_shared(&r.common_git_dir, &r.git_dir);
            let cur_head = read_head_and_branch(r).0;
            if state.reconcile_with_graph(graph, ws_root, cur_head.as_deref()) && guard.is_some() {
                let _ = state.save(&r.common_git_dir);
            }
            state
        })
        .unwrap_or_default();

    // Single-pass slice: attach exact twins & antibodies lazily from Layer 1 focal snippets!
    let mut rep = graph.build_slice_with_context(ws_root, target, dirty_files, budget, |focal| {
        let mut focal_set = std::collections::BTreeSet::new();
        for f in focal {
            focal_set.insert(f.file.clone());
        }
        if target.is_none() {
            for df in dirty_files.iter().take(5) {
                let norm = df.replace('\\', "/");
                let clean = norm.strip_prefix("./").unwrap_or(&norm).to_string();
                if !clean.is_empty() {
                    focal_set.insert(clean);
                }
            }
        }
        let focal_files: Vec<String> = focal_set.into_iter().collect();

        let mut co_notes = Vec::new();
        if let Some(r) = repo {
            for ff in &focal_files {
                for np in naming_mapped_partners(r, ff) {
                    if ws_root.join(&np).is_file() {
                        let kind_label = if np.contains("test") || np.contains("spec") {
                            "test partner by naming convention"
                        } else {
                            "source partner by naming convention"
                        };
                        co_notes.push((np, kind_label.to_string()));
                    }
                }
            }
        }
        if let Some(cc) = cochange {
            for ff in &focal_files {
                if let Some(partners) = cc.partners.get(ff) {
                    for p in partners {
                        if ws_root.join(p).is_file() {
                            let count = cc.together(ff, p);
                            co_notes
                                .push((p.clone(), format!("co-changed in {count} recent commits")));
                            if co_notes.len() >= 12 {
                                break;
                            }
                        }
                    }
                }
            }
        }
        slice_context_for_files(&focal_files, &co_notes, &shared, &private)
    });
    for f in &mut rep.focal {
        f.code = redact_secrets(&f.code);
    }
    for bt in &mut rep.boundary_types {
        bt.definition = redact_secrets(&bt.definition);
    }
    for loc in &mut rep.related {
        loc.excerpt = redact_secrets(&loc.excerpt);
        loc.reason = redact_secrets(&loc.reason);
    }
    for cs in &mut rep.call_sites {
        cs.excerpt = redact_secrets(&cs.excerpt);
    }
    rep
}

pub fn serve_forever_until_idle(ws_root: &Path, git_dir: &Path, idle_ms: u64) -> Result<()> {
    let listener =
        TcpListener::bind("127.0.0.1:0").context("failed binding ephemeral loopback port")?;
    let port = listener.local_addr()?.port();
    let token = generate_ephemeral_token(ws_root);
    let started_ms = Utc::now().timestamp_millis();

    // Publish endpoint immediately after `TcpListener::bind` so the OS accept backlog queues
    // the spawning caller without a 400ms timeout or duplicate foreground graph build!
    let endpoint = KernelEndpoint {
        pid: std::process::id(),
        port,
        token: token.clone(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        causal_rules_version: CAUSAL_RULES_VERSION.to_string(),
        ws_root_canon: canon_ws_string(ws_root),
        started_ms,
        idle_timeout_ms: idle_ms,
    };
    write_endpoint_private(git_dir, &endpoint)?;

    let mut graph = CausalWorkspaceGraph::load_or_refresh(ws_root, Some(git_dir));
    let repo = discover_git_repo(ws_root);
    let mut cochange = repo.as_ref().map(load_or_update_cochange);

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
            // Pre-auth memory DoS cap: bound incoming JSON request line to 512 KiB!
            let mut reader = BufReader::new((&stream).take(512 * 1024));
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
                    let _guard = acquire_state_lock(git_dir, 1_500);
                    graph.save_cache(git_dir);
                }
                let (shared, manifest_err) =
                    muninn_rules::contract::load_shared_contracts_checked(ws_root);
                let private = repo
                    .as_ref()
                    .map(|r| PrivateImmunityStore::load_shared(&r.common_git_dir, &r.git_dir))
                    .unwrap_or_default();
                let mut findings = evaluate_contracts(ws_root, &shared, &private, &dirty_files);
                if let Some(merr) = manifest_err {
                    findings.insert(0, merr);
                }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ephemeral_tokens_are_distinct_64_hex_digests_and_locks_release_cleanly() {
        let dir = tempfile::TempDir::new().unwrap();
        let t1 = generate_ephemeral_token(dir.path());
        let t2 = generate_ephemeral_token(dir.path());
        assert_eq!(t1.len(), 64);
        assert_ne!(t1, t2);

        {
            let _g = acquire_state_lock(dir.path(), 500).expect("first lock");
        }
        let _g2 = acquire_state_lock(dir.path(), 500).expect("re-acquired after drop");
    }

    #[test]
    fn send_rpc_distinguishes_unreachable_closed_port_from_open_busy_socket() {
        // Bind then drop a listener to obtain a closed loopback port -> `RpcError::Unreachable`
        let closed_port = {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let dead_ep = KernelEndpoint {
            pid: 1,
            port: closed_port,
            token: "tok".to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            causal_rules_version: CAUSAL_RULES_VERSION.to_string(),
            ws_root_canon: "/tmp".to_string(),
            started_ms: 0,
            idle_timeout_ms: 1000,
        };
        assert_eq!(
            send_rpc(&dead_ep, KernelOp::Ping, Duration::from_millis(50)).err(),
            Some(RpcError::Unreachable)
        );

        // Keep a listener open that accepts and closes without replying -> `RpcError::IoOrProtocol`
        let live = TcpListener::bind("127.0.0.1:0").unwrap();
        let live_port = live.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            if let Ok((stream, _)) = live.accept() {
                drop(stream);
            }
        });
        let busy_ep = KernelEndpoint {
            port: live_port,
            ..dead_ep
        };
        assert_eq!(
            send_rpc(&busy_ep, KernelOp::Ping, Duration::from_millis(200)).err(),
            Some(RpcError::IoOrProtocol)
        );
        handle.join().unwrap();
    }
}
