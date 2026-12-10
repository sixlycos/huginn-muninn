#!/usr/bin/env python3
"""
Muninn Standalone & On-Demand CLI (`muninn` — muninn_cli.py).

Works whether Huginn (`cm`) is installed or not (`--component muninn` or `--component both`):
  muninn status [--path <dir>] [--json]
  muninn search <query...> [--project <dir>] [--limit 8] [--json]
  muninn register [repo_path] [--name <slug>] [--display <title>] [--json]
  muninn curate [--project <dir>] [--force] [--run [--agent auto|claude|codex|agy]] [--json]
  muninn audit [--days 7] [--json]
  muninn selftest [--quiet]
"""
from __future__ import annotations

import sys as _sys
from pathlib import Path as _Path

if str(_Path(__file__).resolve().parent) not in _sys.path:
    _sys.path.insert(0, str(_Path(__file__).resolve().parent))

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path
from typing import Any

from platform_compat import (
    FileLock,
    IS_WINDOWS,
    atomic_write_json,
    atomic_write_text,
    canon_display_path,
    get_memory_root,
    get_python_exe,
    is_huginn_installed,
    safe_subprocess_env,
)


def _slugify(raw: str) -> str:
    s = re.sub(r"[^a-zA-Z0-9_-]+", "-", raw.strip().lower()).strip("-")
    return s or "project"


def _cmd_status(argv: list[str]) -> int:
    from muninn_orca_precheck import build_status_snapshot

    ap = argparse.ArgumentParser(prog="muninn status")
    ap.add_argument("--path", default="", help="Optional workspace path to match")
    ap.add_argument("--json", action="store_true", help="Emit JSON output")
    args = ap.parse_args(argv)

    root = get_memory_root()
    snap = build_status_snapshot(ws_path=args.path or os.getcwd(), memory_root=root, skip_git=True)
    snap["memory_root"] = str(root)
    snap["huginn_paired"] = is_huginn_installed()

    if args.json:
        print(json.dumps(snap, ensure_ascii=False, indent=2))
        return 0

    s = snap["summary"]
    print(f"Muninn Memory Vault ({root})  [huginn_paired={snap['huginn_paired']}]")
    print(
        f"  Active projects: {s['active_projects']} | Unread logs: {s['total_unread_logs']} | "
        f"Pending decisions: {s['total_pending_owner']} | Repeat lessons: {s['total_repeat_lessons']}"
    )
    for p in snap["projects"]:
        if p.get("is_global"):
            continue
        print(
            f"  - {p['dir']:<18} [{p['lifecycle']:<7}] "
            f"unread={p['unread_logs']} pending={p['pending_owner_count']} cards={p['card_count']} modules={p['module_count']}"
        )
    return 0


def _cmd_search(argv: list[str]) -> int:
    from search import search_memory

    ap = argparse.ArgumentParser(prog="muninn search")
    ap.add_argument("query", nargs="+", help="Search terms")
    ap.add_argument("--project", default=None, help="Filter by project slug")
    ap.add_argument("--limit", type=int, default=8)
    ap.add_argument("--no-log", action="store_true")
    ap.add_argument("--json", action="store_true")
    args = ap.parse_args(argv)

    q = " ".join(args.query).strip()
    hits = search_memory(
        q,
        project=args.project,
        limit=args.limit,
        include_logs=not args.no_log,
        log_search=not args.no_log,
        memory_root=get_memory_root(),
    )
    if args.json:
        print(json.dumps({"ok": True, "query": q, "hits": hits}, ensure_ascii=False, indent=2))
    else:
        if not hits:
            print(f"No hits for: {q}")
        for h in hits:
            print(f"[{h['card_id']}] ({h['group']}) {h['title']}  score={h['score']}")
    return 0


