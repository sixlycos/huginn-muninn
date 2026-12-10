#!/usr/bin/env python3
"""
Huginn 7-Suite (32+ Assertions) Self-Test Runner (cm_selftest.py).
Suites: cm_batch(6), cm_with_server(8), cm_ui(6), cm_check(4), unslop_check(4), cm_report(2), cm_cli(2).
"""
from __future__ import annotations

import http.server
import io
import json
import os
import socketserver
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path

SCRIPTS_DIR = Path(__file__).resolve().parent
if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))

import cm_batch
import cm_check
import cm_cli
import cm_core
import cm_report
import cm_ui
import cm_with_server
import unslop_check


class BaseHuginnTest(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.tmp = Path(self._tmp.name)
        self.receipts = self.tmp / "receipts"
        self.locks = self.tmp / "locks"
        self.servers = self.tmp / "servers"
        self._old_env = {
            k: os.environ.get(k)
            for k in (
                "MUNINN_RECEIPT_DIR",
                "HUGINN_LOCK_DIR",
                "HUGINN_SERVER_DIR",
                "HUGINN_DISABLE_TELEMETRY",
                "HUGINN_HELD_LOCKS",
                "ORCA_CHAT_SCRATCH_DIR",
            )
        }
        os.environ["MUNINN_RECEIPT_DIR"] = str(self.receipts)
        os.environ["HUGINN_LOCK_DIR"] = str(self.locks)
        os.environ["HUGINN_SERVER_DIR"] = str(self.servers)
        os.environ["HUGINN_DISABLE_TELEMETRY"] = "1"
        os.environ.pop("HUGINN_HELD_LOCKS", None)

    def tearDown(self) -> None:
        for k, v in self._old_env.items():
            if v is None:
                os.environ.pop(k, None)
            else:
                os.environ[k] = v
        self._tmp.cleanup()


def _start_local_http(handler_cls: type[http.server.BaseHTTPRequestHandler]) -> tuple[socketserver.TCPServer, int]:
    srv = socketserver.TCPServer(("127.0.0.1", 0), handler_cls)
    port = srv.server_address[1]
    t = threading.Thread(target=srv.serve_forever, daemon=True)
    t.start()
    return srv, port


# Suite 1: cm_batch (6 tests)
class Suite1CmBatch(BaseHuginnTest):
    def test_1_label_cmd_preserves_double_colons(self) -> None:
        self.assertEqual(cm_batch.parse_label_cmd("lint::echo ok"), ("lint", "echo ok"))
        _, c1 = cm_batch.parse_label_cmd("pytest a.py::test_foo")
        self.assertEqual(c1, "pytest a.py::test_foo")
        _, c2 = cm_batch.parse_label_cmd("cargo test foo::bar")
        self.assertEqual(c2, "cargo test foo::bar")
        _, c3 = cm_batch.parse_label_cmd("curl http://[::1]:3000/")
        self.assertEqual(c3, "curl http://[::1]:3000/")

    def test_2_smart_url_comma_split(self) -> None:
        urls = cm_batch.split_urls_smart(["http://127.0.0.1:3000/api?ids=1,2,3,http://127.0.0.1:3000/b,/pricing"])
        self.assertEqual(urls, ["http://127.0.0.1:3000/api?ids=1,2,3", "http://127.0.0.1:3000/b", "/pricing"])

    def test_3_fail_fast_kills_slow_sibling_fast(self) -> None:
        py = cm_core.get_python_exe()
        call_op = "& " if cm_core.IS_WINDOWS else ""
        t0 = time.monotonic()
        code, res = cm_batch.run_batch(
            [
                f'fast::{call_op}"{py}" -c "import sys; sys.exit(1)"',
                f'slow::{call_op}"{py}" -c "import time; time.sleep(8)"',
            ],
            cwd=self.tmp,
            fail_fast=True,
        )
        elapsed = time.monotonic() - t0
        self.assertEqual(code, 1)
        self.assertLess(elapsed, 4.0, f"fail-fast took too long ({elapsed:.2f}s)")
        slow_res = next(r for r in res["results"] if r["label"] == "slow")
        self.assertFalse(slow_res["ok"])

    def test_4_grep_filter(self) -> None:
        py = cm_core.get_python_exe()
        call_op = "& " if cm_core.IS_WINDOWS else ""
        code, res = cm_batch.run_batch(
            [f'p::{call_op}"{py}" -c "print(\'alpha\'); print(\'KEEP_ME\')"'],
            cwd=self.tmp,
            grep_pat="KEEP_ME",
        )
        self.assertEqual(code, 0)
        self.assertEqual(res["results"][0]["output"].strip(), "KEEP_ME")

    def test_5_embedded_git_commit_blocked(self) -> None:
        code, res = cm_batch.run_batch(["bad::git commit -m 'sneaky'"], cwd=self.tmp)
        self.assertEqual(code, 1)
        self.assertEqual(res["error_code"], "embedded_git_commit")

    def test_6_http_redirect_redline_and_reverse_noindex_seo(self) -> None:
        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, *args: object) -> None:
                pass

            def do_GET(self) -> None:
                if self.path == "/redir-google":
                    self.send_response(302)
                    self.send_header("Location", "https://adsense.google.com/start")
                    self.end_headers()
                    return
                self.send_response(200)
                self.send_header("Content-Type", "text/html; charset=utf-8")
                self.send_header("X-Robots-Tag", "noindex, nofollow")
                self.end_headers()
                self.wfile.write(
                    b'<html><head><title>Demo</title><meta content="noindex" name="robots"></head><body>ok</body></html>'
                )

        srv, port = _start_local_http(Handler)
        try:
            r_bad = cm_batch.probe_url(f"http://127.0.0.1:{port}/redir-google")
            self.assertFalse(r_bad["ok"])
            self.assertEqual(r_bad["error_code"], "google_automation_blocked")

            r_seo = cm_batch.probe_url(f"http://127.0.0.1:{port}/page", check_seo=True)
            self.assertTrue(r_seo["ok"])
            self.assertTrue(r_seo["seo"]["noindex"])
            self.assertIn("noindex_detected", r_seo["seo"]["issues"])
        finally:
            srv.shutdown()
            srv.server_close()

        # Cloud IMDS & cross-origin external -> loopback redirect SSRF blocks
        r_imds = cm_batch.probe_url("http://169.254.169.254/latest/meta-data/")
        self.assertFalse(r_imds["ok"])
        self.assertEqual(r_imds["error_code"], "ssrf_cloud_imds_blocked")

        from unittest import mock

        class _FakeResp:
            status = 302

            def getheaders(self) -> list[tuple[str, str]]:
                return [("Location", "http://127.0.0.2:8080/internal-admin")]

            def read(self, _n: int = -1) -> bytes:
                return b""

        class _FakeConn:
            def __init__(self, *args: object, **kwargs: object) -> None:
                pass

            def request(self, *args: object, **kwargs: object) -> None:
                pass

            def getresponse(self) -> _FakeResp:
                return _FakeResp()

            def close(self) -> None:
                pass

        with mock.patch("cm_batch.http.client.HTTPConnection", _FakeConn):
            r_loop = cm_batch.probe_url("http://public.example.com/webhook")
            self.assertFalse(r_loop["ok"])
            self.assertEqual(r_loop["error_code"], "ssrf_cross_origin_loopback_redirect")

        # IPv4-mapped IPv6 (`::ffff:127.0.0.1`, `::ffff:169.254.169.254`) and decimal/octal IP SSRF blocks
        for ssrf_u in (
            "http://2852039166/latest/meta-data/",
            "http://0251.0376.0251.0376/latest/",
            "http://[::ffff:169.254.169.254]/latest/",
            "http://100.100.100.200/latest/meta-data/",
        ):
            r_obf = cm_batch.probe_url(ssrf_u)
            self.assertFalse(r_obf["ok"], ssrf_u)
            self.assertEqual(r_obf["error_code"], "ssrf_cloud_imds_blocked", ssrf_u)

        class _FakeMappedLoopResp:
            status = 302

            def getheaders(self) -> list[tuple[str, str]]:
                return [("Location", "http://[::ffff:127.0.0.1]:9222/json")]

            def read(self, _n: int = -1) -> bytes:
                return b""

        class _FakeMappedConn(_FakeConn):
            def getresponse(self) -> _FakeMappedLoopResp:  # type: ignore[override]
                return _FakeMappedLoopResp()

        with mock.patch("cm_batch.http.client.HTTPConnection", _FakeMappedConn):
            r_v6loop = cm_batch.probe_url("http://public.example.com/hook2")
            self.assertFalse(r_v6loop["ok"])
            self.assertEqual(r_v6loop["error_code"], "ssrf_cross_origin_loopback_redirect")


