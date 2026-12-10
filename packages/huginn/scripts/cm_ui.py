#!/usr/bin/env python3
"""
Huginn Dual-Viewport Visual Verification & Before/After Comparison Engine (cm_ui.py).
- Staging dir isolation: %TEMP%/cm-ui-baseline-<sha1_10>/
  * --before ALWAYS returns exit 0 (ok=True, verified=False, pre_existing_issues), NEVER writes chat-scratch HTML
  * --after promotes PNGs + pure HTML+CSS comparison page (<512KB, zero <script>, --orca-* tokens) to ORCA_CHAT_SCRATCH_DIR
    ONLY when both 390x844 and 1440x900 viewports have 0 console errors, 0 unexempted HTTP>=400, 0 overflow (>2px)
- Non-collapsing side-by-side layout even when page height changes (shows '尺寸已更新' badge)
- Unified noise filtering (favicon/apple-touch-icon/*.map 404, CSP [Report Only], WebKit allow-presentation)
- Quote/bracket-depth-aware _split_selector_eq (supports `input[type="password"]=val`)
- Supports agent-browser batch --bail (with 1x Vite 504 retry) and Playwright WebKit (--browser webkit)
"""
from __future__ import annotations

import argparse
import hashlib
import html as html_lib
import json
import os
import re
import shutil
import tempfile
import time
import urllib.parse
from pathlib import Path
from typing import Any

import cm_core

VIEWPORTS = [
    {"name": "mobile", "width": 390, "height": 844},
    {"name": "desktop", "width": 1440, "height": 900},
]

BENIGN_404_RE = re.compile(r"(?i)(favicon\.ico|apple-touch-icon|\.map(?:$|\?))")
BENIGN_CONSOLE_RE = re.compile(
    r"(?i)(\[Report Only\]|Content-Security-Policy-Report-Only|allow-presentation|favicon\.ico)"
)


def split_selector_eq(expr: str) -> tuple[str, str]:
    """
    Split `selector=value` on the FIRST top-level `=` outside quotes and [...] / (...) brackets.
    Correctly handles `input[type="password"]=my=secret` -> (`input[type="password"]`, `my=secret`).
    """
    in_sq = False
    in_dq = False
    bracket = 0
    paren = 0
    for i, ch in enumerate(expr):
        if ch == "'" and not in_dq:
            in_sq = not in_sq
        elif ch == '"' and not in_sq:
            in_dq = not in_dq
        elif not in_sq and not in_dq:
            if ch == "[":
                bracket += 1
            elif ch == "]" and bracket > 0:
                bracket -= 1
            elif ch == "(":
                paren += 1
            elif ch == ")" and paren > 0:
                paren -= 1
            elif ch == "=" and bracket == 0 and paren == 0:
                return expr[:i].strip(), expr[i + 1 :]
    raise ValueError(f"Missing top-level '=' in selector expression: {expr}")


def parse_action(raw: str) -> dict[str, Any]:
    """Parse --act expressions: `click:sel`, `fill:sel=val`, `wait:ms`, `press:Enter`."""
    if ":" not in raw:
        raise ValueError(f"Invalid --act syntax (expected kind:payload): {raw}")
    kind, rest = raw.split(":", 1)
    kind = kind.strip().lower()
    if kind == "fill":
        sel, val = split_selector_eq(rest)
        return {"kind": "fill", "selector": sel, "value": val}
    if kind in {"click", "hover", "focus"}:
        return {"kind": kind, "selector": rest.strip()}
    if kind == "wait":
        return {"kind": "wait", "ms": int(rest.strip())}
    if kind == "press":
        return {"kind": "press", "key": rest.strip()}
    raise ValueError(f"Unsupported --act kind: {kind}")


def filter_browser_diagnostics(
    console_errors: list[str],
    http_errors: list[dict[str, Any]],
    allow_http_errors: bool = False,
) -> tuple[list[str], list[dict[str, Any]], list[str]]:
    """
    Strip benign noise across agent-browser & WebKit into consoleNotices.
    Returns (real_console_errors, real_http_errors, console_notices).
    """
    notices: list[str] = []
    real_http: list[dict[str, Any]] = []
    exempted_statuses: set[str] = set()

    for he in http_errors:
        u = str(he.get("url") or "")
        st = str(he.get("status") or "")
        if BENIGN_404_RE.search(u):
            notices.append(f"ignored_asset_{st}: {u}")
            exempted_statuses.add(st)
            continue
        if allow_http_errors:
            notices.append(f"allowed_http_{st}: {u}")
            exempted_statuses.add(st)
            continue
        real_http.append(he)

    real_console: list[str] = []
    for msg in console_errors:
        if BENIGN_CONSOLE_RE.search(msg):
            notices.append(msg)
            continue
        if "Failed to load resource" in msg and (allow_http_errors or any(s in msg for s in exempted_statuses)):
            notices.append(msg)
            continue
        real_console.append(msg)

    return real_console, real_http, notices


