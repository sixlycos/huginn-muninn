#!/usr/bin/env python3
"""
Huginn Weekly Code Mode Telemetry & Friction Fusion Report (cm_report.py).
Fuses:
- Huginn cm-runs.jsonl telemetry
- Muninn muninn-friction.jsonl (excluding benign advisory_bot_confirm)
- Muninn search.log
- Muninn guard --selftest health
Triggers:
- P0 GUARD_SELFTEST_FAILED
- P1 REPEAT_ERROR (>=2)
- P1 ADOPTION_GAP_BARE_DEV_SERVER (>=3)
- P1 LOW_PASS_RATE (<85% when runs >= 5)
- P2 FREQUENT_HMR_RETRY (>=3)
- P2 REPEATED_ZERO_DIFF_WARNING (>=2)
Modes: --precheck (exit 0 if any trigger fired, exit 1 silent when clean) | --json | markdown
"""
from __future__ import annotations

import argparse
import collections
import json
import statistics
import sys
import time
from pathlib import Path
from typing import Any

import cm_core


def _read_recent_jsonl(path: Path, days: int) -> list[dict[str, Any]]:
    if not path.exists():
        return []
    cutoff = int(time.time()) - days * 86400
    rows: list[dict[str, Any]] = []
    for line in path.read_text(encoding="utf-8", errors="ignore").splitlines():
        if not line.strip():
            continue
        try:
            d = json.loads(line)
            if int(d.get("ts", 0)) >= cutoff:
                rows.append(d)
        except Exception:
            continue
    return rows


def build_report(
    days: int = 7,
    run_guard_selftest: bool = True,
    huginn_root: Path | None = None,
    memory_root: Path | None = None,
) -> dict[str, Any]:
    hroot = huginn_root or cm_core.get_huginn_root()
    mroot = memory_root or cm_core._MEM_ROOT

    runs = _read_recent_jsonl(hroot / "telemetry" / "cm-runs.jsonl", days)
    frics = [
        r
        for r in _read_recent_jsonl(mroot / ".config" / "muninn-friction.jsonl", days)
        if r.get("rule") != "advisory_bot_confirm"
    ]
    searches = _read_recent_jsonl(mroot / ".config" / "search.log", days)

    total = len(runs)
    passed = sum(1 for r in runs if r.get("ok"))
    pass_rate = round(passed / total, 4) if total else 1.0
    durations = sorted(int(r.get("ms", 0)) for r in runs if isinstance(r.get("ms"), (int, float)))
    p50 = int(statistics.median(durations)) if durations else 0
    p95 = durations[min(len(durations) - 1, int(len(durations) * 0.95))] if durations else 0
    reused_cnt = sum(1 for r in runs if r.get("reused"))
    hmr_retries = sum(1 for r in runs if r.get("hmr_retried"))
    zero_diffs = sum(1 for r in runs if r.get("zero_diff"))

    err_counts = collections.Counter(str(r.get("error_code")) for r in runs if r.get("error_code"))
    fric_counts = collections.Counter(str(r.get("rule")) for r in frics if r.get("rule"))

    guard_ok = True
    if run_guard_selftest and cm_core.HAS_MUNINN:
        guard_py = mroot / ".config" / "bin" / "muninn_guard.py"
        if not guard_py.exists():
            guard_py = cm_core._MUNINN_BIN / "muninn_guard.py"
        if guard_py.exists():
            res = cm_core.run_cmd_group([cm_core.get_python_exe(), "-X", "utf8", str(guard_py), "--selftest"], timeout=30.0)
            guard_ok = res["ok"]

    triggers: list[dict[str, Any]] = []
    if not guard_ok:
        triggers.append({"priority": "P0", "code": "GUARD_SELFTEST_FAILED", "detail": "muninn_guard --selftest failed"})

    for code, cnt in err_counts.most_common(5):
        if cnt >= 2:
            triggers.append({"priority": "P1", "code": "REPEAT_ERROR", "error_code": code, "count": cnt})

    bare_srv = fric_counts.get("bare_dev_server", 0)
    if bare_srv >= 3:
        triggers.append({"priority": "P1", "code": "ADOPTION_GAP_BARE_DEV_SERVER", "count": bare_srv})

    if total >= 5 and pass_rate < 0.85:
        triggers.append({"priority": "P1", "code": "LOW_PASS_RATE", "pass_rate": pass_rate, "total": total})

    if hmr_retries >= 3:
        triggers.append({"priority": "P2", "code": "FREQUENT_HMR_RETRY", "count": hmr_retries})

    if zero_diffs >= 2:
        triggers.append({"priority": "P2", "code": "REPEATED_ZERO_DIFF_WARNING", "count": zero_diffs})

    return {
        "ok": True,
        "days": days,
        "actionable": len(triggers) > 0,
        "triggers": triggers,
        "cm_stats": {
            "total_runs": total,
            "passed": passed,
            "failed": total - passed,
            "pass_rate": pass_rate,
            "p50_ms": p50,
            "p95_ms": p95,
            "reused_server_runs": reused_cnt,
            "hmr_retries": hmr_retries,
            "zero_diff_runs": zero_diffs,
            "top_errors": [{"code": k, "count": v} for k, v in err_counts.most_common(5)],
        },
        "muninn_stats": {
            "guard_selftest_ok": guard_ok,
            "friction_events": len(frics),
            "top_friction": [{"rule": k, "count": v} for k, v in fric_counts.most_common(5)],
            "searches": len(searches),
        },
    }


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(prog="cm report", add_help=False)
    ap.add_argument("--days", type=int, default=7)
    ap.add_argument("--precheck", action="store_true")
    ap.add_argument("--json", action="store_true")
    ap.add_argument("--no-guard-selftest", action="store_true")
    ap.add_argument("-h", "--help", action="store_true")
    args, unknown = ap.parse_known_args(argv)

    if args.help:
        print(json.dumps({"ok": True, "usage": "cm report [--days 7] [--precheck] [--json]"}))
        return 0
    if unknown:
        print(json.dumps({"ok": False, "error_code": "USAGE_ERROR", "unknown": unknown}))
        return 2

    rep = build_report(days=args.days, run_guard_selftest=not args.no_guard_selftest)
    if args.precheck:
        if rep["actionable"]:
            codes = ",".join(t["code"] for t in rep["triggers"])
            print(f"[cm-report] actionable ({len(rep['triggers'])}): {codes}")
            return 0
        return 1

    print(json.dumps(rep, ensure_ascii=False, indent=2 if not args.json else None))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
