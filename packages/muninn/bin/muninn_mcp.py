#!/usr/bin/env python3
"""
Muninn Resident STDIO MCP Server (muninn_mcp.py).
Zero external dependencies, lazy-loaded heavy modules, read-only SQLite connection pool
keyed on (st_ino, st_mtime_ns, st_size) for <5ms search p50.
Exposes 7 tools:
1. memory_search
2. memory_get_brief
3. memory_pending_decisions
4. memory_record_card
5. memory_update_lesson
6. memory_mark_done
7. memory_impact_check
Also supports direct CLI invocation: --cli <tool_name> --args-json '{...}'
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
import sqlite3
import sys
import time
from pathlib import Path
from typing import Any

# Keep startup footprint minimal: import lightweight platform helpers only
from platform_compat import FileLock, atomic_write_text, canon_path, get_memory_root

SERVER_INFO = {"name": "muninn", "version": "7.3.0-win"}
PROTOCOL_VERSION = "2024-11-05"

TOOLS_SPEC: list[dict[str, Any]] = [
    {
        "name": "memory_search",
        "description": "Search Muninn FTS5 v5 project memory (cards, modules, briefs, journals, archives) with bilingual synonym expansion.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "query": {"type": "string", "description": "Search query keywords or phrase"},
                "project": {"type": "string", "description": "Optional project dir or path to narrow search"},
                "limit": {"type": "integer", "default": 8},
                "include_logs": {"type": "boolean", "default": True},
            },
            "required": ["query"],
        },
    },
    {
        "name": "memory_get_brief",
        "description": "Read a project's one-page MEMORY.md brief (auto:cards stripped by default to save 68% tokens), or read a specific card_id (card/module/journal/archive).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "project": {"type": "string", "description": "Project dir, alias, or filesystem path"},
                "card_id": {"type": "string", "description": "Optional card_id returned by memory_search"},
                "include_auto_cards": {"type": "boolean", "default": False},
            },
        },
    },
    {
        "name": "memory_pending_decisions",
        "description": "List pending items under ### 未了事项 (等负责人定或亲手做 / 等开工 / 等数据或到期复看) for one project or all active projects.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "project": {"type": "string", "description": "Optional project dir or path"},
                "only_owner": {"type": "boolean", "default": False},
            },
        },
    },
    {
        "name": "memory_record_card",
        "description": "Atomically record a new decision/lesson/practice/reference/module card with Jaccard duplicate protection, 3-stage redaction, and incremental FTS5 indexing.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "project": {"type": "string", "description": "Project dir or filesystem path"},
                "title": {"type": "string"},
                "description": {"type": "string"},
                "body": {"type": "string"},
                "group": {"type": "string", "enum": ["决策", "教训", "做法", "参考", "模块"], "default": "决策"},
                "card_type": {"type": "string", "enum": ["project", "feedback", "reference", "user"], "default": "project"},
                "keywords": {"type": "array", "items": {"type": "string"}},
                "slug": {"type": "string"},
                "profile": {"type": "string", "enum": ["", "项目", "身份", "说话", "做事"], "default": ""},
                "module": {"type": "string", "description": "Required relative code path prefix when group='模块'"},
                "force": {"type": "boolean", "default": False},
            },
            "required": ["project", "title", "body"],
        },
    },
    {
        "name": "memory_update_lesson",
        "description": "Append a recurrence ('又出现') or upgrade ('已升级') line, or add synonym keywords to an existing lesson card.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "project": {"type": "string"},
                "slug": {"type": "string"},
                "action": {"type": "string", "enum": ["recurred", "mark_upgraded", "add_keywords"]},
                "note": {"type": "string"},
                "keywords": {"type": "array", "items": {"type": "string"}},
            },
            "required": ["project", "slug", "action"],
        },
    },
    {
        "name": "memory_mark_done",
        "description": "Mark a pending item in MEMORY.md as done (or resolved with a decision) and record in journal.md.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "project": {"type": "string"},
                "item": {"type": "string", "description": "Text of the pending item in MEMORY.md"},
                "decision": {"type": "string", "description": "Optional decision text; if provided, records a decision card too"},
            },
            "required": ["project", "item"],
        },
    },
    {
        "name": "memory_impact_check",
        "description": "Before editing code paths, check matching module pitfall cards, project hard rules (profile: 项目), and related lessons.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "project": {"type": "string", "description": "Project dir or workspace path"},
                "paths": {"type": "array", "items": {"type": "string"}, "description": "Relative or absolute code file paths"},
            },
            "required": ["paths"],
        },
    },
]


class _ReadOnlyPool:
    """In-process read-only SQLite connection keyed by main DB + `-wal` stat signature."""

    def __init__(self) -> None:
        self._conn: sqlite3.Connection | None = None
        self._sig: tuple[int, int, int, int, int] | None = None
        self._path: Path | None = None

    def get(self, db_path: Path) -> sqlite3.Connection | None:
        if not db_path.exists():
            self.close()
            return None
        try:
            st = db_path.stat()
            wal_p = Path(str(db_path) + "-wal")
            if wal_p.exists():
                wst = wal_p.stat()
                wal_m, wal_s = wst.st_mtime_ns, wst.st_size
            else:
                wal_m, wal_s = 0, 0
            sig = (st.st_ino, st.st_mtime_ns, st.st_size, wal_m, wal_s)
        except OSError:
            self.close()
            return None
        if self._conn is not None and self._path == db_path and self._sig == sig:
            return self._conn
        self.close()
        conn = sqlite3.connect(f"file:{db_path.as_posix()}?mode=ro", uri=True, timeout=10.0)
        conn.row_factory = sqlite3.Row
        conn.execute("PRAGMA busy_timeout=5000")
        conn.execute("PRAGMA query_only=ON")
        self._conn = conn
        self._sig = sig
        self._path = db_path
        return conn

    def close(self) -> None:
        if self._conn is not None:
            try:
                self._conn.close()
            except Exception:
                pass
            self._conn = None
            self._sig = None
            self._path = None


_POOL = _ReadOnlyPool()


_SAFE_TOKEN_RE = re.compile(r"^[A-Za-z0-9_][A-Za-z0-9_.\-]{0,80}$")


def _is_within(child: Path, parent: Path) -> bool:
    cc = canon_path(child)
    pc = canon_path(parent).rstrip("/")
    return bool(cc and pc and cc.startswith(pc + "/"))


def _safe_int(val: Any, default: int, lo: int, hi: int) -> int:
    if val is None or isinstance(val, bool):
        return default
    try:
        return max(lo, min(hi, int(val)))
    except (ValueError, TypeError):
        return default


def _resolve_project_dir(project: str | None, memory_root: Path) -> str | None:
    if not project:
        return None
    from project_resolver import resolve_path

    p_clean = str(project).strip()
    hit = resolve_path(p_clean, memory_root=memory_root)
    if hit:
        hdir = str(hit.get("dir") or "")
        if _SAFE_TOKEN_RE.match(hdir):
            return hdir
    if _SAFE_TOKEN_RE.match(p_clean):
        projects_root = memory_root / "projects"
        cand = projects_root / p_clean
        if cand.is_dir() and _is_within(cand, projects_root):
            return p_clean
    return None


def _tokens_set(s: str) -> set[str]:
    out: set[str] = set()
    for m in re.finditer(r"[\u4e00-\u9fff]+", s or ""):
        seg = m.group(0)
        if len(seg) == 1:
            out.add(seg)
        else:
            for i in range(len(seg) - 1):
                out.add(seg[i : i + 2])
    for m in re.finditer(r"[a-z0-9]{2,}", (s or "").lower()):
        out.add(m.group(0))
    return out


def _jaccard(a: str, b: str) -> float:
    sa, sb = _tokens_set(a), _tokens_set(b)
    if not sa or not sb:
        return 0.0
    return len(sa & sb) / float(len(sa | sb))


def _slugify_card(title: str, explicit_slug: str = "") -> str:
    if explicit_slug:
        s = re.sub(r"[^a-zA-Z0-9_\-]+", "-", explicit_slug.strip()).strip("-").lower()
        if s:
            return s[:48]
    ascii_part = re.sub(r"[^a-z0-9]+", "-", title.lower()).strip("-")
    h = hashlib.sha1(title.encode("utf-8")).hexdigest()[:6]
    if len(ascii_part) >= 4:
        return f"{ascii_part[:32].strip('-')}-{h}"
    return f"card-{h}"


def handle_tool(name: str, args: dict[str, Any], memory_root: Path | None = None) -> dict[str, Any]:
    root = memory_root or get_memory_root()

    if name == "memory_search":
        from search import index_db_path, rebuild_index, search_memory

        q = str(args.get("query") or "").strip()
        if not q:
            return {"ok": False, "error": "query is required"}
        pdir = _resolve_project_dir(args.get("project"), root) if args.get("project") else None
        limit = _safe_int(args.get("limit"), 8, 1, 30)
        include_logs = bool(args.get("include_logs", True))
        dbp = index_db_path(root)
        if not dbp.exists():
            with FileLock(root / ".config" / "sync.lock", timeout=15.0):
                rebuild_index(root)
        conn = _POOL.get(dbp)
        sid = str(args.get("session_id") or f"mcp-{os.getpid()}")
        try:
            hits = search_memory(
                q,
                project=pdir,
                limit=limit,
                include_logs=include_logs,
                session_id=sid,
                memory_root=root,
                conn=conn,
            )
        except sqlite3.DatabaseError:
            _POOL.close()
            conn = _POOL.get(dbp)
            hits = search_memory(
                q,
                project=pdir,
                limit=limit,
                include_logs=include_logs,
                session_id=sid,
                memory_root=root,
                conn=conn,
            )
        return {"ok": True, "query": q, "project": pdir, "count": len(hits), "hits": hits}

    if name == "memory_get_brief":
        from muninn_sync import AUTO_CARDS_END, AUTO_CARDS_START
        from redact import scrub

        card_id = str(args.get("card_id") or "").strip()
        if card_id:
            # Formats: proj/slug, proj/modules/slug, proj/MEMORY, proj/journal#..., proj/archive/YYYY-MM#...
            base_id, _, frag = card_id.partition("#")
            parts = base_id.split("/")
            if len(parts) < 2:
                return {"ok": False, "error": f"Invalid card_id: {card_id}"}
            pdir = parts[0]
            if not _SAFE_TOKEN_RE.match(pdir) or any(seg in {"", ".", ".."} or "\\" in seg for seg in parts[1:]):
                return {"ok": False, "error": f"Invalid card_id path: {card_id}"}
            proj_base = root / "projects" / pdir
            rest = "/".join(parts[1:])
            if rest == "MEMORY":
                fp = proj_base / "MEMORY.md"
            elif rest == "journal":
                fp = proj_base / "journal.md"
            elif rest.startswith("archive/") or rest.startswith("modules/"):
                if len(parts) != 3 or not _SAFE_TOKEN_RE.match(parts[2]):
                    return {"ok": False, "error": f"Invalid card_id subpath: {card_id}"}
                fp = proj_base / f"{rest}.md"
            else:
                if len(parts) != 2 or not _SAFE_TOKEN_RE.match(parts[1]):
                    return {"ok": False, "error": f"Invalid card_id slug: {card_id}"}
                fp = proj_base / f"{rest}.md"
            if not _is_within(fp, proj_base) or not fp.exists():
                return {"ok": False, "error": f"Card file not found: {card_id}"}
            raw = fp.read_text(encoding="utf-8", errors="replace")
            if rest == "MEMORY" and not args.get("include_auto_cards"):
                raw = re.sub(
                    rf"{re.escape(AUTO_CARDS_START)}[\s\S]*?{re.escape(AUTO_CARDS_END)}",
                    "",
                    raw,
                ).strip()
            if frag and (rest == "journal" or rest.startswith("archive/")):
                # Return matching ## section by prefix/index
                m_idx = re.search(r"-(\d+)$", frag)
                secs = re.split(r"(?m)(?=^##\s+)", raw)
                sec_list = [s.strip() for s in secs if s.strip().startswith("## ")]
                if m_idx and int(m_idx.group(1)) < len(sec_list):
                    raw = sec_list[int(m_idx.group(1))]
            return {"ok": True, "card_id": card_id, "content": scrub(raw)[:12000]}

        pdir = _resolve_project_dir(args.get("project"), root) or "_global"
        mp = root / "projects" / pdir / "MEMORY.md"
        if not mp.exists():
            return {"ok": False, "error": f"MEMORY.md not found for {pdir}"}
        raw = mp.read_text(encoding="utf-8", errors="replace")
        if not args.get("include_auto_cards"):
            raw = re.sub(
                rf"{re.escape(AUTO_CARDS_START)}[\s\S]*?{re.escape(AUTO_CARDS_END)}",
                "",
                raw,
            ).strip()
        return {"ok": True, "project": pdir, "content": scrub(raw)}

    if name == "memory_pending_decisions":
        from muninn_sync import parse_pending_items
        from project_resolver import classify_lifecycle, load_projects_registry

        only_owner = bool(args.get("only_owner", False))
        p_arg = args.get("project")
        out: list[dict[str, Any]] = []
        if p_arg:
            pdir = _resolve_project_dir(str(p_arg), root)
            if not pdir:
                return {"ok": False, "error": f"Unknown project: {p_arg}"}
            parsed = parse_pending_items(root / "projects" / pdir)
            if only_owner:
                parsed = {"等负责人定或亲手做": parsed["等负责人定或亲手做"]}
            out.append({"project": pdir, "pending": parsed})
        else:
            for proj in load_projects_registry(root):
                if proj.get("retired") or proj.get("private"):
                    continue
                if classify_lifecycle(proj, memory_root=root, skip_git=True) != "active":
                    continue
                pdir = str(proj.get("dir", ""))
                parsed = parse_pending_items(root / "projects" / pdir)
                if only_owner:
                    parsed = {"等负责人定或亲手做": parsed["等负责人定或亲手做"]}
                total = sum(len(v) for v in parsed.values())
                if total > 0:
                    out.append({"project": pdir, "display": proj.get("display", pdir), "pending": parsed})
        return {"ok": True, "projects": out}

    if name == "memory_record_card":
        from muninn_sync import scan_project_cards, update_memory_auto_cards
        from redact import scrub
        from search import format_frontmatter, upsert_single_file

        pdir = _resolve_project_dir(str(args.get("project") or ""), root)
        if not pdir:
            return {"ok": False, "error": f"Unknown project: {args.get('project')}"}
        title = scrub(str(args.get("title") or "").strip())
        desc = scrub(str(args.get("description") or title).strip())
        body = scrub(str(args.get("body") or "").strip())
        grp = str(args.get("group") or "决策")
        ctype = str(args.get("card_type") or "project")
        profile = str(args.get("profile") or "")
        module_pref = str(args.get("module") or "").strip().replace("\\", "/")
        keywords = [scrub(str(k).strip()) for k in (args.get("keywords") or []) if str(k).strip()]
        force = bool(args.get("force", False))

        if grp == "模块" and not module_pref:
            return {"ok": False, "error": "group='模块' requires non-empty 'module' code path prefix."}

        mem_dir = root / "projects" / pdir
        mem_dir.mkdir(parents=True, exist_ok=True)
        slug = _slugify_card(title, str(args.get("slug") or ""))
        if grp == "模块":
            target_file = mem_dir / "modules" / f"{slug}.md"
            card_id = f"{pdir}/modules/{slug}"
        else:
            target_file = mem_dir / f"{slug}.md"
            card_id = f"{pdir}/{slug}"

        with FileLock(root / ".config" / "sync.lock", timeout=15.0):
            # Duplicate-card guard (exact slug collision OR Jaccard similarity >= 0.65)
            if not force:
                if target_file.exists():
                    return {
                        "ok": False,
                        "error": "duplicate_card_suspected",
                        "similar_slug": slug,
                        "similar_title": title,
                        "similarity": 1.0,
                        "hint": "Card already exists; pass force=true to overwrite or use memory_update_lesson.",
                    }
                existing_scan = scan_project_cards(mem_dir)
                probe = f"{title} {desc}"
                for c in existing_scan["cards"]:
                    sim = _jaccard(probe, f"{c['title']} {c['description']}")
                    if sim >= 0.65:
                        return {
                            "ok": False,
                            "error": "duplicate_card_suspected",
                            "similar_slug": c["slug"],
                            "similar_title": c["title"],
                            "similarity": round(sim, 3),
                            "hint": "Update existing card or pass force=true if genuinely distinct.",
                        }

            today = dt.date.today().isoformat()
            meta: dict[str, Any] = {
                "type": ctype,
                "title": title,
                "keywords": keywords or [title[:12]],
                "group": grp,
                "modified": today,
            }
            if profile:
                meta["profile"] = profile
            if module_pref:
                meta["module"] = module_pref
            fm = {"name": slug, "description": desc, "metadata": meta}
            target_file.parent.mkdir(parents=True, exist_ok=True)
            atomic_write_text(target_file, format_frontmatter(fm) + "\n" + body + "\n")

            scan = scan_project_cards(mem_dir)
            update_memory_auto_cards(mem_dir, scan, pdir)
            upsert_single_file(target_file, pdir, memory_root=root)
            upsert_single_file(mem_dir / "MEMORY.md", pdir, memory_root=root)
            atomic_write_text(root / ".config" / "last-refresh", f"{int(time.time())}\n")

        return {"ok": True, "card_id": card_id, "slug": slug, "file": str(target_file)}

    if name == "memory_update_lesson":
        from redact import scrub
        from search import format_frontmatter, parse_frontmatter, upsert_single_file

        pdir = _resolve_project_dir(str(args.get("project") or ""), root)
        slug = str(args.get("slug") or "").strip()
        action = str(args.get("action") or "")
        if not pdir or not slug:
            return {"ok": False, "error": "project and slug are required"}
        if not _SAFE_TOKEN_RE.match(slug):
            return {"ok": False, "error": f"Invalid lesson slug: {slug}"}
        proj_base = root / "projects" / pdir
        fp = proj_base / f"{slug}.md"
        if not _is_within(fp, proj_base) or not fp.exists():
            return {"ok": False, "error": f"Lesson card not found: {pdir}/{slug}.md"}

        today = dt.date.today().isoformat()
        with FileLock(root / ".config" / "sync.lock", timeout=15.0):
            fm, body = parse_frontmatter(fp.read_text(encoding="utf-8", errors="replace"))
            meta = fm.setdefault("metadata", {})
            if action == "recurred":
                note = scrub(str(args.get("note") or "再次复发").strip())
                body = body.rstrip() + f"\n- 又出现 · {today}：{note}\n"
            elif action == "mark_upgraded":
                note = scrub(str(args.get("note") or "已升级为自动检查或硬门禁").strip())
                body = body.rstrip() + f"\n- 已升级 · {today}：{note}\n"
            elif action == "add_keywords":
                cur_kw = meta.get("keywords")
                kw_list = list(cur_kw) if isinstance(cur_kw, list) else ([str(cur_kw)] if cur_kw else [])
                for k in args.get("keywords") or []:
                    ks = scrub(str(k).strip())
                    if ks and ks not in kw_list:
                        kw_list.append(ks)
                meta["keywords"] = kw_list
            else:
                return {"ok": False, "error": f"Unsupported action: {action}"}

            meta["modified"] = today
            atomic_write_text(fp, format_frontmatter(fm) + "\n" + body.lstrip("\n"))
            upsert_single_file(fp, pdir, memory_root=root)
            atomic_write_text(root / ".config" / "last-refresh", f"{int(time.time())}\n")

        return {"ok": True, "project": pdir, "slug": slug, "action": action}

    if name == "memory_mark_done":
        from muninn_panel_actions import action_resolve

        pdir = _resolve_project_dir(str(args.get("project") or ""), root)
        item = str(args.get("item") or "").strip()
        decision = str(args.get("decision") or "").strip()
        if not pdir or not item:
            return {"ok": False, "error": "project and item are required"}
        mode = "decide" if decision else "done"
        return action_resolve(pdir, item, mode=mode, decision_text=decision, memory_root=root, commit=False)

    if name == "memory_impact_check":
        from project_resolver import project_paths, resolve_path
        from redact import scrub
        from search import get_meta, parse_frontmatter
        from platform_compat import canon_path

        paths = [str(x) for x in (args.get("paths") or []) if str(x).strip()]
        p_arg = args.get("project")
        pdir = _resolve_project_dir(str(p_arg), root) if p_arg else None
        proj_rec = None
        if not pdir and paths:
            proj_rec = resolve_path(paths[0], memory_root=root)
            if proj_rec:
                pdir = str(proj_rec.get("dir"))
        elif pdir:
            proj_rec = resolve_path(pdir, memory_root=root)
        if not pdir:
            return {"ok": True, "project": None, "hard_rules": [], "modules": []}

        mem_dir = root / "projects" / pdir
        proj_roots = [canon_path(x) for x in (project_paths(proj_rec) if proj_rec else [])]

        # Normalize candidate paths to repo-relative forward-slash strings
        rel_paths: list[str] = []
        for raw_p in paths:
            cp = canon_path(raw_p)
            rel = raw_p.replace("\\", "/").lstrip("./").lower()
            for pr in proj_roots:
                if cp == pr:
                    rel = ""
                    break
                if cp.startswith(pr + "/"):
                    rel = cp[len(pr) + 1 :]
                    break
            rel_paths.append(rel)

        hard_rules: list[dict[str, str]] = []
        if mem_dir.exists():
            for md in sorted(mem_dir.glob("*.md")):
                if md.name in {"MEMORY.md", "journal.md"}:
                    continue
                fm, body = parse_frontmatter(md.read_text(encoding="utf-8", errors="replace"))
                if str(get_meta(fm, "profile", "")) == "项目":
                    hard_rules.append(
                        {
                            "slug": md.stem,
                            "title": str(get_meta(fm, "title", md.stem)),
                            "summary": scrub(body.strip())[:400],
                        }
                    )

        matched_modules: list[dict[str, Any]] = []
        mod_dir = mem_dir / "modules"
        if mod_dir.is_dir():
            for md in sorted(mod_dir.glob("*.md")):
                fm, body = parse_frontmatter(md.read_text(encoding="utf-8", errors="replace"))
                pref = str(get_meta(fm, "module", "") or "").replace("\\", "/").strip("/").lower()
                if not pref:
                    continue
                if any(rp == pref or rp.startswith(pref + "/") or pref in rp for rp in rel_paths):
                    matched_modules.append(
                        {
                            "slug": md.stem,
                            "title": str(get_meta(fm, "title", md.stem)),
                            "module": pref,
                            "content": scrub(body.strip())[:1600],
                        }
                    )

        return {
            "ok": True,
            "project": pdir,
            "hard_rules": hard_rules,
            "modules": matched_modules,
        }

    return {"ok": False, "error": f"Unknown tool: {name}"}


# ---------------------------------------------------------------------------
# STDIO JSON-RPC 2.0 Transport (supports Content-Length & NDJSON framing)
# ---------------------------------------------------------------------------

def _write_jsonrpc(msg: dict[str, Any], use_lsp_headers: bool) -> None:
    raw = json.dumps(msg, ensure_ascii=False).encode("utf-8")
    if use_lsp_headers:
        header = f"Content-Length: {len(raw)}\r\n\r\n".encode("ascii")
        sys.stdout.buffer.write(header + raw)
    else:
        sys.stdout.buffer.write(raw + b"\n")
    sys.stdout.buffer.flush()


def _dispatch_rpc(req: dict[str, Any]) -> dict[str, Any] | None:
    req_id = req.get("id")
    method = str(req.get("method") or "")
    params = req.get("params") if isinstance(req.get("params"), dict) else {}

    if method == "notifications/initialized" or method.startswith("notifications/"):
        return None
    if method == "initialize":
        return {
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {"tools": {"listChanged": False}},
                "serverInfo": SERVER_INFO,
            },
        }
    if method == "ping":
        return {"jsonrpc": "2.0", "id": req_id, "result": {}}
    if method == "tools/list":
        return {"jsonrpc": "2.0", "id": req_id, "result": {"tools": TOOLS_SPEC}}
    if method == "tools/call":
        tname = str(params.get("name") or "")
        targs = params.get("arguments") if isinstance(params.get("arguments"), dict) else {}
        try:
            res = handle_tool(tname, targs)
            is_err = not bool(res.get("ok", True))
            return {
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "content": [{"type": "text", "text": json.dumps(res, ensure_ascii=False, indent=2)}],
                    "isError": is_err,
                },
            }
        except Exception as exc:
            return {
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "content": [{"type": "text", "text": json.dumps({"ok": False, "error": str(exc)}, ensure_ascii=False)}],
                    "isError": True,
                },
            }

    if req_id is None:
        return None
    return {
        "jsonrpc": "2.0",
        "id": req_id,
        "error": {"code": -32601, "message": f"Method not found: {method}"},
    }


def serve_stdio() -> int:
    stdin = sys.stdin.buffer
    while True:
        line = stdin.readline()
        if not line:
            break
        stripped = line.strip()
        if not stripped:
            continue
        use_headers = False
        if stripped.lower().startswith(b"content-length:"):
            use_headers = True
            length = int(stripped.split(b":", 1)[1].strip())
            while True:
                hdr = stdin.readline()
                if not hdr or hdr in (b"\r\n", b"\n"):
                    break
            body = stdin.read(length)
        else:
            body = stripped

        try:
            req = json.loads(body.decode("utf-8"))
        except Exception:
            continue
        resp = _dispatch_rpc(req)
        if resp is not None:
            _write_jsonrpc(resp, use_headers)
    _POOL.close()
    return 0


def main() -> int:
    ap = argparse.ArgumentParser(description="Muninn MCP Server & Direct Tool CLI")
    ap.add_argument("--cli", default="", help="Invoke one MCP tool directly and exit")
    ap.add_argument("--args-json", default="{}", help="JSON arguments for --cli")
    args = ap.parse_args()

    if args.cli:
        try:
            targs = json.loads(args.args_json)
        except Exception as exc:
            print(json.dumps({"ok": False, "error": f"Invalid --args-json: {exc}"}))
            return 1
        res = handle_tool(args.cli, targs)
        print(json.dumps(res, ensure_ascii=False, indent=2))
        return 0 if res.get("ok") else 1

    return serve_stdio()


if __name__ == "__main__":
    raise SystemExit(main())