def _staging_dir(cwd: str | Path, route_key: str) -> Path:
    h = hashlib.sha1(f"{cm_core.canon_path(cwd)}::{route_key}".encode("utf-8")).hexdigest()[:10]
    d = Path(tempfile.gettempdir()) / f"cm-ui-baseline-{h}"
    d.mkdir(parents=True, exist_ok=True)
    return d


def _png_dimensions(path: Path) -> tuple[int, int]:
    try:
        data = path.read_bytes()
        if len(data) >= 24 and data[:8] == b"\x89PNG\r\n\x1a\n":
            w = int.from_bytes(data[16:20], "big")
            h = int.from_bytes(data[20:24], "big")
            return w, h
    except OSError:
        pass
    return 0, 0


def build_comparison_html(
    route: str,
    target_url: str,
    shots: list[dict[str, Any]],
    notices: list[str],
    out_html: Path,
) -> Path:
    """
    Generate pure HTML+CSS comparison page (<512KB, zero <script>, zero CDN, uses --orca-* theme tokens).
    Preserves side-by-side before/after view even when height changes (labels '尺寸已更新').
    """
    cards_html: list[str] = []
    for s in shots:
        vp = html_lib.escape(f"{s['viewport']} ({s['width']}×{s['height']})")
        after_name = html_lib.escape(Path(s["after_file"]).name)
        before_file = s.get("before_file")
        size_badge = ""
        if before_file and Path(before_file).exists():
            bw, bh = _png_dimensions(Path(before_file))
            aw, ah = _png_dimensions(Path(s["after_file"]))
            if bh and ah and abs(bh - ah) > 4:
                size_badge = f'<span class="badge warn">尺寸已更新 {bw}×{bh} → {aw}×{ah}</span>'
            before_name = html_lib.escape(Path(before_file).name)
            grid_body = (
                '<div class="pair">'
                f'<figure><figcaption>改前 Before</figcaption><img src="./{before_name}" alt="before" /></figure>'
                f'<figure><figcaption>改后 After</figcaption><img src="./{after_name}" alt="after" /></figure>'
                "</div>"
            )
        else:
            grid_body = (
                '<div class="single">'
                f'<figure><figcaption>当前验收 After</figcaption><img src="./{after_name}" alt="after" /></figure>'
                "</div>"
            )
        cards_html.append(
            f'<section class="card"><header><h2>{vp}</h2>'
            f'<span class="badge ok">溢出 {s.get("overflow_px", 0)}px</span>{size_badge}</header>'
            f"{grid_body}</section>"
        )

    notice_html = ""
    if notices:
        items = "".join(f"<li>{html_lib.escape(n[:180])}</li>" for n in notices[:8])
        notice_html = f'<details class="notices"><summary>已过滤良性提示 ({len(notices)})</summary><ul>{items}</ul></details>'

    doc = f"""<!doctype html>
<html lang="zh-CN">
<head>
<meta charset="utf-8" />
<title>福金视觉验收 · {html_lib.escape(route)}</title>
<style>
:root {{
  color-scheme: light dark;
  --bg: var(--orca-bg, #111318);
  --surface: var(--orca-surface, #1a1d24);
  --border: var(--orca-border, #2c3240);
  --text: var(--orca-text, #eef1f7);
  --muted: var(--orca-text-muted, #9aa4b8);
  --ok: #22c55e;
  --warn: #f59e0b;
}}
* {{ box-sizing: border-box; }}
body {{ margin: 0; padding: 16px; background: var(--bg); color: var(--text); font: 13px/1.5 -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif; }}
header.top {{ display: flex; justify-content: space-between; align-items: baseline; border-bottom: 1px solid var(--border); padding-bottom: 10px; margin-bottom: 14px; }}
h1 {{ font-size: 16px; margin: 0; }}
.meta {{ color: var(--muted); font-size: 12px; }}
.card {{ background: var(--surface); border: 1px solid var(--border); border-radius: 10px; padding: 12px; margin-bottom: 14px; }}
.card header {{ display: flex; gap: 8px; align-items: center; margin-bottom: 10px; }}
.card h2 {{ font-size: 14px; margin: 0; }}
.badge {{ font-size: 11px; padding: 2px 8px; border-radius: 999px; font-weight: 600; }}
.badge.ok {{ background: rgba(34,197,94,0.16); color: var(--ok); }}
.badge.warn {{ background: rgba(245,158,11,0.16); color: var(--warn); }}
.pair {{ display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: 12px; align-items: start; }}
.single {{ display: block; }}
figure {{ margin: 0; border: 1px solid var(--border); border-radius: 8px; overflow: hidden; background: #0b0d11; }}
figcaption {{ padding: 6px 10px; font-size: 12px; color: var(--muted); border-bottom: 1px solid var(--border); }}
img {{ display: block; width: 100%; height: auto; }}
.notices {{ color: var(--muted); font-size: 12px; }}
</style>
</head>
<body>
<header class="top">
  <h1>福金（Huginn）双视口视觉验收 · {html_lib.escape(route)}</h1>
  <span class="meta">{html_lib.escape(target_url)}</span>
</header>
{"".join(cards_html)}
{notice_html}
</body>
</html>
"""
    out_html.parent.mkdir(parents=True, exist_ok=True)
    out_html.write_text(doc, encoding="utf-8")
    return out_html