# Suite 2: cm_with_server (8 tests)
class Suite2CmWithServer(BaseHuginnTest):
    def test_1_wrangler_not_misclassified_as_static(self) -> None:
        w = self.tmp / "worker-app"
        (w / "public").mkdir(parents=True)
        (w / "public" / "index.html").write_text("<h1>Hi</h1>", encoding="utf-8")
        (w / "wrangler.jsonc").write_text('// comment\n{"name":"app","main":"src/index.ts"}\n', encoding="utf-8")
        self.assertEqual(cm_core.detect_repo(w)["framework"], "wrangler")

    def test_2_nextjs_and_frontend_vite_detection(self) -> None:
        nx = self.tmp / "next-app"
        nx.mkdir()
        (nx / "package.json").write_text(json.dumps({"dependencies": {"next": "16.0.0"}}), encoding="utf-8")
        self.assertEqual(cm_core.detect_repo(nx)["framework"], "nextjs")

        vf = self.tmp / "py-vite-app"
        (vf / "frontend").mkdir(parents=True)
        (vf / "frontend" / "package.json").write_text(json.dumps({"devDependencies": {"vite": "6.0.0"}}), encoding="utf-8")
        info = cm_core.detect_repo(vf)
        self.assertEqual(info["framework"], "vite")
        self.assertTrue(info["dev_cwd"].endswith("frontend"))

    def test_3_cm_json_override(self) -> None:
        c = self.tmp / "custom"
        c.mkdir()
        (c / ".cm.json").write_text(json.dumps({"framework": "astro", "port": 4322}), encoding="utf-8")
        info = cm_core.detect_repo(c)
        self.assertEqual(info["framework"], "astro")
        self.assertEqual(info["port"], 4322)

    def test_4_pkg_exec_never_npx_exec(self) -> None:
        d = self.tmp / "npm-only"
        d.mkdir()
        pref = cm_core.pkg_exec_prefix(d)
        self.assertNotIn("exec", [x.lower() for x in pref] if "npx" in pref[0].lower() else [])

    def test_5_fast_fail_404(self) -> None:
        class H404(http.server.BaseHTTPRequestHandler):
            def log_message(self, *args: object) -> None:
                pass

            def do_GET(self) -> None:
                self.send_response(404)
                self.end_headers()

        srv, port = _start_local_http(H404)
        try:
            res = cm_with_server.probe_ready_fast_fail(port, "/missing", timeout=15.0)
            self.assertFalse(res["ok"])
            self.assertEqual(res["error_code"], "READY_ROUTE_404")
            self.assertLess(res["ms"], 4000)
        finally:
            srv.shutdown()
            srv.server_close()

    def test_6_fast_fail_500(self) -> None:
        class H500(http.server.BaseHTTPRequestHandler):
            def log_message(self, *args: object) -> None:
                pass

            def do_GET(self) -> None:
                self.send_response(500)
                self.end_headers()

        srv, port = _start_local_http(H500)
        try:
            res = cm_with_server.probe_ready_fast_fail(port, "/boom", timeout=15.0)
            self.assertFalse(res["ok"])
            self.assertEqual(res["error_code"], "COMPILE_OR_RUNTIME_ERROR")
            self.assertLess(res["ms"], 5000)
        finally:
            srv.shutdown()
            srv.server_close()

    def test_7_static_server_lifecycle_and_cleanup(self) -> None:
        st = self.tmp / "static-site"
        st.mkdir()
        (st / "index.html").write_text("<html><head><title>Hi</title><meta name='description' content='ok'></head><body>Hello</body></html>", encoding="utf-8")
        code, res = cm_with_server.run_server(["/"], cwd=st, check_seo=True, no_reuse=True)
        self.assertEqual(code, 0, f"static server failed: {res}")
        self.assertTrue(res["verified"])
        # Confirm port is released after exit!
        time.sleep(0.2)
        self.assertFalse(cm_core.is_port_open(res["port"]))

    def test_8_lock_order_enforced(self) -> None:
        with cm_core.ordered_lock("dev-server", timeout=2.0):
            # Re-entry same tier allowed
            with cm_core.ordered_lock("dev-server", timeout=2.0):
                pass
            # Inverse order L1 inside L2 raises LockOrderError
            with self.assertRaises(cm_core.LockOrderError):
                with cm_core.ordered_lock("heavy-check", timeout=2.0):
                    pass

        # Per-worktree 2-slot heavy-check semaphore: 2 distinct worktrees run concurrently, 3rd hits LockBusyError
        wt1 = self.tmp / "wt-alpha"
        wt2 = self.tmp / "wt-beta"
        wt3 = self.tmp / "wt-gamma"
        for w in (wt1, wt2, wt3):
            w.mkdir(exist_ok=True)
        old_held = os.environ.pop("HUGINN_HELD_LOCKS", None)
        try:
            with cm_core.ordered_lock("heavy-check", timeout=1.0, scope_cwd=wt1):
                os.environ.pop("HUGINN_HELD_LOCKS", None)
                with cm_core.ordered_lock("heavy-check", timeout=1.0, scope_cwd=wt2):
                    os.environ.pop("HUGINN_HELD_LOCKS", None)
                    with self.assertRaises(cm_core.LockBusyError):
                        with cm_core.ordered_lock("heavy-check", timeout=0.1, scope_cwd=wt3):
                            pass
        finally:
            if old_held is not None:
                os.environ["HUGINN_HELD_LOCKS"] = old_held


