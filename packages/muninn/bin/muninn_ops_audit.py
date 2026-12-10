#!/usr/bin/env python3
"""
Muninn Weekly Friction & Waste 7-Dimension Audit (muninn_ops_audit.py).

Cross-platform (macOS launchctl + Windows schtasks + Linux).
Dimensions:
1. friction: top repeated guard blocks / failures in past N days (excluding benign advisory_bot_confirm)
2. search_quality: search miss rate & top 0-hit queries from search.log
3. curation_health: noshow / stuck backlog from curator-state.json
4. memory_hygiene: page_full projects & un-upgraded repeat lessons
5. rule_drift: optional cross-harness rule sync check (via HUGINN_RULE_SYNC_CMD or <hq_root>/scripts/sync.py)
6. schedulers: OS scheduler health (Windows schtasks / macOS launchctl)
7. efficiency_hints: actionable reduction suggestions

Modes:
- --precheck: exit 0 + 1-line summary if actionable issues exist; exit 1 with ZERO output if clean!
- --report [--json]: full structured report
"""
from __future__ import annotations

import sys as _sys
from pathlib import Path as _Path
if str(_Path(__file__).resolve().parent) not in _sys.path:
    _sys.path.insert(0, str(_Path(__file__).resolve().parent))

import argparse
import collections
import csv
import io
import json
import os
import shlex
import subprocess
import sys
import time
from pathlib import Path
from typing import Any

from curator import judge, load_curator_state
from muninn_sync import scan_project_cards
from platform_compat import IS_MACOS, IS_WINDOWS, get_hq_root, get_memory_root, get_python_exe
from project_resolver import load_muninn_config, load_projects_registry


def _load_jsonl_recent(path: Path, days: int) -> list[dict[str, Any]]:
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


def _check_rule_drift() -> dict[str, Any]:
    custom_cmd = os.environ.get("HUGINN_RULE_SYNC_CMD", "").strip()
    if custom_cmd:
        argv = shlex.split(custom_cmd)
    else:
        sync_py = get_hq_root() / "scripts" / "sync.py"
        if not sync_py.exists():
            return {"ok": True, "drifts": []}
        argv = [get_python_exe(), "-X", "utf8", str(sync_py), "--check"]
    try:
        kwargs: dict[str, Any] = {
            "capture_output": True,
            "text": True,
            "timeout": 15,
            "encoding": "utf-8",
            "errors": "replace",
        }
        if IS_WINDOWS:
            kwargs["creationflags"] = subprocess.CREATE_NO_WINDOW
        res = subprocess.run(argv, **kwargs)
        lines = [ln.strip() for ln in (res.stdout or "").splitlines() if "DRIFT" in ln or "EXTRA" in ln]
        return {"ok": res.returncode == 0, "drifts": lines}
    except Exception as exc:
        return {"ok": False, "drifts": [f"sync check error: {exc}"]}


