#!/usr/bin/env python3
"""
Muninn Memory Sync, Auto-Cards Maintainer, 14-Day Journal Archiver & Indexer (muninn_sync.py).
Responsibilities:
1. Maintain <!-- auto:cards -->...<!-- /auto:cards --> block inside each project's MEMORY.md
2. Archive journal.md sections older than 14 days into archive/YYYY-MM.md
3. Build .config/hint-index.json (for ms-level PreInvocation hints)
4. Write .config/status.json & .config/last-refresh (triggers Orca plugin polling)
5. Rebuild or incrementally update SQLite FTS5 v5 index under sync.lock
6. Optional local git commit (--commit) inside memory repo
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
import os
import re
import subprocess
import time
from pathlib import Path
from typing import Any

from project_resolver import classify_lifecycle, load_muninn_config, load_projects_registry
from search import get_meta, parse_frontmatter, rebuild_index
from platform_compat import FileLock, atomic_write_json, atomic_write_text, get_memory_root

AUTO_CARDS_START = "<!-- auto:cards -->"
AUTO_CARDS_END = "<!-- /auto:cards -->"
DISMISSAL_HEAD_RE = re.compile(r"侧边栏划掉待办|划掉待办")


def _parse_date_head(heading: str) -> dt.date | None:
    m = re.match(r"^(\d{4})-(\d{2})-(\d{2})\b", heading.strip())
    if not m:
        return None
    try:
        return dt.date(int(m.group(1)), int(m.group(2)), int(m.group(3)))
    except ValueError:
        return None


def archive_old_journal(mem_dir: Path, retain_days: int = 14, today: dt.date | None = None) -> int:
    """Move journal sections older than retain_days to archive/YYYY-MM.md."""
    jp = mem_dir / "journal.md"
    if not jp.exists():
        return 0
    raw = jp.read_text(encoding="utf-8", errors="replace")
    lines = raw.splitlines()
    preamble: list[str] = []
    sections: list[tuple[str, list[str]]] = []
    cur_head: str | None = None
    cur_body: list[str] = []
    for line in lines:
        m = re.match(r"^##\s+(.+)$", line)
        if m:
            if cur_head is not None:
                sections.append((cur_head, cur_body))
            cur_head = m.group(1).strip()
            cur_body = []
        else:
            if cur_head is None:
                preamble.append(line)
            else:
                cur_body.append(line)
    if cur_head is not None:
        sections.append((cur_head, cur_body))

    ref = today or dt.date.today()
    keep: list[tuple[str, list[str]]] = []
    archived_by_month: dict[str, list[str]] = {}
    moved = 0

    for head, body in sections:
        d = _parse_date_head(head)
        if d and (ref - d).days > retain_days:
            ym = f"{d.year:04d}-{d.month:02d}"
            block = "\n".join([f"## {head}", *body]).strip()
            archived_by_month.setdefault(ym, []).append(block)
            moved += 1
        else:
            keep.append((head, body))

    if moved == 0:
        return 0

    arch_dir = mem_dir / "archive"
    arch_dir.mkdir(parents=True, exist_ok=True)
    for ym, blocks in archived_by_month.items():
        ap = arch_dir / f"{ym}.md"
        existing = ap.read_text(encoding="utf-8", errors="replace").strip() if ap.exists() else f"# {ym} 归档日志"
        addition = "\n\n".join(b for b in blocks if b not in existing)
        if addition:
            new_arch = existing + "\n\n" + addition + "\n"
            atomic_write_text(ap, new_arch)

    out_parts = [("\n".join(preamble).strip() or "# 工作日志")]
    for head, body in keep:
        out_parts.append("\n".join([f"## {head}", *body]).strip())
    atomic_write_text(jp, "\n\n".join(out_parts).strip() + "\n")
    return moved


def scan_project_cards(mem_dir: Path) -> dict[str, Any]:
    """Scan flat *.md cards and modules/*.md in a project memory folder."""
    cards: list[dict[str, Any]] = []
    modules: list[dict[str, Any]] = []
    hard_rules = 0
    decisions = 0
    repeat_lessons: list[dict[str, Any]] = []

    if not mem_dir.exists():
        return {
            "cards": cards,
            "modules": modules,
            "hard_rules": 0,
            "decisions": 0,
            "repeat_lessons": repeat_lessons,
        }

    for md in sorted(mem_dir.glob("*.md")):
        if md.name in {"MEMORY.md", "journal.md", "architecture.md"}:
            continue
        text = md.read_text(encoding="utf-8", errors="replace")
        fm, body = parse_frontmatter(text)
        slug = md.stem
        title = str(get_meta(fm, "title", "") or slug)
        grp = str(get_meta(fm, "group", "参考"))
        prof = str(get_meta(fm, "profile", "") or "")
        kw = get_meta(fm, "keywords", [])
        kw_list = kw if isinstance(kw, list) else ([str(kw)] if kw else [])
        desc = str(fm.get("description", "") or "")
        item = {
            "slug": slug,
            "title": title,
            "group": grp,
            "profile": prof,
            "keywords": kw_list,
            "description": desc,
            "rel_file": md.name,
        }
        cards.append(item)
        if prof == "项目":
            hard_rules += 1
        if grp == "决策":
            decisions += 1
        if grp == "教训":
            repeats = len(re.findall(r"(?m)^\s*-\s*又出现\s*·", body))
            upgraded = bool(re.search(r"(?m)^\s*-\s*已升级\s*·", body))
            if repeats > 0 and not upgraded:
                repeat_lessons.append(
                    {
                        "slug": slug,
                        "title": title,
                        "repeats": repeats,
                        "description": desc,
                    }
                )

    mod_dir = mem_dir / "modules"
    if mod_dir.is_dir():
        for md in sorted(mod_dir.glob("*.md")):
            text = md.read_text(encoding="utf-8", errors="replace")
            fm, body = parse_frontmatter(text)
            slug = md.stem
            title = str(get_meta(fm, "title", "") or slug)
            prefix = str(get_meta(fm, "module", "") or "")
            kw = get_meta(fm, "keywords", [])
            kw_list = kw if isinstance(kw, list) else ([str(kw)] if kw else [])
            modules.append(
                {
                    "slug": slug,
                    "title": title,
                    "module": prefix,
                    "keywords": kw_list,
                    "rel_file": f"modules/{md.name}",
                }
            )

    return {
        "cards": cards,
        "modules": modules,
        "hard_rules": hard_rules,
        "decisions": decisions,
        "repeat_lessons": repeat_lessons,
    }


def render_auto_cards_block(scan: dict[str, Any]) -> str:
    lines = [AUTO_CARDS_START]
    cards = scan["cards"]
    modules = scan["modules"]
    if not cards and not modules:
        lines.append("- （暂无独立卡片）")
    else:
        for c in cards:
            tag = f"[{c['group']}]"
            if c.get("profile"):
                tag = f"[{c['group']}/{c['profile']}]"
            desc = f" — {c['description']}" if c.get("description") else ""
            lines.append(f"- `{c['slug']}` {tag} {c['title']}{desc}")
        for m in modules:
            mp = f" (`{m['module']}`)" if m.get("module") else ""
            lines.append(f"- `module-{m['slug']}` [模块]{mp} {m['title']}")
    lines.append(AUTO_CARDS_END)
    return "\n".join(lines)


def update_memory_auto_cards(mem_dir: Path, scan: dict[str, Any], display: str) -> dict[str, Any]:
    mp = mem_dir / "MEMORY.md"
    block = render_auto_cards_block(scan)
    if not mp.exists():
        template = (
            f"# {display}\n\n"
            f"{block}\n\n"
            "## 简报\n\n"
            "### 现状\n"
            "- 已接入本机雾尼记忆库。\n\n"
            "### 未了事项\n"
            "等负责人定或亲手做：\n"
            "等开工：\n"
            "等数据或到期复看：\n\n"
            "### 名词表\n"
            "- （待补充）\n"
        )
        atomic_write_text(mp, template)
        raw = template
    else:
        raw = mp.read_text(encoding="utf-8", errors="replace")
        pat = re.compile(r"<!--\s*auto:cards\s*-->[\s\S]*?<!--\s*/auto:cards\s*-->")
        if pat.search(raw):
            new_raw = pat.sub(lambda _m: block, raw, count=1)
        else:
            # Insert right after first H1 heading
            m = re.match(r"^(# .+\r?\n)", raw)
            if m:
                new_raw = raw[: m.end()] + "\n" + block + "\n" + raw[m.end() :]
            else:
                new_raw = f"# {display}\n\n{block}\n\n" + raw
        if new_raw != raw:
            atomic_write_text(mp, new_raw)
            raw = new_raw

    lines_cnt = len(raw.splitlines())
    chars_cnt = len(raw)
    return {"lines": lines_cnt, "chars": chars_cnt}


