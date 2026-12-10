#!/usr/bin/env python3
"""
Muninn Orca Orphan Terminal Reaper (muninn_orca_reap.py).
Conservatively closes finished automation terminals belonging to Muninn's memory workspace
when they are idle and no active curator claim is running. Never touches user workspaces.
"""
from __future__ import annotations

import sys as _sys
from pathlib import Path as _Path
if str(_Path(__file__).resolve().parent) not in _sys.path:
    _sys.path.insert(0, str(_Path(__file__).resolve().parent))

import argparse
import json
import os
import subprocess
import sys
from pathlib import Path
from typing import Any

from curator import load_curator_state
from platform_compat import canon_path, get_memory_root, get_orca_exe


def _run_orca(args: list[str], timeout: float = 8.0) -> dict[str, Any] | None:
    exe = get_orca_exe()
    if not exe:
        return None
    try:
        kwargs: dict[str, Any] = {
            "capture_output": True,
            "text": True,
            "timeout": timeout,
            "encoding": "utf-8",
            "errors": "replace",
        }
        if os.name == "nt":
            kwargs["creationflags"] = subprocess.CREATE_NO_WINDOW
        res = subprocess.run([exe, *args, "--json"], **kwargs)
        if res.returncode != 0 or not (res.stdout or "").strip():
            return None
        return json.loads(res.stdout)
    except Exception:
        return None


def reap_orphan_terminals(dry_run: bool = False, memory_root: Path | None = None) -> dict[str, Any]:
    root = memory_root or get_memory_root()
    state = load_curator_state(root)
    # Never reap if any curator claim is currently started/in-flight
    for pstate in (state.get("projects") or {}).values():
        claim = pstate.get("active_claim") if isinstance(pstate, dict) else None
        if isinstance(claim, dict) and claim.get("started_at"):
            return {"ok": True, "reaped": 0, "skipped": "curator_active"}

    ps_data = _run_orca(["worktree", "ps", "--environment", "local"])
    if not ps_data or not ps_data.get("ok"):
        return {"ok": True, "reaped": 0, "skipped": "orca_unavailable"}

    mem_c = canon_path(root)
    candidates: list[str] = []
    for wt in (ps_data.get("result") or {}).get("worktrees") or []:
        if canon_path(str(wt.get("path") or "")) != mem_c:
            continue
        for ag in wt.get("agents") or []:
            prompt = str(ag.get("prompt") or "")
            if "[MUNINN-CURATOR-AUTO]" not in prompt:
                continue
            if ag.get("state") == "done" and ag.get("terminalHandle"):
                candidates.append(str(ag["terminalHandle"]))

    reaped = 0
    for handle in candidates:
        if dry_run:
            reaped += 1
            continue
        out = _run_orca(["terminal", "close", "--terminal", handle])
        if out and out.get("ok"):
            reaped += 1

    return {"ok": True, "reaped": reaped, "candidates": candidates, "dry_run": dry_run}


if __name__ == "__main__":
    ap = argparse.ArgumentParser(description="Reap completed Muninn automation orphan terminals")
    ap.add_argument("--dry-run", action="store_true")
    args = ap.parse_args()
    print(json.dumps(reap_orphan_terminals(dry_run=args.dry_run), ensure_ascii=False))
    sys.exit(0)