def _check_schedulers() -> dict[str, Any]:
    if IS_WINDOWS:
        try:
            res = subprocess.run(
                ["schtasks", "/Query", "/FO", "CSV", "/NH"],
                capture_output=True,
                text=True,
                timeout=10,
                encoding="utf-8",
                errors="replace",
                creationflags=subprocess.CREATE_NO_WINDOW,
            )
            if res.returncode != 0:
                return {"checked": False, "os": "windows", "failed_tasks": []}
            failed: list[dict[str, str]] = []
            reader = csv.reader(io.StringIO(res.stdout or ""))
            for row in reader:
                if len(row) < 3:
                    continue
                tname = row[0]
                if any(k in tname.lower() for k in ("muninn", "huginn")):
                    status = row[2]
                    if not any(ok_word in status.lower() for ok_word in ("disabled", "ready", "running")):
                        failed.append({"task": tname, "status": status})
            return {"checked": True, "os": "windows", "failed_tasks": failed}
        except Exception:
            return {"checked": False, "os": "windows", "failed_tasks": []}

    if IS_MACOS:
        try:
            res = subprocess.run(
                ["launchctl", "list"],
                capture_output=True,
                text=True,
                timeout=8,
                encoding="utf-8",
                errors="replace",
            )
            if res.returncode != 0:
                return {"checked": False, "os": "macos", "failed_tasks": []}
            failed_mac: list[dict[str, str]] = []
            for line in (res.stdout or "").splitlines()[1:]:
                parts = line.split("\t")
                if len(parts) < 3:
                    parts = line.split()
                if len(parts) < 3:
                    continue
                _pid, exit_code, label = parts[0], parts[1], parts[2]
                if any(k in label.lower() for k in ("muninn", "huginn")):
                    if exit_code not in {"0", "-"}:
                        failed_mac.append({"task": label, "status": f"exit={exit_code}"})
            return {"checked": True, "os": "macos", "failed_tasks": failed_mac}
        except Exception:
            return {"checked": False, "os": "macos", "failed_tasks": []}

    return {"checked": False, "os": sys.platform, "failed_tasks": []}


def run_audit(days: int = 7, memory_root: Path | None = None, check_drift: bool = True) -> dict[str, Any]:
    root = memory_root or get_memory_root()
    cfg = load_muninn_config(root)

    # 1. Friction
    fric_rows = _load_jsonl_recent(root / ".config" / "muninn-friction.jsonl", days)
    filtered_fric = [r for r in fric_rows if r.get("rule") != "advisory_bot_confirm"]
    rule_counts = collections.Counter(f"{r.get('decision')}:{r.get('rule')}" for r in filtered_fric)
    top_friction = [{"key": k, "count": v} for k, v in rule_counts.most_common(5) if v >= 2]

    # 2. Search quality
    search_rows = _load_jsonl_recent(root / ".config" / "search.log", days)
    total_searches = len(search_rows)
    zero_hits = [r for r in search_rows if int(r.get("hits", 0)) == 0]
    miss_rate = round(len(zero_hits) / total_searches, 3) if total_searches else 0.0
    top_misses = [
        {"query": q, "count": c}
        for q, c in collections.Counter(str(r.get("q", "")) for r in zero_hits).most_common(5)
        if c >= 2
    ]

    # 3 & 4. Curation health & memory hygiene
    state = load_curator_state(root)
    projs = load_projects_registry(root)
    stuck_projects: list[str] = []
    noshow_projects: list[str] = []
    page_full_projects: list[str] = []
    unupgraded_lessons: list[dict[str, Any]] = []

    for proj in projs:
        if proj.get("retired") or proj.get("private"):
            continue
        pdir = str(proj.get("dir", ""))
        j = judge(proj, state, memory_root=root, cfg=cfg, skip_git=True)
        if j["lifecycle"] != "active":
            continue
        if j.get("stuck"):
            stuck_projects.append(pdir)
        if j.get("noshow_alert"):
            noshow_projects.append(pdir)
        if j.get("page_full"):
            page_full_projects.append(pdir)
        scan = scan_project_cards(root / "projects" / pdir)
        for rl in scan["repeat_lessons"]:
            unupgraded_lessons.append(
                {"project": pdir, "slug": rl["slug"], "title": rl["title"], "repeats": rl["repeats"]}
            )

    # 5. Rule drift
    drift = _check_rule_drift() if check_drift else {"ok": True, "drifts": []}

    # 6. Schedulers
    sched = _check_schedulers()

    # 7. Efficiency hints & actionable flags
    hints: list[str] = []
    if top_friction:
        hints.append(
            f"Repeated guard block {top_friction[0]['key']} ({top_friction[0]['count']}x) — review rule or fix caller."
        )
    if unupgraded_lessons:
        hints.append(f"{len(unupgraded_lessons)} repeat lesson(s) have not been upgraded into automated checks or guards.")
    if page_full_projects:
        hints.append(f"Projects near MEMORY.md budget: {', '.join(page_full_projects)} — distill details into cards.")
    if not drift["ok"]:
        hints.append("Cross-harness rule drift detected; re-run your rule sync command.")

    actionable = bool(
        top_friction
        or (total_searches >= 10 and miss_rate >= 0.4)
        or stuck_projects
        or noshow_projects
        or page_full_projects
        or unupgraded_lessons
        or not drift["ok"]
        or sched.get("failed_tasks")
    )

    return {
        "ok": True,
        "days": days,
        "actionable": actionable,
        "friction": {"total": len(filtered_fric), "top": top_friction},
        "search_quality": {"total": total_searches, "miss_rate": miss_rate, "top_misses": top_misses},
        "curation_health": {"stuck": stuck_projects, "noshow": noshow_projects},
        "memory_hygiene": {"page_full": page_full_projects, "unupgraded_lessons": unupgraded_lessons},
        "rule_drift": drift,
        "schedulers": sched,
        "efficiency_hints": hints,
    }


