#!/usr/bin/env python3
"""
Huginn Top-Level CLI Entrypoint (`cm` v3.2 — cm_cli.py).
- Subcommand modules are lazy-imported on demand so `cm` cold-start stays fast (~35ms on Windows).
- Works both standalone (`--component huginn`) and paired with Muninn (`--component both`).
- Blocks guessed aliases (test/verify/tsc/shot/dev/probe/prose/run) with exit 2 + concise hint.
- Emits <140B single-line JSON help and invalidates stale receipts on --help.
"""
from __future__ import annotations

import json
import os
import sys
from pathlib import Path

SCRIPTS_DIR = Path(__file__).resolve().parent
if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))

SUBCOMMAND_HINTS: dict[str, str] = {
    "test": "Use: cm check [files...] [--typecheck]",
    "verify": "Use: cm check [files...] [--typecheck]",
    "tsc": "Use: cm check --typecheck",
    "typecheck": "Use: cm check --typecheck",
    "shot": "Use: cm ui /route [--before|--after]",
    "screenshot": "Use: cm ui /route [--before|--after]",
    "visual": "Use: cm ui /route [--before|--after]",
    "dev": "Use: cm server [/route] [--ui /route --after]",
    "serve": "Use: cm server [/route]",
    "probe": "Use: cm http <url...> [--seo]",
    "prose": "Use: cm unslop <files...> [--mode auto|general|reading]",
    "run": "Retired (Huginn Anti-Job): edit files via native tools, run via cm check/batch/server.",
}


def _cmd_doctor(argv: list[str]) -> int:
    import cm_core

    target = argv[0] if argv and not argv[0].startswith("-") else "."
    info = cm_core.detect_repo(target)
    running = cm_core.find_running_repo_server(target)
    print(
        json.dumps(
            {
                "ok": True,
                "standalone": not cm_core.HAS_MUNINN,
                "muninn_paired": cm_core.HAS_MUNINN,
                "repo": info,
                "running_server": running,
                "python": cm_core.get_python_exe(),
            },
            ensure_ascii=False,
            indent=2,
        )
    )
    return 0


def main(argv: list[str] | None = None) -> int:
    args = list(sys.argv[1:] if argv is None else argv)
    os.environ.setdefault("CM_CALLER_CWD", os.getcwd())

    if not args or args[0] in {"-h", "--help", "help"}:
        import cm_core

        for _k in ("check", "ui", "server"):
            cm_core.emit_verify_receipt(_k, os.getcwd(), ok=True, verified=False, executed_checks=0)
        print('{"ok":true,"cmds":"check|ui|server|batch|http|unslop|doctor|report|selftest"}')
        return 0

    sub = args[0].lower()
    rest = args[1:]

    if sub in SUBCOMMAND_HINTS:
        print(json.dumps({"ok": False, "error_code": "USAGE_ERROR", "hint": SUBCOMMAND_HINTS[sub]}, ensure_ascii=False))
        return 2

    if sub == "check":
        import cm_check

        return cm_check.main(rest)
    if sub == "ui":
        import cm_ui

        return cm_ui.main(rest)
    if sub == "server":
        import cm_with_server

        return cm_with_server.main(rest)
    if sub == "batch":
        import cm_batch

        return cm_batch.main_batch(rest)
    if sub == "http":
        import cm_batch

        return cm_batch.main_http(rest)
    if sub == "unslop":
        import unslop_check

        return unslop_check.main(rest)
    if sub == "doctor":
        return _cmd_doctor(rest)
    if sub == "report":
        import cm_report

        return cm_report.main(rest)
    if sub == "selftest":
        import cm_selftest

        return cm_selftest.main(rest)

    print(
        json.dumps(
            {
                "ok": False,
                "error_code": "USAGE_ERROR",
                "hint": f"Unknown subcommand '{sub}'. Valid: check|ui|server|batch|http|unslop|doctor|report|selftest",
            },
            ensure_ascii=False,
        )
    )
    return 2


if __name__ == "__main__":
    raise SystemExit(main())
