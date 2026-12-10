#!/usr/bin/env python3
"""
Muninn SQLite FTS5 v5 Search Engine & Frontmatter Parser (search.py).
- WAL + auto_vacuum=INCREMENTAL + content='', contentless_delete=1, tokenize='unicode61'
- zlib-compressed 600-char body preview (body_z) -> zero duplicate full text, 70%+ smaller DB
- CJK Bigram + English token indexing
- 3-tier search: exact phrase -> all-terms (with bilingual SYNONYM_GROUPS) -> multi-term coverage
- Safe Connection.backup() full rebuild (Windows lock-safe; never os.replace open SQLite!)
- Millisecond upsert_single_file() incremental index update
"""
from __future__ import annotations

import sys as _sys
from pathlib import Path as _Path
if str(_Path(__file__).resolve().parent) not in _sys.path:
    _sys.path.insert(0, str(_Path(__file__).resolve().parent))

import json
import os
import re
import sqlite3
import tempfile
import time
import zlib
from pathlib import Path
from typing import Any

from project_resolver import load_projects_registry
from platform_compat import FileLock, get_memory_root

SCHEMA_VERSION = 5

SYNONYM_GROUPS: list[set[str]] = [
    {"支付", "付费", "收费", "计费", "订阅", "stripe", "webhook", "checkout", "billing", "payment", "paywall"},
    {"鉴权", "登录", "认证", "权限", "auth", "oauth", "login", "session", "jwt", "token", "better-auth"},
    {"部署", "发布", "上线", "发版", "deploy", "publish", "release", "cloudflare", "wrangler", "vercel", "worker"},
    {"外链", "反向链接", "backlink", "seo", "geo", "sitemap", "schema", "json-ld", "收录", "排名"},
    {"门禁", "护栏", "拦截", "红线", "guard", "guardrail", "hook", "redline", "receipt", "回执"},
    {"记忆", "雾尼", "整理", "卡片", "简报", "muninn", "memory", "curator", "brief", "journal"},
    {"福金", "测试", "验证", "截图", "视觉", "huginn", "cm", "check", "verify", "ui", "visual", "playwright"},
    {"数据库", "迁移", "sqlite", "fts5", "d1", "postgres", "drizzle", "prisma", "sql", "schema"},
    {"插件", "面板", "侧边栏", "状态栏", "plugin", "panel", "worker", "orca"},
    {"缓存", "锁", "并发", "竞态", "cache", "lock", "race", "idempotent", "幂等"},
]

_SYNONYM_MAP: dict[str, set[str]] = {}
for _grp in SYNONYM_GROUPS:
    for _tok in _grp:
        _SYNONYM_MAP.setdefault(_tok.lower(), set()).update(x.lower() for x in _grp)

TYPE_MULTIPLIERS = {
    "feedback": 1.3,
    "修正": 1.3,
    "教训": 1.15,
    "card": 1.0,
    "module": 1.0,
    "brief": 1.05,
    "journal": 0.7,
    "archive": 0.5,
}

_CJK_RE = re.compile(r"[\u4e00-\u9fff\u3400-\u4dbf]+")
_WORD_RE = re.compile(r"[A-Za-z0-9_.\-/]{2,}")


# ---------------------------------------------------------------------------
# Lightweight YAML Frontmatter Parser (Zero External Dependencies)
# ---------------------------------------------------------------------------