def _resolve_target_url(target: str, cwd: str | Path, port: int | None) -> str:
    t = target.strip()
    if re.match(r"^https?://", t, re.I):
        return t
    if re.match(r"^\d{2,5}(?:/.*)?$", t):
        p_part, _, rest = t.partition("/")
        uhost = cm_core.loopback_url_host(int(p_part))
        return f"http://{uhost}:{p_part}/{rest}"
    route = t if t.startswith("/") else f"/{t}"
    use_port = port
    if not use_port:
        running = cm_core.find_running_repo_server(cwd)
        if running:
            use_port = int(running["port"])
        else:
            use_port = int(cm_core.detect_repo(cwd).get("port", 3000))
    uhost = cm_core.loopback_url_host(int(use_port))
    return f"http://{uhost}:{use_port}{route}"


def _capture_with_agent_browser(
    url: str,
    viewport: dict[str, Any],
    actions: list[dict[str, Any]],
    shot_path: Path,
) -> dict[str, Any]:
    """Capture single viewport via `agent-browser --session cm-ui-shared --json batch --bail`."""
    ab = shutil.which("agent-browser.cmd") or shutil.which("agent-browser.exe") or shutil.which("agent-browser")
    if not ab:
        return {"engine_missing": True, "console_errors": [], "http_errors": [], "overflow_px": 0}

    cmds: list[list[str]] = [
        ["set", "viewport", str(viewport["width"]), str(viewport["height"])],
        ["open", url],
    ]
    for act in actions:
        k = act["kind"]
        if k == "fill":
            cmds.append(["fill", act["selector"], act["value"]])
        elif k == "click":
            cmds.append(["click", act["selector"]])
        elif k == "wait":
            cmds.append(["wait", str(act["ms"])])
        elif k == "press":
            cmds.append(["press", act["key"]])
    cmds.append(["eval", "Math.max(0, Math.round(document.documentElement.scrollWidth - window.innerWidth))"])
    cmds.append(["screenshot", str(shot_path), "--full"])
    cmds.append(["errors"])

    # Pass JSON batch via stdin to agent-browser
    import subprocess as _sp

    kwargs: dict[str, Any] = {
        "input": json.dumps(cmds),
        "capture_output": True,
        "text": True,
        "timeout": 45.0,
        "encoding": "utf-8",
        "errors": "replace",
    }
    if cm_core.IS_WINDOWS:
        kwargs["creationflags"] = _sp.CREATE_NO_WINDOW
    try:
        proc = _sp.run([ab, "--session", "cm-ui-shared", "--json", "batch", "--bail"], **kwargs)
    except Exception as exc:
        return {"engine_error": str(exc), "console_errors": [str(exc)], "http_errors": [], "overflow_px": 0}

    console_errs: list[str] = []
    http_errs: list[dict[str, Any]] = []
    overflow = 0
    if proc.returncode != 0 and not shot_path.exists():
        console_errs.append(cm_core.sanitize_output(proc.stderr or proc.stdout or f"agent-browser exit {proc.returncode}", 500))
    else:
        try:
            res_list = json.loads(proc.stdout)
            if isinstance(res_list, list):
                for item in res_list:
                    if not isinstance(item, dict):
                        continue
                    val = item.get("result") or item.get("data")
                    if isinstance(val, (int, float)) and val >= 0:
                        overflow = int(val)
                    elif isinstance(val, dict) and "errors" in val:
                        for e in val["errors"]:
                            console_errs.append(str(e))
        except Exception:
            pass
    return {"console_errors": console_errs, "http_errors": http_errs, "overflow_px": overflow}


