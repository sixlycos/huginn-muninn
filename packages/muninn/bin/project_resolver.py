#!/usr/bin/env python3
"""
Muninn Project Resolver & 4-State Lifecycle Classifier (project_resolver.py).
Resolution priority:
1. Deepest non-retired path prefix (non-outer projects first)
2. Git worktree --git-common-dir tracing back to main repo path
3. Git remote.origin.url canonical match
4. Outer container fallback (is_outer: true)
Lifecycle states: private -> paused -> dormant -> active
"""
from __future__ import annotations

import sys as _sys
from pathlib import Path as _Path
if str(_Path(__file__).resolve().parent) not in _sys.path:
    _sys.path.insert(0, str(_Path(__file__).resolve().parent))

import datetime as dt
import json
import os
import re
import subprocess
from pathlib import Path
from typing import Any

from platform_compat import canon_path, get_memory_root, is_abs_path

DEFAULT_CONFIG: dict[str, Any] = {
    "inactive_days": 14,
    "max_memory_lines": 200,
    "max_memory_chars": 25000,
    "page_full_ratio": 0.9,
    "journal_retain_days": 14,
    "receipt_default_max_age_sec": 180,
    "receipt_hook_max_age_sec": 300,
    "curator_reclaim_sec": 7200,
    "curator_noshow_sec": 900,
    "curator_max_per_day": 3,
    "curator_max_noshow": 3,
}


def load_muninn_config(memory_root: Path | None = None) -> dict[str, Any]:
    root = memory_root or get_memory_root()
    cfg = dict(DEFAULT_CONFIG)
    p = root / ".config" / "muninn.json"
    try:
        if p.exists():
            data = json.loads(p.read_text(encoding="utf-8"))
            if isinstance(data, dict):
                cfg.update(data)
    except Exception:
        pass
    return cfg


def load_projects_registry(memory_root: Path | None = None) -> list[dict[str, Any]]:
    root = memory_root or get_memory_root()
    p = root / ".config" / "projects.json"
    if not p.exists():
        return []
    try:
        data = json.loads(p.read_text(encoding="utf-8"))
        if isinstance(data, dict) and isinstance(data.get("projects"), list):
            return [x for x in data["projects"] if isinstance(x, dict)]
        if isinstance(data, list):
            return [x for x in data if isinstance(x, dict)]
    except Exception:
        pass
    return []


def project_paths(proj: dict[str, Any]) -> list[str]:
    out: list[str] = []
    if isinstance(proj.get("path"), str) and proj["path"].strip():
        out.append(proj["path"].strip())
    if isinstance(proj.get("paths"), list):
        for item in proj["paths"]:
            if isinstance(item, str) and item.strip():
                out.append(item.strip())
    seen: set[str] = set()
    res: list[str] = []
    for p in out:
        cp = canon_path(p)
        if cp and cp not in seen:
            seen.add(cp)
            res.append(p)
    return res


def canonical_git_remote(url: str) -> str:
    u = (url or "").strip().lower()
    if not u:
        return ""
    u = re.sub(r"\.git$", "", u)
    # git@github.com:owner/repo -> github.com/owner/repo
    m = re.match(r"^(?:ssh://)?git@([^:/]+)[:/](.+)$", u)
    if m:
        return f"{m.group(1)}/{m.group(2).lstrip('/')}"
    m2 = re.match(r"^https?://(?:[^@]+@)?([^/]+)/(.*)$", u)
    if m2:
        return f"{m2.group(1)}/{m2.group(2).lstrip('/')}"
    return u


def _git_query(cwd: str, args: list[str], timeout: float = 2.0) -> str | None:
    if not cwd or not Path(cwd).exists():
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
        res = subprocess.run(["git", "-C", cwd, *args], **kwargs)
        if res.returncode == 0:
            return (res.stdout or "").strip()
    except Exception:
        pass
    return None


def find_git_toplevel(path: str) -> str | None:
    p = Path(path)
    cwd = str(p if p.is_dir() else p.parent)
    out = _git_query(cwd, ["rev-parse", "--show-toplevel"])
    return canon_path(out) if out else None


def find_git_common_repo(path: str) -> str | None:
    """Resolve a git worktree back to its main repository root via --git-common-dir."""
    p = Path(path)
    cwd = str(p if p.is_dir() else p.parent)
    common = _git_query(cwd, ["rev-parse", "--git-common-dir"])
    if not common:
        return None
    cpath = Path(common)
    if not is_abs_path(common):
        cpath = (Path(cwd) / cpath).resolve()
    if cpath.name.lower() == ".git":
        return canon_path(cpath.parent)
    return canon_path(cpath)


def find_git_remote(path: str) -> str:
    p = Path(path)
    cwd = str(p if p.is_dir() else p.parent)
    out = _git_query(cwd, ["remote", "get-url", "origin"])
    return canonical_git_remote(out or "")


def _prefix_match(target_canon: str, prefix_canon: str) -> bool:
    if not target_canon or not prefix_canon:
        return False
    return target_canon == prefix_canon or target_canon.startswith(prefix_canon + "/")