def parse_frontmatter(text: str) -> tuple[dict[str, Any], str]:
    """Parse Muninn card frontmatter (top-level keys + nested metadata: block)."""
    if not text.startswith("---"):
        return {}, text
    lines = text.splitlines()
    end_idx = -1
    for i in range(1, len(lines)):
        if lines[i].strip() == "---":
            end_idx = i
            break
    if end_idx == -1:
        return {}, text

    fm: dict[str, Any] = {}
    meta: dict[str, Any] = {}
    in_meta = False
    list_key: str | None = None
    list_in_meta = False

    def _parse_val(v: str) -> Any:
        s = v.strip()
        if not s:
            return ""
        if s.startswith("[") and s.endswith("]"):
            inner = s[1:-1].strip()
            if not inner:
                return []
            return [item.strip().strip("\"'") for item in inner.split(",") if item.strip()]
        if s.lower() in {"true", "false"}:
            return s.lower() == "true"
        return s.strip("\"'")

    for raw in lines[1:end_idx]:
        if not raw.strip() or raw.strip().startswith("#"):
            continue
        indent = len(raw) - len(raw.lstrip(" "))
        stripped = raw.strip()
        if stripped.startswith("- ") and list_key:
            val = stripped[2:].strip().strip("\"'")
            target = meta if list_in_meta else fm
            if not isinstance(target.get(list_key), list):
                target[list_key] = []
            target[list_key].append(val)
            continue
        list_key = None
        if ":" not in stripped:
            continue
        k, v = stripped.split(":", 1)
        key = k.strip()
        val_s = v.strip()
        if indent == 0:
            in_meta = key == "metadata"
            if in_meta:
                continue
            if not val_s:
                fm[key] = []
                list_key = key
                list_in_meta = False
            else:
                fm[key] = _parse_val(val_s)
        elif in_meta:
            if not val_s:
                meta[key] = []
                list_key = key
                list_in_meta = True
            else:
                meta[key] = _parse_val(val_s)

    if meta:
        fm["metadata"] = meta
    body = "\n".join(lines[end_idx + 1 :]).lstrip("\r\n")
    return fm, body


def get_meta(fm: dict[str, Any], key: str, default: Any = "") -> Any:
    meta = fm.get("metadata") if isinstance(fm.get("metadata"), dict) else {}
    if key in meta and meta[key] not in (None, ""):
        return meta[key]
    if key in fm and fm[key] not in (None, ""):
        return fm[key]
    return default


def format_frontmatter(fm: dict[str, Any]) -> str:
    """Serialize Muninn frontmatter cleanly."""
    lines = ["---"]
    for k in ("name", "description"):
        if k in fm and fm[k] not in (None, ""):
            lines.append(f"{k}: {fm[k]}")
    meta = fm.get("metadata") if isinstance(fm.get("metadata"), dict) else {}
    if meta:
        lines.append("metadata:")
        order = ("type", "title", "keywords", "group", "profile", "module", "modified")
        seen: set[str] = set()
        for k in list(order) + [x for x in meta.keys() if x not in order]:
            if k in seen or k not in meta or meta[k] in (None, ""):
                continue
            seen.add(k)
            val = meta[k]
            if isinstance(val, list):
                joined = ", ".join(str(x) for x in val if str(x).strip())
                lines.append(f"  {k}: [{joined}]")
            else:
                lines.append(f"  {k}: {val}")
    lines.append("---")
    return "\n".join(lines) + "\n"


# ---------------------------------------------------------------------------
# CJK Bigram + English Tokenization
# ---------------------------------------------------------------------------

def tokenize_for_index(text: str) -> str:
    """Emit space-separated tokens: overlapping CJK bigrams + individual CJK chars + ASCII words."""
    if not text:
        return ""
    tokens: list[str] = []
    for m in _CJK_RE.finditer(text):
        seg = m.group(0)
        if len(seg) == 1:
            tokens.append(seg)
        else:
            for i in range(len(seg) - 1):
                tokens.append(seg[i : i + 2])
            if len(seg) <= 4:
                tokens.append(seg)
    for m in _WORD_RE.finditer(text.lower()):
        tok = m.group(0).strip(".-/")
        if len(tok) >= 2:
            tokens.append(tok)
    return " ".join(tokens)


def extract_query_terms(query: str) -> list[str]:
    q = (query or "").strip()
    if not q:
        return []
    terms: list[str] = []
    for part in re.split(r"[\s,，、;；]+", q):
        p = part.strip()
        if not p:
            continue
        # If pure CJK > 3 chars, add overlapping bigrams plus whole segment
        if _CJK_RE.fullmatch(p) and len(p) > 2:
            for i in range(len(p) - 1):
                terms.append(p[i : i + 2])
        else:
            terms.append(p.lower())
    seen: set[str] = set()
    out: list[str] = []
    for t in terms:
        if t and t not in seen:
            seen.add(t)
            out.append(t)
    return out


# ---------------------------------------------------------------------------
# SQLite FTS5 v5 Schema & Document Extraction
# ---------------------------------------------------------------------------

