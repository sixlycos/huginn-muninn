#!/usr/bin/env python3
"""
Muninn Stop Hook (muninn_stop.py).

1. One-shot verification nudge when code (especially payment/auth paths) was modified
   without any subsequent verification run (anti-loop, respects fullyIdle/continuationActive).
2. Triggers non-blocking background `muninn_sync.py --if-changed --quiet` and `muninn_orca_reap.py`
   (disabled when MUNINN_DISABLE_STOP_BG=1 during unit tests).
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

from muninn_guard import append_friction, load_session_state, save_session_state
from platform_compat import IS_WINDOWS, get_hq_root, get_memory_root, get_python_exe, is_huginn_installed


def _load_stop_cfg() -> dict[str, Any]:
    defaults = {
        "stop_gate_enabled": True,
        "money_auth_strict_stop": True,
        "repeat_failure_threshold": 3,
    }
    p = get_hq_root() / "config.json"
    try:
        if p.exists():
            data = json.loads(p.read_text(encoding="utf-8"))
            if isinstance(data, dict):
                defaults.update(data)
    except Exception:
        pass
    return defaults


def _spawn_background_maintenance(memory_root: Path) -> None:
    if os.environ.get("MUNINN_DISABLE_STOP_BG") == "1" or os.environ.get("POTETO_DISABLE_AUTO_AUDIT") == "1":
        return
    py = get_python_exe()
    bin_dir = Path(__file__).resolve().parent
    sync_py = memory_root / ".config" / "bin" / "muninn_sync.py"
    if not sync_py.exists():
        sync_py = bin_dir / "muninn_sync.py"
    reap_py = memory_root / ".config" / "bin" / "muninn_orca_reap.py"
    if not reap_py.exists():
        reap_py = bin_dir / "muninn_orca_reap.py"

    kwargs: dict[str, Any] = {
        "stdin": subprocess.DEVNULL,
        "stdout": subprocess.DEVNULL,
        "stderr": subprocess.DEVNULL,
        "close_fds": True,
    }
    if IS_WINDOWS:
        kwargs["creationflags"] = subprocess.CREATE_NO_WINDOW | subprocess.DETACHED_PROCESS
    else:
        kwargs["start_new_session"] = True

    for script, extra in ((sync_py, ["--if-changed", "--quiet", "--skip-git"]), (reap_py, [])):
        if script.exists():
            try:
                subprocess.Popen([py, "-X", "utf8", str(script), *extra], **kwargs)
            except Exception:
                pass


def evaluate_stop(
    harness: str,
    payload: dict[str, Any],
    memory_root: Path | None = None,
) -> dict[str, Any]:
    root = memory_root or get_memory_root()
    allow_resp: dict[str, Any] = {"decision": ""} if harness == "antigravity" else {}

    term_reason = str(payload.get("terminationReason") or "").upper()
    if term_reason and term_reason != "NO_TOOL_CALL":
        return allow_resp
    if payload.get("continuationActive") or payload.get("stop_hook_active"):
        return allow_resp
    if payload.get("fullyIdle") is False:
        return allow_resp

    cfg = _load_stop_cfg()
    session_id = str(payload.get("conversationId") or payload.get("session_id") or payload.get("sessionId") or "")
    cwd = str(payload.get("cwd") or payload.get("workspaceRoot") or "")
    state = load_session_state(session_id, cwd, root)

    files = state.get("edited_code_files") or []
    verified = bool(state.get("verified_after_edit", True))
    last_edit = float(state.get("last_code_edit_ts", 0.0))
    last_nudge = float(state.get("stop_nudged_for_edit_ts", 0.0))
    money_auth = bool(state.get("touched_money_or_auth", False))

    gate_active = bool(cfg.get("stop_gate_enabled", True)) or (
        money_auth and bool(cfg.get("money_auth_strict_stop", True))
    )
    if gate_active and files and not verified and last_edit > 0 and last_nudge != last_edit:
        state["stop_nudged_for_edit_ts"] = last_edit
        save_session_state(session_id, cwd, state, root)
        file_list = ", ".join(files[:5]) + ("..." if len(files) > 5 else "")
        append_friction(
            "stop_nudge",
            "money_auth_verify" if money_auth else "code_verify",
            "Stop",
            memory_root=root,
        )
        v_cmd = "`cm check`" if is_huginn_installed() else "your project's test suite (`pytest` / `vitest` / `tsc`)"
        if money_auth:
            reason = (
                f"[Muninn Money/Auth Gate] Payment/auth files modified ({file_list}) without verification. "
                f"Run {v_cmd} (and verify idempotency, signature checks, and race conditions) before shipping."
            )
        else:
            reason = (
                f"[Muninn Verify Gate] Code files modified ({file_list}) without verification. "
                f"Run {v_cmd} and include real command output before declaring completion."
            )
        if harness == "antigravity":
            return {"decision": "continue", "reason": reason}
        return {"decision": "block", "reason": reason}

    _spawn_background_maintenance(root)
    return allow_resp


def main() -> int:
    ap = argparse.ArgumentParser(description="Muninn Stop Hook")
    ap.add_argument("--harness", choices=["antigravity", "claude", "codex", "grok"], default="antigravity")
    args = ap.parse_args()
    try:
        raw = sys.stdin.read()
        payload = json.loads(raw) if raw.strip() else {}
        out = evaluate_stop(args.harness, payload if isinstance(payload, dict) else {})
    except Exception:
        out = {"decision": ""} if args.harness == "antigravity" else {}
    sys.stdout.write(json.dumps(out, ensure_ascii=False) + "\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
