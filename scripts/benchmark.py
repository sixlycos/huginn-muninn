#!/usr/bin/env python3
"""
Reproducible local benchmark suite for Huginn & Muninn (Python >= 3.10 stdlib only).

Measures real wall-clock latencies, index footprint, and context byte/token reductions
on your own machine in ~3 seconds:
  python3 -X utf8 scripts/benchmark.py
  python3 -X utf8 scripts/benchmark.py --json
"""
from __future__ import annotations

import argparse
import base64
import http.server
import io
import json
import os
import platform
import socketserver
import statistics
import sys
import tempfile
import threading
import time
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parent.parent
MUNINN_BIN = REPO_ROOT / "packages" / "muninn" / "bin"
HUGINN_SCRIPTS = REPO_ROOT / "packages" / "huginn" / "scripts"

for p in (str(MUNINN_BIN), str(HUGINN_SCRIPTS)):
    if p not in sys.path:
        sys.path.insert(0, p)

import cm_cli  # noqa: E402
import cm_with_server  # noqa: E402
import curator  # noqa: E402
import muninn_guard  # noqa: E402
import muninn_mcp  # noqa: E402
import muninn_sync  # noqa: E402


def _percentile(sorted_vals: list[float], pct: float) -> float:
    if not sorted_vals:
        return 0.0
    idx = min(len(sorted_vals) - 1, max(0, int(round((pct / 100.0) * (len(sorted_vals) - 1)))))
    return sorted_vals[idx]


def _start_ephemeral_status_server(status_code: int) -> tuple[socketserver.TCPServer, int]:
    class _Handler(http.server.BaseHTTPRequestHandler):
        def log_message(self, *args: object) -> None:
            pass

        def do_GET(self) -> None:
            self.send_response(status_code)
            self.end_headers()

    srv = socketserver.TCPServer(("127.0.0.1", 0), _Handler)
    port = int(srv.server_address[1])
    t = threading.Thread(target=srv.serve_forever, daemon=True)
    t.start()
    return srv, port


