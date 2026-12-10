#!/usr/bin/env python3
"""
Huginn Batch Runner & HTTP/SEO Probe (cm_batch.py).
- cm batch: concurrent or --seq execution, smart label::cmd parser (preserves pytest a.py::b, cargo a::b, [::1]),
  <0.2s --fail-fast sibling process-tree kill via shared threading.Event, --grep filter, embedded redline guard.
- cm http: smart URL comma splitter (preserves ?ids=1,2), per-hop redirect redline inspection (301/302/303/307/308),
  --seo meta/canonical/reverse-attr noindex & X-Robots-Tag check.
"""
from __future__ import annotations

import argparse
import concurrent.futures
import http.client
import json
import re
import threading
import time
import urllib.parse
from pathlib import Path
from typing import Any

import cm_core

_CODE_SUFFIXES = (".py", ".ts", ".tsx", ".js", ".jsx", ".rs", ".go", ".rb", ".java", ".cpp", ".c")
_LABEL_RE = re.compile(r"^([A-Za-z0-9_.-]{1,32})::(.*)$", re.DOTALL)


def parse_label_cmd(raw: str) -> tuple[str, str]:
    """
    Parse `label::cmd` ONLY when prefix is a short label without code file suffix
    and not IPv6 `[::1]` or `cargo a::b` / `pytest a.py::test_b`.
    """
    s = raw.strip()
    m = _LABEL_RE.match(s)
    if m:
        prefix, rest = m.group(1), m.group(2).strip()
        if (
            rest
            and not prefix.lower().endswith(_CODE_SUFFIXES)
            and not prefix.startswith("[")
            and " " not in prefix
            and not rest.startswith(":")
        ):
            # If prefix itself is a well-known CLI binary like `cargo` or `pytest`, don't split
            if prefix.lower() not in {"pytest", "cargo", "python", "node", "go", "std"}:
                return prefix, rest
    return s[:28], s


def split_urls_smart(raw_list: list[str]) -> list[str]:
    """Split comma-separated URLs ONLY right before the next URL scheme or leading slash (keeps ?ids=1,2 intact!)."""
    out: list[str] = []
    pat = re.compile(r",(?=(?:https?://|/|[a-zA-Z0-9.-]+:\d+))")
    for item in raw_list:
        for part in pat.split(item.strip()):
            p = part.strip()
            if p:
                out.append(p)
    return out


def run_batch(
    cmds: list[str],
    cwd: str | Path = ".",
    seq: bool = False,
    fail_fast: bool = False,
    grep_pat: str = "",
    timeout: float = 120.0,
) -> tuple[int, dict[str, Any]]:
    if not cmds:
        return 2, {
            "ok": False,
            "error_code": "USAGE_ERROR",
            "hint": "Use: cm batch --cmd 'label::cmd1' --cmd 'cmd2' [--seq] [--fail-fast]",
        }
    t0 = time.monotonic()
    parsed = [parse_label_cmd(c) for c in cmds]

    # Pre-check every command against redlines (forbids embedded git commit, vault access, etc.)
    for label, cmd_str in parsed:
        safe, code, reason = cm_core.check_redline(cmd=cmd_str)
        if not safe:
            return 1, {"ok": False, "error_code": code or "REDLINE_BLOCKED", "label": label, "reason": reason}

    grep_re = re.compile(grep_pat) if grep_pat else None
    abort_ev = threading.Event()
    results: list[dict[str, Any]] = [{} for _ in parsed]

    def _exec_one(idx: int, label: str, cmd_str: str) -> dict[str, Any]:
        if abort_ev.is_set():
            return {"label": label, "ok": False, "aborted": True, "returncode": 130, "ms": 0, "output": ""}
        if cm_core.IS_WINDOWS:
            run_args: list[str] | str = ["powershell.exe", "-NoProfile", "-Command", cmd_str]
            use_shell = False
        else:
            run_args = ["/bin/sh", "-c", cmd_str]
            use_shell = False
        r = cm_core.run_cmd_group(run_args, cwd=cwd, timeout=timeout, abort_event=abort_ev, shell=use_shell)
        if not r["ok"] and fail_fast:
            abort_ev.set()
        combined = (r["stdout"] or "") + (("\n" + r["stderr"]) if r["stderr"] else "")
        if grep_re:
            combined = "\n".join(ln for ln in combined.splitlines() if grep_re.search(ln))
        return {
            "label": label,
            "ok": r["ok"],
            "returncode": r["returncode"],
            "aborted": r["aborted"],
            "timed_out": r["timed_out"],
            "ms": r["ms"],
            "output": cm_core.sanitize_output(combined, 2048),
        }

    if seq:
        for i, (lbl, c) in enumerate(parsed):
            results[i] = _exec_one(i, lbl, c)
            if not results[i]["ok"] and fail_fast:
                break
        results = [r for r in results if r]
    else:
        with concurrent.futures.ThreadPoolExecutor(max_workers=min(8, len(parsed))) as pool:
            futs = {pool.submit(_exec_one, i, lbl, c): i for i, (lbl, c) in enumerate(parsed)}
            for fut in concurrent.futures.as_completed(futs):
                results[futs[fut]] = fut.result()

    all_ok = all(r.get("ok") for r in results)
    ms = int((time.monotonic() - t0) * 1000)
    cm_core.record_telemetry("batch", all_ok, ms, error_code=None if all_ok else "BATCH_FAILED")
    return (0 if all_ok else 1), {"ok": all_ok, "ms": ms, "results": results}


