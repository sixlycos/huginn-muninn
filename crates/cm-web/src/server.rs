#![forbid(unsafe_code)]

use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use regex::Regex;
use serde::Serialize;
use serde_json::{json, Value};

#[derive(Debug, Clone, Serialize)]
pub struct HttpProbeReport {
    pub url: String,
    pub ok: bool,
    pub status: u16,
    pub duration_ms: u64,
    pub seo: Option<SeoAudit>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SeoAudit {
    pub title: Option<String>,
    pub meta_description: Option<String>,
    pub canonical: Option<String>,
    pub h1_count: usize,
    pub has_json_ld: bool,
}

pub fn kill_process_tree(pid: u32) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = Command::new("taskkill")
            .args(["/F", "/T", "/PID", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .status();
    }
    #[cfg(not(windows))]
    {
        let _ = Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

pub fn is_port_open(port: u16) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&addr, Duration::from_millis(120)).is_ok()
}

pub fn probe_http(url: &str, with_seo: bool) -> HttpProbeReport {
    let t0 = Instant::now();
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(6))
        .build();

    let (status, body, err_msg) = match agent.get(url).set("User-Agent", "cm-http/3.1").call() {
        Ok(resp) => {
            let st = resp.status();
            let txt = resp.into_string().unwrap_or_default();
            (st, txt, None)
        }
        Err(ureq::Error::Status(st, resp)) => {
            let txt = resp.into_string().unwrap_or_default();
            (st, txt, None)
        }
        Err(e) => (0, String::new(), Some(e.to_string())),
    };

    let seo = with_seo.then(|| extract_seo(&body));
    HttpProbeReport {
        url: url.to_string(),
        ok: (200..400).contains(&status),
        status,
        duration_ms: t0.elapsed().as_millis() as u64,
        seo,
        error: err_msg,
    }
}

fn extract_seo(html: &str) -> SeoAudit {
    let title_re = Regex::new(r"(?is)<title[^>]*>(.*?)</title>").unwrap();
    let desc_re =
        Regex::new(r#"(?is)<meta[^>]+name=["']description["'][^>]+content=["']([^"']*)["']"#)
            .unwrap();
    let canon_re =
        Regex::new(r#"(?is)<link[^>]+rel=["']canonical["'][^>]+href=["']([^"']*)["']"#).unwrap();
    let h1_re = Regex::new(r"(?is)<h1\b").unwrap();
    let ld_re = Regex::new(r#"(?is)<script[^>]+type=["']application/ld\+json["']"#).unwrap();

    SeoAudit {
        title: title_re
            .captures(html)
            .and_then(|c| c.get(1))
            .map(|m| m.as_str().trim().to_string()),
        meta_description: desc_re
            .captures(html)
            .and_then(|c| c.get(1))
            .map(|m| m.as_str().trim().to_string()),
        canonical: canon_re
            .captures(html)
            .and_then(|c| c.get(1))
            .map(|m| m.as_str().trim().to_string()),
        h1_count: h1_re.find_iter(html).count(),
        has_json_ld: ld_re.is_match(html),
    }
}

/// Poll a local dev server with fast-fail on 2x `4xx` or 3x `5xx` instead of hanging 90s!
pub fn wait_server_ready_fast_fail(
    port: u16,
    route: &str,
    mut child: Option<&mut Child>,
    timeout_secs: u64,
) -> Value {
    let t0 = Instant::now();
    let deadline = Duration::from_secs(timeout_secs);
    let clean_route = if route.starts_with('/') {
        route.to_string()
    } else {
        format!("/{route}")
    };
    let url = format!("http://127.0.0.1:{port}{clean_route}");
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_millis(2500))
        .build();

    let mut consec_4xx = 0usize;
    let mut consec_5xx = 0usize;
    let mut last_status = 0u16;

    while t0.elapsed() < deadline {
        if let Some(c) = child.as_deref_mut() {
            if let Ok(Some(exit_st)) = c.try_wait() {
                return json!({
                    "ok": false,
                    "error_code": "SERVER_EXITED_EARLY",
                    "exit_code": exit_st.code(),
                    "ms": t0.elapsed().as_millis() as u64,
                });
            }
        }

        if !is_port_open(port) {
            thread::sleep(Duration::from_millis(200));
            continue;
        }

        let st_opt = match agent.get(&url).call() {
            Ok(r) => Some(r.status()),
            Err(ureq::Error::Status(st, _)) => Some(st),
            Err(_) => None,
        };

        if let Some(st) = st_opt {
            last_status = st;
            if (200..400).contains(&st) {
                return json!({
                    "ok": true,
                    "url": url,
                    "status": st,
                    "ms": t0.elapsed().as_millis() as u64,
                });
            }
            if (400..500).contains(&st) {
                consec_4xx += 1;
                consec_5xx = 0;
                if consec_4xx >= 2 {
                    return json!({
                        "ok": false,
                        "error_code": if st == 404 { "READY_ROUTE_404" } else { "READY_ROUTE_4XX" },
                        "url": url,
                        "status": st,
                        "ms": t0.elapsed().as_millis() as u64,
                    });
                }
            } else if st >= 500 {
                consec_5xx += 1;
                consec_4xx = 0;
                if consec_5xx >= 3 {
                    return json!({
                        "ok": false,
                        "error_code": "COMPILE_OR_RUNTIME_ERROR",
                        "url": url,
                        "status": st,
                        "ms": t0.elapsed().as_millis() as u64,
                    });
                }
            }
        }
        thread::sleep(Duration::from_millis(300));
    }

    json!({
        "ok": false,
        "error_code": "READY_TIMEOUT",
        "url": url,
        "last_status": last_status,
        "ms": t0.elapsed().as_millis() as u64,
    })
}

pub fn spawn_dev_command(cwd: &Path, cmd_line: &str) -> Result<Child> {
    if cmd_line.trim().is_empty() {
        bail!("No dev command provided or auto-sensed for workspace");
    }
    #[cfg(windows)]
    let child = Command::new("cmd")
        .args(["/C", cmd_line])
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    #[cfg(not(windows))]
    let child = Command::new("sh")
        .args(["-c", cmd_line])
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(child)
}
