#!/usr/bin/env python3
"""
Muninn Orca Panel Backend Actions (muninn_panel_actions.py).
Provides zero-token atomic actions invoked by local.muninn-panel worker:
- detail: resolve 〔ref〕 cards / open-items section / module card / FTS5 fallback (max 3200 chars, scrubbed)
- lesson_detail: return stripped lesson card body & project path
- resolve --mode decide|done: single sync.lock 4-step atomic writeback (zero orphan decision cards!)
- set_project_state --action pause|resume: update projects.json under projects.lock
- resolve_workspaces: match Orca workspace list to local project directory
"""
from __future__ import annotations

import sys as _sys
from pathlib import Path as _Path
if str(_Path(__file__).resolve().parent) not in _sys.path:
    _sys.path.insert(0, str(_Path(__file__).resolve().parent))

import argparse
import datetime as dt
import hashlib
import json
import re
import sys
from pathlib import Path
from typing import Any

from curator import load_curator_state, save_curator_state
from muninn_sync import AUTO_CARDS_END, run_sync
from project_resolver import load_projects_registry, project_paths, resolve_path
from redact import scrub
from search import format_frontmatter, get_meta, parse_frontmatter, search_memory
from platform_compat import (
    FileLock,
    atomic_write_json,
    atomic_write_text,
    canon_path,
    get_memory_root,
)

MAX_DETAIL_CHARS = 3200


def _cjk_bigrams(text: str) -> set[str]:
    out: set[str] = set()
    for m in re.finditer(r"[\u4e00-\u9fff]+", text):
        s = m.group(0)
        for i in range(len(s) - 1):
            out.add(s[i : i + 2])
    for m in re.finditer(r"[a-z0-9]{2,}", text.lower()):
        out.add(m.group(0))
    return out


def _best_markdown_section(body: str, query_text: str) -> str:
    """For multi-section files like open-items.md, pick best matching ##/### section by bigram overlap >= 3."""
    sections: list[tuple[str, str]] = []
    cur_h = ""
    cur_lines: list[str] = []
    for line in body.splitlines():
        if re.match(r"^#{2,3}\s+", line):
            if cur_h or cur_lines:
                sections.append((cur_h, "\n".join(cur_lines).strip()))
            cur_h = line.strip()
            cur_lines = [line]
        else:
            cur_lines.append(line)
    if cur_h or cur_lines:
        sections.append((cur_h, "\n".join(cur_lines).strip()))

    if len(sections) <= 1:
        return body

    q_grams = _cjk_bigrams(query_text)
    best_score = 0
    best_sec = ""
    for _h, sec_txt in sections:
        score = len(q_grams & _cjk_bigrams(sec_txt))
        if score > best_score:
            best_score = score
            best_sec = sec_txt
    return best_sec if best_score >= 3 else body


_SAFE_SLUG_RE = re.compile(r"^[A-Za-z0-9_][A-Za-z0-9_.\-]{0,80}$")


def _within_dir(target: Path, parent: Path) -> bool:
    tc = canon_path(target)
    pc = canon_path(parent).rstrip("/")
    return bool(tc and pc and tc.startswith(pc + "/"))


def _read_card_file(mem_dir: Path, ref: str) -> tuple[str, str, str] | None:
    slug = ref.strip().strip("`")
    if not _SAFE_SLUG_RE.match(slug):
        return None
    if slug.startswith("module-"):
        mod_slug = slug[len("module-") :]
        if not _SAFE_SLUG_RE.match(mod_slug):
            return None
        fp = mem_dir / "modules" / f"{mod_slug}.md"
    else:
        fp = mem_dir / f"{slug}.md"
        if not fp.exists():
            fp2 = mem_dir / "modules" / f"{slug}.md"
            if fp2.exists():
                fp = fp2
    if not _within_dir(fp, mem_dir) or not fp.exists():
        return None
    raw = fp.read_text(encoding="utf-8", errors="replace")
    fm, body = parse_frontmatter(raw)
    title = str(get_meta(fm, "title", "") or slug)
    return slug, title, body