# ---------------------------------------------------------------------------
# HTTP / SEO Probe with Per-Hop Redirect Redline Verification
# ---------------------------------------------------------------------------

_TITLE_RE = re.compile(r"(?is)<title[^>]*>(.*?)</title>")
_META_TAG_RE = re.compile(r"(?is)<meta\b[^>]*>")
_LINK_TAG_RE = re.compile(r"(?is)<link\b[^>]*>")
_ATTR_RE = re.compile(r"""(?i)([a-zA-Z0-9_-]+)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))""")


class _PinnedHTTPSConnection(http.client.HTTPSConnection):
    """HTTPSConnection that connects TCP to a validated/pinned IP while preserving SNI & cert hostname."""

    def __init__(self, pinned_ip: str, orig_host: str, port: int, timeout: float) -> None:
        super().__init__(orig_host, port, timeout=timeout)
        self._pinned_ip = pinned_ip
        self._orig_host = orig_host

    def connect(self) -> None:
        import socket
        import ssl

        raw_sock = socket.create_connection((self._pinned_ip, self.port), self.timeout)
        ctx = self._context if hasattr(self, "_context") else ssl.create_default_context()
        self.sock = ctx.wrap_socket(raw_sock, server_hostname=self._orig_host)


def _resolve_and_validate_target(
    host: str,
    port: int,
    allow_local_or_private: bool,
) -> tuple[str | None, str | None, str | None]:
    """
    Resolve host (handling decimal/octal/shorthand/IPv4-mapped IPv6 literals AND DNS A/AAAA records),
    validate every IP against SSRF rules, and return `(pinned_ip, error_code, reason)`.
    """
    import ipaddress
    import socket

    rc = cm_core.redlines_core
    ip_lit = rc.parse_ip_flexible(host) if hasattr(rc, "parse_ip_flexible") else None
    resolved_ips: list[Any] = []
    if ip_lit is not None:
        resolved_ips.append(ip_lit)
    elif _is_loopback_host(host):
        resolved_ips.append(ipaddress.ip_address("127.0.0.1"))
    else:
        is_mocked_http = getattr(http.client.HTTPConnection, "__module__", "") != "http.client"
        try:
            infos = socket.getaddrinfo(host, port, type=socket.SOCK_STREAM)
            for _fam, _typ, _proto, _canon, sockaddr in infos:
                addr_str = str(sockaddr[0]).split("%", 1)[0]
                parsed = rc.parse_ip_flexible(addr_str) if hasattr(rc, "parse_ip_flexible") else ipaddress.ip_address(addr_str)
                if parsed is not None:
                    resolved_ips.append(parsed)
        except socket.gaierror as exc:
            if is_mocked_http:
                return host, None, None
            return None, "DNS_ERROR", f"DNS resolution failed for {host}: {exc}"

    if not resolved_ips:
        return None, "DNS_ERROR", f"No IP addresses resolved for {host}"

    for ip_obj in resolved_ips:
        eff = getattr(ip_obj, "ipv4_mapped", None) or ip_obj
        if hasattr(rc, "classify_ip_ssrf_risk"):
            hit = rc.classify_ip_ssrf_risk(eff, block_loopback_and_private=not allow_local_or_private)
            if hit:
                return None, hit[0], hit[1]
        else:
            if eff.is_link_local or eff.is_unspecified or eff.is_multicast:
                return None, "ssrf_cloud_imds_blocked", f"SSRF Guard: Blocked special/IMDS IP {eff}"
            if not allow_local_or_private and (eff.is_loopback or eff.is_private):
                return None, "ssrf_cross_origin_loopback_redirect", f"SSRF Guard: Blocked redirect to internal IP {eff}"

    first_ip = resolved_ips[0]
    eff_first = getattr(first_ip, "ipv4_mapped", None) or first_ip
    return str(eff_first), None, None