def parse_pending_items(mem_dir: Path) -> dict[str, list[dict[str, Any]]]:
    """Parse ### 未了事项 into its 3 canonical groups."""
    groups: dict[str, list[dict[str, Any]]] = {
        "等负责人定或亲手做": [],
        "等开工": [],
        "等数据或到期复看": [],
    }
    mp = mem_dir / "MEMORY.md"
    if not mp.exists():
        return groups
    raw = mp.read_text(encoding="utf-8", errors="replace")
    # Search after <!-- /auto:cards -->
    end_marker = raw.find(AUTO_CARDS_END)
    body = raw[end_marker + len(AUTO_CARDS_END) :] if end_marker != -1 else raw
    m_sec = re.search(r"(?m)^###\s+未了事项\s*$", body)
    if not m_sec:
        return groups
    sec_tail = body[m_sec.end() :]
    m_next = re.search(r"(?m)^#{2,3}\s+", sec_tail)
    sec = sec_tail[: m_next.start()] if m_next else sec_tail

    cur_grp: str | None = None
    cur_item: dict[str, Any] | None = None
    for line in sec.splitlines():
        s = line.strip()
        if not s:
            continue
        clean_hdr = s.rstrip("：:")
        if clean_hdr in groups and not line.startswith(" ") and not line.startswith("-"):
            cur_grp = clean_hdr
            cur_item = None
            continue
        if cur_grp and re.match(r"^-\s+", line):
            text = line[2:].strip()
            refs = re.findall(r"〔([^〕]+)〕", text)
            clean_text = re.sub(r"\s*〔[^〕]+〕", "", text).strip()
            cur_item = {
                "group": cur_grp,
                "raw": text,
                "text": clean_text,
                "refs": refs,
                "continuation": [],
            }
            groups[cur_grp].append(cur_item)
        elif cur_item is not None and (line.startswith("  ") or line.startswith("\t")):
            cur_item["continuation"].append(s)
    return groups