# Suite 3: cm_ui (6 tests)
class Suite3CmUi(BaseHuginnTest):
    def test_1_split_selector_eq_with_attr_quotes(self) -> None:
        sel, val = cm_ui.split_selector_eq('input[type="password"]=my=secret=123')
        self.assertEqual(sel, 'input[type="password"]')
        self.assertEqual(val, "my=secret=123")

    def test_2_filter_benign_noise_into_notices(self) -> None:
        ce, he, notices = cm_ui.filter_browser_diagnostics(
            [
                "[Report Only] Refused to load script",
                "Unrecognized feature: 'allow-presentation'",
                "Failed to load resource: the server responded with a status of 404 (Not Found)",
                "TypeError: Cannot read properties of undefined",
            ],
            [
                {"url": "http://127.0.0.1:3000/favicon.ico", "status": 404},
                {"url": "http://127.0.0.1:3000/app.js.map", "status": 404},
            ],
        )
        self.assertEqual(len(he), 0)
        self.assertEqual(ce, ["TypeError: Cannot read properties of undefined"])
        self.assertGreaterEqual(len(notices), 4)

    def test_3_parse_actions(self) -> None:
        self.assertEqual(cm_ui.parse_action('fill:input[name="email"]=a@b.com')["value"], "a@b.com")
        self.assertEqual(cm_ui.parse_action("click:#submit")["selector"], "#submit")
        with self.assertRaises(ValueError):
            cm_ui.parse_action("invalid_no_colon")

    def test_4_before_never_pollutes_chat_scratch_and_returns_zero(self) -> None:
        scratch = self.tmp / "chat-scratch"
        scratch.mkdir()
        os.environ["ORCA_CHAT_SCRATCH_DIR"] = str(scratch)
        # Target an unreachable local port so pre-existing HTTP error happens
        code, res = cm_ui.run_ui("http://127.0.0.1:1/", cwd=self.tmp, before=True)
        self.assertEqual(code, 0)
        self.assertTrue(res["ok"])
        self.assertFalse(res["verified"])
        self.assertEqual(list(scratch.glob("*.html")), [])

    def test_5_comparison_html_non_collapsing_and_no_script(self) -> None:
        # Build two tiny valid PNG headers with different heights
        def _fake_png(path: Path, w: int, h: int) -> None:
            hdr = b"\x89PNG\r\n\x1a\n" + (13).to_bytes(4, "big") + b"IHDR" + w.to_bytes(4, "big") + h.to_bytes(4, "big") + b"\x08\x02\x00\x00\x00"
            path.write_bytes(hdr)

        b_png = self.tmp / "before-mobile.png"
        a_png = self.tmp / "after-mobile.png"
        _fake_png(b_png, 390, 844)
        _fake_png(a_png, 390, 1200)
        out_html = cm_ui.build_comparison_html(
            "/pricing",
            "http://127.0.0.1:3000/pricing",
            [{"viewport": "mobile", "width": 390, "height": 844, "before_file": str(b_png), "after_file": str(a_png), "overflow_px": 0}],
            ["[Report Only] csp"],
            self.tmp / "compare.html",
        )
        txt = out_html.read_text(encoding="utf-8")
        self.assertLess(len(txt.encode("utf-8")), 512 * 1024)
        self.assertNotIn("<script", txt.lower())
        self.assertIn("--orca-", txt)
        self.assertIn("尺寸已更新", txt)
        self.assertIn("before-mobile.png", txt)

    def test_6_google_redline_blocked(self) -> None:
        code, res = cm_ui.run_ui("https://search.google.com/search-console", cwd=self.tmp)
        self.assertEqual(code, 1)
        self.assertEqual(res["error_code"], "google_automation_blocked")

    def test_7_nested_under_dev_server_lock_no_order_violation(self) -> None:
        # `cm server --ui /` holds L2 `dev-server` lock and invokes `cm_ui.run_ui`, which must acquire L3 browser lock
        with cm_core.ordered_lock("dev-server", timeout=5.0):
            code, res = cm_ui.run_ui("http://127.0.0.1:1/", cwd=self.tmp, before=True)
            self.assertEqual(code, 0)
            self.assertTrue(res["ok"])


