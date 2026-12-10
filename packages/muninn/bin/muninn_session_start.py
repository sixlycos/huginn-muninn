#!/usr/bin/env python3
"""
Muninn SessionStart Context Injector (muninn_session_start.py).
Fast (<20ms), zero polling: resolves current workspace project and injects:
- Active project hard rules (profile: 项目 cards)
- Compact brief status (pending owner decisions count, un-upgraded repeat lessons)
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

from muninn_sync import parse_pending_items, scan_project_cards
from project_resolver import resolve_path
from redact import scrub
from search import get_meta, parse_frontmatter
from platform_compat import get_memory_root


def build_session_context(cwd: str, memory_root: Path | None = None) -> str:
    root = memory_root or get_memory_root()
    proj = resolve_path(cwd, memory_root=root) if cwd else None
    if not proj or proj.get("private"):
        return ""
    pdir = str(proj.get("dir", ""))
    display = str(proj.get("display", pdir))
    mem_dir = root / "projects" / pdir
    if not mem_dir.exists():
        return ""

    hard_rule_lines: list[str] = []
    for md in sorted(mem_dir.glob("*.md")):
        if md.name in {"MEMORY.md", "journal.md", "architecture.md"}:
            continue
        fm, body = parse_frontmatter(md.read_text(encoding="utf-8", errors="replace"))
        if str(get_meta(fm, "profile", "")) == "项目":
            title = str(get_meta(fm, "title", md.stem))
            snippet = scrub(body.strip()).replace("\n", " ")[:220]
            hard_rule_lines.append(f"- [{md.stem}] {title}: {snippet}")

    scan = scan_project_cards(mem_dir)
    pending = parse_pending_items(mem_dir)
    n_owner = len(pending["等负责人定或亲手做"])
    n_rep = len(scan["repeat_lessons"])

    if not hard_rule_lines and n_owner == 0 and n_rep == 0:
        return ""

    lines = [f"[Muninn · {display} ({pdir})]"]
    if hard_rule_lines:
        lines.append("项目硬规则 (profile: 项目)：")
        lines.extend(hard_rule_lines[:5])
    status_bits: list[str] = []
    if n_owner > 0:
        status_bits.append(f"等负责人定 {n_owner} 项")
    if n_rep > 0:
        status_bits.append(f"待升级重复教训 {n_rep} 项")
    if status_bits:
        lines.append("简报提醒：" + "，".join(status_bits) + "（可用 `memory_get_brief` / `memory_search` 按需查阅）。")
    return "\n".join(lines)[:1400]


def evaluate_session_start(
    harness: str,
    payload: dict[str, Any],
    memory_root: Path | None = None,
) -> dict[str, Any]:
    cwd = str(payload.get("cwd") or "")
    if not cwd:
        ws = payload.get("workspacePaths")
        if isinstance(ws, list) and ws:
            cwd = str(ws[0])
    ctx = build_session_context(cwd, memory_root=memory_root)
    if not ctx:
        return {}
    if harness == "antigravity":
        return {"injectSteps": [{"systemMessage": {"systemMessage": ctx}}]}
    return {
        "hookSpecificOutput": {
            "hookEventName": "SessionStart",
            "additionalContext": ctx,
        }
    }


def main() -> int:
    ap = argparse.ArgumentParser(description="Muninn SessionStart Hook")
    ap.add_argument("--harness", choices=["antigravity", "claude", "codex", "grok"], default="antigravity")
    args = ap.parse_args()
    try:
        raw = sys.stdin.read()
        payload = json.loads(raw) if raw.strip() else {}
        out = evaluate_session_start(args.harness, payload if isinstance(payload, dict) else {})
    except Exception:
        out = {}
    sys.stdout.write(json.dumps(out, ensure_ascii=False) + "\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
