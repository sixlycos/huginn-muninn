#![forbid(unsafe_code)]

use std::env;
use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use serde::Serialize;
use serde_json::{json, Value};
use tempfile::TempDir;
use tungstenite::{connect, Message};

use crate::server::kill_process_tree;

#[derive(Debug, Clone, Copy)]
pub struct Viewport {
    pub name: &'static str,
    pub width: u32,
    pub height: u32,
    pub mobile: bool,
}

pub const DEFAULT_VIEWPORTS: &[Viewport] = &[
    Viewport {
        name: "mobile",
        width: 390,
        height: 844,
        mobile: true,
    },
    Viewport {
        name: "desktop",
        width: 1440,
        height: 900,
        mobile: false,
    },
];

#[derive(Debug, Clone, Serialize)]
pub struct ViewportResult {
    pub viewport: String,
    pub width: u32,
    pub height: u32,
    pub screenshot_path: String,
    pub horizontal_overflow_px: i64,
    pub console_errors: Vec<String>,
    pub http_errors: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UiCaptureReport {
    pub ok: bool,
    pub url: String,
    pub mode: String, // "before" | "after" | "single"
    pub browser_used: String,
    pub viewports: Vec<ViewportResult>,
    pub comparison_html: Option<String>,
}

pub fn discover_local_chromium() -> Option<PathBuf> {
    if let Ok(custom) = env::var("CM_BROWSER_BIN") {
        let p = PathBuf::from(custom.trim());
        if p.is_file() {
            return Some(p);
        }
    }
    #[cfg(windows)]
    {
        let candidates = [
            r"C:\Program Files\Google\Chrome\Application\chrome.exe",
            r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
            r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
            r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
            r"C:\Program Files\BraveSoftware\Brave-Browser\Application\brave.exe",
        ];
        for c in candidates {
            let p = PathBuf::from(c);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        let candidates = [
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
            "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
            "/Applications/Chromium.app/Contents/MacOS/Chromium",
        ];
        for c in candidates {
            let p = PathBuf::from(c);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    #[cfg(target_os = "linux")]
    {
        for bin in [
            "google-chrome",
            "chromium-browser",
            "chromium",
            "microsoft-edge",
        ] {
            if let Ok(out) = Command::new("which").arg(bin).output() {
                if out.status.success() {
                    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
                    if !s.is_empty() {
                        return Some(PathBuf::from(s));
                    }
                }
            }
        }
    }
    None
}

fn allocate_ephemeral_port() -> Result<u16> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    Ok(listener.local_addr()?.port())
}

fn is_benign_noise(s: &str) -> bool {
    let low = s.to_ascii_lowercase();
    low.contains("favicon.ico")
        || low.contains("apple-touch-icon")
        || low.ends_with(".map")
        || low.contains("[report only]")
}

/// Pure-Rust Dual-Viewport Visual Verifier via direct local Chrome/Edge CDP WebSocket (`0` Python, `0` Playwright!).
pub fn capture_ui_dual_viewport(
    url: &str,
    mode: &str, // "before" | "after" | "single"
    repo_root: &Path,
    allow_http_errors: bool,
) -> Result<UiCaptureReport> {
    let browser_exe = discover_local_chromium().context(
        "No local Chromium/Chrome/Edge browser found. Set CM_BROWSER_BIN to your browser path.",
    )?;
    let port = allocate_ephemeral_port()?;
    let profile_dir = TempDir::new()?;

    let mut cmd = Command::new(&browser_exe);
    cmd.args([
        "--headless=new",
        "--disable-gpu",
        "--no-first-run",
        "--no-default-browser-check",
        "--disable-extensions",
        "--hide-scrollbars",
        &format!("--remote-debugging-port={port}"),
        &format!("--user-data-dir={}", profile_dir.path().display()),
        "about:blank",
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

    let child = cmd
        .spawn()
        .context("failed spawning headless Chrome/Edge")?;
    let pid = child.id();

    let res = drive_cdp_session(
        port,
        url,
        mode,
        repo_root,
        allow_http_errors,
        &browser_exe.to_string_lossy(),
    );

    kill_process_tree(pid);
    res
}

fn wait_for_page_ws_url(port: u16) -> Result<String> {
    let list_url = format!("http://127.0.0.1:{port}/json/list");
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_millis(1200))
        .build();
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(10) {
        if let Ok(resp) = agent.get(&list_url).call() {
            if let Ok(text) = resp.into_string() {
                if let Ok(arr) = serde_json::from_str::<Vec<Value>>(&text) {
                    if let Some(ws) = arr
                        .iter()
                        .filter(|it| it.get("type").and_then(Value::as_str) == Some("page"))
                        .find_map(|it| it.get("webSocketDebuggerUrl").and_then(Value::as_str))
                    {
                        return Ok(ws.to_string());
                    }
                }
            }
        }
        thread::sleep(Duration::from_millis(100));
    }
    bail!("Timed out waiting for headless browser CDP endpoint on port {port}");
}

fn drive_cdp_session(
    port: u16,
    url: &str,
    mode: &str,
    repo_root: &Path,
    allow_http_errors: bool,
    browser_label: &str,
) -> Result<UiCaptureReport> {
    let ws_url = wait_for_page_ws_url(port)?;
    let (mut sock, _) = connect(&ws_url).context("failed connecting CDP WebSocket")?;

    let mut rpc_id = 0u64;
    let mut send_cdp = |sock: &mut tungstenite::WebSocket<_>,
                        method: &str,
                        params: Value,
                        console_errs: &mut Vec<String>,
                        http_errs: &mut Vec<String>|
     -> Result<Value> {
        rpc_id += 1;
        let my_id = rpc_id;
        let req = json!({ "id": my_id, "method": method, "params": params });
        sock.send(Message::Text(req.to_string()))?;
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_secs(15) {
            let msg = sock.read()?;
            if let Message::Text(txt) = msg {
                let v: Value = serde_json::from_str(&txt).unwrap_or_default();
                if v.get("id").and_then(Value::as_u64) == Some(my_id) {
                    return Ok(v.get("result").cloned().unwrap_or_default());
                }
                if let Some(ev_method) = v.get("method").and_then(Value::as_str) {
                    match ev_method {
                        "Runtime.exceptionThrown" => {
                            let desc = v
                                .pointer("/params/exceptionDetails/text")
                                .and_then(Value::as_str)
                                .unwrap_or("uncaught exception");
                            if !is_benign_noise(desc) {
                                console_errs.push(desc.to_string());
                            }
                        }
                        "Log.entryAdded" => {
                            if v.pointer("/params/entry/level").and_then(Value::as_str)
                                == Some("error")
                            {
                                let txt_e = v
                                    .pointer("/params/entry/text")
                                    .and_then(Value::as_str)
                                    .unwrap_or("");
                                if !txt_e.is_empty() && !is_benign_noise(txt_e) {
                                    console_errs.push(txt_e.to_string());
                                }
                            }
                        }
                        "Network.responseReceived" => {
                            let st = v
                                .pointer("/params/response/status")
                                .and_then(Value::as_u64)
                                .unwrap_or(200);
                            let r_url = v
                                .pointer("/params/response/url")
                                .and_then(Value::as_str)
                                .unwrap_or("");
                            if st >= 400 && !allow_http_errors && !is_benign_noise(r_url) {
                                http_errs.push(format!("{st} {r_url}"));
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        bail!("CDP command `{method}` timed out");
    };

    let mut dummy_c = Vec::new();
    let mut dummy_h = Vec::new();
    send_cdp(
        &mut sock,
        "Page.enable",
        json!({}),
        &mut dummy_c,
        &mut dummy_h,
    )?;
    send_cdp(
        &mut sock,
        "Runtime.enable",
        json!({}),
        &mut dummy_c,
        &mut dummy_h,
    )?;
    send_cdp(
        &mut sock,
        "Log.enable",
        json!({}),
        &mut dummy_c,
        &mut dummy_h,
    )?;
    send_cdp(
        &mut sock,
        "Network.enable",
        json!({}),
        &mut dummy_c,
        &mut dummy_h,
    )?;

    let repo_hash = &blake3::hash(repo_root.to_string_lossy().as_bytes()).to_hex()[..10];
    let stage_dir = env::temp_dir().join(format!("cm-ui-stage-{repo_hash}"));
    fs::create_dir_all(&stage_dir)?;

    let out_dir = if mode == "before" {
        stage_dir.clone()
    } else if let Ok(orca_scratch) = env::var("ORCA_CHAT_SCRATCH_DIR") {
        if !orca_scratch.trim().is_empty() {
            PathBuf::from(orca_scratch)
        } else {
            repo_root.join(".cm").join("visuals")
        }
    } else {
        repo_root.join(".cm").join("visuals")
    };
    fs::create_dir_all(&out_dir)?;

    let suffix = if mode == "before" { "before" } else { "after" };
    let mut vp_results = Vec::new();

    for vp in DEFAULT_VIEWPORTS {
        let mut c_errs = Vec::new();
        let mut h_errs = Vec::new();

        send_cdp(
            &mut sock,
            "Emulation.setDeviceMetricsOverride",
            json!({
                "width": vp.width,
                "height": vp.height,
                "deviceScaleFactor": 1,
                "mobile": vp.mobile
            }),
            &mut c_errs,
            &mut h_errs,
        )?;

        send_cdp(
            &mut sock,
            "Page.navigate",
            json!({ "url": url }),
            &mut c_errs,
            &mut h_errs,
        )?;

        // Wait until `document.readyState === 'complete'` (up to 8s)
        let wait_t0 = Instant::now();
        while wait_t0.elapsed() < Duration::from_secs(8) {
            let r = send_cdp(
                &mut sock,
                "Runtime.evaluate",
                json!({
                    "expression": "document.readyState",
                    "returnByValue": true
                }),
                &mut c_errs,
                &mut h_errs,
            )?;
            if r.pointer("/result/value").and_then(Value::as_str) == Some("complete") {
                break;
            }
            thread::sleep(Duration::from_millis(80));
        }
        // Brief paint settle
        thread::sleep(Duration::from_millis(120));

        let ov_res = send_cdp(
            &mut sock,
            "Runtime.evaluate",
            json!({
                "expression": "Math.max(0, document.documentElement.scrollWidth - window.innerWidth)",
                "returnByValue": true
            }),
            &mut c_errs,
            &mut h_errs,
        )?;
        let overflow_px = ov_res
            .pointer("/result/value")
            .and_then(Value::as_i64)
            .unwrap_or(0);

        let shot = send_cdp(
            &mut sock,
            "Page.captureScreenshot",
            json!({ "format": "png" }),
            &mut c_errs,
            &mut h_errs,
        )?;
        let b64_str = shot
            .get("data")
            .and_then(Value::as_str)
            .context("CDP captureScreenshot returned empty data")?;
        let png_bytes = B64.decode(b64_str)?;

        let png_name = format!("cm-{}-{suffix}.png", vp.name);
        let png_path = out_dir.join(&png_name);
        fs::write(&png_path, png_bytes)?;

        // Copy baseline `before` PNG into `out_dir` when running `after` so HTML side-by-side works cleanly!
        if mode == "after" {
            let before_src = stage_dir.join(format!("cm-{}-before.png", vp.name));
            let before_dst = out_dir.join(format!("cm-{}-before.png", vp.name));
            if before_src.is_file() && before_src != before_dst {
                let _ = fs::copy(&before_src, &before_dst);
            }
        }

        vp_results.push(ViewportResult {
            viewport: vp.name.to_string(),
            width: vp.width,
            height: vp.height,
            screenshot_path: png_path.to_string_lossy().replace('\\', "/"),
            horizontal_overflow_px: overflow_px,
            console_errors: c_errs,
            http_errors: h_errs,
        });
    }

    let all_clean = vp_results.iter().all(|v| {
        v.console_errors.is_empty() && v.http_errors.is_empty() && v.horizontal_overflow_px <= 2
    });

    let comparison_html = if mode != "before" {
        let html_path = out_dir.join(format!("cm-ui-diff-{repo_hash}.html"));
        let has_before = out_dir.join("cm-desktop-before.png").is_file();
        let html_content = render_comparison_html(url, has_before, &vp_results);
        fs::write(&html_path, html_content)?;
        Some(html_path.to_string_lossy().replace('\\', "/"))
    } else {
        None
    };

    Ok(UiCaptureReport {
        ok: if mode == "before" { true } else { all_clean },
        url: url.to_string(),
        mode: mode.to_string(),
        browser_used: browser_label.to_string(),
        viewports: vp_results,
        comparison_html,
    })
}

fn render_comparison_html(url: &str, has_before: bool, vps: &[ViewportResult]) -> String {
    let mut sections = String::new();
    for v in vps {
        let after_img = format!("cm-{}-after.png", v.viewport);
        let before_img = format!("cm-{}-before.png", v.viewport);
        if has_before {
            sections.push_str(&format!(
                r#"<div class="card"><h4>{} ({}x{}) · overflow {}px</h4><div class="pair"><div><div class="lbl">Before</div><img src="{before_img}"></div><div><div class="lbl">After</div><img src="{after_img}"></div></div></div>"#,
                v.viewport, v.width, v.height, v.horizontal_overflow_px
            ));
        } else {
            sections.push_str(&format!(
                r#"<div class="card"><h4>{} ({}x{}) · overflow {}px</h4><img src="{after_img}"></div>"#,
                v.viewport, v.width, v.height, v.horizontal_overflow_px
            ));
        }
    }
    format!(
        r#"<!DOCTYPE html><html><head><meta charset="utf-8"><style>
*{{box-sizing:border-box;margin:0;padding:0}}
body{{font-family:var(--font-sans,system-ui,sans-serif);color:var(--foreground,#111);background:transparent;font-size:13px}}
.hdr{{margin-bottom:10px;font-weight:600}}
.stack{{display:flex;flex-direction:column;gap:12px}}
.card{{background:var(--card,#f8fafc);border:1px solid var(--border,#e2e8f0);border-radius:var(--radius,8px);padding:12px}}
h4{{margin-bottom:8px;font-size:13px}}
.pair{{display:grid;grid-template-columns:1fr 1fr;gap:10px}}
.lbl{{font-size:11px;color:var(--muted-foreground,#64748b);margin-bottom:4px}}
img{{width:100%;height:auto;border:1px solid var(--border,#e2e8f0);border-radius:6px;display:block}}
</style></head><body><div class="hdr">cm ui visual check · {url}</div><div class="stack">{sections}</div></body></html>"#
    )
}