def _compute_tree_fingerprint(memory_root: Path) -> str:
    h = hashlib.sha256()
    cfg = memory_root / ".config"
    for f in (cfg / "projects.json", cfg / "muninn.json"):
        if f.exists():
            st = f.stat()
            h.update(f"{f.name}:{st.st_mtime_ns}:{st.st_size}\n".encode("utf-8"))
    pdir = memory_root / "projects"
    if pdir.exists():
        for md in sorted(pdir.rglob("*.md")):
            st = md.stat()
            rel = md.relative_to(memory_root).as_posix()
            h.update(f"{rel}:{st.st_mtime_ns}:{st.st_size}\n".encode("utf-8"))
    return h.hexdigest()


def _git_commit_memory(memory_root: Path, msg: str) -> bool:
    if not (memory_root / ".git").exists():
        return False
    try:
        kwargs: dict[str, Any] = {
            "capture_output": True,
            "text": True,
            "timeout": 15,
            "encoding": "utf-8",
            "errors": "replace",
        }
        if os.name == "nt":
            kwargs["creationflags"] = subprocess.CREATE_NO_WINDOW
        st = subprocess.run(["git", "-C", str(memory_root), "status", "--porcelain"], **kwargs)
        if not (st.stdout or "").strip():
            return False
        subprocess.run(["git", "-C", str(memory_root), "add", "-A"], **kwargs)
        res = subprocess.run(["git", "-C", str(memory_root), "commit", "-m", msg], **kwargs)
        return res.returncode == 0
    except Exception:
        return False