def run_benchmarks(num_cards: int = 120) -> dict[str, Any]:
    with tempfile.TemporaryDirectory() as tmp_dir:
        tmp = Path(tmp_dir)
        mem = tmp / "memory"
        repo = tmp / "sample-repo"
        receipts = tmp / "receipts"
        (mem / ".config").mkdir(parents=True)
        (mem / "projects" / "bench" / "modules").mkdir(parents=True)
        (repo / "src" / "billing").mkdir(parents=True)
        sample_file = repo / "src" / "billing" / "checkout.ts"
        sample_file.write_text("export const ok = true;\n", encoding="utf-8")

        old_env = {k: os.environ.get(k) for k in ("MEMORY_ROOT", "MUNINN_MEMORY_ROOT", "MUNINN_RECEIPT_DIR")}
        os.environ["MEMORY_ROOT"] = str(mem)
        os.environ["MUNINN_MEMORY_ROOT"] = str(mem)
        os.environ["MUNINN_RECEIPT_DIR"] = str(receipts)

        try:
            (mem / ".config" / "projects.json").write_text(
                json.dumps({"projects": [{"dir": "bench", "display": "Bench App", "path": str(repo)}]}, indent=2),
                encoding="utf-8",
            )
            (mem / ".config" / "muninn.json").write_text(json.dumps({"inactive_days": 14}), encoding="utf-8")
            (mem / ".config" / "policy.json").write_text(
                json.dumps({"forbidden_domains": ["forbidden.example.test"], "blocked_ports": [9876]}),
                encoding="utf-8",
            )

            brief_body = (
                "# Bench App\n\n"
                "<!-- auto:cards -->\n<!-- /auto:cards -->\n\n"
                "## 简报\n\n"
                "### 现状\n"
                "- Core billing webhook idempotency & SQLite FTS5 v5 local hybrid index verified across 3 OSes.\n\n"
                "### 未了事项\n"
                "等负责人定或亲手做：\n"
                "- Enable Stripe automatic tax invoicing for EU B2B tiers? 〔decision-stripe-tax〕\n\n"
                "等开工：\n\n"
                "等数据或到期复看：\n\n"
                "### 名词表\n"
                "- **Verification Receipt**: HMAC-SHA256 signed JSON proof binding file SHA-256 hashes to real test runs.\n"
            )
            mem_md = mem / "projects" / "bench" / "MEMORY.md"
            mem_md.write_text(brief_body, encoding="utf-8")
            (mem / "projects" / "bench" / "journal.md").write_text(
                "## 2026-12-10 10:00 Benchmark baseline\n- 做了：Initialized synthetic corpus.\n",
                encoding="utf-8",
            )

            topics = [
                ("stripe-webhook-idempotency", "决策", "Stripe webhook idempotency & row lock strategy", "billing, stripe, webhook, 幂等"),
                ("sqlite-fts5-hybrid-ranking", "决策", "SQLite FTS5 BM25 + CJK bigram hybrid ranking", "sqlite, fts5, search, 检索"),
                ("cloudflare-worker-d1-batch", "做法", "Cloudflare Workers D1 batch write & dry-run gate", "cloudflare, wrangler, d1, 部署"),
                ("nextjs-app-router-cache", "教训", "Next.js App Router stale route cache pitfall", "nextjs, cache, routing, 缓存"),
                ("oauth-session-cookie-samesite", "教训", "OAuth callback SameSite=Lax cookie drop on redirect", "auth, oauth, cookie, 登录"),
                ("hmac-receipt-commit-gate", "决策", "HMAC-SHA256 receipt handshake before git commit", "hmac, receipt, commit, 验证"),
            ]

            for i in range(num_cards):
                slug_base, grp, title_base, kw = topics[i % len(topics)]
                slug = f"{slug_base}-{i:03d}"
                card_text = (
                    f"---\n"
                    f"name: {slug}\n"
                    f"description: {title_base} (architecture note #{i} covering latency, edge cases, and rollback)\n"
                    f"metadata:\n"
                    f"  type: project\n"
                    f"  title: {title_base} #{i}\n"
                    f"  keywords: [{kw}, rev{i}]\n"
                    f"  group: {grp}\n"
                    f"  modified: 2026-12-10\n"
                    f"---\n\n"
                    f"## Context & Root Cause #{i}\n"
                    f"When concurrent requests hit endpoint `/api/v1/resource/{i}`, naive optimistic checks race under retries.\n"
                    f"Enforcing deterministic SQLite / Postgres idempotency keys and HMAC-verified test receipts prevents silent corruption.\n\n"
                    f"## Concrete Guardrail\n"
                    f"1. Verify signature before parsing body.\n"
                    f"2. Acquire atomic sidecar lock or `INSERT ... ON CONFLICT DO NOTHING`.\n"
                    f"3. Run `cm check` to sign verification receipt before `git commit`.\n"
                )
                (mem / "projects" / "bench" / f"{slug}.md").write_text(card_text, encoding="utf-8")

            t_sync0 = time.perf_counter()
            muninn_sync.run_sync(mem, quiet=True, skip_git_lifecycle=True)
            index_build_ms = round((time.perf_counter() - t_sync0) * 1000.0, 2)

            raw_md_bytes = sum(p.stat().st_size for p in (mem / "projects" / "bench").rglob("*.md"))
            index_sqlite_bytes = (mem / ".config" / "index.sqlite").stat().st_size

            # 1. Brief distillation token/byte savings (raw MEMORY.md with auto:cards vs distilled brief)
            full_memory_md_bytes = len(mem_md.read_text(encoding="utf-8").encode("utf-8"))
            brief_res = muninn_mcp.handle_tool("memory_get_brief", {"project": "bench"}, mem)
            distilled_brief_bytes = len(str(brief_res.get("content") or brief_res).encode("utf-8"))
            brief_savings_pct = round((1.0 - (distilled_brief_bytes / max(1, full_memory_md_bytes))) * 100.0, 1)

            # 2. FTS5 Hybrid Search latency (60 queries across English, CJK, and mixed synonyms)
            queries = [
                "stripe webhook 幂等",
                "SQLite FTS5 检索",
                "cloudflare d1 dry-run",
                "nextjs route 缓存",
                "oauth cookie 登录",
                "HMAC commit 验证",
            ] * 10
            # Warm connection pool once
            muninn_mcp.handle_tool("memory_search", {"query": "stripe", "project": "bench", "limit": 5}, mem)
            search_times: list[float] = []
            for q in queries:
                t0 = time.perf_counter()
                muninn_mcp.handle_tool("memory_search", {"query": q, "project": "bench", "limit": 5}, mem)
                search_times.append((time.perf_counter() - t0) * 1000.0)
            search_times.sort()

            # 3. PreToolUse Guard latency: Read-only fast path vs 3-layer nested shell AST + PowerShell -enc
            ro_payload = {
                "conversationId": "bench-s",
                "cwd": str(repo),
                "toolCall": {"name": "read_file", "args": {"Path": str(sample_file)}},
            }
            muninn_guard.evaluate_pre_tool_use("antigravity", ro_payload, mem)
            ro_times: list[float] = []
            for _ in range(200):
                t0 = time.perf_counter()
                muninn_guard.evaluate_pre_tool_use("antigravity", ro_payload, mem)
                ro_times.append((time.perf_counter() - t0) * 1000.0)
            ro_times.sort()

            ps_safe = base64.b64encode("Write-Output 'hello'".encode("utf-16le")).decode("ascii")
            ast_cmd = f'env FOO=1 bash -c "cd src && git status && powershell -enc {ps_safe}"'
            ast_payload = {
                "conversationId": "bench-s",
                "cwd": str(repo),
                "toolCall": {"name": "run_command", "args": {"CommandLine": ast_cmd}},
            }
            muninn_guard.evaluate_pre_tool_use("antigravity", ast_payload, mem)
            ast_times: list[float] = []
            for _ in range(200):
                t0 = time.perf_counter()
                muninn_guard.evaluate_pre_tool_use("antigravity", ast_payload, mem)
                ast_times.append((time.perf_counter() - t0) * 1000.0)
            ast_times.sort()

            # 4. Huginn cm --help output size
            buf = io.StringIO()
            old_stdout = sys.stdout
            sys.stdout = buf
            try:
                cm_cli.main(["--help"])
            finally:
                sys.stdout = old_stdout
            cm_help_bytes = len(buf.getvalue().strip().encode("utf-8"))

            # 5. Fast-fail HTTP 404 & 500 server readiness probes
            srv404, port404 = _start_ephemeral_status_server(404)
            try:
                r404 = cm_with_server.probe_ready_fast_fail(port404, "/missing", timeout=15.0)
                fast_fail_404_ms = int(r404["ms"])
            finally:
                srv404.shutdown()
                srv404.server_close()

            srv500, port500 = _start_ephemeral_status_server(500)
            try:
                r500 = cm_with_server.probe_ready_fast_fail(port500, "/boom", timeout=15.0)
                fast_fail_500_ms = int(r500["ms"])
            finally:
                srv500.shutdown()
                srv500.server_close()

            # 6. Zero-token idle curator check (hashes all 120 cards + journal headings locally)
            state_p = mem / ".config" / "curator-state.json"
            state_p.write_text(
                json.dumps(
                    {
                        "projects": {
                            "bench": {
                                "last_done_day": time.strftime("%Y-%m-%d"),
                                "seen": ["2026-12-10 10:00 Benchmark baseline"],
                                "seen_cards": curator._card_hashes(mem / "projects" / "bench"),
                            }
                        }
                    }
                ),
                encoding="utf-8",
            )
            t_idle0 = time.perf_counter()
            idle_pick = curator.pick(memory_root=mem, skip_git=True)
            idle_precheck_ms = round((time.perf_counter() - t_idle0) * 1000.0, 2)
            assert idle_pick is None

            muninn_mcp._POOL.close()

            os_rel = platform.release()
            if platform.system() == "Windows" and hasattr(sys, "getwindowsversion") and sys.getwindowsversion().build >= 22000:
                os_rel = "11"

            return {
                "environment": {
                    "os": f"{platform.system()} {os_rel}",
                    "python": platform.python_version(),
                    "cards": num_cards,
                },
                "metrics": {
                    "raw_markdown_kb": round(raw_md_bytes / 1024.0, 1),
                    "fts5_index_kb": round(index_sqlite_bytes / 1024.0, 1),
                    "index_build_ms": index_build_ms,
                    "fts5_search_p50_ms": round(statistics.median(search_times), 2),
                    "fts5_search_p95_ms": round(_percentile(search_times, 95), 2),
                    "guard_fastpath_p50_ms": round(statistics.median(ro_times), 2),
                    "guard_fastpath_p95_ms": round(_percentile(ro_times, 95), 2),
                    "guard_ast_3layer_p50_ms": round(statistics.median(ast_times), 2),
                    "guard_ast_3layer_p95_ms": round(_percentile(ast_times, 95), 2),
                    "full_memory_md_bytes": full_memory_md_bytes,
                    "distilled_brief_bytes": distilled_brief_bytes,
                    "brief_savings_pct": brief_savings_pct,
                    "cm_help_bytes": cm_help_bytes,
                    "fast_fail_404_ms": fast_fail_404_ms,
                    "fast_fail_500_ms": fast_fail_500_ms,
                    "idle_precheck_ms": idle_precheck_ms,
                    "idle_precheck_tokens": 0,
                },
            }
        finally:
            muninn_mcp._POOL.close()
            for k, v in old_env.items():
                if v is None:
                    os.environ.pop(k, None)
                else:
                    os.environ[k] = v


