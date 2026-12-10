#!/usr/bin/env python3
"""
Muninn Curator 9-Invariant Contract Validator (curator_contract.py).
Enforces all 9 non-negotiable invariants before accepting a curator handoff:
1. Single-project write boundary & no forbidden cards/ subdir
2. MEMORY.md budget <= 200 lines AND <= 25,000 chars
3. No raw 7-40 char git commit hashes inside ### 现状
4. Exact 3 plain-text group headers under ### 未了事项 (no ####, no **)
5. No deleted profile: cards
6. Lesson (group: 教训) and module (modules/*.md) bodies untouched (only lesson keywords: may grow)
7. Every un-upgraded repeat lesson (- 又出现 · without - 已升级 ·) listed in ### 未了事项
8. journal.md top ## heading matches own_title verbatim
9. No live secrets leaked into project memory files
"""
from __future__ import annotations

import sys as _sys
from pathlib import Path as _Path
if str(_Path(__file__).resolve().parent) not in _sys.path:
    _sys.path.insert(0, str(_Path(__file__).resolve().parent))

import hashlib
import re
from pathlib import Path
from typing import Any

from muninn_sync import AUTO_CARDS_END, parse_pending_items, scan_project_cards
from project_resolver import load_muninn_config
from redact import has_live_secret
from search import get_meta, parse_frontmatter
from platform_compat import get_memory_root

CANONICAL_PENDING_HEADERS = (
    "等负责人定或亲手做：",
    "等开工：",
    "等数据或到期复看：",
)

_RAW_HASH_RE = re.compile(r"\b[0-9a-f]{7,40}\b")
_BAD_PENDING_HDR_RE = re.compile(
    r"(?m)^\s*(?:#{1,6}\s*|\*\*|-\s*\*\*)(?:等负责人定或亲手做|等开工|等数据或到期复看)"
)


def snapshot_project_invariants(mem_dir: Path) -> dict[str, Any]:
    """Capture pre-curation immutable hashes (profile cards, lesson bodies, module bodies)."""
    snap: dict[str, Any] = {
        "profile_cards": [],
        "lesson_body_hashes": {},
        "module_body_hashes": {},
    }
    if not mem_dir.exists():
        return snap
    for md in sorted(mem_dir.glob("*.md")):
        if md.name in {"MEMORY.md", "journal.md", "architecture.md"}:
            continue
        text = md.read_text(encoding="utf-8", errors="replace")
        fm, body = parse_frontmatter(text)
        prof = str(get_meta(fm, "profile", "") or "")
        grp = str(get_meta(fm, "group", "") or "")
        if prof:
            snap["profile_cards"].append(md.name)
        if grp == "教训":
            snap["lesson_body_hashes"][md.name] = hashlib.sha256(body.strip().encode("utf-8")).hexdigest()
    mod_dir = mem_dir / "modules"
    if mod_dir.is_dir():
        for md in sorted(mod_dir.glob("*.md")):
            text = md.read_text(encoding="utf-8", errors="replace")
            _, body = parse_frontmatter(text)
            snap["module_body_hashes"][md.name] = hashlib.sha256(body.strip().encode("utf-8")).hexdigest()
    return snap


def _extract_section(body: str, heading: str) -> str:
    m = re.search(rf"(?m)^###\s+{re.escape(heading)}\s*$", body)
    if not m:
        return ""
    tail = body[m.end() :]
    m_next = re.search(r"(?m)^#{2,3}\s+", tail)
    return tail[: m_next.start()] if m_next else tail


