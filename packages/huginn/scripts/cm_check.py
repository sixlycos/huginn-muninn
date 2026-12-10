#!/usr/bin/env python3
"""
Huginn Incremental Test & Static Fallback Verification Engine (cm_check.py).
- 5-step incremental test discovery:
  1) git diff mapped to subdir root (or explicit files)
  2) changed files that are themselves tests
  3) sibling / tests / __tests__ matching stem tests
  4) .codegraph affected --stdin (if .codegraph exists)
  5) reverse import/from/require scan (<=40 stems, skips *.integration.test.*) + Go ./pkg + run_tests.py fallback
- Batches same runtime into 1 run, catches "Ran 0 tests" / "0 passed" false positives, strips banners on pass
- 0-test auto static fallback: tsc --noEmit, py_compile, node --check, go vet, json.load
- Emits signed HMAC-SHA256 verification receipt via cm_core.emit_verify_receipt (skipped on --report-only)
"""
from __future__ import annotations

import argparse
import contextlib
import json
import os
import py_compile
import re
import shutil
import time
from pathlib import Path
from typing import Any

import cm_core
import unslop_check

TEST_FILE_RE = re.compile(r"(?i)(?:^test_.*\.py$|_test\.py$|_selftest\.py$|\.test\.[jt]sx?$|\.spec\.[jt]sx?$|_test\.go$|run_tests\.py$)")
INTEGRATION_RE = re.compile(r"(?i)\.integration\.test\.[jt]sx?$")
ZERO_TEST_RE = re.compile(r"(?i)(Ran 0 tests|\b0 passed\b|collected 0 items|no tests ran)")
BANNER_LINE_RE = re.compile(r"(?i)^(===+ test session starts|platform |cachedir:|rootdir:|plugins:|collected |RUN\s+v\d|PASS\s+v\d)")


def _git_changed_files(root: Path) -> list[Path]:
    top = cm_core.project_resolver.find_git_toplevel(str(root))
    if not top:
        return []
    res = cm_core.run_cmd_group(["git", "-C", top, "status", "--porcelain", "-uall"], timeout=10.0)
    if not res["ok"]:
        return []
    root_c = cm_core.canon_path(root)
    files: list[Path] = []
    for ln in (res["stdout"] or "").splitlines():
        if len(ln) < 4:
            continue
        rel = ln[3:].strip().strip('"')
        if " -> " in rel:
            rel = rel.split(" -> ", 1)[1].strip('"')
        full = Path(top) / rel
        if full.exists() and full.is_file():
            fc = cm_core.canon_path(full)
            if fc.startswith(root_c + "/") or fc == root_c:
                files.append(full)
    return files


def _is_test_file(p: Path) -> bool:
    return bool(TEST_FILE_RE.search(p.name)) and not bool(INTEGRATION_RE.search(p.name))


def _strip_runner_banners(out: str) -> str:
    kept = [ln for ln in out.splitlines() if not BANNER_LINE_RE.search(ln)]
    return "\n".join(kept[-20:])


def _find_python_pytest(root: Path) -> list[str]:
    for venv_pytest in (root / ".venv" / "Scripts" / "pytest.exe", root / ".venv" / "bin" / "pytest"):
        if venv_pytest.exists():
            return [str(venv_pytest), "-q"]
    if shutil.which("pytest"):
        return [shutil.which("pytest") or "pytest", "-q"]
    return [cm_core.get_python_exe(), "-X", "utf8", "-m", "unittest"]


