#!/usr/bin/env python3
"""
Muninn PreInvocation / UserPromptSubmit Hook (muninn_pre_invocation.py).
Millisecond (<5ms) per-turn helper:
1. Flushes queued Antigravity pending_hints (e.g. Module L1 summaries / friction alerts)
2. Detects context compaction (initialNumSteps drop) and re-emits active read_modules summary
3. Matches user prompt against .config/hint-index.json keywords to whisper relevant card_ids
"""
from __future__ import annotations

import sys as _sys
from pathlib import Path as _Path
if str(_Path(__file__).resolve().parent) not in _sys.path:
    _sys.path.insert(0, str(_Path(__file__).resolve().parent))

import argparse
import json
import sys
from pathlib import Path
from typing import Any

from muninn_guard import load_session_state, save_session_state
from project_resolver import resolve_path
from platform_compat import get_memory_root


def match_hints(prompt: str, project_dir: str | None, memory_root: Path) -> list[str]:
    if not prompt or len(prompt.strip()) < 2:
        return []
    hp = memory_root / ".config" / "hint-index.json"
    if not hp.exists():
        return []
    try:
        data = json.loads(hp.read_text(encoding="utf-8"))
        proj_map = data.get("projects") if isinstance(data, dict) else {}
    except Exception:
        return []

    low = prompt.lower()
    scopes = [project_dir, "_global"] if project_dir and project_dir != "_global" else ["_global"]
    scored: list[tuple[int, str]] = []
    seen: set[str] = set()
    for sc in scopes:
        if not sc or sc not in proj_map:
            continue
        for entry in proj_map.get(sc) or []:
            cid = str(entry.get("card_id") or "")
            if not cid or cid in seen:
                continue
            hits = sum(1 for kw in (entry.get("keywords") or []) if kw and str(kw).lower() in low)
            if hits > 0:
                seen.add(cid)
                scored.append((hits, f"`{cid}` ({entry.get('title', '')})"))

    scored.sort(key=lambda x: -x[0])
    return [item for _, item in scored[:3]]


def evaluate_pre_invocation(
    harness: str,
    payload: dict[str, Any],
    memory_root: Path | None = None,
) -> dict[str, Any]:
    root = memory_root or get_memory_root()
    session_id = str(payload.get("conversationId") or payload.get("session_id") or payload.get("sessionId") or "")
    cwd = str(payload.get("cwd") or "")
    if not cwd:
        ws = payload.get("workspacePaths")
        if isinstance(ws, list) and ws:
            cwd = str(ws[0])
    prompt = str(payload.get("lastUserInput") or payload.get("prompt") or payload.get("user_prompt") or "")

    state = load_session_state(session_id, cwd, root)
    messages: list[str] = []
    dirty = False

    # 1. Flush queued pending_hints (Antigravity L1 module summaries / friction alerts)
    pending = list(state.get("pending_hints") or [])
    if pending:
        messages.extend(pending)
        state["pending_hints"] = []
        dirty = True

    # 2. Detect context compaction via initialNumSteps drop
    num_steps = payload.get("initialNumSteps")
    if isinstance(num_steps, int):
        prev_steps = int(state.get("last_num_steps") or 0)
        if prev_steps > 10 and num_steps < prev_steps:
            mods = state.get("read_modules") or []
            if mods:
                messages.append(
                    "[Muninn Compaction Recovery] 上下文已压缩，本会话活跃模块避坑卡："
                    + ", ".join(f"`{m}`" for m in mods[:6])
                    + "（编辑前如需细则请调 `memory_get_brief`）。"
                )
        if num_steps != prev_steps:
            state["last_num_steps"] = num_steps
            dirty = True

    # 3. Keyword hint matching (only once per unique prompt)
    if prompt:
        last_prompt = str(state.get("last_hinted_prompt") or "")
        if prompt != last_prompt:
            proj = resolve_path(cwd, memory_root=root) if cwd else None
            pdir = str(proj.get("dir")) if proj and not proj.get("private") else None
            matched = match_hints(prompt, pdir, root)
            already_hinted = set(state.get("hinted_cards") or [])
            fresh = [m for m in matched if m not in already_hinted]
            if fresh:
                messages.append("[Muninn 记忆线索] 可能相关的历史卡片：" + "、".join(fresh) + "。")
                already_hinted.update(fresh)
                state["hinted_cards"] = sorted(already_hinted)[-30:]
            state["last_hinted_prompt"] = prompt[:200]
            dirty = True

    if dirty:
        save_session_state(session_id, cwd, state, root)

    if not messages:
        return {"terminationBehavior": ""} if harness == "antigravity" else {}

    combined = "\n".join(messages)[:1200]
    if harness == "antigravity":
        return {
            "injectSteps": [{"systemMessage": {"systemMessage": combined}}],
            "terminationBehavior": "",
        }
    return {
        "hookSpecificOutput": {
            "hookEventName": "UserPromptSubmit",
            "additionalContext": combined,
        }
    }


def main() -> int:
    ap = argparse.ArgumentParser(description="Muninn PreInvocation Hook")
    ap.add_argument("--harness", choices=["antigravity", "claude", "codex", "grok"], default="antigravity")
    args = ap.parse_args()
    try:
        raw = sys.stdin.read()
        payload = json.loads(raw) if raw.strip() else {}
        out = evaluate_pre_invocation(args.harness, payload if isinstance(payload, dict) else {})
    except Exception:
        out = {}
    sys.stdout.write(json.dumps(out, ensure_ascii=False) + "\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