def validate_curator_handoff(
    project_dir: str,
    own_title: str,
    baseline_snapshot: dict[str, Any] | None = None,
    modified_files: list[str] | None = None,
    memory_root: Path | None = None,
) -> tuple[bool, list[str]]:
    """Validate all 9 curator invariants. Returns (ok, list_of_errors)."""
    root = memory_root or get_memory_root()
    cfg = load_muninn_config(root)
    max_lines = int(cfg.get("max_memory_lines", 200))
    max_chars = int(cfg.get("max_memory_chars", 25000))
    mem_dir = root / "projects" / project_dir
    errors: list[str] = []

    # 1. Single-project write boundary & no cards/ subdir
    if (mem_dir / "cards").exists():
        errors.append("INV-1: Forbidden cards/ subdirectory created; cards must live flat in projects/<dir>/.")
    if modified_files:
        allowed_pref = f"projects/{project_dir}/"
        for f in modified_files:
            nf = f.replace("\\", "/").lstrip("./")
            if not nf.startswith(allowed_pref):
                errors.append(f"INV-1: Out-of-scope file modified by curator: {nf}")

    # 2. MEMORY.md budget
    mp = mem_dir / "MEMORY.md"
    if not mp.exists():
        errors.append("INV-2: MEMORY.md missing.")
        return False, errors

    mem_raw = mp.read_text(encoding="utf-8", errors="replace")
    line_count = len(mem_raw.splitlines())
    char_count = len(mem_raw)
    if line_count > max_lines:
        errors.append(f"INV-2: MEMORY.md exceeds line budget ({line_count} > {max_lines}).")
    if char_count > max_chars:
        errors.append(f"INV-2: MEMORY.md exceeds char budget ({char_count} > {max_chars}).")

    end_idx = mem_raw.find(AUTO_CARDS_END)
    body = mem_raw[end_idx + len(AUTO_CARDS_END) :] if end_idx != -1 else mem_raw

    # 3. No raw commit hashes in ### 现状
    status_sec = _extract_section(body, "现状")
    for m in _RAW_HASH_RE.finditer(status_sec):
        tok = m.group(0)
        # Require at least one digit and one hex letter to avoid matching normal English words
        if any(c.isdigit() for c in tok) and any(c in "abcdef" for c in tok):
            errors.append(f"INV-3: Raw commit hash '{tok}' forbidden in ### 现状.")
            break

    # 4. Exact 3 plain-text headers under ### 未了事项
    pending_sec = _extract_section(body, "未了事项")
    if _BAD_PENDING_HDR_RE.search(pending_sec):
        errors.append("INV-4: Pending group headers must be plain text (no #### or ** bold formatting).")
    pending_lines = [ln.strip() for ln in pending_sec.splitlines() if ln.strip()]
    for hdr in CANONICAL_PENDING_HEADERS:
        if hdr not in pending_lines:
            errors.append(f"INV-4: Missing exact plain-text header '{hdr}' under ### 未了事项.")

    # 5 & 6. Protected profile cards, lesson bodies, module bodies
    if baseline_snapshot:
        for fname in baseline_snapshot.get("profile_cards") or []:
            if not (mem_dir / fname).exists():
                errors.append(f"INV-5: Protected profile card deleted: {fname}")
        for fname, old_hash in (baseline_snapshot.get("lesson_body_hashes") or {}).items():
            fp = mem_dir / fname
            if not fp.exists():
                errors.append(f"INV-6: Lesson card deleted: {fname}")
            else:
                _, cur_body = parse_frontmatter(fp.read_text(encoding="utf-8", errors="replace"))
                cur_hash = hashlib.sha256(cur_body.strip().encode("utf-8")).hexdigest()
                if cur_hash != old_hash:
                    errors.append(f"INV-6: Lesson card body modified (only keywords: may be updated): {fname}")
        for fname, old_hash in (baseline_snapshot.get("module_body_hashes") or {}).items():
            fp = mem_dir / "modules" / fname
            if not fp.exists():
                errors.append(f"INV-6: Module card deleted: modules/{fname}")
            else:
                _, cur_body = parse_frontmatter(fp.read_text(encoding="utf-8", errors="replace"))
                cur_hash = hashlib.sha256(cur_body.strip().encode("utf-8")).hexdigest()
                if cur_hash != old_hash:
                    errors.append(f"INV-6: Module card body modified: modules/{fname}")

    # 7. Un-upgraded repeat lessons must be referenced in ### 未了事项
    scan = scan_project_cards(mem_dir)
    if scan["repeat_lessons"]:
        pending_parsed = parse_pending_items(mem_dir)
        all_pending_text = " ".join(
            item["raw"] for grp_items in pending_parsed.values() for item in grp_items
        )
        for rl in scan["repeat_lessons"]:
            slug = rl["slug"]
            if f"〔{slug}〕" not in all_pending_text and slug not in all_pending_text:
                errors.append(f"INV-7: Un-upgraded repeat lesson '{slug}' not listed in ### 未了事项.")

    # 8. journal.md top heading must match own_title verbatim
    jp = mem_dir / "journal.md"
    if not jp.exists():
        errors.append("INV-8: journal.md missing.")
    else:
        jraw = jp.read_text(encoding="utf-8", errors="replace")
        m_top = re.search(r"(?m)^##\s+(.+)$", jraw)
        top_title = m_top.group(1).strip() if m_top else ""
        if own_title and top_title != own_title.strip():
            errors.append(
                f"INV-8: Top journal.md heading '{top_title}' does not match own_title '{own_title}'."
            )

    # 9. No live secrets leaked
    for md in list(mem_dir.glob("*.md")) + list((mem_dir / "modules").glob("*.md") if (mem_dir / "modules").is_dir() else []):
        if has_live_secret(md.read_text(encoding="utf-8", errors="replace")):
            errors.append(f"INV-9: Live secret detected in {md.name}.")

    return len(errors) == 0, errors
