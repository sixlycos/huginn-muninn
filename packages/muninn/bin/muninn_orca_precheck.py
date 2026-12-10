#!/usr/bin/env python3
"""
Muninn Orca Precheck & Panel Snapshot CLI (muninn_orca_precheck.py).
Modes:
- default (precheck): sync if changed; if any 'go' project exists print 1-line summary & exit 0;
  if idle print NOTHING & exit 1 (0-token Orca automation skip); on error exit 2.
- --fast: skip git lifecycle scan for sub-second response (used by Orca panel curateNow).
- --claim-next: claim next 'go' project and print JSON dispatch brief.
- --status-json [--path <wsPath>]: emit full JSON snapshot for local.muninn-panel v7.3.0.
"""
from __future__ import annotations

import sys as _sys
from pathlib import Path as _Path
if str(_Path(__file__).resolve().parent) not in _sys.path:
    _sys.path.insert(0, str(_Path(__file__).resolve().parent))

import argparse
import json
import sys
import time
from pathlib import Path
from typing import Any

from curator import claim_next, judge, load_curator_state, pick
from muninn_sync import parse_pending_items, run_sync, scan_project_cards
from project_resolver import (
    load_muninn_config,
    load_projects_registry,
    project_paths,
    resolve_path,
)
from platform_compat import get_memory_root


def build_status_snapshot(
    ws_path: str | None = None,
    memory_root: Path | None = None,
    skip_git: bool = True,
) -> dict[str, Any]:
    root = memory_root or get_memory_root()
    cfg = load_muninn_config(root)
    state = load_curator_state(root)
    projs = load_projects_registry(root)

    matched_proj = resolve_path(ws_path, memory_root=root, projects=projs) if ws_path else None
    matched_dir = matched_proj.get("dir") if matched_proj else None

    rows: list[dict[str, Any]] = []
    active_unread_logs = 0
    active_alerts = 0
    active_pending_owner = 0
    active_repeat_lessons: list[dict[str, Any]] = []

    for proj in projs:
        if proj.get("retired"):
            continue
        pdir = str(proj.get("dir", ""))
        if not pdir:
            continue
        display = str(proj.get("display", pdir))
        mem_dir = root / "projects" / pdir
        j = judge(proj, state, memory_root=root, cfg=cfg, skip_git=skip_git)
        scan = scan_project_cards(mem_dir)
        pending = parse_pending_items(mem_dir)
        mp = mem_dir / "MEMORY.md"
        mem_raw = mp.read_text(encoding="utf-8", errors="replace") if mp.exists() else ""

        lifecycle = j["lifecycle"]
        unread_logs = len(j["new_h"])
        has_alert = bool(j.get("stuck") or j.get("noshow_alert"))
        owner_items = pending["等负责人定或亲手做"]
        todo_items = pending["等开工"]
        watch_items = pending["等数据或到期复看"]

        if lifecycle == "active":
            active_unread_logs += unread_logs
            if has_alert:
                active_alerts += 1
            active_pending_owner += len(owner_items)
            for rl in scan["repeat_lessons"]:
                active_repeat_lessons.append(
                    {
                        "project": pdir,
                        "display": display,
                        "slug": rl["slug"],
                        "title": rl["title"],
                        "repeats": rl["repeats"],
                        "description": rl.get("description", ""),
                    }
                )

        ppaths = project_paths(proj)
        rows.append(
            {
                "dir": pdir,
                "display": display,
                "lifecycle": lifecycle,
                "private": bool(proj.get("private")),
                "paused": bool(proj.get("paused")),
                "is_outer": bool(proj.get("is_outer")),
                "is_global": bool(proj.get("is_global")),
                "project_path": ppaths[0] if ppaths else "",
                "lines": len(mem_raw.splitlines()),
                "chars": len(mem_raw),
                "max_lines": int(cfg.get("max_memory_lines", 200)),
                "max_chars": int(cfg.get("max_memory_chars", 25000)),
                "page_full": bool(j["page_full"]),
                "stuck": bool(j["stuck"]),
                "noshow_alert": bool(j["noshow_alert"]),
                "curator_status": j["status"],
                "curator_reason": j["reason"],
                "unread_logs": unread_logs,
                "modified_cards": len(j["new_c"]),
                "hard_rules": scan["hard_rules"],
                "decisions": scan["decisions"],
                "card_count": len(scan["cards"]),
                "module_count": len(scan["modules"]),
                "pending_owner_count": len(owner_items),
                "pending_todo_count": len(todo_items),
                "pending_watch_count": len(watch_items),
                "pending_owner": owner_items,
                "pending_todo": todo_items,
                "pending_watch": watch_items,
                "repeat_lessons": scan["repeat_lessons"],
            }
        )

    return {
        "ok": True,
        "updated_at": int(time.time()),
        "workspace_path": ws_path or "",
        "matched_project": matched_dir,
        "summary": {
            "active_projects": sum(1 for r in rows if r["lifecycle"] == "active"),
            "total_unread_logs": active_unread_logs,
            "alerts": active_alerts,
            "total_pending_owner": active_pending_owner,
            "total_repeat_lessons": len(active_repeat_lessons),
        },
        "projects": rows,
        "repeat_lessons": active_repeat_lessons,
    }


def main() -> int:
    ap = argparse.ArgumentParser(description="Muninn Orca Precheck & Status Snapshot")
    ap.add_argument("--fast", action="store_true", help="Skip git lifecycle scan for fast response")
    ap.add_argument("--claim-next", action="store_true", help="Claim next go project and print dispatch JSON")
    ap.add_argument("--status-json", action="store_true", help="Emit full panel snapshot JSON")
    ap.add_argument("--path", default="", help="Current Orca workspace path for --status-json")
    args = ap.parse_args()

    try:
        root = get_memory_root()
        if args.status_json:
            snap = build_status_snapshot(ws_path=args.path or None, memory_root=root, skip_git=True)
            print(json.dumps(snap, ensure_ascii=False))
            return 0

        # Refresh index if changed before precheck / claim
        run_sync(memory_root=root, if_changed=True, quiet=True, skip_git_lifecycle=args.fast)

        if args.claim_next:
            res = claim_next(memory_root=root, skip_git=args.fast)
            print(json.dumps(res, ensure_ascii=False, indent=2))
            return 0

        picked = pick(memory_root=root, skip_git=args.fast)
        if not picked:
            # Strict 0-token silence when no work
            return 1
        proj, j = picked
        print(
            f"[muninn-precheck] go: {proj.get('dir')} "
            f"(new_logs={len(j['new_h'])}, new_cards={len(j['new_c'])}, page_full={j['page_full']})"
        )
        return 0
    except Exception as exc:
        if args.status_json:
            print(json.dumps({"ok": False, "error": str(exc)}, ensure_ascii=False))
            return 0
        sys.stderr.write(f"[muninn-precheck] error: {exc}\n")
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