def register_project(
    repo_path: str | Path,
    name: str = "",
    display: str = "",
    memory_root: Path | None = None,
) -> dict[str, Any]:
    from muninn_sync import run_sync
    from project_resolver import find_git_toplevel

    root = memory_root or get_memory_root()
    target = Path(repo_path).resolve()
    git_top = find_git_toplevel(str(target))
    eff_path = Path(git_top) if git_top else target
    disp_path = canon_display_path(eff_path)
    slug = _slugify(name or eff_path.name)
    disp_title = display.strip() or eff_path.name

    reg_path = root / ".config" / "projects.json"
    reg_path.parent.mkdir(parents=True, exist_ok=True)

    with FileLock(root / ".config" / "projects.lock", timeout=10.0):
        doc: dict[str, Any] = {"projects": []}
        if reg_path.exists():
            try:
                loaded = json.loads(reg_path.read_text(encoding="utf-8"))
                if isinstance(loaded, dict):
                    doc = loaded
                elif isinstance(loaded, list):
                    doc = {"projects": loaded}
            except Exception:
                pass

        projs: list[dict[str, Any]] = list(doc.get("projects") or [])
        existing = next((p for p in projs if str(p.get("dir", "")) == slug), None)
        created = False
        if existing is not None:
            paths = list(existing.get("paths") or ([existing["path"]] if existing.get("path") else []))
            if disp_path not in paths:
                paths.append(disp_path)
            existing["paths"] = paths
            existing.setdefault("path", paths[0])
        else:
            created = True
            projs.append(
                {
                    "dir": slug,
                    "display": disp_title,
                    "path": disp_path,
                    "paths": [disp_path],
                    "aliases": [slug],
                }
            )
        doc["projects"] = projs
        atomic_write_json(reg_path, doc, indent=2)

    mem_dir = root / "projects" / slug
    (mem_dir / "modules").mkdir(parents=True, exist_ok=True)
    mp = mem_dir / "MEMORY.md"
    if not mp.exists():
        atomic_write_text(
            mp,
            f"# {disp_title}\n\n"
            "<!-- auto:cards -->\n<!-- /auto:cards -->\n\n"
            "## 简报\n\n"
            "### 现状\n"
            f"- 已纳管本地仓库 `{disp_path}`。\n\n"
            "### 未了事项\n"
            "等负责人定或亲手做：\n\n"
            "等开工：\n\n"
            "等数据或到期复看：\n\n"
            "### 名词表\n",
        )
    jp = mem_dir / "journal.md"
    if not jp.exists():
        atomic_write_text(jp, "# 工作日志\n")

    run_sync(memory_root=root, quiet=True, skip_git_lifecycle=True)
    return {"ok": True, "created": created, "dir": slug, "display": disp_title, "path": disp_path, "memory_dir": str(mem_dir)}