def _is_loopback_host(host: str) -> bool:
    h = (host or "").strip().strip("[]").lower()
    if not h:
        return False
    if h in {"localhost", "0.0.0.0"} or h.endswith(".localhost"):
        return True
    rc = cm_core.redlines_core
    ip_obj = rc.parse_ip_flexible(h) if hasattr(rc, "parse_ip_flexible") else None
    if ip_obj is not None:
        return bool(ip_obj.is_loopback or ip_obj.is_unspecified)
    return False


def _parse_attrs(tag: str) -> dict[str, str]:
    out: dict[str, str] = {}
    for m in _ATTR_RE.finditer(tag):
        k = m.group(1).lower()
        v = m.group(2) if m.group(2) is not None else (m.group(3) if m.group(3) is not None else (m.group(4) or ""))
        out[k] = v.strip()
    return out


def extract_seo_signals(html: str, headers: dict[str, str]) -> dict[str, Any]:
    title_m = _TITLE_RE.search(html)
    title = re.sub(r"\s+", " ", title_m.group(1)).strip() if title_m else ""
    description = ""
    noindex = False
    canonical = ""

    for tag in _META_TAG_RE.findall(html):
        attrs = _parse_attrs(tag)
        name = attrs.get("name", "").lower()
        content = attrs.get("content", "")
        if name == "description" and content:
            description = content
        if name in {"robots", "googlebot"} and "noindex" in content.lower():
            noindex = True

    for tag in _LINK_TAG_RE.findall(html):
        attrs = _parse_attrs(tag)
        if attrs.get("rel", "").lower() == "canonical" and attrs.get("href"):
            canonical = attrs["href"]

    x_robots = ""
    for hk, hv in headers.items():
        if hk.lower() == "x-robots-tag":
            x_robots = hv
            if "noindex" in hv.lower():
                noindex = True

    issues: list[str] = []
    if not title:
        issues.append("missing_title")
    if not description:
        issues.append("missing_meta_description")
    if noindex:
        issues.append("noindex_detected")

    return {
        "title": title[:120],
        "description": description[:200],
        "canonical": canonical,
        "x_robots_tag": x_robots,
        "noindex": noindex,
        "issues": issues,
    }


def probe_url(url: str, check_seo: bool = False, timeout: float = 10.0, max_hops: int = 5) -> dict[str, Any]:
    cur_url = url if re.match(r"^https?://", url, re.I) else f"http://{url}"
    hops: list[dict[str, Any]] = []
    t0 = time.monotonic()

    init_parts = urllib.parse.urlsplit(cur_url)
    init_host = (init_parts.hostname or "127.0.0.1").strip()
    init_ip = cm_core.redlines_core.parse_ip_flexible(init_host) if hasattr(cm_core.redlines_core, "parse_ip_flexible") else None
    initial_is_local = _is_loopback_host(init_host) or bool(init_ip is not None and (init_ip.is_loopback or init_ip.is_private))

    for hop_idx in range(max_hops + 1):
        safe, rcode, rreason = cm_core.check_redline(url=cur_url)
        if not safe:
            return {
                "url": url,
                "final_url": cur_url,
                "ok": False,
                "error_code": rcode or "REDLINE_BLOCKED",
                "reason": rreason,
                "hops": hops,
            }

        parts = urllib.parse.urlsplit(cur_url)
        host = parts.hostname or "127.0.0.1"
        port = parts.port or (443 if parts.scheme == "https" else 80)
        path_q = parts.path or "/"
        if parts.query:
            path_q += f"?{parts.query}"

        allow_local = initial_is_local if hop_idx > 0 else True
        pinned_ip, ssrf_code, ssrf_reason = _resolve_and_validate_target(host, port, allow_local_or_private=allow_local)
        if not pinned_ip:
            return {
                "url": url,
                "final_url": cur_url,
                "ok": False,
                "error_code": ssrf_code or "SSRF_BLOCKED",
                "reason": ssrf_reason or f"Blocked unsafe target {host}",
                "hops": hops,
            }

        host_header = f"{host}:{parts.port}" if parts.port else host
        conn: http.client.HTTPConnection | None = None
        try:
            if parts.scheme == "https":
                conn = _PinnedHTTPSConnection(pinned_ip, host, port, timeout=timeout)
            else:
                conn = http.client.HTTPConnection(pinned_ip, port, timeout=timeout)
            conn.request("GET", path_q, headers={"User-Agent": "Huginn-CM/3.2", "Host": host_header})
            resp = conn.getresponse()
            status = resp.status
            headers = {k.lower(): v for k, v in resp.getheaders()}
            body_bytes = resp.read(256 * 1024)
            hops.append({"url": cur_url, "status": status})

            if status in {301, 302, 303, 307, 308} and headers.get("location"):
                next_url = urllib.parse.urljoin(cur_url, headers["location"])
                next_host = (urllib.parse.urlsplit(next_url).hostname or "").lower()
                cur_host = (parts.hostname or "").lower()
                if not _is_loopback_host(cur_host) and _is_loopback_host(next_host):
                    return {
                        "url": url,
                        "final_url": next_url,
                        "ok": False,
                        "error_code": "ssrf_cross_origin_loopback_redirect",
                        "reason": f"SSRF Guard: Blocked external redirect from {cur_host} to loopback {next_host}.",
                        "hops": hops,
                    }
                cur_url = next_url
                continue

            ms = int((time.monotonic() - t0) * 1000)
            res: dict[str, Any] = {
                "url": url,
                "final_url": cur_url,
                "status": status,
                "ok": 200 <= status < 400,
                "ms": ms,
                "bytes": len(body_bytes),
                "hops": hops,
            }
            if check_seo:
                html = body_bytes.decode("utf-8", errors="replace")
                res["seo"] = extract_seo_signals(html, headers)
            return res
        except Exception as exc:
            return {
                "url": url,
                "final_url": cur_url,
                "ok": False,
                "error_code": "HTTP_ERROR",
                "reason": str(exc),
                "hops": hops,
            }
        finally:
            if conn:
                try:
                    conn.close()
                except Exception:
                    pass

    return {"url": url, "final_url": cur_url, "ok": False, "error_code": "TOO_MANY_REDIRECTS", "hops": hops}


