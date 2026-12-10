#!/usr/bin/env python3
"""
Huginn Managed Dev Server & Fast-Fail Diagnostic Runner (cm_with_server.py).
- Safe same-repo dev server reuse by default (registry + lsof/ps on POSIX or netstat/CIM on Windows), avoiding duplicate ports
- Custom --env colliding with running Next.js dev server fails fast (<2s) with DEV_LOCK_CONFLICT
- Fast-fail ready probe:
  * Early child exit immediately extracts stderr
  * 2 consecutive 4xx (~0.8s) -> READY_ROUTE_404 / READY_ROUTE_4XX
  * 3 consecutive 5xx (~1.2s) -> COMPILE_OR_RUNTIME_ERROR
- Chains --seo / --ui / --check, and guarantees process-tree termination on exit!
"""
from __future__ import annotations

import argparse
import http.client
import json
import os
import shlex
import subprocess
import time
from pathlib import Path
from typing import Any

import cm_batch
import cm_core
import cm_ui


def probe_ready_fast_fail(
    port: int,
    ready_path: str = "/",
    proc: subprocess.Popen[str] | None = None,
    timeout: float = 45.0,
) -> dict[str, Any]:
    """
    Poll TCP bind then HTTP GET ready_path.
    Fast-fails on 2 consecutive 4xx (~0.8s) or 3 consecutive 5xx (~1.2s) instead of waiting 90s!
    """
    t0 = time.monotonic()
    deadline = t0 + float(timeout)
    consec_4xx = 0
    consec_5xx = 0
    last_status = 0
    path = ready_path if ready_path.startswith("/") else f"/{ready_path}"

    while time.monotonic() < deadline:
        if proc is not None and proc.poll() is not None:
            err = ""
            try:
                err = (proc.stderr.read() if proc.stderr else "") or (proc.stdout.read() if proc.stdout else "")
            except Exception:
                pass
            return {
                "ok": False,
                "error_code": "SERVER_EXITED_EARLY",
                "returncode": proc.returncode,
                "stderr": cm_core.sanitize_output(err, 1200),
                "ms": int((time.monotonic() - t0) * 1000),
            }

        open_host = cm_core.resolve_loopback_host(port)
        if not open_host:
            time.sleep(0.25)
            continue

        conn: http.client.HTTPConnection | None = None
        try:
            http_host = "[::1]" if open_host == "::1" else open_host
            conn = http.client.HTTPConnection(http_host, port, timeout=2.5)
            conn.request("GET", path, headers={"User-Agent": "Huginn-Ready/3.2"})
            resp = conn.getresponse()
            last_status = resp.status
            resp.read(4096)
            if 200 <= last_status < 400:
                return {"ok": True, "status": last_status, "ms": int((time.monotonic() - t0) * 1000)}
            if 400 <= last_status < 500:
                consec_4xx += 1
                consec_5xx = 0
                if consec_4xx >= 2:
                    code = "READY_ROUTE_404" if last_status == 404 else "READY_ROUTE_4XX"
                    return {
                        "ok": False,
                        "error_code": code,
                        "status": last_status,
                        "ms": int((time.monotonic() - t0) * 1000),
                    }
            elif last_status >= 500:
                consec_5xx += 1
                consec_4xx = 0
                if consec_5xx >= 3:
                    return {
                        "ok": False,
                        "error_code": "COMPILE_OR_RUNTIME_ERROR",
                        "status": last_status,
                        "ms": int((time.monotonic() - t0) * 1000),
                    }
        except Exception:
            pass
        finally:
            if conn:
                try:
                    conn.close()
                except Exception:
                    pass
        time.sleep(0.35)

    return {
        "ok": False,
        "error_code": "READY_TIMEOUT",
        "last_status": last_status,
        "ms": int((time.monotonic() - t0) * 1000),
    }


def _parse_env_pairs(raw_env: list[str]) -> dict[str, str]:
    out: dict[str, str] = {}
    for item in raw_env:
        if "=" in item:
            k, v = item.split("=", 1)
            out[k.strip()] = v
    return out


