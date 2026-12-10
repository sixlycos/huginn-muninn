#!/usr/bin/env python3
"""
Muninn Daily Curator Dispatch State Machine (curator.py).
States: idle | busy | capped | go
Invariants:
- Same-day done -> idle
- No unread journal headings (excluding DISMISSAL_HEAD_RE), no modified cards, and not first-time page_full -> idle
- Started within RECLAIM=7200s or claimed within NOSHOW=900s -> busy
- Daily completed >= MAX_PER_DAY=3 or noshows >= MAX_NOSHOW=3 -> capped
- Claim generates brief .config/curator/<dir>-<cid>.md + start_cmd/done_cmd/own_title
- start_cmd claims lease; superseded cids are rejected on start & done
- done_cmd enforces curator_contract.py 9 invariants, advances seen/done, and syncs+commits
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
import secrets
import sys
import time
from pathlib import Path
from typing import Any

from curator_contract import snapshot_project_invariants, validate_curator_handoff
from muninn_sync import DISMISSAL_HEAD_RE, run_sync, scan_project_cards
from project_resolver import (
    classify_lifecycle,
    load_muninn_config,
    load_projects_registry,
    project_paths,
)
from platform_compat import (
    FileLock,
    atomic_write_json,
    atomic_write_text,
    get_memory_root,
    get_python_exe,
)


def _state_path(memory_root: Path) -> Path:
    return memory_root / ".config" / "curator-state.json"


def load_curator_state(memory_root: Path | None = None) -> dict[str, Any]:
    root = memory_root or get_memory_root()
    p = _state_path(root)
    if p.exists():
        try:
            data = json.loads(p.read_text(encoding="utf-8"))
            if isinstance(data, dict):
                data.setdefault("projects", {})
                return data
        except Exception:
            pass
    return {"version": 2, "projects": {}}


def save_curator_state(state: dict[str, Any], memory_root: Path | None = None) -> None:
    root = memory_root or get_memory_root()
    atomic_write_json(_state_path(root), state)


def _journal_headings(mem_dir: Path) -> list[str]:
    jp = mem_dir / "journal.md"
    if not jp.exists():
        return []
    raw = jp.read_text(encoding="utf-8", errors="replace")
    return [m.group(1).strip() for m in re.finditer(r"(?m)^##\s+(.+)$", raw)]


def _card_hashes(mem_dir: Path) -> dict[str, str]:
    out: dict[str, str] = {}
    if not mem_dir.exists():
        return out
    for md in sorted(mem_dir.glob("*.md")):
        if md.name in {"MEMORY.md", "journal.md"}:
            continue
        out[md.name] = hashlib.sha1(md.read_bytes()).hexdigest()[:12]
    mod_dir = mem_dir / "modules"
    if mod_dir.is_dir():
        for md in sorted(mod_dir.glob("*.md")):
            out[f"modules/{md.name}"] = hashlib.sha1(md.read_bytes()).hexdigest()[:12]
    return out


def _is_page_full(mem_dir: Path, cfg: dict[str, Any]) -> bool:
    mp = mem_dir / "MEMORY.md"
    if not mp.exists():
        return False
    raw = mp.read_text(encoding="utf-8", errors="replace")
    max_lines = int(cfg.get("max_memory_lines", 200))
    max_chars = int(cfg.get("max_memory_chars", 25000))
    ratio = float(cfg.get("page_full_ratio", 0.9))
    return len(raw.splitlines()) >= int(max_lines * ratio) or len(raw) >= int(max_chars * ratio)


def _extract_search_synonym_pairs(memory_root: Path, project_dir: str, since_ts: int) -> list[tuple[str, str]]:
    """Find same-session queries within 3 min where first missed (0 hits) and second hit (>0)."""
    lp = memory_root / ".config" / "search.log"
    if not lp.exists():
        return []
    entries: list[dict[str, Any]] = []
    try:
        for line in lp.read_text(encoding="utf-8", errors="ignore").splitlines()[-500:]:
            if not line.strip():
                continue
            d = json.loads(line)
            if int(d.get("ts", 0)) >= since_ts and d.get("project") in {project_dir, "*"}:
                entries.append(d)
    except Exception:
        return []

    pairs: list[tuple[str, str]] = []
    seen_pairs: set[tuple[str, str]] = set()
    for i, e1 in enumerate(entries):
        if int(e1.get("hits", 0)) != 0:
            continue
        q1 = str(e1.get("q", "")).strip()
        ts1 = int(e1.get("ts", 0))
        sid1 = str(e1.get("sid", ""))
        for e2 in entries[i + 1 :]:
            ts2 = int(e2.get("ts", 0))
            if ts2 - ts1 > 180:
                break
            if sid1 and str(e2.get("sid", "")) != sid1:
                continue
            if int(e2.get("hits", 0)) > 0:
                q2 = str(e2.get("q", "")).strip()
                if q1 and q2 and q1 != q2 and (q1, q2) not in seen_pairs:
                    seen_pairs.add((q1, q2))
                    pairs.append((q1, q2))
                break
    return pairs[:10]


def judge(
    proj: dict[str, Any],
    state: dict[str, Any],
    memory_root: Path | None = None,
    cfg: dict[str, Any] | None = None,
    now: float | None = None,
    today_str: str | None = None,
    skip_git: bool = False,
) -> dict[str, Any]:
    """Evaluate a project's curation eligibility: idle | busy | capped | go."""
    root = memory_root or get_memory_root()
    conf = cfg or load_muninn_config(root)
    cur_now = float(now if now is not None else time.time())
    today = today_str or dt.date.today().isoformat()
    pdir = str(proj.get("dir", ""))
    mem_dir = root / "projects" / pdir
    pstate = dict((state.get("projects") or {}).get(pdir) or {})

    lifecycle = classify_lifecycle(proj, memory_root=root, cfg=conf, skip_git=skip_git)
    if lifecycle != "active" or proj.get("retired"):
        return {
            "status": "idle",
            "reason": f"lifecycle_{lifecycle}",
            "lifecycle": lifecycle,
            "new_h": [],
            "new_c": [],
            "page_full": False,
            "stuck": bool(pstate.get("stuck")),
            "noshow_alert": False,
        }

    reclaim_sec = int(conf.get("curator_reclaim_sec", 7200))
    noshow_sec = int(conf.get("curator_noshow_sec", 900))
    max_per_day = int(conf.get("curator_max_per_day", 3))
    max_noshow = int(conf.get("curator_max_noshow", 3))

    # Check unread journal headings (exempting DISMISSAL_HEAD_RE)
    seen = set(pstate.get("seen") or [])
    all_heads = _journal_headings(mem_dir)
    new_h = [h for h in all_heads if h not in seen and not DISMISSAL_HEAD_RE.search(h)]

    # Check modified cards
    seen_cards = dict(pstate.get("seen_cards") or {})
    cur_cards = _card_hashes(mem_dir)
    new_c = [k for k, v in cur_cards.items() if seen_cards.get(k) != v]

    page_full = _is_page_full(mem_dir, conf)
    stuck = bool(pstate.get("stuck"))

    # Active lease checks
    active_claim = pstate.get("active_claim") if isinstance(pstate.get("active_claim"), dict) else None
    noshow_alert = False
    if active_claim:
        claimed_at = float(active_claim.get("claimed_at") or 0)
        started_at = float(active_claim.get("started_at") or 0)
        if started_at > 0 and (cur_now - started_at) < reclaim_sec:
            return {
                "status": "busy",
                "reason": "in_progress",
                "lifecycle": lifecycle,
                "new_h": new_h,
                "new_c": new_c,
                "page_full": page_full,
                "stuck": stuck,
                "noshow_alert": False,
            }
        if started_at == 0 and (cur_now - claimed_at) < noshow_sec:
            return {
                "status": "busy",
                "reason": "claimed_awaiting_start",
                "lifecycle": lifecycle,
                "new_h": new_h,
                "new_c": new_c,
                "page_full": page_full,
                "stuck": stuck,
                "noshow_alert": False,
            }
        if started_at == 0 and (cur_now - claimed_at) >= noshow_sec:
            noshow_alert = True

    # Daily caps
    day_counts = pstate.get("day_counts") if isinstance(pstate.get("day_counts"), dict) else {}
    today_done = int(day_counts.get(today, {}).get("done", 0))
    today_noshow = int(day_counts.get(today, {}).get("noshow", 0))
    if today_done >= max_per_day or today_noshow >= max_noshow:
        return {
            "status": "capped",
            "reason": "daily_cap_reached",
            "lifecycle": lifecycle,
            "new_h": new_h,
            "new_c": new_c,
            "page_full": page_full,
            "stuck": stuck,
            "noshow_alert": noshow_alert or today_noshow >= max_noshow,
        }

    # Same-day already done (unless new unread logs/cards arrived later and under cap)
    last_done_day = str(pstate.get("last_done_day") or "")
    if last_done_day == today and not new_h and not new_c:
        return {
            "status": "idle",
            "reason": "done_today",
            "lifecycle": lifecycle,
            "new_h": new_h,
            "new_c": new_c,
            "page_full": page_full,
            "stuck": stuck,
            "noshow_alert": noshow_alert,
        }

    # Nothing new and not first-time page_full
    if not new_h and not new_c and not (page_full and not stuck):
        return {
            "status": "idle",
            "reason": "nothing_new",
            "lifecycle": lifecycle,
            "new_h": new_h,
            "new_c": new_c,
            "page_full": page_full,
            "stuck": stuck,
            "noshow_alert": noshow_alert,
        }

    return {
        "status": "go",
        "reason": "work_available",
        "lifecycle": lifecycle,
        "new_h": new_h,
        "new_c": new_c,
        "page_full": page_full,
        "stuck": stuck,
        "noshow_alert": noshow_alert,
    }