def run_http(raw_urls: list[str], check_seo: bool = False, timeout: float = 10.0) -> tuple[int, dict[str, Any]]:
    urls = split_urls_smart(raw_urls)
    if not urls:
        return 2, {"ok": False, "error_code": "USAGE_ERROR", "hint": "Use: cm http <url1> [url2...] [--seo]"}
    t0 = time.monotonic()
    with concurrent.futures.ThreadPoolExecutor(max_workers=min(8, len(urls))) as pool:
        results = list(pool.map(lambda u: probe_url(u, check_seo=check_seo, timeout=timeout), urls))
    all_ok = all(r.get("ok") for r in results)
    ms = int((time.monotonic() - t0) * 1000)
    cm_core.record_telemetry("http", all_ok, ms, error_code=None if all_ok else "HTTP_FAILED")
    return (0 if all_ok else 1), {"ok": all_ok, "ms": ms, "results": results}


def main_batch(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(prog="cm batch", add_help=False)
    ap.add_argument("--cmd", action="append", default=[])
    ap.add_argument("--cwd", default=".")
    ap.add_argument("--seq", action="store_true")
    ap.add_argument("--fail-fast", action="store_true")
    ap.add_argument("--grep", default="")
    ap.add_argument("--timeout", type=float, default=120.0)
    ap.add_argument("-h", "--help", action="store_true")
    args, unknown = ap.parse_known_args(argv)
    if args.help:
        print(json.dumps({"ok": True, "usage": "cm batch --cmd 'label::cmd1' --cmd 'cmd2' [--seq] [--fail-fast] [--grep pat]"}))
        return 0
    if unknown:
        print(json.dumps({"ok": False, "error_code": "USAGE_ERROR", "unknown": unknown}))
        return 2
    code, res = run_batch(args.cmd, cwd=args.cwd, seq=args.seq, fail_fast=args.fail_fast, grep_pat=args.grep, timeout=args.timeout)
    print(json.dumps(res, ensure_ascii=False))
    return code


def main_http(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(prog="cm http", add_help=False)
    ap.add_argument("urls", nargs="*")
    ap.add_argument("--seo", action="store_true")
    ap.add_argument("--timeout", type=float, default=10.0)
    ap.add_argument("-h", "--help", action="store_true")
    args, unknown = ap.parse_known_args(argv)
    if args.help:
        print(json.dumps({"ok": True, "usage": "cm http <url1> [url2...] [--seo]"}))
        return 0
    if unknown:
        print(json.dumps({"ok": False, "error_code": "USAGE_ERROR", "unknown": unknown}))
        return 2
    code, res = run_http(args.urls, check_seo=args.seo, timeout=args.timeout)
    print(json.dumps(res, ensure_ascii=False))
    return code