def _init_db(conn: sqlite3.Connection, use_wal: bool = True) -> None:
    conn.execute("PRAGMA journal_mode=WAL" if use_wal else "PRAGMA journal_mode=DELETE")
    conn.execute("PRAGMA auto_vacuum=INCREMENTAL")
    conn.execute("PRAGMA synchronous=NORMAL")
    conn.execute(
        """
        CREATE TABLE IF NOT EXISTS meta (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        )
        """
    )
    conn.execute(
        """
        CREATE TABLE IF NOT EXISTS docs (
            doc_id INTEGER PRIMARY KEY AUTOINCREMENT,
            card_id TEXT UNIQUE NOT NULL,
            project TEXT NOT NULL,
            doc_type TEXT NOT NULL,
            grp TEXT NOT NULL DEFAULT '',
            title TEXT NOT NULL DEFAULT '',
            keywords TEXT NOT NULL DEFAULT '',
            rel_path TEXT NOT NULL,
            mtime REAL NOT NULL DEFAULT 0,
            is_private INTEGER NOT NULL DEFAULT 0,
            body_z BLOB NOT NULL
        )
        """
    )
    conn.execute(
        """
        CREATE VIRTUAL TABLE IF NOT EXISTS memo USING fts5(
            project,
            card_id,
            title,
            keywords,
            grp,
            description,
            body,
            content='',
            contentless_delete=1,
            tokenize='unicode61'
        )
        """
    )
    conn.execute("INSERT OR REPLACE INTO meta(key, value) VALUES ('schema_version', ?)", (str(SCHEMA_VERSION),))


def _compress_preview(text: str, max_chars: int = 600) -> bytes:
    preview = re.sub(r"\s+", " ", (text or "").strip())[:max_chars]
    return zlib.compress(preview.encode("utf-8"), level=6)


def _decompress_preview(blob: bytes) -> str:
    if not blob:
        return ""
    try:
        return zlib.decompress(blob).decode("utf-8", errors="replace")
    except Exception:
        return ""


def _split_journal_sections(text: str) -> list[tuple[str, str]]:
    sections: list[tuple[str, str]] = []
    cur_head: str | None = None
    cur_lines: list[str] = []
    for line in text.splitlines():
        m = re.match(r"^##\s+(.+)$", line)
        if m:
            if cur_head is not None:
                sections.append((cur_head, "\n".join(cur_lines).strip()))
            cur_head = m.group(1).strip()
            cur_lines = []
        elif cur_head is not None:
            cur_lines.append(line)
    if cur_head is not None:
        sections.append((cur_head, "\n".join(cur_lines).strip()))
    return sections


def extract_records_from_file(
    file_path: Path,
    project_dir: str,
    memory_root: Path,
    is_private: bool = False,
) -> list[dict[str, Any]]:
    if not file_path.exists() or file_path.suffix.lower() != ".md":
        return []
    try:
        text = file_path.read_text(encoding="utf-8", errors="replace")
        mtime = file_path.stat().st_mtime
    except OSError:
        return []

    rel = file_path.relative_to(memory_root).as_posix()
    name = file_path.name
    parent_name = file_path.parent.name

    # Journal & Archive: index per ## section
    if name == "journal.md" or parent_name == "archive":
        doc_type = "journal" if name == "journal.md" else "archive"
        prefix = f"{project_dir}/journal" if doc_type == "journal" else f"{project_dir}/archive/{file_path.stem}"
        recs: list[dict[str, Any]] = []
        for idx, (head, body) in enumerate(_split_journal_sections(text)):
            slug_h = re.sub(r"\s+", "-", head)[:48]
            card_id = f"{prefix}#{slug_h}-{idx}"
            recs.append(
                {
                    "card_id": card_id,
                    "project": project_dir,
                    "doc_type": doc_type,
                    "grp": "日志" if doc_type == "journal" else "旧档",
                    "title": head,
                    "keywords": "",
                    "description": head,
                    "body": body,
                    "rel_path": rel,
                    "mtime": mtime,
                    "is_private": 1 if is_private else 0,
                }
            )
        return recs

    # MEMORY.md brief
    if name == "MEMORY.md":
        clean = re.sub(r"<!--\s*auto:cards\s*-->[\s\S]*?<!--\s*/auto:cards\s*-->", "", text).strip()
        return [
            {
                "card_id": f"{project_dir}/MEMORY",
                "project": project_dir,
                "doc_type": "brief",
                "grp": "简报",
                "title": f"{project_dir} 简报",
                "keywords": "简报 现状 未了事项 名词表",
                "description": "项目一页纸简报",
                "body": clean,
                "rel_path": rel,
                "mtime": mtime,
                "is_private": 1 if is_private else 0,
            }
        ]

    # Card or Module card
    fm, body = parse_frontmatter(text)
    slug = file_path.stem
    if parent_name == "modules":
        card_id = f"{project_dir}/modules/{slug}"
        doc_type = "module"
        grp = str(get_meta(fm, "group", "模块"))
    else:
        card_id = f"{project_dir}/{slug}"
        fm_type = str(get_meta(fm, "type", "project")).lower()
        doc_type = "feedback" if fm_type == "feedback" else "card"
        grp = str(get_meta(fm, "group", "参考"))

    title = str(get_meta(fm, "title", "") or slug)
    kw_raw = get_meta(fm, "keywords", [])
    if isinstance(kw_raw, list):
        kw_str = " ".join(str(x) for x in kw_raw)
    else:
        kw_str = str(kw_raw or "")
    mod_path = str(get_meta(fm, "module", "") or "")
    if mod_path:
        kw_str = f"{kw_str} {mod_path}".strip()
    desc = str(fm.get("description", "") or title)

    return [
        {
            "card_id": card_id,
            "project": project_dir,
            "doc_type": doc_type,
            "grp": grp,
            "title": title,
            "keywords": kw_str,
            "description": desc,
            "body": body,
            "rel_path": rel,
            "mtime": mtime,
            "is_private": 1 if is_private else 0,
        }
    ]