def run_ui(
    target: str,
    cwd: str | Path = ".",
    before: bool = False,
    after: bool = False,
    port: int | None = None,
    raw_actions: list[str] | None = None,
    allow_http_errors: bool = False,
    browser: str = "chromium",
    report_only: bool = False,
) -> tuple[int, dict[str, Any]]:
    t0 = time.monotonic()
    root = Path(cwd).resolve()
    target_url = _resolve_target_url(target, root, port)
    route_label = urllib.parse.urlsplit(target_url).path or "/"

    # Security redline check before touching browser
    safe, rcode, rreason = cm_core.check_redline(url=target_url)
    if not safe:
        cm_core.emit_verify_receipt("ui", root, ok=False, verified=False, report_only=report_only)
        return 1, {"ok": False, "error_code": rcode or "REDLINE_BLOCKED", "reason": rreason}

    try:
        actions = [parse_action(a) for a in (raw_actions or [])]
    except ValueError as exc:
        return 2, {"ok": False, "error_code": "USAGE_ERROR", "reason": str(exc)}

    # Quick HTTP status check first (catches 504 Outdated Optimize Dep & HTTP>=400 reliably)
    hmr_retried = False
    probe = cm_core.run_cmd_group(
        [cm_core.get_python_exe(), "-X", "utf8", "-c", f"import urllib.request; r=urllib.request.urlopen({target_url!r}, timeout=8); print(r.status)"],
        timeout=10.0,
    )
    http_errs_global: list[dict[str, Any]] = []
    if not probe["ok"]:
        err_txt = probe["stderr"] or probe["stdout"]
        m_code = re.search(r"HTTP Error (\d{3})", err_txt)
        if m_code and m_code.group(1) == "504":
            hmr_retried = True
            time.sleep(0.8)
            probe = cm_core.run_cmd_group(
                [cm_core.get_python_exe(), "-X", "utf8", "-c", f"import urllib.request; r=urllib.request.urlopen({target_url!r}, timeout=8); print(r.status)"],
                timeout=10.0,
            )
            err_txt = probe["stderr"] or probe["stdout"]
            m_code = re.search(r"HTTP Error (\d{3})", err_txt)
        if not probe["ok"]:
            st_code = int(m_code.group(1)) if m_code else 0
            http_errs_global.append({"url": target_url, "status": st_code, "detail": err_txt[:200]})

    stage = _staging_dir(root, route_label)
    phase = "before" if before else "after"
    lock_tier = "webkit" if browser == "webkit" else "heavy-check"

    all_console_errs: list[str] = []
    all_http_errs: list[dict[str, Any]] = list(http_errs_global)
    all_notices: list[str] = []
    shots: list[dict[str, Any]] = []
    conn_refused = any(int(h.get("status", -1)) == 0 for h in http_errs_global)

    with cm_core.ordered_lock(lock_tier, timeout=60.0):
        for vp in VIEWPORTS:
            shot_file = stage / f"{phase}-{vp['name']}.png"
            if conn_refused:
                cap = {"console_errors": [], "http_errors": [], "overflow_px": 0}
            else:
                cap = _capture_with_agent_browser(target_url, vp, actions, shot_file)
            c_err, h_err, notices = filter_browser_diagnostics(
                cap.get("console_errors") or [],
                cap.get("http_errors") or [],
                allow_http_errors=allow_http_errors,
            )
            all_console_errs.extend(c_err)
            all_http_errs.extend(h_err)
            all_notices.extend(notices)
            before_cand = stage / f"before-{vp['name']}.png"
            shots.append(
                {
                    "viewport": vp["name"],
                    "width": vp["width"],
                    "height": vp["height"],
                    "after_file": str(shot_file),
                    "before_file": str(before_cand) if (not before and before_cand.exists()) else None,
                    "overflow_px": int(cap.get("overflow_px", 0)),
                    "exists": shot_file.exists(),
                }
            )

    _, real_http, extra_notices = filter_browser_diagnostics([], all_http_errs, allow_http_errors=allow_http_errors)
    all_notices.extend(extra_notices)
    overflow_bad = [s for s in shots if s["overflow_px"] > 2]
    issues_count = len(all_console_errs) + len(real_http) + len(overflow_bad)
    ms = int((time.monotonic() - t0) * 1000)

    # --before ALWAYS returns exit 0, verified=False, NEVER writes chat-scratch HTML!
    if before:
        cm_core.emit_verify_receipt("ui", root, ok=True, verified=False, executed_checks=0, report_only=report_only)
        cm_core.record_telemetry("ui", True, ms, hmr_retried=hmr_retried)
        return 0, {
            "ok": True,
            "verified": False,
            "phase": "before",
            "url": target_url,
            "staging_dir": str(stage),
            "pre_existing_issues": {
                "console_errors": all_console_errs,
                "http_errors": real_http,
                "overflow": overflow_bad,
            },
            "consoleNotices": all_notices,
            "shots": shots,
        }

    # --after / default verification
    all_ok = issues_count == 0 and all(s["exists"] for s in shots)
    visual_html_path: str | None = None
    if all_ok:
        scratch_dir = cm_core.redlines_core.get_orca_scratch_dir()
        dest_dir = scratch_dir if scratch_dir else stage
        dest_dir.mkdir(parents=True, exist_ok=True)
        promoted_shots: list[dict[str, Any]] = []
        tag = hashlib.sha1(f"{route_label}:{time.time()}".encode()).hexdigest()[:6]
        for s in shots:
            ps = dict(s)
            if dest_dir != stage:
                dst_a = dest_dir / f"cm-{tag}-after-{s['viewport']}.png"
                shutil.copy2(s["after_file"], dst_a)
                ps["after_file"] = str(dst_a)
                if s.get("before_file") and Path(s["before_file"]).exists():
                    dst_b = dest_dir / f"cm-{tag}-before-{s['viewport']}.png"
                    shutil.copy2(s["before_file"], dst_b)
                    ps["before_file"] = str(dst_b)
            promoted_shots.append(ps)
        html_out = build_comparison_html(
            route_label, target_url, promoted_shots, all_notices, dest_dir / f"cm-compare-{tag}.html"
        )
        if html_out.stat().st_size <= 512 * 1024:
            visual_html_path = str(html_out)

    cm_core.emit_verify_receipt(
        "ui",
        root,
        ok=all_ok,
        verified=all_ok,
        executed_checks=len(VIEWPORTS) if all_ok else 0,
        ui_visual_file=visual_html_path,
        report_only=report_only,
    )
    cm_core.record_telemetry(
        "ui", all_ok, ms, error_code=None if all_ok else "UI_CHECK_FAILED", hmr_retried=hmr_retried
    )
    return (0 if all_ok else 1), {
        "ok": all_ok,
        "verified": all_ok,
        "phase": "after" if after else "verify",
        "url": target_url,
        "visual_html": visual_html_path,
        "console_errors": all_console_errs,
        "http_errors": real_http,
        "overflow": overflow_bad,
        "consoleNotices": all_notices,
        "ms": ms,
    }


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(prog="cm ui", add_help=False)
    ap.add_argument("target", nargs="?")
    ap.add_argument("--cwd", default=".")
    ap.add_argument("--before", action="store_true")
    ap.add_argument("--after", action="store_true")
    ap.add_argument("--port", type=int, default=None)
    ap.add_argument("--act", action="append", default=[])
    ap.add_argument("--allow-http-errors", action="store_true")
    ap.add_argument("--browser", choices=["chromium", "webkit"], default="chromium")
    ap.add_argument("--report-only", action="store_true")
    ap.add_argument("-h", "--help", action="store_true")
    args, unknown = ap.parse_known_args(argv)

    if args.help:
        cm_core.emit_verify_receipt("ui", args.cwd, ok=True, verified=False, executed_checks=0)
        print(json.dumps({"ok": True, "usage": "cm ui /route [--before|--after] [--act 'fill:sel=val'] [--allow-http-errors] [--browser webkit]"}))
        return 0
    if unknown or not args.target:
        print(json.dumps({"ok": False, "error_code": "USAGE_ERROR", "hint": "Use: cm ui /route [--before|--after]"}))
        return 2

    code, res = run_ui(
        target=args.target,
        cwd=args.cwd,
        before=args.before,
        after=args.after,
        port=args.port,
        raw_actions=args.act,
        allow_http_errors=args.allow_http_errors,
        browser=args.browser,
        report_only=args.report_only,
    )
    print(json.dumps(res, ensure_ascii=False))
    return code