def _format_table(report: dict[str, Any]) -> str:
    env = report["environment"]
    m = report["metrics"]
    lines = [
        f"Huginn & Muninn Benchmark ({env['os']} · Python {env['python']} · {env['cards']} cards)",
        "=" * 78,
        f"  SQLite FTS5 v5 Index Size     : {m['fts5_index_kb']:>6.1f} KB  (from {m['raw_markdown_kb']:.1f} KB raw Markdown, built in {m['index_build_ms']:.0f} ms)",
        f"  FTS5 Hybrid Search Latency    : {m['fts5_search_p50_ms']:>6.2f} ms p50  ({m['fts5_search_p95_ms']:.2f} ms p95, $0 API cost)",
        f"  Guard Read-Only Fast Path     : {m['guard_fastpath_p50_ms']:>6.2f} ms p50  ({m['guard_fastpath_p95_ms']:.2f} ms p95)",
        f"  Guard 3-Layer Shell + -enc AST: {m['guard_ast_3layer_p50_ms']:>6.2f} ms p50  ({m['guard_ast_3layer_p95_ms']:.2f} ms p95)",
        f"  Brief Context Distillation    : -{m['brief_savings_pct']:.1f}% bytes ({m['full_memory_md_bytes']:,} B -> {m['distilled_brief_bytes']:,} B)",
        f"  Compact `cm --help` Payload   : {m['cm_help_bytes']:>6d} B   (single-line JSON, <140 B budget)",
        f"  Dev Server 404 / 500 Fast-Fail: {m['fast_fail_404_ms']:>6d} ms (404) / {m['fast_fail_500_ms']} ms (500)  vs 60,000-90,000 ms hang",
        f"  Idle Curator Precheck         : {m['idle_precheck_ms']:>6.2f} ms  ({m['idle_precheck_tokens']} LLM tokens burned when clean)",
    ]
    return "\n".join(lines)


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="Run reproducible Huginn & Muninn local benchmarks")
    ap.add_argument("--cards", type=int, default=120, help="Number of synthetic architecture cards (default: 120)")
    ap.add_argument("--json", action="store_true", help="Emit JSON output")
    args = ap.parse_args(argv)

    rep = run_benchmarks(num_cards=max(10, args.cards))
    if args.json:
        print(json.dumps(rep, indent=2))
    else:
        print(_format_table(rep))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