def run_server(
    routes: list[str] | None = None,
    cwd: str | Path = ".",
    port: int | None = None,
    custom_cmd: str = "",
    env_pairs: list[str] | None = None,
    check_seo: bool = False,
    ui_route: str = "",
    ui_before: bool = False,
    ui_after: bool = False,
    check_cmd: str = "",
    no_reuse: bool = False,
    report_only: bool = False,
) -> tuple[int, dict[str, Any]]:
    t0 = time.monotonic()
    root = Path(cwd).resolve()
    info = cm_core.detect_repo(root)
    extra_env = _parse_env_pairs(env_pairs or [])

    if check_cmd:
        safe, rcode, rreason = cm_core.check_redline(cmd=check_cmd)
        if not safe:
            return 1, {"ok": False, "error_code": rcode, "reason": rreason}

    route_list = cm_batch.split_urls_smart(routes or []) or [str(info.get("ready_path") or "/")]
    ready_path = route_list[0] if route_list[0].startswith("/") else "/"

    # Fast conflict check: custom --env against running Next.js dev server
    running = cm_core.find_running_repo_server(root)
    if running and extra_env and info["framework"] == "nextjs":
        ms = int((time.monotonic() - t0) * 1000)
        cm_core.record_telemetry("server", False, ms, error_code="DEV_LOCK_CONFLICT", framework=info["framework"])
        return 1, {
            "ok": False,
            "error_code": "DEV_LOCK_CONFLICT",
            "reason": f"Running Next.js dev server on port {running['port']} conflicts with custom --env.",
        }

    reused = False
    proc: subprocess.Popen[str] | None = None
    active_port = port or int(info.get("port", 3000))

    with cm_core.ordered_lock("dev-server", timeout=60.0):
        try:
            can_reuse = (not no_reuse) and (not custom_cmd) and (not extra_env) and (port is None)
            if can_reuse and running:
                reused = True
                active_port = int(running["port"])
            else:
                active_port = port or cm_core.pick_free_port(int(info.get("port", 3000)))
                dev_cwd = Path(info.get("dev_cwd") or root)
                if custom_cmd:
                    cmd_list = ["powershell.exe", "-NoProfile", "-Command", custom_cmd] if cm_core.IS_WINDOWS else ["/bin/sh", "-c", custom_cmd]
                elif info.get("dev_cmd"):
                    cmd_list = [str(x).replace("{port}", str(active_port)) for x in info["dev_cmd"]]
                else:
                    return 1, {
                        "ok": False,
                        "error_code": "NO_DEV_CMD",
                        "framework": info["framework"],
                        "hint": "Provide --cmd '...' or add .cm.json with dev_cmd.",
                    }

                run_env = cm_core.safe_subprocess_env({**extra_env, "PORT": str(active_port)})
                kwargs: dict[str, Any] = {
                    "cwd": str(dev_cwd),
                    "env": run_env,
                    "stdout": subprocess.PIPE,
                    "stderr": subprocess.PIPE,
                    "text": True,
                    "encoding": "utf-8",
                    "errors": "replace",
                }
                if cm_core.IS_WINDOWS:
                    kwargs["creationflags"] = subprocess.CREATE_NEW_PROCESS_GROUP | subprocess.CREATE_NO_WINDOW
                else:
                    kwargs["start_new_session"] = True
                proc = subprocess.Popen(cmd_list, **kwargs)
                cm_core.register_server_port(active_port, proc.pid, str(root), info["framework"])

            ready = probe_ready_fast_fail(active_port, ready_path=ready_path, proc=proc, timeout=45.0)
            if not ready["ok"]:
                ms = int((time.monotonic() - t0) * 1000)
                cm_core.emit_verify_receipt("server", root, ok=False, verified=False, report_only=report_only)
                cm_core.record_telemetry(
                    "server", False, ms, error_code=ready.get("error_code"), framework=info["framework"], reused=reused
                )
                return 1, {"ok": False, "framework": info["framework"], "reused": reused, "port": active_port, **ready}

            # Probe requested routes (supports both IPv4 127.0.0.1 and IPv6 [::1] dev servers)
            url_host = cm_core.loopback_url_host(active_port)
            full_urls = [
                r if r.startswith("http") else f"http://{url_host}:{active_port}{r if r.startswith('/') else '/' + r}"
                for r in route_list
            ]
            http_code, http_res = cm_batch.run_http(full_urls, check_seo=check_seo)
            executed = len(full_urls)
            all_ok = http_code == 0
            visual_html: str | None = None
            ui_res: dict[str, Any] | None = None
            check_res: dict[str, Any] | None = None

            if all_ok and ui_route:
                uc, ur = cm_ui.run_ui(
                    target=ui_route,
                    cwd=root,
                    before=ui_before,
                    after=ui_after,
                    port=active_port,
                    report_only=report_only,
                )
                ui_res = ur
                if uc != 0:
                    all_ok = False
                elif ur.get("visual_html"):
                    visual_html = ur["visual_html"]
                    executed += 1

            if all_ok and check_cmd:
                bc, br = cm_batch.run_batch([check_cmd], cwd=root, seq=True)
                check_res = br
                if bc != 0:
                    all_ok = False
                else:
                    executed += 1

            ms = int((time.monotonic() - t0) * 1000)
            verified = all_ok and not ui_before
            cm_core.emit_verify_receipt(
                "server",
                root,
                ok=all_ok,
                verified=verified,
                executed_checks=executed,
                ui_visual_file=visual_html,
                report_only=report_only,
            )
            cm_core.record_telemetry(
                "server", all_ok, ms, error_code=None if all_ok else "SERVER_CHECK_FAILED", framework=info["framework"], reused=reused
            )
            return (0 if all_ok else 1), {
                "ok": all_ok,
                "verified": verified,
                "framework": info["framework"],
                "port": active_port,
                "reused": reused,
                "ms": ms,
                "http": http_res,
                "ui": ui_res,
                "check": check_res,
            }
        finally:
            if proc is not None:
                cm_core.terminate_process_tree(proc.pid, timeout=2.0)
                cm_core.unregister_server_port(active_port)


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(prog="cm server", add_help=False)
    ap.add_argument("routes", nargs="*")
    ap.add_argument("--cwd", default=".")
    ap.add_argument("--port", type=int, default=None)
    ap.add_argument("--cmd", default="")
    ap.add_argument("--env", action="append", default=[])
    ap.add_argument("--seo", action="store_true")
    ap.add_argument("--ui", default="")
    ap.add_argument("--before", action="store_true")
    ap.add_argument("--after", action="store_true")
    ap.add_argument("--check", default="")
    ap.add_argument("--no-reuse", action="store_true")
    ap.add_argument("--report-only", action="store_true")
    ap.add_argument("-h", "--help", action="store_true")
    args, unknown = ap.parse_known_args(argv)

    if args.help:
        cm_core.emit_verify_receipt("server", args.cwd, ok=True, verified=False, executed_checks=0)
        print(json.dumps({"ok": True, "usage": "cm server [/a,/b] [--seo] [--ui /a --after] [--check 'cmd'] [--port N]"}))
        return 0
    if unknown:
        print(json.dumps({"ok": False, "error_code": "USAGE_ERROR", "unknown": unknown}))
        return 2

    code, res = run_server(
        routes=args.routes,
        cwd=args.cwd,
        port=args.port,
        custom_cmd=args.cmd,
        env_pairs=args.env,
        check_seo=args.seo,
        ui_route=args.ui,
        ui_before=args.before,
        ui_after=args.after,
        check_cmd=args.check,
        no_reuse=args.no_reuse,
        report_only=args.report_only,
    )
    print(json.dumps(res, ensure_ascii=False))
    return code