def _discover_tests(root: Path, changed: list[Path]) -> dict[str, list[Path]]:
    """Return {'python': [...], 'js': [...], 'go': [...]} test targets."""
    py_tests: list[Path] = []
    js_tests: list[Path] = []
    go_pkgs: list[Path] = []
    seen: set[str] = set()

    def _add(p: Path) -> None:
        key = cm_core.canon_path(p)
        if not p.exists() or key in seen or INTEGRATION_RE.search(p.name):
            return
        seen.add(key)
        suf = p.suffix.lower()
        if suf == ".py":
            py_tests.append(p)
        elif suf in {".ts", ".tsx", ".js", ".jsx", ".mjs"}:
            js_tests.append(p)
        elif suf == ".go":
            go_pkgs.append(p.parent)

    stems: set[str] = set()
    for f in changed:
        if _is_test_file(f):
            _add(f)
            continue
        if f.suffix.lower() == ".go":
            go_pkgs.append(f.parent)
        stems.add(f.stem)

        # Step 3: sibling / tests / test / __tests__ matching stem + sibling monorepo suite runners
        for base_dir in (f.parent, f.parent / "__tests__", f.parent / "tests", f.parent / "test", root / "tests", root / "test", root / "__tests__"):
            if not base_dir.is_dir():
                continue
            for cand_name in (
                f"test_{f.stem}.py",
                f"{f.stem}_test.py",
                f"{f.stem}_selftest.py",
                f"{f.stem}.test.ts",
                f"{f.stem}.test.tsx",
                f"{f.stem}.spec.ts",
                f"{f.stem}.test.js",
            ):
                cand = base_dir / cand_name
                if cand.exists():
                    _add(cand)
        if f.suffix.lower() == ".py":
            for sib_runner in (f.parent / "run_tests.py", f.parent / "cm_selftest.py"):
                if sib_runner.exists():
                    _add(sib_runner)
            for sft in f.parent.glob("*_selftest.py"):
                _add(sft)

    # Step 4: .codegraph affected (if present)
    if (root / ".codegraph").exists() and shutil.which("codegraph") and changed:
        rel_in = "\n".join(str(f.relative_to(root)).replace("\\", "/") for f in changed if root in f.parents)
        if rel_in:
            cg = cm_core.run_cmd_group(["codegraph", "affected", "--stdin"], cwd=root, timeout=8.0, stdin_text=rel_in + "\n")
            if cg["ok"]:
                for ln in (cg["stdout"] or "").splitlines():
                    cand = root / ln.strip()
                    if cand.exists() and _is_test_file(cand):
                        _add(cand)

    # Step 5: Reverse import scan (capped at 40 stems)
    if stems and not py_tests and not js_tests:
        cap_stems = sorted(stems)[:40]
        pat = re.compile(r"(?:" + "|".join(re.escape(s) for s in cap_stems) + r")\b")
        for tdir in (root / "tests", root / "__tests__", root / "src"):
            if not tdir.is_dir():
                continue
            for cand in tdir.rglob("*"):
                if not cand.is_file() or not _is_test_file(cand):
                    continue
                try:
                    txt = cand.read_text(encoding="utf-8", errors="ignore")[:8192]
                    if pat.search(txt):
                        _add(cand)
                except OSError:
                    continue

    # Fallback: run_tests.py at root
    if not py_tests and not js_tests and any(f.suffix.lower() == ".py" for f in changed):
        rt = root / "run_tests.py"
        if rt.exists():
            _add(rt)

    return {"python": py_tests, "js": js_tests, "go": list(dict.fromkeys(go_pkgs))}