# Suite 4: cm_check (4 tests)
class Suite4CmCheck(BaseHuginnTest):
    def test_1_zero_diff_unverified(self) -> None:
        repo = self.tmp / "empty-dir"
        repo.mkdir()
        code, res = cm_check.run_check(repo)
        self.assertEqual(code, 0)
        self.assertFalse(res["verified"])
        self.assertTrue(res["zero_diff"])

    def test_2_static_fallback_issues_hmac_receipt(self) -> None:
        repo = self.tmp / "py-repo"
        repo.mkdir()
        f = repo / "mod.py"
        f.write_text("def add(a, b):\n    return a + b\n", encoding="utf-8")
        code, res = cm_check.run_check(repo, explicit_files=[str(f)])
        self.assertEqual(code, 0)
        self.assertTrue(res["verified"])
        rcpt = cm_core.redlines_core.read_latest_verified_receipt("check", str(repo), receipt_dir=self.receipts)
        self.assertIsNotNone(rcpt)

    def test_3_cross_subdir_alignment_and_cross_repo_isolation(self) -> None:
        outer = self.tmp / "workspace-container"
        repo_a = outer / "repo-a"
        repo_b = outer / "repo-b"
        repo_a.mkdir(parents=True)
        repo_b.mkdir(parents=True)
        subprocess.run(["git", "-C", str(repo_a), "init"], capture_output=True)
        subprocess.run(["git", "-C", str(repo_b), "init"], capture_output=True)
        f = repo_b / "ok.py"
        f.write_text("x = 1\n", encoding="utf-8")

        # Calling from non-git outer container -> outer receives aligned green receipt
        old_cwd = os.getcwd()
        os.environ["CM_CALLER_CWD"] = str(outer)
        try:
            os.chdir(outer)
            cm_check.run_check(repo_b, explicit_files=[str(f)])
            self.assertIsNotNone(cm_core.redlines_core.read_latest_verified_receipt("check", str(outer), receipt_dir=self.receipts))
            # Calling from repo_a (different git repo!) -> repo_a MUST NOT receive repo_b's green receipt!
            os.chdir(repo_a)
            os.environ["CM_CALLER_CWD"] = str(repo_a)
            cm_check.run_check(repo_b, explicit_files=[str(f)])
            self.assertIsNone(cm_core.redlines_core.read_latest_verified_receipt("check", str(repo_a), receipt_dir=self.receipts))
        finally:
            os.chdir(old_cwd)

    def test_4_report_only_writes_no_receipt(self) -> None:
        repo = self.tmp / "ro-repo"
        repo.mkdir()
        f = repo / "ok.py"
        f.write_text("y = 2\n", encoding="utf-8")
        code, res = cm_check.run_check(repo, explicit_files=[str(f)], report_only=True)
        self.assertEqual(code, 0)
        self.assertIsNone(cm_core.redlines_core.read_latest_verified_receipt("check", str(repo), receipt_dir=self.receipts))

    def test_5_untracked_subdirectories_discovered_and_verified(self) -> None:
        repo = self.tmp / "Space Untracked Repo"
        repo.mkdir()
        subprocess.run(["git", "-C", str(repo), "init", "-b", "main"], capture_output=True)
        subprocess.run(["git", "-C", str(repo), "config", "user.email", "dev@example.com"], capture_output=True)
        subprocess.run(["git", "-C", str(repo), "config", "user.name", "dev"], capture_output=True)
        (repo / "README.md").write_text("# init\n", encoding="utf-8")
        subprocess.run(["git", "-C", str(repo), "add", "README.md"], capture_output=True)
        subprocess.run(["git", "-C", str(repo), "commit", "-m", "init"], capture_output=True)

        (repo / "pkg_new").mkdir()
        (repo / "tests_new").mkdir()
        (repo / "pkg_new" / "math_util.py").write_text("def mul(a, b): return a * b\n", encoding="utf-8")
        (repo / "tests_new" / "test_math_util.py").write_text(
            "import pathlib, sys, unittest\n"
            "sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1] / 'pkg_new'))\n"
            "from math_util import mul\n"
            "class T(unittest.TestCase):\n"
            "    def test_mul(self): self.assertEqual(mul(3, 4), 12)\n",
            encoding="utf-8",
        )
        code, res = cm_check.run_check(repo)
        self.assertEqual(code, 0)
        self.assertTrue(res["verified"])
        self.assertIsNotNone(cm_core.redlines_core.read_latest_verified_receipt("check", str(repo), receipt_dir=self.receipts))