def _insert_record(conn: sqlite3.Connection, rec: dict[str, Any]) -> None:
    cur = conn.execute(
        """
        INSERT INTO docs (card_id, project, doc_type, grp, title, keywords, rel_path, mtime, is_private, body_z)
        VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
        """,
        (
            rec["card_id"],
            rec["project"],
            rec["doc_type"],
            rec["grp"],
            rec["title"],
            rec["keywords"],
            rec["rel_path"],
            rec["mtime"],
            rec["is_private"],
            _compress_preview(rec["body"]),
        ),
    )
    doc_id = cur.lastrowid
    conn.execute(
        """
        INSERT INTO memo (rowid, project, card_id, title, keywords, grp, description, body)
        VALUES (?, ?, ?, ?, ?, ?, ?, ?)
        """,
        (
            doc_id,
            tokenize_for_index(rec["project"]),
            tokenize_for_index(rec["card_id"]),
            tokenize_for_index(rec["title"]),
            tokenize_for_index(rec["keywords"]),
            tokenize_for_index(rec["grp"]),
            tokenize_for_index(rec["description"]),
            tokenize_for_index(rec["body"]),
        ),
    )


def index_db_path(memory_root: Path | None = None) -> Path:
    root = memory_root or get_memory_root()
    return root / ".config" / "index.sqlite"


def rebuild_index(memory_root: Path | None = None) -> dict[str, Any]:
    """
    Full rebuild into a temp SQLite DB, then copy in-place via sqlite3.Connection.backup().
    Safe even when muninn_mcp.py holds an open read-only connection on Windows!
    """
    root = memory_root or get_memory_root()
    db_path = index_db_path(root)
    db_path.parent.mkdir(parents=True, exist_ok=True)
    projs = load_projects_registry(root)
    priv_map = {str(p.get("dir", "")): bool(p.get("private")) for p in projs}

    projects_dir = root / "projects"
    records: list[dict[str, Any]] = []
    if projects_dir.exists():
        for pdir in sorted(projects_dir.iterdir()):
            if not pdir.is_dir():
                continue
            pname = pdir.name
            is_priv = priv_map.get(pname, False)
            for md in sorted(pdir.glob("*.md")):
                records.extend(extract_records_from_file(md, pname, root, is_priv))
            mod_dir = pdir / "modules"
            if mod_dir.is_dir():
                for md in sorted(mod_dir.glob("*.md")):
                    records.extend(extract_records_from_file(md, pname, root, is_priv))
            arch_dir = pdir / "archive"
            if arch_dir.is_dir():
                for md in sorted(arch_dir.glob("*.md")):
                    records.extend(extract_records_from_file(md, pname, root, is_priv))

    fd, tmp_db = tempfile.mkstemp(prefix=".index-build-", suffix=".sqlite", dir=str(db_path.parent))
    os.close(fd)
    try:
        src_conn = sqlite3.connect(tmp_db)
        try:
            _init_db(src_conn, use_wal=False)
            for rec in records:
                _insert_record(src_conn, rec)
            src_conn.commit()
            dst_conn = sqlite3.connect(str(db_path), timeout=10.0)
            try:
                dst_conn.execute("PRAGMA busy_timeout=5000")
                src_conn.backup(dst_conn, pages=64, sleep=0.005)
                dst_conn.execute("PRAGMA journal_mode=WAL")
                dst_conn.execute("PRAGMA wal_checkpoint(TRUNCATE)")
                dst_conn.commit()
            finally:
                dst_conn.close()
        finally:
            src_conn.close()
    finally:
        for suf in ("", "-wal", "-shm"):
            try:
                os.unlink(tmp_db + suf)
            except OSError:
                pass

    return {"indexed_docs": len(records), "db_path": str(db_path), "schema_version": SCHEMA_VERSION}