def action_detail(
    project_dir: str,
    item_text: str,
    refs: list[str] | None = None,
    memory_root: Path | None = None,
) -> dict[str, Any]:
    if not _SAFE_SLUG_RE.match(str(project_dir or "")):
        return {"ok": False, "error": f"Invalid project identifier: {project_dir}", "cards": []}
    if not _SAFE_SLUG_RE.match(str(project_dir or "")):
        return {"ok": False, "error": f"Invalid project identifier: {project_dir}"}
    root = memory_root or get_memory_root()
    mem_dir = root / "projects" / project_dir
    ref_list = list(refs or [])
    if not ref_list:
        ref_list = re.findall(r"〔([^〕]+)〕", item_text or "")

    # Guarantee open-items stays in top 5 when >=4 refs
    if len(ref_list) >= 4 and "open-items" in ref_list:
        ref_list = ["open-items"] + [r for r in ref_list if r != "open-items"]
    ref_list = ref_list[:5]

    cards_out: list[dict[str, str]] = []
    total_chars = 0
    for r in ref_list:
        found = _read_card_file(mem_dir, r)
        if not found:
            continue
        slug, title, body = found
        if slug == "open-items":
            body = _best_markdown_section(body, item_text)
        clean_body = scrub(body.strip())
        budget = max(200, MAX_DETAIL_CHARS - total_chars)
        if len(clean_body) > budget:
            clean_body = clean_body[:budget].rstrip() + "\n…（已截断）"
        total_chars += len(clean_body)
        cards_out.append({"slug": slug, "title": title, "content": clean_body})
        if total_chars >= MAX_DETAIL_CHARS:
            break

    # Fallback: single FTS5 --no-log card hit when no explicit refs resolved
    if not cards_out and item_text.strip():
        hits = search_memory(
            item_text,
            project=project_dir,
            limit=1,
            include_logs=False,
            log_search=False,
            memory_root=root,
        )
        for h in hits:
            fp = root / h["rel_path"]
            if fp.exists():
                _, body = parse_frontmatter(fp.read_text(encoding="utf-8", errors="replace"))
                clean_body = scrub(body.strip())[:MAX_DETAIL_CHARS]
                cards_out.append({"slug": h["card_id"], "title": h["title"], "content": clean_body})

    return {"ok": True, "project": project_dir, "cards": cards_out}


def action_lesson_detail(project_dir: str, slug: str, memory_root: Path | None = None) -> dict[str, Any]:
    if not _SAFE_SLUG_RE.match(str(project_dir or "")) or not _SAFE_SLUG_RE.match(str(slug or "")):
        return {"ok": False, "error": f"Invalid project or lesson slug: {project_dir}/{slug}"}
    if not _SAFE_SLUG_RE.match(str(project_dir or "")):
        return {"ok": False, "error": f"Invalid project identifier: {project_dir}"}
    root = memory_root or get_memory_root()
    mem_dir = root / "projects" / project_dir
    fp = mem_dir / f"{slug}.md"
    if not _within_dir(fp, mem_dir) or not fp.exists():
        return {"ok": False, "error": f"Lesson card not found: {project_dir}/{slug}.md"}
    fm, body = parse_frontmatter(fp.read_text(encoding="utf-8", errors="replace"))
    projs = load_projects_registry(root)
    proj = next((p for p in projs if p.get("dir") == project_dir), None)
    ppaths = project_paths(proj) if proj else []
    return {
        "ok": True,
        "project": project_dir,
        "slug": slug,
        "title": str(get_meta(fm, "title", "") or slug),
        "project_path": ppaths[0] if ppaths else "",
        "content": scrub(body.strip())[:MAX_DETAIL_CHARS],
    }


def _collapse_ws(s: str) -> str:
    return re.sub(r"\s+", " ", (s or "").strip())


def _strip_refs(s: str) -> str:
    return _collapse_ws(re.sub(r"\s*〔[^〕]+〕", "", s or ""))