def run_sync(
    memory_root: Path | None = None,
    if_changed: bool = False,
    project_filter: str | None = None,
    commit: bool = False,
    commit_msg: str = "muninn: sync memory & index",
    quiet: bool = False,
    skip_git_lifecycle: bool = False,
) -> dict[str, Any]:
    root = memory_root or get_memory_root()
    cfg = load_muninn_config(root)
    max_lines = int(cfg.get("max_memory_lines", 200))
    max_chars = int(cfg.get("max_memory_chars", 25000))
    page_full_ratio = float(cfg.get("page_full_ratio", 0.9))
    retain_days = int(cfg.get("journal_retain_days", 14))

    lock_path = root / ".config" / "sync.lock"
    with FileLock(lock_path, timeout=15.0):
        fp_file = root / ".config" / ".tmp" / "last-sync-fp.txt"
        fp = _compute_tree_fingerprint(root)
        if if_changed and fp_file.exists() and (root / ".config" / "index.sqlite").exists():
            if fp_file.read_text(encoding="utf-8").strip() == fp:
                return {"changed": False, "skipped": True}

        projs = load_projects_registry(root)
        status_projects: dict[str, Any] = {}
        hint_index: dict[str, list[dict[str, Any]]] = {}
        archived_total = 0

        for proj in projs:
            if proj.get("retired"):
                continue
            pdir_name = str(proj.get("dir", ""))
            if not pdir_name:
                continue
            mem_dir = root / "projects" / pdir_name
            mem_dir.mkdir(parents=True, exist_ok=True)
            display = str(proj.get("display", pdir_name))

            if not project_filter or project_filter == pdir_name:
                archived_total += archive_old_journal(mem_dir, retain_days=retain_days)

            scan = scan_project_cards(mem_dir)
            budget = update_memory_auto_cards(mem_dir, scan, display)
            pending = parse_pending_items(mem_dir)
            lifecycle = classify_lifecycle(proj, memory_root=root, cfg=cfg, skip_git=skip_git_lifecycle)

            page_full = (
                budget["lines"] >= int(max_lines * page_full_ratio)
                or budget["chars"] >= int(max_chars * page_full_ratio)
            )

            status_projects[pdir_name] = {
                "dir": pdir_name,
                "display": display,
                "lifecycle": lifecycle,
                "private": bool(proj.get("private")),
                "paused": bool(proj.get("paused")),
                "is_outer": bool(proj.get("is_outer")),
                "is_global": bool(proj.get("is_global")),
                "lines": budget["lines"],
                "chars": budget["chars"],
                "page_full": page_full,
                "card_count": len(scan["cards"]),
                "module_count": len(scan["modules"]),
                "hard_rules": scan["hard_rules"],
                "decisions": scan["decisions"],
                "pending_owner": len(pending["等负责人定或亲手做"]),
                "pending_todo": len(pending["等开工"]),
                "pending_watch": len(pending["等数据或到期复看"]),
                "repeat_lessons": scan["repeat_lessons"],
            }

            # Build hint-index entries (keywords -> card slug/title)
            if not proj.get("private"):
                entries: list[dict[str, Any]] = []
                for c in scan["cards"]:
                    kws = [str(k).strip().lower() for k in c["keywords"] if len(str(k).strip()) >= 2]
                    if kws:
                        entries.append(
                            {
                                "card_id": f"{pdir_name}/{c['slug']}",
                                "title": c["title"],
                                "group": c["group"],
                                "keywords": kws[:12],
                            }
                        )
                for m in scan["modules"]:
                    kws = [str(k).strip().lower() for k in m["keywords"] if len(str(k).strip()) >= 2]
                    if m.get("module"):
                        kws.append(str(m["module"]).lower())
                    if kws:
                        entries.append(
                            {
                                "card_id": f"{pdir_name}/modules/{m['slug']}",
                                "title": m["title"],
                                "group": "模块",
                                "keywords": kws[:12],
                            }
                        )
                hint_index[pdir_name] = entries

        idx_info = rebuild_index(root)
        now_ts = int(time.time())
        status_doc = {
            "updated_at": now_ts,
            "indexed_docs": idx_info["indexed_docs"],
            "archived_sections": archived_total,
            "projects": status_projects,
        }
        atomic_write_json(root / ".config" / "status.json", status_doc)
        atomic_write_json(root / ".config" / "hint-index.json", {"updated_at": now_ts, "projects": hint_index})
        atomic_write_text(root / ".config" / "last-refresh", f"{now_ts}\n")

        # Update fingerprint after our own writes
        new_fp = _compute_tree_fingerprint(root)
        atomic_write_text(fp_file, new_fp + "\n")

        committed = _git_commit_memory(root, commit_msg) if commit else False
        result = {
            "changed": True,
            "indexed_docs": idx_info["indexed_docs"],
            "archived_sections": archived_total,
            "projects_count": len(status_projects),
            "committed": committed,
        }
        if not quiet:
            print(json.dumps(result, ensure_ascii=False))
        return result


if __name__ == "__main__":
    ap = argparse.ArgumentParser(description="Muninn sync: auto-cards, 14-day archive, FTS5 v5 index")
    ap.add_argument("--if-changed", action="store_true")
    ap.add_argument("--project", default=None)
    ap.add_argument("--commit", action="store_true")
    ap.add_argument("--message", default="muninn: sync memory & index")
    ap.add_argument("--quiet", action="store_true")
    ap.add_argument("--skip-git", action="store_true")
    args = ap.parse_args()
    run_sync(
        if_changed=args.if_changed,
        project_filter=args.project,
        commit=args.commit,
        commit_msg=args.message,
        quiet=args.quiet,
        skip_git_lifecycle=args.skip_git,
    )