def upsert_single_file(file_path: Path, project_dir: str, memory_root: Path | None = None) -> int:
    """Incremental single-file upsert inside sync.lock (milliseconds)."""
    root = memory_root or get_memory_root()
    db_path = index_db_path(root)
    if not db_path.exists():
        rebuild_index(root)
        return 1
    projs = load_projects_registry(root)
    is_priv = any(p.get("dir") == project_dir and p.get("private") for p in projs)
    rel = file_path.relative_to(root).as_posix()

    conn = sqlite3.connect(str(db_path), timeout=10.0)
    try:
        conn.execute("PRAGMA busy_timeout=5000")
        has_docs = conn.execute("SELECT 1 FROM sqlite_master WHERE type='table' AND name='docs'").fetchone()
        if not has_docs:
            _init_db(conn)
        rows = conn.execute("SELECT doc_id FROM docs WHERE rel_path = ?", (rel,)).fetchall()
        for (doc_id,) in rows:
            conn.execute("DELETE FROM memo WHERE rowid = ?", (doc_id,))
        conn.execute("DELETE FROM docs WHERE rel_path = ?", (rel,))
        recs = extract_records_from_file(file_path, project_dir, root, is_priv) if file_path.exists() else []
        for rec in recs:
            _insert_record(conn, rec)
        conn.commit()
        return len(recs)
    finally:
        conn.close()


# ---------------------------------------------------------------------------
# 3-Tier FTS5 Search
# ---------------------------------------------------------------------------

def _fts_quote(tok: str) -> str:
    clean = tok.replace('"', "")
    return f'"{clean}"'


def _expand_term_clause(term: str) -> str:
    variants: set[str] = set()
    low = term.lower()
    if low in _SYNONYM_MAP:
        for syn in _SYNONYM_MAP[low]:
            for sub in tokenize_for_index(syn).split():
                if sub:
                    variants.add(sub)
    for sub in tokenize_for_index(term).split():
        if sub:
            variants.add(sub)
    if not variants:
        variants.add(low)
    return "(" + " OR ".join(_fts_quote(v) for v in sorted(variants)[:12]) + ")"


def _append_search_log(
    memory_root: Path,
    query: str,
    project: str | None,
    hit_count: int,
    session_id: str = "",
) -> None:
    try:
        log_path = memory_root / ".config" / "search.log"
        log_path.parent.mkdir(parents=True, exist_ok=True)
        rec = {
            "ts": int(time.time()),
            "q": query[:120],
            "project": project or "*",
            "hits": hit_count,
            "sid": session_id[:24] if session_id else "",
        }
        with log_path.open("a", encoding="utf-8") as fh:
            fh.write(json.dumps(rec, ensure_ascii=False) + "\n")
    except Exception:
        pass