def pick(
    memory_root: Path | None = None,
    now: float | None = None,
    skip_git: bool = False,
) -> tuple[dict[str, Any], dict[str, Any]] | None:
    """Pick the highest-priority 'go' project by (oldest_head(new_h), last_done_ts, dir)."""
    root = memory_root or get_memory_root()
    cfg = load_muninn_config(root)
    state = load_curator_state(root)
    projs = load_projects_registry(root)
    candidates: list[tuple[tuple[str, float, str], dict[str, Any], dict[str, Any]]] = []

    for proj in projs:
        j = judge(proj, state, memory_root=root, cfg=cfg, now=now, skip_git=skip_git)
        if j["status"] != "go":
            continue
        pdir = str(proj.get("dir", ""))
        pstate = (state.get("projects") or {}).get(pdir) or {}
        oldest_h = sorted(j["new_h"])[0] if j["new_h"] else "9999-99-99"
        last_done = float(pstate.get("last_done_ts") or 0.0)
        candidates.append(((oldest_h, last_done, pdir), proj, j))

    if not candidates:
        return None
    candidates.sort(key=lambda x: x[0])
    _, proj, j = candidates[0]
    return proj, j


def claim_next(
    memory_root: Path | None = None,
    now: float | None = None,
    skip_git: bool = False,
    target_project: str | None = None,
    force: bool = False,
) -> dict[str, Any]:
    """Claim the next 'go' project (or an explicit on-demand target_project), write brief, record lease."""
    root = memory_root or get_memory_root()
    cfg = load_muninn_config(root)
    cur_now = float(now if now is not None else time.time())
    today = dt.date.today().isoformat()

    with FileLock(root / ".config" / "curator.lock", timeout=10.0):
        state = load_curator_state(root)
        picked: tuple[dict[str, Any], dict[str, Any]] | None = None
        if target_project:
            projs = load_projects_registry(root)
            match = next((p for p in projs if str(p.get("dir", "")) == target_project and not p.get("retired")), None)
            if not match:
                return {"dispatch": False, "reason": "unknown_project", "project": target_project}
            j_target = judge(match, state, memory_root=root, cfg=cfg, now=cur_now, skip_git=skip_git)
            if j_target["status"] != "go" and not force:
                return {
                    "dispatch": False,
                    "reason": j_target["reason"],
                    "status": j_target["status"],
                    "project": target_project,
                    "hint": f"Pass --force to curate '{target_project}' on-demand even when status is {j_target['status']}.",
                }
            picked = (match, j_target)
        else:
            picked = pick(root, now=cur_now, skip_git=skip_git)
            if not picked and force:
                projs = [p for p in load_projects_registry(root) if not p.get("retired") and not p.get("private") and p.get("dir") != "_global"]
                if projs:
                    j_first = judge(projs[0], state, memory_root=root, cfg=cfg, now=cur_now, skip_git=skip_git)
                    picked = (projs[0], j_first)

        if not picked:
            return {"dispatch": False, "reason": "no_go_project"}

        proj, j = picked
        pdir = str(proj.get("dir", ""))
        display = str(proj.get("display", pdir))
        mem_dir = root / "projects" / pdir
        pstate = state.setdefault("projects", {}).setdefault(pdir, {})

        # If superseding a stale claim, record noshow & mark old cid superseded
        prev = pstate.get("active_claim")
        if isinstance(prev, dict) and prev.get("cid"):
            sup = list(pstate.get("superseded") or [])
            if prev["cid"] not in sup:
                sup.append(prev["cid"])
            pstate["superseded"] = sup[-20:]
            if not prev.get("started_at"):
                dc = pstate.setdefault("day_counts", {}).setdefault(today, {"done": 0, "noshow": 0})
                dc["noshow"] = int(dc.get("noshow", 0)) + 1

        cid = secrets.token_hex(4)
        stamp = dt.datetime.now().strftime("%Y-%m-%d %H:%M")
        own_title = f"{stamp} 雾尼例行整理 · {cid}"
        baseline = snapshot_project_invariants(mem_dir)

        pstate["active_claim"] = {
            "cid": cid,
            "claimed_at": cur_now,
            "started_at": 0.0,
            "own_title": own_title,
            "baseline": baseline,
        }
        save_curator_state(state, root)

        # Generate brief file
        syn_pairs = _extract_search_synonym_pairs(root, pdir, int(pstate.get("last_searched_ts") or 0))
        ppaths = project_paths(proj)
        project_path = ppaths[0] if ppaths else ""
        py_exe = get_python_exe()
        cand_cur = root / ".config" / "bin" / "curator.py"
        cur_script = str((cand_cur if cand_cur.exists() else Path(__file__)).resolve())

        start_cmd = f'"{py_exe}" -X utf8 "{cur_script}" start --project {pdir} --cid {cid}'
        done_cmd = f'"{py_exe}" -X utf8 "{cur_script}" done --project {pdir} --cid {cid}'

        mp = mem_dir / "MEMORY.md"
        mem_text = mp.read_text(encoding="utf-8", errors="replace") if mp.exists() else ""
        brief_lines = [
            f"# 雾尼整理员派工单 · {display} ({pdir})",
            "",
            f"- **派工编号 (cid)**：`{cid}`",
            f"- **目标记忆目录**：`{mem_dir}`",
            f"- **只读业务代码目录**：`{project_path or '（无本地仓库）'}`",
            f"- **精确交班标题 (`own_title`)**：`{own_title}`",
            f"- **报到命令 (`start_cmd`)**：`{start_cmd}`",
            f"- **交班命令 (`done_cmd`)**：`{done_cmd}`",
            f"- **MEMORY.md 负载**：{len(mem_text.splitlines())} 行 / {len(mem_text)} 字（上限 {cfg.get('max_memory_lines', 200)} 行 / {cfg.get('max_memory_chars', 25000)} 字）",
            "",
            "## 未读日志段",
        ]
        for h in j["new_h"][:20]:
            brief_lines.append(f"- {h}")
        if not j["new_h"]:
            brief_lines.append("- （无新增日志）")

        brief_lines.append("")
        brief_lines.append("## 变动卡片")
        for c in j["new_c"][:20]:
            brief_lines.append(f"- {c}")
        if not j["new_c"]:
            brief_lines.append("- （无改动卡片）")

        if syn_pairs:
            brief_lines.append("")
            brief_lines.append("## 检索改词同义词线索（可补充至相关教训卡 keywords:）")
            for q1, q2 in syn_pairs:
                brief_lines.append(f"- `{q1}` (0命中) -> `{q2}` (命中)")

        brief_path = root / ".config" / "curator" / f"{pdir}-{cid}.md"
        atomic_write_text(brief_path, "\n".join(brief_lines) + "\n")

        return {
            "dispatch": True,
            "dir": pdir,
            "display": display,
            "cid": cid,
            "brief": str(brief_path),
            "memory_dir": str(mem_dir),
            "project_path": project_path,
            "new_logs": len(j["new_h"]),
            "new_cards": len(j["new_c"]),
            "start_cmd": start_cmd,
            "done_cmd": done_cmd,
            "own_title": own_title,
        }


