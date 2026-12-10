#!/usr/bin/env python3
"""
Unified Proof-of-Work Verification Runner (scripts/run_all_tests.py).

Runs in strict sequence:
1. Privacy & secret audit gate (scripts/privacy_audit.py)
2. Muninn 22-suite unit & red-team test harness (packages/muninn/bin/run_tests.py)
3. Huginn 7-suite / 32-assertion self-test (packages/huginn/scripts/cm_selftest.py)
4. Optional Orca plugin validate / check / test when Orca CLI is installed locally
"""
from __future__ import annotations

import argparse
import os
import shutil
import subprocess
import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent


def _run(label: str, cmd: list[str]) -> bool:
    print(f"\n=== {label} ===")
    env = os.environ.copy()
    env["PYTHONUTF8"] = "1"
    env["PYTHONIOENCODING"] = "utf-8"
    res = subprocess.run(cmd, cwd=str(REPO_ROOT), env=env)
    ok = res.returncode == 0
    print(f"[{label}] {'PASS' if ok else f'FAIL (exit {res.returncode})'}")
    return ok


def _find_orca() -> str | None:
    env = os.environ.get("ORCA_CLI_COMMAND", "").strip()
    if env and Path(env).exists():
        return env
    cands = [
        shutil.which("orca.exe"),
        shutil.which("orca"),
        str(Path.home() / "AppData" / "Local" / "Programs" / "orca" / "resources" / "bin" / "orca.exe"),
        "/Applications/Orca.app/Contents/Resources/bin/orca",
    ]
    for c in cands:
        if c and Path(c).exists():
            return c
    return None


def main() -> int:
    ap = argparse.ArgumentParser(description="Run all Huginn & Muninn verification suites")
    ap.add_argument("--skip-orca", action="store_true", help="Skip Orca plugin validate/check/test")
    args = ap.parse_args()

    py = sys.executable
    all_ok = True

    all_ok &= _run("Privacy Audit", [py, "-X", "utf8", "scripts/privacy_audit.py"])
    all_ok &= _run("Standalone Core Sync Check", [py, "-X", "utf8", "scripts/sync_standalone.py", "--check"])
    all_ok &= _run("Muninn 22 Suites", [py, "-X", "utf8", "packages/muninn/bin/run_tests.py"])
    all_ok &= _run("Huginn 7 Suites", [py, "-X", "utf8", "packages/huginn/scripts/cm_selftest.py"])

    if not args.skip_orca:
        orca = _find_orca()
        plugin_dir = str(REPO_ROOT / "adapters" / "orca-plugin")
        if orca:
            all_ok &= _run("Orca Plugin Validate", [orca, "plugin", "validate", plugin_dir])
            all_ok &= _run("Orca Plugin Check", [orca, "plugin", "check", plugin_dir])
            all_ok &= _run("Orca Plugin Test", [orca, "plugin", "test", plugin_dir])
        else:
            print("\n=== Orca Plugin Adapter ===")
            print("[Orca Plugin Adapter] SKIPPED (orca CLI not installed on this runner)")

    print("\n" + ("ALL CHECKS PASSED." if all_ok else "ONE OR MORE CHECKS FAILED."))
    return 0 if all_ok else 1


if __name__ == "__main__":
    raise SystemExit(main())