def search_memory(
    query: str,
    project: str | None = None,
    limit: int = 8,
    include_logs: bool = True,
    include_private: bool = False,
    log_search: bool = True,
    session_id: str = "",
    memory_root: Path | None = None,
    conn: sqlite3.Connection | None = None,
) -> list[dict[str, Any]]:
    root = memory_root or get_memory_root()
    db_path = index_db_path(root)
    if not db_path.exists():
        with FileLock(root / ".config" / "sync.lock", timeout=15.0):
            if not db_path.exists():
                rebuild_index(root)

    terms = extract_query_terms(query)
    if not terms:
        return []

    own_conn = conn is None
    if own_conn:
        conn = sqlite3.connect(f"file:{db_path.as_posix()}?mode=ro", uri=True, timeout=5.0)
        conn.row_factory = sqlite3.Row
    try:
        where_extra: list[str] = []
        base_params: list[Any] = []
        if project:
            where_extra.append("d.project = ?")
            base_params.append(project)
        if not include_logs:
            where_extra.append("d.doc_type NOT IN ('journal', 'archive')")
        if not include_private:
            where_extra.append("d.is_private = 0")
        extra_sql = (" AND " + " AND ".join(where_extra)) if where_extra else ""

        sql = f"""
            SELECT d.doc_id, d.card_id, d.project, d.doc_type, d.grp, d.title, d.keywords,
                   d.rel_path, d.mtime, d.body_z,
                   bm25(memo, 1.0, 5.0, 8.0, 8.0, 3.0, 1.0, 0.5) AS rank
            FROM memo
            JOIN docs d ON d.doc_id = memo.rowid
            WHERE memo MATCH ? {extra_sql}
            ORDER BY rank ASC
            LIMIT ?
        """

        results: dict[str, dict[str, Any]] = {}

        def _run_tier(match_expr: str, tier_boost: float) -> None:
            if not match_expr.strip():
                return
            try:
                rows = conn.execute(sql, [match_expr, *base_params, max(limit * 3, 20)]).fetchall()
            except sqlite3.OperationalError:
                return
            for r in rows:
                cid = r["card_id"]
                mult = TYPE_MULTIPLIERS.get(r["grp"], TYPE_MULTIPLIERS.get(r["doc_type"], 1.0))
                # bm25 returns negative numbers where more negative = better match
                raw_score = abs(float(r["rank"])) + 0.1
                score = round(raw_score * mult * tier_boost, 4)
                if cid not in results or score > results[cid]["score"]:
                    results[cid] = {
                        "card_id": cid,
                        "project": r["project"],
                        "doc_type": r["doc_type"],
                        "group": r["grp"],
                        "title": r["title"],
                        "keywords": r["keywords"],
                        "rel_path": r["rel_path"],
                        "preview": _decompress_preview(r["body_z"]),
                        "score": score,
                    }

        # Tier 1: Exact phrase match on tokenized query
        phrase_toks = tokenize_for_index(query).split()
        if phrase_toks:
            phrase_expr = '"' + " ".join(t.replace('"', "") for t in phrase_toks[:8]) + '"'
            _run_tier(phrase_expr, 1.6)

        # Tier 2: All-terms AND with bilingual synonym expansion
        if len(results) < limit:
            and_expr = " AND ".join(_expand_term_clause(t) for t in terms[:8])
            _run_tier(and_expr, 1.2)

        # Tier 3: Broad multi-term OR coverage
        if len(results) < limit:
            or_expr = " OR ".join(_expand_term_clause(t) for t in terms[:10])
            _run_tier(or_expr, 0.85)

        ranked = sorted(results.values(), key=lambda x: (-x["score"], x["card_id"]))[:limit]
        if log_search:
            _append_search_log(root, query, project, len(ranked), session_id=session_id)
        return ranked
    finally:
        if own_conn and conn is not None:
            conn.close()


if __name__ == "__main__":
    import argparse
    import sys

    ap = argparse.ArgumentParser(description="Muninn FTS5 v5 search & rebuild CLI")
    ap.add_argument("query", nargs="*", help="Search query")
    ap.add_argument("--project", default=None)
    ap.add_argument("--limit", type=int, default=8)
    ap.add_argument("--no-log", action="store_true")
    ap.add_argument("--rebuild", action="store_true")
    ap.add_argument("--json", action="store_true")
    args = ap.parse_args()

    if args.rebuild:
        with FileLock(get_memory_root() / ".config" / "sync.lock", timeout=15.0):
            info = rebuild_index()
        print(json.dumps(info, ensure_ascii=False))
        sys.exit(0)

    q = " ".join(args.query).strip()
    hits = search_memory(q, project=args.project, limit=args.limit, include_logs=not args.no_log, log_search=not args.no_log)
    if args.json:
        print(json.dumps({"ok": True, "query": q, "hits": hits}, ensure_ascii=False, indent=2))
    else:
        for h in hits:
            print(f"[{h['card_id']}] ({h['group']}) {h['title']} :: {h['preview'][:100]}")