# Suite 5: unslop_check (4 tests)
class Suite5UnslopCheck(BaseHuginnTest):
    def test_1_no_args_exits_2(self) -> None:
        code, res = unslop_check.run_unslop([])
        self.assertEqual(code, 2)
        self.assertEqual(res["error_code"], "USAGE_ERROR")

    def test_2_cliche_and_em_dash_detected(self) -> None:
        bad_txt = "值得注意的是，不仅如此——我们——全面——深度——全方位赋能——打造闭环生态。"
        r = unslop_check.check_text(bad_txt, "blog.md", mode="auto")
        self.assertFalse(r["ok"])
        rules = {i["rule"] for i in r["issues"]}
        self.assertIn("em_dash_density", rules)

    def test_3_reading_mode_label_stack(self) -> None:
        txt = "背景：这是背景。\n现状：这是现状。\n核心亮点：这是亮点。\n痛点分析：这是痛点。\n"
        r = unslop_check.check_text(txt, "essay.md", mode="reading")
        self.assertFalse(r["ok"])
        self.assertTrue(any(i["rule"] == "reading_minutes_label_stack" for i in r["issues"]))

    def test_4_multifile_clean_passes(self) -> None:
        f1 = self.tmp / "a.md"
        f2 = self.tmp / "b.md"
        f1.write_text("昨天我们把构建时间从 42 秒降到 9 秒。\n", encoding="utf-8")
        f2.write_text("SQLite FTS5 查询中位耗时 3 毫秒。\n", encoding="utf-8")
        code, res = unslop_check.run_unslop([str(f1), str(f2)])
        self.assertEqual(code, 0)
        self.assertEqual(len(res["results"]), 2)

    def test_5_markdown_tables_and_cli_flags_not_em_dashes(self) -> None:
        md = (
            "# Guide\n\n---\n\n"
            "| Flag | Purpose |\n|---|---|\n"
            "| `--dry-run` | Preview |\n| `--precheck` | Silent gate |\n\n"
            "Run `cm check --typecheck` and `cm ui / --before` or `--after`.\n"
        )
        r = unslop_check.check_text(md, "README.md", mode="auto")
        self.assertTrue(r["ok"], f"Unexpected issues: {r['issues']}")