def resolve_path(
    target_path: str,
    memory_root: Path | None = None,
    projects: list[dict[str, Any]] | None = None,
) -> dict[str, Any] | None:
    """Resolve a filesystem path (or project dir/alias) to a project registry record."""
    if not target_path:
        return None
    projs = projects if projects is not None else load_projects_registry(memory_root)
    if not projs:
        return None

    # Allow direct dir/alias lookup when not an absolute path
    if not is_abs_path(target_path) and "/" not in target_path and "\\" not in target_path:
        low = target_path.strip().lower()
        for p in projs:
            if p.get("retired"):
                continue
            if str(p.get("dir", "")).lower() == low or str(p.get("display", "")).lower() == low:
                return p
            for alias in p.get("aliases") or []:
                if str(alias).lower() == low:
                    return p

    target_c = canon_path(target_path)
    if not target_c:
        return None

    active_projs = [p for p in projs if not p.get("retired")]

    def _deepest_match(cand_c: str, include_outer: bool) -> dict[str, Any] | None:
        best: tuple[int, dict[str, Any]] | None = None
        for p in active_projs:
            is_outer = bool(p.get("is_outer"))
            if is_outer and not include_outer:
                continue
            if not is_outer and include_outer:
                continue
            for raw_p in project_paths(p):
                pc = canon_path(raw_p)
                if _prefix_match(cand_c, pc):
                    score = len(pc)
                    if best is None or score > best[0]:
                        best = (score, p)
        return best[1] if best else None

    # Step 1: Deepest non-outer path prefix
    hit = _deepest_match(target_c, include_outer=False)
    if hit:
        return hit

    # Step 2: Git worktree --git-common-dir tracing
    common_c = find_git_common_repo(target_path)
    if common_c and common_c != target_c:
        hit = _deepest_match(common_c, include_outer=False)
        if hit:
            return hit

    # Step 3: Git remote.origin.url match
    remote_c = find_git_remote(target_path)
    if remote_c:
        for p in active_projs:
            for r in p.get("git_remotes") or []:
                if canonical_git_remote(str(r)) == remote_c:
                    return p

    # Step 4: Outer container fallback (is_outer: true)
    hit = _deepest_match(target_c, include_outer=True)
    if hit:
        return hit

    return None


def _parse_iso_date(val: Any) -> dt.date | None:
    if not val or not isinstance(val, str):
        return None
    m = re.match(r"^(\d{4})-(\d{2})-(\d{2})", val.strip())
    if not m:
        return None
    try:
        return dt.date(int(m.group(1)), int(m.group(2)), int(m.group(3)))
    except ValueError:
        return None


def _latest_journal_date(mem_dir: Path) -> dt.date | None:
    jp = mem_dir / "journal.md"
    if not jp.exists():
        return None
    try:
        text = jp.read_text(encoding="utf-8", errors="ignore")
    except OSError:
        return None
    latest: dt.date | None = None
    for m in re.finditer(r"(?m)^##\s+(\d{4}-\d{2}-\d{2})\b", text):
        d = _parse_iso_date(m.group(1))
        if d and (latest is None or d > latest):
            latest = d
    return latest


def _latest_git_commit_date(proj: dict[str, Any]) -> dt.date | None:
    for raw_p in project_paths(proj):
        if not Path(raw_p).exists():
            continue
        out = _git_query(raw_p, ["log", "-1", "--format=%cs"], timeout=2.0)
        d = _parse_iso_date(out)
        if d:
            return d
    return None


def classify_lifecycle(
    proj: dict[str, Any],
    memory_root: Path | None = None,
    cfg: dict[str, Any] | None = None,
    today: dt.date | None = None,
    skip_git: bool = False,
) -> str:
    """
    4-state lifecycle: private -> paused -> dormant -> active.
    Paused projects skip git scanning.
    """
    if proj.get("private"):
        return "private"
    if proj.get("paused"):
        return "paused"
    if proj.get("is_global"):
        return "active"

    conf = cfg or load_muninn_config(memory_root)
    inactive_days = int(conf.get("inactive_days", 14))
    ref_day = today or dt.date.today()

    resumed = _parse_iso_date(proj.get("resumed_at"))
    if resumed and (ref_day - resumed).days <= inactive_days:
        return "active"

    root = memory_root or get_memory_root()
    mem_dir = root / "projects" / str(proj.get("dir", ""))
    j_date = _latest_journal_date(mem_dir)
    if j_date and (ref_day - j_date).days <= inactive_days:
        return "active"

    if not skip_git:
        g_date = _latest_git_commit_date(proj)
        if g_date and (ref_day - g_date).days <= inactive_days:
            return "active"

    # Newly seeded memory dir with no journal yet stays active if MEMORY.md modified recently
    mp = mem_dir / "MEMORY.md"
    if mp.exists():
        try:
            mtime_d = dt.date.fromtimestamp(mp.stat().st_mtime)
            if (ref_day - mtime_d).days <= inactive_days:
                return "active"
        except OSError:
            pass

    return "dormant"


def resolve_project_by_dir(
    dir_name: str,
    memory_root: Path | None = None,
) -> dict[str, Any] | None:
    for p in load_projects_registry(memory_root):
        if p.get("dir") == dir_name:
            return p
    return None