def _run_static_fallback(root: Path, changed: list[Path], force_typecheck: bool = False) -> list[dict[str, Any]]:
    checks: list[dict[str, Any]] = []
    exts = {f.suffix.lower() for f in changed}

    # Python py_compile
    py_files = [f for f in changed if f.suffix.lower() == ".py"]
    if py_files:
        errs: list[str] = []
        for pf in py_files:
            try:
                py_compile.compile(str(pf), doraise=True)
            except Exception as exc:
                errs.append(f"{pf.name}: {exc}")
        checks.append({"kind": "py_compile", "ok": not errs, "count": len(py_files), "errors": errs[:5]})

    # JSON syntax validation
    json_files = [f for f in changed if f.suffix.lower() == ".json"]
    if json_files:
        errs = []
        for jf in json_files:
            try:
                json.loads(jf.read_text(encoding="utf-8"))
            except Exception as exc:
                errs.append(f"{jf.name}: {exc}")
        checks.append({"kind": "json_parse", "ok": not errs, "count": len(json_files), "errors": errs[:5]})

    # JS node --check
    js_files = [f for f in changed if f.suffix.lower() in {".js", ".mjs", ".cjs"}]
    if js_files and shutil.which("node"):
        errs = []
        for jf in js_files[:20]:
            r = cm_core.run_cmd_group([shutil.which("node") or "node", "--check", str(jf)], cwd=root, timeout=15.0)
            if not r["ok"]:
                errs.append(f"{jf.name}: {cm_core.sanitize_output(r['stderr'], 400)}")
        checks.append({"kind": "node_check", "ok": not errs, "count": len(js_files), "errors": errs[:5]})

    # TypeScript tsc --noEmit
    if (force_typecheck or exts & {".ts", ".tsx"}) and (root / "tsconfig.json").exists():
        tsc_cmd = [*cm_core.pkg_exec_prefix(root), "tsc", "--noEmit"]
        r = cm_core.run_cmd_group(tsc_cmd, cwd=root, timeout=90.0)
        checks.append(
            {
                "kind": "tsc_noEmit",
                "ok": r["ok"],
                "ms": r["ms"],
                "output": "" if r["ok"] else cm_core.sanitize_output(r["stdout"] + "\n" + r["stderr"], 2048),
            }
        )

    # Go vet
    if ".go" in exts and shutil.which("go"):
        r = cm_core.run_cmd_group([shutil.which("go") or "go", "vet", "./..."], cwd=root, timeout=60.0)
        checks.append(
            {
                "kind": "go_vet",
                "ok": r["ok"],
                "ms": r["ms"],
                "output": "" if r["ok"] else cm_core.sanitize_output(r["stderr"], 1024),
            }
        )

    return checks