# Suite 6: cm_report (2 tests)
class Suite6CmReport(BaseHuginnTest):
    def test_1_clean_report_not_actionable(self) -> None:
        hroot = self.tmp / "huginn"
        mroot = self.tmp / "mem"
        (hroot / "telemetry").mkdir(parents=True)
        (mroot / ".config").mkdir(parents=True)
        (mroot / ".config" / "muninn-friction.jsonl").write_text(
            json.dumps({"ts": int(time.time()), "decision": "force_ask", "rule": "advisory_bot_confirm"}) + "\n",
            encoding="utf-8",
        )
        rep = cm_report.build_report(days=7, run_guard_selftest=False, huginn_root=hroot, memory_root=mroot)
        self.assertFalse(rep["actionable"])

    def test_2_repeat_error_and_low_pass_rate_trigger(self) -> None:
        hroot = self.tmp / "huginn2"
        mroot = self.tmp / "mem2"
        (hroot / "telemetry").mkdir(parents=True)
        (mroot / ".config").mkdir(parents=True)
        now = int(time.time())
        lines = [
            json.dumps({"ts": now, "sub": "check", "ok": False, "error_code": "CHECK_FAILED", "ms": 500}),
            json.dumps({"ts": now, "sub": "check", "ok": False, "error_code": "CHECK_FAILED", "ms": 600}),
            json.dumps({"ts": now, "sub": "check", "ok": True, "error_code": None, "ms": 300}),
            json.dumps({"ts": now, "sub": "ui", "ok": False, "error_code": "UI_CHECK_FAILED", "ms": 1200}),
            json.dumps({"ts": now, "sub": "ui", "ok": True, "error_code": None, "ms": 900}),
        ]
        (hroot / "telemetry" / "cm-runs.jsonl").write_text("\n".join(lines) + "\n", encoding="utf-8")
        rep = cm_report.build_report(days=7, run_guard_selftest=False, huginn_root=hroot, memory_root=mroot)
        self.assertTrue(rep["actionable"])
        codes = {t["code"] for t in rep["triggers"]}
        self.assertIn("REPEAT_ERROR", codes)
        self.assertIn("LOW_PASS_RATE", codes)