def _cmd_register(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(prog="muninn register")
    ap.add_argument("path", nargs="?", default=".", help="Repository directory to register (default: current dir)")
    ap.add_argument("--name", default="", help="Custom project slug")
    ap.add_argument("--display", default="", help="Human display name")
    ap.add_argument("--json", action="store_true")
    args = ap.parse_args(argv)

    res = register_project(args.path, name=args.name, display=args.display)
    if args.json:
        print(json.dumps(res, ensure_ascii=False, indent=2))
    else:
        verb = "Registered" if res["created"] else "Updated"
        print(f"[ok] {verb} project '{res['dir']}' -> {res['path']} (vault: {res['memory_dir']})")
    return 0


def _detect_agent_cli(preferred: str) -> tuple[str, str] | None:
    order = ("claude", "codex", "agy") if preferred == "auto" else (preferred,)
    for name in order:
        exe = shutil.which(name)
        if exe:
            return name, exe
    return None


def _build_curator_agent_prompt(claim: dict[str, Any], curator_md_path: Path) -> str:
    return (
        "[MUNINN-CURATOR-AUTO]\n"
        f"请严格按 `{curator_md_path}` 的 9 大不变量整理单项目记忆：`{claim['display']}` (`{claim['dir']}`)。\n"
        f"1. 先阅读派工单：`{claim['brief']}` 与 `{curator_md_path}`；\n"
        f"2. 执行报到命令：{claim['start_cmd']}\n"
        f"3. 仅在 `{claim['memory_dir']}` 内提炼未读日志入扁平卡、收敛 `MEMORY.md`（<=200行/25KB，严守三行纯文本未了事项分组头，禁止删 `profile:` 卡或改教训/模块卡正文）；\n"
        f"4. 在 `{claim['memory_dir']}/journal.md` 顶部写入精确标题 `## {claim['own_title']}` 的整理说明；\n"
        f"5. 执行交班校验提交命令：{claim['done_cmd']}\n"
    )


def _cmd_curate(argv: list[str]) -> int:
    from curator import claim_next
    from muninn_sync import run_sync
    from project_resolver import resolve_path

    ap = argparse.ArgumentParser(prog="muninn curate", description="On-demand Muninn memory curation (no background cron needed)")
    ap.add_argument("--project", default="", help="Project slug (defaults to current workspace repo or next eligible project)")
    ap.add_argument("--force", action="store_true", help="Create curation brief even if project currently has no unread logs")
    ap.add_argument("--run", action="store_true", help="Immediately spawn local AI CLI agent in curator sandbox to execute curation")
    ap.add_argument("--agent", choices=["auto", "claude", "codex", "agy"], default="auto", help="Agent CLI for --run")
    ap.add_argument("--json", action="store_true")
    args = ap.parse_args(argv)

    root = get_memory_root()
    run_sync(memory_root=root, if_changed=True, quiet=True, skip_git_lifecycle=True)

    target_proj = args.project.strip()
    if not target_proj:
        matched = resolve_path(os.getcwd(), memory_root=root)
        if matched and not matched.get("is_outer") and not matched.get("private") and matched.get("dir") != "_global":
            target_proj = str(matched.get("dir") or "")

    claim = claim_next(
        memory_root=root,
        skip_git=True,
        target_project=target_proj or None,
        force=args.force,
    )
    if not claim.get("dispatch"):
        if args.json:
            print(json.dumps(claim, ensure_ascii=False, indent=2))
        else:
            reason = claim.get("reason", "idle")
            hint = claim.get("hint") or "Pass --force (or --project <slug> --force) to run an on-demand curation pass anyway."
            print(f"[muninn curate] Nothing requires curation right now (reason={reason}). {hint}")
        return 0

    curator_md = root / "curator.md"
    if not curator_md.exists():
        repo_cur = Path(__file__).resolve().parent.parent / "curator.md"
        if repo_cur.exists():
            curator_md = repo_cur
    prompt = _build_curator_agent_prompt(claim, curator_md)
    claim["agent_prompt"] = prompt

    if not args.run:
        if args.json:
            print(json.dumps(claim, ensure_ascii=False, indent=2))
        else:
            print(f"[ok] On-demand curation brief ready for '{claim['dir']}' (cid={claim['cid']}):")
            print(f"  Brief file : {claim['brief']}")
            print(f"  Start cmd  : {claim['start_cmd']}")
            print(f"  Done cmd   : {claim['done_cmd']}")
            print(f"\nRun `muninn curate --project {claim['dir']} --run` to execute in an isolated curator sandbox:")
            print("-" * 72)
            print(prompt.strip())
            print("-" * 72)
        return 0

    found = _detect_agent_cli(args.agent)
    if not found:
        claim["run_ok"] = False
        claim["run_error"] = f"No CLI agent found on PATH for --agent={args.agent} (expected claude, codex, or agy)."
        print(json.dumps(claim, ensure_ascii=False, indent=2) if args.json else f"[error] {claim['run_error']}", file=sys.stderr)
        return 1

    agent_name, agent_exe = found
    env = safe_subprocess_env(
        {
            "MUNINN_SANDBOX_MODE": "curator",
            "MUNINN_CURATOR_PROJECT": str(claim["dir"]),
            "MUNINN_CURATOR_CID": str(claim["cid"]),
            "MUNINN_MEMORY_ROOT": str(root),
        }
    )
    if agent_name == "claude":
        cmd = [agent_exe, "-p", prompt]
    elif agent_name == "codex":
        cmd = [agent_exe, "exec", prompt]
    else:
        cmd = [agent_exe, prompt]

    if IS_WINDOWS and agent_exe.lower().endswith((".cmd", ".bat")):
        cmd = ["cmd.exe", "/d", "/c", *cmd]

    res = subprocess.run(cmd, cwd=str(root), env=env)
    claim["run_agent"] = agent_name
    claim["run_returncode"] = res.returncode
    claim["run_ok"] = res.returncode == 0
    if args.json:
        print(json.dumps(claim, ensure_ascii=False, indent=2))
    return res.returncode


def _cmd_audit(argv: list[str]) -> int:
    import muninn_ops_audit

    return muninn_ops_audit.main_cli(argv) if hasattr(muninn_ops_audit, "main_cli") else subprocess.call(
        [get_python_exe(), "-X", "utf8", str(Path(__file__).resolve().parent / "muninn_ops_audit.py"), "--report", *argv]
    )


def _cmd_selftest(argv: list[str]) -> int:
    return subprocess.call([get_python_exe(), "-X", "utf8", str(Path(__file__).resolve().parent / "run_tests.py"), *argv])


def main(argv: list[str] | None = None) -> int:
    args = list(sys.argv[1:] if argv is None else argv)
    if not args or args[0] in {"-h", "--help", "help"}:
        print('{"ok":true,"cmds":"status|search|register|curate|audit|selftest"}')
        return 0

    sub = args[0].lower()
    rest = args[1:]
    if sub == "status":
        return _cmd_status(rest)
    if sub == "search":
        return _cmd_search(rest)
    if sub == "register":
        return _cmd_register(rest)
    if sub == "curate":
        return _cmd_curate(rest)
    if sub == "audit":
        return _cmd_audit(rest)
    if sub == "selftest":
        return _cmd_selftest(rest)

    print(
        json.dumps(
            {
                "ok": False,
                "error_code": "USAGE_ERROR",
                "hint": f"Unknown muninn subcommand '{sub}'. Valid: status|search|register|curate|audit|selftest",
            },
            ensure_ascii=False,
        )
    )
    return 2


if __name__ == "__main__":
    raise SystemExit(main())