def _locate_pending_line(mem_raw: str, target_item: str) -> tuple[int, int, str]:
    """
    Locate a unique `- ` item inside ### 未了事项 (after <!-- /auto:cards -->).
    Returns (start_line_idx, end_line_idx_exclusive, matched_raw_text).
    Raises ValueError if 0 or >1 ambiguous matches (zero orphan decision cards!).
    """
    lines = mem_raw.splitlines()
    end_marker_line = 0
    for idx, ln in enumerate(lines):
        if AUTO_CARDS_END in ln:
            end_marker_line = idx + 1
            break

    sec_start = -1
    sec_end = len(lines)
    for idx in range(end_marker_line, len(lines)):
        if re.match(r"^###\s+未了事项\s*$", lines[idx].strip()):
            sec_start = idx + 1
            continue
        if sec_start != -1 and re.match(r"^#{2,3}\s+", lines[idx].strip()):
            sec_end = idx
            break

    if sec_start == -1:
        raise ValueError("MEMORY.md missing '### 未了事项' section.")

    candidates: list[tuple[int, int, str]] = []
    i = sec_start
    while i < sec_end:
        if re.match(r"^-\s+", lines[i]):
            raw_item = lines[i][2:].strip()
            j = i + 1
            while j < sec_end and (lines[j].startswith("  ") or lines[j].startswith("\t")):
                j += 1
            candidates.append((i, j, raw_item))
            i = j
        else:
            i += 1

    t_exact = _collapse_ws(target_item)
    t_noref = _strip_refs(target_item)

    # Pass 1: exact collapsed match
    m1 = [c for c in candidates if _collapse_ws(c[2]) == t_exact]
    if len(m1) == 1:
        return m1[0]
    if len(m1) > 1:
        raise ValueError(f"Ambiguous exact matches ({len(m1)}) for pending item.")

    # Pass 2: ref-stripped exact match
    m2 = [c for c in candidates if _strip_refs(c[2]) == t_noref]
    if len(m2) == 1:
        return m2[0]
    if len(m2) > 1:
        raise ValueError(f"Ambiguous ref-stripped matches ({len(m2)}) for pending item.")

    # Pass 3: unique 24-char prefix match
    pref = t_noref[:24]
    if len(pref) >= 8:
        m3 = [c for c in candidates if _strip_refs(c[2]).startswith(pref)]
        if len(m3) == 1:
            return m3[0]
        if len(m3) > 1:
            raise ValueError(f"Ambiguous prefix matches ({len(m3)}) for '{pref}'.")

    raise ValueError(f"Pending item not found uniquely in MEMORY.md: {t_noref[:40]}")


def _slugify(text: str) -> str:
    ascii_part = re.sub(r"[^a-z0-9]+", "-", text.lower()).strip("-")
    if len(ascii_part) >= 4:
        return ascii_part[:28].strip("-")
    return "item"


def _prepend_journal(mem_dir: Path, heading: str, bullet: str) -> None:
    jp = mem_dir / "journal.md"
    existing = jp.read_text(encoding="utf-8", errors="replace").strip() if jp.exists() else "# 工作日志"
    entry = f"## {heading}\n- {bullet}"
    lines = existing.splitlines()
    if lines and lines[0].startswith("# "):
        top = lines[0]
        rest = "\n".join(lines[1:]).strip()
        new_txt = f"{top}\n\n{entry}\n\n{rest}\n" if rest else f"{top}\n\n{entry}\n"
    else:
        new_txt = f"# 工作日志\n\n{entry}\n\n{existing}\n" if existing else f"# 工作日志\n\n{entry}\n"
    atomic_write_text(jp, new_txt)