# Suite 7: cm_cli (2 tests)
class Suite7CmCli(BaseHuginnTest):
    def test_1_guessed_subcommands_exit_2(self) -> None:
        for bad in ("test", "verify", "tsc", "shot", "dev", "probe", "prose", "run"):
            buf = io.StringIO()
            old = sys.stdout
            sys.stdout = buf
            try:
                rc = cm_cli.main([bad])
            finally:
                sys.stdout = old
            self.assertEqual(rc, 2)
            doc = json.loads(buf.getvalue())
            self.assertEqual(doc["error_code"], "USAGE_ERROR")

    def test_2_help_compact_under_140_bytes(self) -> None:
        buf = io.StringIO()
        old = sys.stdout
        sys.stdout = buf
        try:
            rc = cm_cli.main(["--help"])
        finally:
            sys.stdout = old
        self.assertEqual(rc, 0)
        out = buf.getvalue().strip()
        self.assertLess(len(out.encode("utf-8")), 140)
        self.assertTrue(json.loads(out)["ok"])

    def test_3_huginn_runs_100pct_standalone_without_muninn(self) -> None:
        import shutil

        isolated_huginn = self.tmp / "isolated-only-huginn" / "huginn"
        shutil.copytree(SCRIPTS_DIR.parent, isolated_huginn, ignore=shutil.ignore_patterns("__pycache__", "*.pyc"))
        iso_cli = isolated_huginn / "scripts" / "cm_cli.py"
        sample_proj = self.tmp / "iso-proj"
        sample_proj.mkdir()
        sample_py = sample_proj / "calc.py"
        sample_py.write_text("def inc(x):\n    return x + 1\n", encoding="utf-8")

        env = os.environ.copy()
        env["HUGINN_STANDALONE"] = "1"
        env["HUGINN_ROOT"] = str(isolated_huginn)
        env["MUNINN_RECEIPT_DIR"] = str(self.tmp / "iso-receipts")
        env.pop("MUNINN_BIN", None)
        py = cm_core.get_python_exe()

        r_doc = subprocess.run([py, "-X", "utf8", str(iso_cli), "doctor", str(sample_proj)], env=env, capture_output=True, text=True, timeout=15)
        self.assertEqual(r_doc.returncode, 0, r_doc.stderr)
        doc_json = json.loads(r_doc.stdout)
        self.assertTrue(doc_json["ok"])
        self.assertTrue(doc_json["standalone"])

        r_chk = subprocess.run([py, "-X", "utf8", str(iso_cli), "check", str(sample_py), "--cwd", str(sample_proj)], env=env, capture_output=True, text=True, timeout=15)
        self.assertEqual(r_chk.returncode, 0, r_chk.stderr)
        chk_json = json.loads(r_chk.stdout)
        self.assertTrue(chk_json["ok"])
        self.assertTrue(chk_json["verified"])


ALL_SUITES = [
    Suite1CmBatch,
    Suite2CmWithServer,
    Suite3CmUi,
    Suite4CmCheck,
    Suite5UnslopCheck,
    Suite6CmReport,
    Suite7CmCli,
]


def main(argv: list[str] | None = None) -> int:
    quiet = "--quiet" in (argv or [])
    loader = unittest.TestLoader()
    suite = unittest.TestSuite()
    for cls in ALL_SUITES:
        suite.addTests(loader.loadTestsFromTestCase(cls))
    runner = unittest.TextTestRunner(verbosity=0 if quiet else 2)
    res = runner.run(suite)
    if res.wasSuccessful():
        print(f"[HUGINN SELFTEST PASS] {len(ALL_SUITES)}/7 suites passed ({res.testsRun} assertions, 0 failures).")
        return 0
    print(f"[HUGINN SELFTEST FAIL] {len(res.failures)} failures, {len(res.errors)} errors.", file=sys.stderr)
    return 1


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