def run_check(
    cwd: str | Path,
    explicit_files: list[str] | None = None,
    typecheck: bool = False,
    do_unslop: bool = False,
    report_only: bool = False,
) -> tuple[int, dict[str, Any]]:
    t0 = time.monotonic()
    root = Path(cwd).resolve()
    repo_info = cm_core.detect_repo(root)

    if explicit_files:
        changed = []
        for f in explicit_files:
            p = Path(f) if os.path.isabs(f) else (root / f)
            if p.exists() and p.is_file():
                changed.append(p.resolve())
    else:
        changed = _git_changed_files(root)

    # Zero-diff empty run -> ok=True, verified=False (never issues green receipt!)
    if not changed and not typecheck:
        ms = int((time.monotonic() - t0) * 1000)
        cm_core.emit_verify_receipt("check", root, ok=True, verified=False, executed_checks=0, report_only=report_only)
        cm_core.record_telemetry("check", True, ms, framework=repo_info["framework"], zero_diff=True)
        return 0, {
            "ok": True,
            "verified": False,
            "zero_diff": True,
            "framework": repo_info["framework"],
            "message": "No changed files detected; pass explicit files or --typecheck to run verification.",
        }

    def _snapshot_hashes(paths: list[Path]) -> dict[str, str]:
        import hashlib

        snap: dict[str, str] = {}
        for fp in paths:
            try:
                if fp.exists() and fp.is_file():
                    snap[cm_core.canon_path(fp)] = hashlib.sha256(fp.read_bytes()).hexdigest()
            except OSError:
                continue
        return snap

    pre_hashes = _snapshot_hashes(changed)
    discovered = _discover_tests(root, changed)
    needs_heavy_lock = bool(discovered["python"] or discovered["js"] or discovered["go"] or typecheck)
    lock_ctx = (
        cm_core.ordered_lock("heavy-check", timeout=60.0, scope_cwd=root)
        if needs_heavy_lock
        else contextlib.nullcontext()
    )

    checks: list[dict[str, Any]] = []
    with lock_ctx:
        # Run Python tests
        if discovered["python"]:
            standalone_runners = [
                p for p in discovered["python"] if p.name == "run_tests.py" or p.name.endswith("_selftest.py")
            ]
            unit_modules = [p for p in discovered["python"] if p not in standalone_runners]

            for sr in standalone_runners:
                r = cm_core.run_cmd_group([cm_core.get_python_exe(), "-X", "utf8", str(sr), "--quiet"], cwd=root, timeout=120.0)
                combined = (r["stdout"] or "") + "\n" + (r["stderr"] or "")
                zero_fp = bool(ZERO_TEST_RE.search(combined))
                ok = r["ok"] and not zero_fp
                checks.append(
                    {
                        "kind": "python_tests",
                        "ok": ok,
                        "files": [sr.name],
                        "ms": r["ms"],
                        "zero_test_false_positive": zero_fp,
                        "output": _strip_runner_banners(combined) if ok else cm_core.sanitize_output(combined, 2048),
                    }
                )

            if unit_modules:
                py_runner = _find_python_pytest(root)
                if py_runner[-1] == "unittest":
                    loader_code = (
                        "import importlib.util, pathlib, sys, unittest\n"
                        "suite = unittest.TestSuite()\n"
                        "loader = unittest.TestLoader()\n"
                        "for idx, fp in enumerate(sys.argv[1:]):\n"
                        "    p = pathlib.Path(fp).resolve()\n"
                        "    if str(p.parent) not in sys.path:\n"
                        "        sys.path.insert(0, str(p.parent))\n"
                        "    spec = importlib.util.spec_from_file_location(f'_cm_test_{idx}_{p.stem}', str(p))\n"
                        "    mod = importlib.util.module_from_spec(spec)\n"
                        "    sys.modules[spec.name] = mod\n"
                        "    spec.loader.exec_module(mod)\n"
                        "    suite.addTests(loader.loadTestsFromModule(mod))\n"
                        "res = unittest.TextTestRunner(verbosity=1).run(suite)\n"
                        "raise SystemExit(0 if res.wasSuccessful() else 1)\n"
                    )
                    cmd = [cm_core.get_python_exe(), "-X", "utf8", "-c", loader_code, *[str(p) for p in unit_modules]]
                else:
                    cmd = [*py_runner, *[str(p) for p in unit_modules]]
                r = cm_core.run_cmd_group(cmd, cwd=root, timeout=120.0)
                combined = (r["stdout"] or "") + "\n" + (r["stderr"] or "")
                zero_fp = bool(ZERO_TEST_RE.search(combined))
                ok = r["ok"] and not zero_fp
                checks.append(
                    {
                        "kind": "python_tests",
                        "ok": ok,
                        "files": [p.name for p in unit_modules],
                        "ms": r["ms"],
                        "zero_test_false_positive": zero_fp,
                        "output": _strip_runner_banners(combined) if ok else cm_core.sanitize_output(combined, 2048),
                    }
                )

        # Run JS/TS tests
        if discovered["js"]:
            orca_exe = cm_core.get_orca_exe()
            if (root / "orca-plugin.json").exists() and orca_exe:
                cmd = [orca_exe, "plugin", "test", str(root), "--json"]
            else:
                pkg = {}
                if (root / "package.json").exists():
                    try:
                        pkg = json.loads((root / "package.json").read_text(encoding="utf-8"))
                    except Exception:
                        pass
                deps = {**(pkg.get("dependencies") or {}), **(pkg.get("devDependencies") or {})}
                if "vitest" in deps:
                    cmd = [*cm_core.pkg_exec_prefix(root), "vitest", "run", *[str(p) for p in discovered["js"]]]
                elif "jest" in deps:
                    cmd = [*cm_core.pkg_exec_prefix(root), "jest", *[str(p) for p in discovered["js"]]]
                else:
                    cmd = [shutil.which("node") or "node", "--test", *[str(p) for p in discovered["js"]]]
            r = cm_core.run_cmd_group(cmd, cwd=root, timeout=120.0)
            combined = (r["stdout"] or "") + "\n" + (r["stderr"] or "")
            zero_fp = bool(ZERO_TEST_RE.search(combined))
            ok = r["ok"] and not zero_fp
            checks.append(
                {
                    "kind": "js_tests",
                    "ok": ok,
                    "files": [p.name for p in discovered["js"]],
                    "ms": r["ms"],
                    "output": _strip_runner_banners(combined) if ok else cm_core.sanitize_output(combined, 2048),
                }
            )

        # Run Go tests
        if discovered["go"] and shutil.which("go"):
            rel_pkgs = [
                "./" + str(p.relative_to(root)).replace("\\", "/") if p != root else "."
                for p in discovered["go"]
            ]
            r = cm_core.run_cmd_group([shutil.which("go") or "go", "test", *rel_pkgs], cwd=root, timeout=120.0)
            checks.append(
                {
                    "kind": "go_tests",
                    "ok": r["ok"],
                    "ms": r["ms"],
                    "output": _strip_runner_banners(r["stdout"]) if r["ok"] else cm_core.sanitize_output(r["stdout"] + r["stderr"], 2048),
                }
            )

        # 0-test auto static fallback (or explicit --typecheck)
        if not checks or typecheck:
            static_checks = _run_static_fallback(root, changed, force_typecheck=typecheck)
            checks.extend(static_checks)

        # Optional --unslop on markdown/txt changed files
        if do_unslop:
            md_files = [str(f) for f in changed if f.suffix.lower() in {".md", ".mdx", ".txt"}]
            if md_files:
                ucode, ures = unslop_check.run_unslop(md_files, mode="auto")
                checks.append({"kind": "unslop", "ok": ucode == 0, "details": ures})

    post_hashes = _snapshot_hashes(changed)
    concurrent_drift = pre_hashes != post_hashes
    executed = len(checks)
    all_ok = executed > 0 and all(c["ok"] for c in checks) and not concurrent_drift
    verified = all_ok and executed > 0
    ms = int((time.monotonic() - t0) * 1000)

    cm_core.emit_verify_receipt(
        "check",
        root,
        ok=all_ok,
        verified=verified,
        executed_checks=executed,
        file_hashes=post_hashes if verified else None,
        report_only=report_only,
    )
    err_code = (
        "CONCURRENT_EDIT_DURING_CHECK"
        if concurrent_drift
        else (None if all_ok else ("NO_CHECKS_EXECUTED" if executed == 0 else "CHECK_FAILED"))
    )
    cm_core.record_telemetry("check", all_ok, ms, error_code=err_code, framework=repo_info["framework"])

    out_doc: dict[str, Any] = {
        "ok": all_ok,
        "verified": verified,
        "framework": repo_info["framework"],
        "executed_checks": executed,
        "ms": ms,
        "checks": checks,
    }
    if err_code:
        out_doc["error_code"] = err_code
    return (0 if all_ok else 1), out_doc


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(prog="cm check", add_help=False)
    ap.add_argument("files", nargs="*")
    ap.add_argument("--files", "--file", "--path", "--paths", dest="opt_files", action="append", default=[])
    ap.add_argument("--cwd", default=".")
    ap.add_argument("--typecheck", action="store_true")
    ap.add_argument("--unslop", action="store_true")
    ap.add_argument("--report-only", action="store_true")
    ap.add_argument("-h", "--help", action="store_true")
    args, unknown = ap.parse_known_args(argv)

    if args.help:
        # Invalidate stale receipt on --help
        cm_core.emit_verify_receipt("check", args.cwd, ok=True, verified=False, executed_checks=0)
        print(json.dumps({"ok": True, "usage": "cm check [files...] [--typecheck] [--unslop] [--cwd dir]"}))
        return 0
    if unknown:
        print(json.dumps({"ok": False, "error_code": "USAGE_ERROR", "unknown": unknown}))
        return 2

    all_files = list(args.files)
    for item in args.opt_files:
        all_files.extend([x.strip() for x in item.split(",") if x.strip()])

    code, res = run_check(
        cwd=args.cwd,
        explicit_files=all_files or None,
        typecheck=args.typecheck,
        do_unslop=args.unslop,
        report_only=args.report_only,
    )
    print(json.dumps(res, ensure_ascii=False))
    return code


if __name__ == "__main__":
    raise SystemExit(main())