def action_resolve(
    project_dir: str,
    item_text: str,
    mode: str,
    decision_text: str = "",
    memory_root: Path | None = None,
    commit: bool = True,
) -> dict[str, Any]:
    """
    Atomic 4-step writeback under single sync.lock (zero orphan decision cards):
    1. Uniquely locate item in MEMORY.md ### 未了事项 (raises before creating any card!)
    2. If mode == 'decide', escape leading '#' + scrub & write decision-<slug>-<sha1_6>.md
    3. Remove item + indented continuation lines from MEMORY.md
    4. Prepend journal.md entry (and for mode == 'done', mark heading seen so curator stays asleep)
    5. Sync & commit
    """
    if mode not in {"decide", "done"}:
        return {"ok": False, "error": f"Invalid mode: {mode}"}
    if mode == "decide" and not (decision_text or "").strip():
        return {"ok": False, "error": "Decision text cannot be empty."}

    if not _SAFE_SLUG_RE.match(str(project_dir or "")):
        return {"ok": False, "error": f"Invalid project identifier: {project_dir}"}
    root = memory_root or get_memory_root()
    mem_dir = root / "projects" / project_dir
    mp = mem_dir / "MEMORY.md"
    if not mp.exists():
        return {"ok": False, "error": f"MEMORY.md not found for {project_dir}"}

    today = dt.date.today().isoformat()
    stamp = dt.datetime.now().strftime("%Y-%m-%d %H:%M")
    card_slug = ""

    with FileLock(root / ".config" / "sync.lock", timeout=15.0):
        mem_raw = mp.read_text(encoding="utf-8", errors="replace")
        try:
            start_i, end_i, matched_raw = _locate_pending_line(mem_raw, item_text)
        except ValueError as exc:
            return {"ok": False, "error": str(exc)}

        clean_label = _strip_refs(matched_raw)
        short_label = clean_label[:20]

        if mode == "decide":
            safe_dec = scrub(decision_text.strip())
            # Escape user-entered leading '#' so markdown headings don't break card structure
            safe_dec = re.sub(r"(?m)^(#+)", r"\\\1", safe_dec)
            digest = hashlib.sha1(f"{today}:{clean_label}:{safe_dec}".encode("utf-8")).hexdigest()[:6]
            card_slug = f"decision-{_slugify(clean_label)}-{digest}"
            fm = {
                "name": card_slug,
                "description": f"负责人拍板结论：{clean_label[:48]}",
                "metadata": {
                    "type": "project",
                    "title": f"拍板：{clean_label[:36]}",
                    "keywords": [short_label, "拍板", "决策"],
                    "group": "决策",
                    "modified": today,
                },
            }
            card_body = (
                f"**已定 · {today} · 负责人（于雾尼侧边栏直接拍板）**\n\n"
                f"### 原待定事项\n{scrub(matched_raw)}\n\n"
                f"### 拍板结论\n{safe_dec}\n"
            )
            atomic_write_text(mem_dir / f"{card_slug}.md", format_frontmatter(fm) + "\n" + card_body)

        # Remove matched pending item and continuation lines
        lines = mem_raw.splitlines()
        new_lines = lines[:start_i] + lines[end_i:]
        atomic_write_text(mp, "\n".join(new_lines) + "\n")

        if mode == "decide":
            heading = f"{stamp} 侧边栏拍板 · {short_label}"
            bullet = f"做了：负责人直接拍板：{scrub(decision_text.strip())[:120]}（见 `〔{card_slug}〕`）"
            _prepend_journal(mem_dir, heading, bullet)
            dismiss_heading = ""
        else:
            heading = f"{stamp} 侧边栏划掉待办 · {short_label}"
            bullet = f"做了：负责人在侧边栏划掉已办事项：{scrub(clean_label)[:120]}"
            _prepend_journal(mem_dir, heading, bullet)
            dismiss_heading = heading

    # Canonical lock hierarchy: projects.lock (L1) -> curator.lock (L2) -> sync.lock (L3).
    # Never acquire curator.lock inside sync.lock!
    if dismiss_heading:
        with FileLock(root / ".config" / "curator.lock", timeout=10.0):
            cstate = load_curator_state(root)
            pstate = cstate.setdefault("projects", {}).setdefault(project_dir, {})
            seen = list(pstate.get("seen") or [])
            if dismiss_heading not in seen:
                seen.insert(0, dismiss_heading)
            pstate["seen"] = seen[:200]
            save_curator_state(cstate, root)

    sync_res = run_sync(
        memory_root=root,
        project_filter=project_dir,
        commit=commit,
        commit_msg=f"muninn(panel): {mode} pending item in {project_dir}",
        quiet=True,
        skip_git_lifecycle=True,
    )
    return {
        "ok": True,
        "mode": mode,
        "project": project_dir,
        "card_slug": card_slug or None,
        "sync": sync_res,
    }