def start_claim(project_dir: str, cid: str, memory_root: Path | None = None, now: float | None = None) -> dict[str, Any]:
    root = memory_root or get_memory_root()
    cur_now = float(now if now is not None else time.time())
    with FileLock(root / ".config" / "curator.lock", timeout=10.0):
        state = load_curator_state(root)
        pstate = (state.get("projects") or {}).get(project_dir) or {}
        if cid in (pstate.get("superseded") or []):
            return {"ok": False, "error": "superseded", "message": f"Claim {cid} was already superseded."}
        claim = pstate.get("active_claim")
        if not isinstance(claim, dict) or claim.get("cid") != cid:
            return {"ok": False, "error": "invalid_claim", "message": f"No active claim matching {cid}."}
        claim["started_at"] = cur_now
        save_curator_state(state, root)
        return {"ok": True, "project": project_dir, "cid": cid, "own_title": claim.get("own_title")}


def done_claim(
    project_dir: str,
    cid: str,
    memory_root: Path | None = None,
    now: float | None = None,
    commit: bool = True,
) -> dict[str, Any]:
    root = memory_root or get_memory_root()
    cfg = load_muninn_config(root)
    cur_now = float(now if now is not None else time.time())
    today = dt.date.today().isoformat()

    with FileLock(root / ".config" / "curator.lock", timeout=10.0):
        state = load_curator_state(root)
        pstate = (state.get("projects") or {}).get(project_dir) or {}
        if cid in (pstate.get("superseded") or []):
            return {"ok": False, "error": "superseded", "errors": [f"Claim {cid} was superseded; handoff refused."]}
        claim = pstate.get("active_claim")
        if not isinstance(claim, dict) or claim.get("cid") != cid:
            return {"ok": False, "error": "invalid_claim", "errors": [f"No active claim matching {cid}."]}
        if not claim.get("started_at"):
            return {"ok": False, "error": "not_started", "errors": ["Must run start_cmd before done_cmd."]}

        own_title = str(claim.get("own_title") or "")
        baseline = claim.get("baseline") if isinstance(claim.get("baseline"), dict) else None
        ok, errors = validate_curator_handoff(
            project_dir=project_dir,
            own_title=own_title,
            baseline_snapshot=baseline,
            memory_root=root,
        )
        if not ok:
            return {"ok": False, "error": "contract_failed", "errors": errors}

        mem_dir = root / "projects" / project_dir
        pstate["seen"] = _journal_headings(mem_dir)[:200]
        pstate["seen_cards"] = _card_hashes(mem_dir)
        pstate["last_done_ts"] = cur_now
        pstate["last_done_day"] = today
        pstate["last_searched_ts"] = int(cur_now)
        pstate["stuck"] = _is_page_full(mem_dir, cfg)
        pstate["active_claim"] = None
        dc = pstate.setdefault("day_counts", {}).setdefault(today, {"done": 0, "noshow": 0})
        dc["done"] = int(dc.get("done", 0)) + 1
        save_curator_state(state, root)

    sync_res = run_sync(
        memory_root=root,
        project_filter=project_dir,
        commit=commit,
        commit_msg=f"muninn(curator): curate {project_dir} ({cid})",
        quiet=True,
        skip_git_lifecycle=True,
    )
    return {"ok": True, "project": project_dir, "cid": cid, "sync": sync_res}


if __name__ == "__main__":
    ap = argparse.ArgumentParser(description="Muninn Curator CLI")
    sub = ap.add_subparsers(dest="cmd", required=True)
    sub.add_parser("claim")
    p_st = sub.add_parser("start")
    p_st.add_argument("--project", required=True)
    p_st.add_argument("--cid", required=True)
    p_dn = sub.add_parser("done")
    p_dn.add_argument("--project", required=True)
    p_dn.add_argument("--cid", required=True)
    p_dn.add_argument("--no-commit", action="store_true")
    args = ap.parse_args()

    if args.cmd == "claim":
        res = claim_next()
        print(json.dumps(res, ensure_ascii=False, indent=2))
        sys.exit(0)
    if args.cmd == "start":
        res = start_claim(args.project, args.cid)
        print(json.dumps(res, ensure_ascii=False))
        sys.exit(0 if res.get("ok") else 1)
    if args.cmd == "done":
        res = done_claim(args.project, args.cid, commit=not args.no_commit)
        print(json.dumps(res, ensure_ascii=False))
        sys.exit(0 if res.get("ok") else 1)