def format_markdown(rep: dict[str, Any]) -> str:
    lines = [f"# Muninn Weekly Friction & Hygiene Audit (past {rep['days']} days)", ""]
    if not rep["actionable"]:
        lines.append("- All 7 dimensions healthy; no backlog or anomalies detected.")
        return "\n".join(lines)
    if rep["friction"]["top"]:
        items = ", ".join(f"{x['key']}x{x['count']}" for x in rep["friction"]["top"])
        lines.append(f"- **Guard Friction**: {rep['friction']['total']} events; top: {items}")
    if rep["search_quality"]["total"]:
        lines.append(
            f"- **Search Quality**: {rep['search_quality']['total']} queries, miss rate {rep['search_quality']['miss_rate']*100:.1f}%"
        )
    if rep["curation_health"]["stuck"] or rep["curation_health"]["noshow"]:
        lines.append(
            f"- **Curation Health**: stuck={rep['curation_health']['stuck']}, noshow={rep['curation_health']['noshow']}"
        )
    if rep["memory_hygiene"]["unupgraded_lessons"]:
        ls = ", ".join(
            f"{x['project']}/{x['slug']}({x['repeats']}x)" for x in rep["memory_hygiene"]["unupgraded_lessons"][:5]
        )
        lines.append(f"- **Un-upgraded Repeat Lessons**: {ls}")
    if rep["memory_hygiene"]["page_full"]:
        lines.append(f"- **Page Budget Warnings**: {', '.join(rep['memory_hygiene']['page_full'])}")
    if not rep["rule_drift"]["ok"]:
        lines.append(f"- **Rule Drift**: {len(rep['rule_drift']['drifts'])} drift(s) detected")
    if rep["efficiency_hints"]:
        lines.append("- **Recommended Actions**: " + "; ".join(rep["efficiency_hints"][:2]))
    return "\n".join(lines)


def main() -> int:
    ap = argparse.ArgumentParser(description="Muninn Weekly Friction & Waste Audit")
    ap.add_argument("--days", type=int, default=7)
    ap.add_argument("--precheck", action="store_true")
    ap.add_argument("--report", action="store_true")
    ap.add_argument("--json", action="store_true")
    ap.add_argument("--no-drift", action="store_true")
    args = ap.parse_args()

    rep = run_audit(days=args.days, check_drift=not args.no_drift)
    if args.precheck:
        if rep["actionable"]:
            print(
                f"[muninn-ops-audit] actionable: friction={len(rep['friction']['top'])}, "
                f"lessons={len(rep['memory_hygiene']['unupgraded_lessons'])}, "
                f"drift={not rep['rule_drift']['ok']}"
            )
            return 0
        return 1

    if args.json:
        print(json.dumps(rep, ensure_ascii=False, indent=2))
    else:
        print(format_markdown(rep))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