def action_set_project_state(
    project_dir: str,
    action: str,
    memory_root: Path | None = None,
    commit: bool = True,
) -> dict[str, Any]:
    if action not in {"pause", "resume"}:
        return {"ok": False, "error": f"Invalid action: {action}"}
    root = memory_root or get_memory_root()
    pfile = root / ".config" / "projects.json"
    today = dt.date.today().isoformat()
    with FileLock(root / ".config" / "projects.lock", timeout=10.0):
        data = json.loads(pfile.read_text(encoding="utf-8"))
        projs = data.get("projects") if isinstance(data, dict) else data
        found = False
        for p in projs:
            if p.get("dir") == project_dir:
                if action == "pause":
                    p["paused"] = True
                else:
                    p["paused"] = False
                    p["resumed_at"] = today
                found = True
                break
        if not found:
            return {"ok": False, "error": f"Project not found: {project_dir}"}
        atomic_write_json(pfile, data)

    run_sync(
        memory_root=root,
        project_filter=project_dir,
        commit=commit,
        commit_msg=f"muninn(panel): {action} project {project_dir}",
        quiet=True,
        skip_git_lifecycle=True,
    )
    return {"ok": True, "project": project_dir, "action": action}


def action_resolve_workspaces(
    project_dir: str,
    workspaces: list[dict[str, Any]],
    memory_root: Path | None = None,
) -> dict[str, Any]:
    """Filter out non-local SSH/remote workspaces and find best local workspace for project_dir."""
    root = memory_root or get_memory_root()
    projs = load_projects_registry(root)
    local_ws = [
        w
        for w in workspaces
        if isinstance(w, dict) and (w.get("hostId") in (None, "", "local"))
    ]

    matches: list[tuple[int, dict[str, Any]]] = []
    for w in local_ws:
        wpath = str(w.get("path") or "")
        if not wpath:
            continue
        resolved = resolve_path(wpath, memory_root=root, projects=projs)
        if resolved and resolved.get("dir") == project_dir:
            # Prefer exact registered root path (score 2) over nested worktree (score 1)
            p_roots = {canon_path(x) for x in project_paths(resolved)}
            score = 2 if canon_path(wpath) in p_roots else 1
            matches.append((score, w))

    matches.sort(key=lambda x: -x[0])
    chosen = matches[0][1] if matches else None
    return {
        "ok": True,
        "project": project_dir,
        "workspace": chosen,
        "candidate_count": len(matches),
    }


def main() -> int:
    ap = argparse.ArgumentParser(description="Muninn Panel Actions CLI")
    sub = ap.add_subparsers(dest="cmd", required=True)

    p_det = sub.add_parser("detail")
    p_det.add_argument("--project", required=True)
    p_det.add_argument("--item", required=True)
    p_det.add_argument("--refs", default="")

    p_les = sub.add_parser("lesson_detail")
    p_les.add_argument("--project", required=True)
    p_les.add_argument("--slug", required=True)

    p_res = sub.add_parser("resolve")
    p_res.add_argument("--project", required=True)
    p_res.add_argument("--item", required=True)
    p_res.add_argument("--mode", choices=["decide", "done"], required=True)
    p_res.add_argument("--decision", default="")
    p_res.add_argument("--decision-stdin", action="store_true")
    p_res.add_argument("--no-commit", action="store_true")

    p_st = sub.add_parser("set_project_state")
    p_st.add_argument("--project", required=True)
    p_st.add_argument("--action", choices=["pause", "resume"], required=True)
    p_st.add_argument("--no-commit", action="store_true")

    p_ws = sub.add_parser("resolve_workspaces")
    p_ws.add_argument("--project", required=True)

    args = ap.parse_args()
    if args.cmd == "detail":
        refs = [r.strip() for r in args.refs.split(",") if r.strip()] if args.refs else None
        out = action_detail(args.project, args.item, refs=refs)
    elif args.cmd == "lesson_detail":
        out = action_lesson_detail(args.project, args.slug)
    elif args.cmd == "resolve":
        dec = sys.stdin.read() if args.decision_stdin else args.decision
        out = action_resolve(args.project, args.item, args.mode, decision_text=dec, commit=not args.no_commit)
    elif args.cmd == "set_project_state":
        out = action_set_project_state(args.project, args.action, commit=not args.no_commit)
    elif args.cmd == "resolve_workspaces":
        raw_in = sys.stdin.read().strip()
        ws_list = json.loads(raw_in) if raw_in else []
        out = action_resolve_workspaces(args.project, ws_list)
    else:
        out = {"ok": False, "error": "unknown_cmd"}

    print(json.dumps(out, ensure_ascii=False))
    return 0 if out.get("ok") else 1


if __name__ == "__main__":
    raise SystemExit(main())
