#!/usr/bin/env python3
"""
Muninn Unified Mechanical Guardrail Engine (muninn_guard.py).
Single-process cross-platform PreToolUse deterministic gate (macOS / Windows / Linux):
- <15ms fast-path for read-only tools (lazy imports, checks Redline 12 & receipt vault only)
- 5x Fail-Closed: empty/bad JSON, core import failure, >3-layer shell recursion (force_ask),
  unclosed quote with sensitive keywords, top-level unexpected exception
- Cross-shell AST unpacking (PowerShell 5.1, cmd, bash, python/node -c/-e, $(...), cm batch/server)
- 3-tier session sandbox: curator | strict (read-only bot) | advisory (drafts in temp/chat-scratch)
- Module pitfall blind_edit_guard (blocks first un-read edit to module-bound path & delivers full card)
- git commit triple gate: shared_staged_commit, unverified_commit_gate (SHA-256 HMAC receipt),
  ui_visual_delivery_gate (Orca <512KB fresh HTML comparison)
- Zero-path anonymized friction telemetry (.config/muninn-friction.jsonl)
"""
from __future__ import annotations

import sys as _sys
from pathlib import Path as _Path
if str(_Path(__file__).resolve().parent) not in _sys.path:
    _sys.path.insert(0, str(_Path(__file__).resolve().parent))

import argparse
import hashlib
import json
import os
import re
import subprocess
import sys
import time
from pathlib import Path
from typing import Any

from platform_compat import (
    FileLock,
    atomic_write_json,
    canon_path,
    get_memory_root,
    get_orca_scratch_dir,
    get_policy_file,
    get_receipt_dir,
    is_abs_path,
    is_huginn_installed,
)

READ_ONLY_TOOLS = {
    "read_file",
    "view_file",
    "view_file_outline",
    "view_code_item",
    "list_dir",
    "find_by_name",
    "grep_search",
    "read",
    "glob",
    "grep",
    "ls",
}

SHELL_TOOLS = {
    "run_command",
    "bash",
    "run_terminal_command",
    "shell",
    "execute_command",
    "terminal",
}

EDIT_TOOLS = {
    "write_file",
    "edit_file",
    "write",
    "edit",
    "multiedit",
    "search_replace",
    "hashline_edit",
    "apply_patch",
    "strreplace",
    "replace_file_content",
    "multi_replace_file_content",
    "write_to_file",
}

MCP_BROWSER_TOOL_RE = re.compile(r"(?i)(chrome-devtools|playwright|puppeteer|browser_|mcp__.*browser)")


def _session_file(session_id: str, cwd: str, memory_root: Path | None = None) -> Path:
    root = memory_root or get_memory_root()
    key = session_id or cwd or "default"
    digest = hashlib.sha256(key.encode("utf-8", errors="ignore")).hexdigest()[:16]
    return root / ".config" / ".tmp" / "agy-sessions" / f"{digest}.json"


def load_session_state(session_id: str, cwd: str, memory_root: Path | None = None) -> dict[str, Any]:
    p = _session_file(session_id, cwd, memory_root)
    try:
        if p.exists():
            data = json.loads(p.read_text(encoding="utf-8"))
            if isinstance(data, dict) and time.time() - float(data.get("updated_at", 0)) < 86400:
                return data
    except Exception:
        pass
    return {
        "edited_files": {},
        "verified_hashes": {},
        "ui_edited_files": {},
        "ui_visual_file": "",
        "last_ui_visual_ts": 0.0,
        "read_modules": [],
        "blind_warned_modules": [],
        "pending_hints": [],
        "touched_money_or_auth": False,
        "edited_code_files": [],
        "last_code_edit_ts": 0.0,
        "verified_after_edit": True,
        "stop_nudged_for_edit_ts": 0.0,
        "failure_counts": {},
        "sandbox_mode": "",
        "curator_project": "",
        "updated_at": time.time(),
    }


def session_state_lock(session_id: str, cwd: str, memory_root: Path | None = None) -> FileLock:
    p = _session_file(session_id, cwd, memory_root)
    return FileLock(p.with_suffix(".json.lock"), timeout=2.0)


def save_session_state(session_id: str, cwd: str, state: dict[str, Any], memory_root: Path | None = None) -> None:
    p = _session_file(session_id, cwd, memory_root)
    state["updated_at"] = time.time()
    try:
        with FileLock(p.with_suffix(".json.lock"), timeout=2.0):
            atomic_write_json(p, state, indent=None)
    except Exception:
        pass


def _resolve_wt_key(path_or_cwd: str) -> str:
    if not path_or_cwd:
        return ""
    from project_resolver import find_git_toplevel

    p = Path(path_or_cwd)
    probe = str(p if p.is_dir() else p.parent)
    top = find_git_toplevel(probe) or canon_path(probe)
    if not top:
        return ""
    return hashlib.sha1(canon_path(top).encode("utf-8")).hexdigest()[:16]


def _wt_ledger_file(path_or_cwd: str, memory_root: Path | None = None) -> Path | None:
    key = _resolve_wt_key(path_or_cwd)
    if not key:
        return None
    root = memory_root or get_memory_root()
    return root / ".config" / ".tmp" / "wt-ledgers" / f"{key}.json"


def load_worktree_ledger(path_or_cwd: str, memory_root: Path | None = None) -> dict[str, Any]:
    lp = _wt_ledger_file(path_or_cwd, memory_root)
    if lp and lp.exists():
        try:
            data = json.loads(lp.read_text(encoding="utf-8"))
            if isinstance(data, dict) and (time.time() - float(data.get("updated_at", 0))) < 86400:
                return data
        except Exception:
            pass
    return {"edited_files": {}, "verified_hashes": {}, "ui_edited_files": {}, "updated_at": time.time()}


def update_worktree_ledger(
    path_or_cwd: str,
    updater: Any,
    memory_root: Path | None = None,
) -> None:
    lp = _wt_ledger_file(path_or_cwd, memory_root)
    if not lp:
        return
    try:
        with FileLock(lp.with_suffix(".json.lock"), timeout=2.0):
            cur = load_worktree_ledger(path_or_cwd, memory_root)
            updater(cur)
            cur["updated_at"] = time.time()
            atomic_write_json(lp, cur, indent=None)
    except Exception:
        pass


def append_friction(
    decision: str,
    rule: str,
    tool: str,
    project: str = "_unknown",
    is_private: bool = False,
    memory_root: Path | None = None,
) -> None:
    """Zero-path, zero-arg anonymized friction log."""
    root = memory_root or get_memory_root()
    fpath = root / ".config" / "muninn-friction.jsonl"
    try:
        fpath.parent.mkdir(parents=True, exist_ok=True)
        rec = {
            "ts": int(time.time()),
            "decision": decision,
            "rule": rule,
            "tool": tool,
            "project": "_private" if is_private else (project or "_unknown"),
        }
        with fpath.open("a", encoding="utf-8") as fh:
            fh.write(json.dumps(rec, ensure_ascii=False) + "\n")
    except Exception:
        pass


def extract_tool(payload: dict[str, Any]) -> tuple[str, dict[str, Any]]:
    tc = payload.get("toolCall")
    if isinstance(tc, dict):
        name = str(tc.get("name") or "")
        args = tc.get("args") if isinstance(tc.get("args"), dict) else {}
        return name, args
    name = str(payload.get("tool_name") or payload.get("toolName") or "")
    args = payload.get("tool_input") or payload.get("toolInput") or {}
    if not isinstance(args, dict):
        args = {}
    return name, args


def extract_command(args: dict[str, Any]) -> str:
    for key in ("CommandLine", "command", "cmd", "script"):
        val = args.get(key)
        if isinstance(val, str) and val.strip():
            return val
    return ""


def extract_file_path(args: dict[str, Any]) -> str:
    for key in ("Path", "file_path", "path", "TargetFile", "target_file", "filename"):
        val = args.get(key)
        if isinstance(val, str) and val.strip():
            return val
    return ""


def extract_written_text(args: dict[str, Any]) -> str:
    parts: list[str] = []
    for key in ("Content", "content", "contents", "Replacement", "new_string", "new_str"):
        val = args.get(key)
        if isinstance(val, str):
            parts.append(val)
    edits = args.get("Edits") or args.get("edits")
    if isinstance(edits, list):
        for item in edits:
            if isinstance(item, dict):
                rep = item.get("Replacement") or item.get("new_string") or ""
                if isinstance(rep, str):
                    parts.append(rep)
    return "\n".join(parts)


def format_decision(
    harness: str,
    action: str,
    reason: str = "",
    auto_approve: bool = False,
) -> dict[str, Any]:
    if action == "allow":
        return {"decision": "allow"} if harness == "antigravity" else {}

    effective = action
    if action in {"ask", "force_ask"} and auto_approve and harness in {"claude", "grok", "codex"}:
        effective = "deny"
        reason = f"{reason} (Auto-approve active: stop and obtain explicit user approval before running this one-way action.)"

    if harness == "antigravity":
        dec = "deny" if effective == "deny" else ("force_ask" if effective == "force_ask" else "ask")
        return {"decision": dec, "reason": f"[Muninn Guard] {reason}"}

    if harness == "codex":
        dec = "deny" if effective == "deny" else "ask"
        return {
            "permissionDecision": dec,
            "permissionDecisionReason": f"[Muninn Guard] {reason}",
            "hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "permissionDecision": dec,
                "permissionDecisionReason": f"[Muninn Guard] {reason}",
            },
        }

    dec = "deny" if effective == "deny" else "ask"
    return {
        "hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": dec,
            "permissionDecisionReason": f"[Muninn Guard] {reason}",
        }
    }


def _detect_sandbox_mode(payload: dict[str, Any], state: dict[str, Any], cwd: str) -> tuple[str, str]:
    """Detect curator / strict / advisory sandbox from env, session state, or muninn-bots.json."""
    env_mode = os.environ.get("MUNINN_SANDBOX_MODE", "").strip().lower()
    if env_mode in {"curator", "strict", "advisory"}:
        return env_mode, os.environ.get("MUNINN_CURATOR_PROJECT", "") or str(state.get("curator_project") or "")

    if state.get("sandbox_mode") in {"curator", "strict", "advisory"}:
        return str(state["sandbox_mode"]), str(state.get("curator_project") or "")

    # Check if cwd is an Orca bot folder listed in muninn-bots.json
    bot_name = os.environ.get("ORCA_BOT_NAME", "").strip()
    bots_file = get_memory_root() / ".config" / "muninn-bots.json"
    if bot_name and bots_file.exists():
        try:
            bdata = json.loads(bots_file.read_text(encoding="utf-8"))
            binfo = (bdata.get("bots") or {}).get(bot_name)
            if isinstance(binfo, dict):
                btier = str(binfo.get("tier") or binfo.get("sandbox") or "")
                if btier in {"strict", "advisory"}:
                    return btier, ""
        except Exception:
            pass
    return "", ""


def _file_sha256(path_str: str) -> str:
    try:
        return hashlib.sha256(Path(path_str).read_bytes()).hexdigest()
    except OSError:
        return ""


def _git_staged_files(cwd: str, include_unstaged_tracked: bool = False) -> list[str]:
    if not cwd or not Path(cwd).exists():
        return []
    try:
        kwargs: dict[str, Any] = {
            "capture_output": True,
            "text": True,
            "timeout": 3.0,
            "encoding": "utf-8",
            "errors": "replace",
        }
        if os.name == "nt":
            kwargs["creationflags"] = subprocess.CREATE_NO_WINDOW
        top_res = subprocess.run(["git", "-C", cwd, "rev-parse", "--show-toplevel"], **kwargs)
        if top_res.returncode != 0:
            return []
        top = top_res.stdout.strip()
        res = subprocess.run(["git", "-C", top, "diff", "--cached", "--name-only"], **kwargs)
        files = {canon_path(os.path.join(top, ln.strip())) for ln in (res.stdout or "").splitlines() if ln.strip()}
        if include_unstaged_tracked:
            res_u = subprocess.run(["git", "-C", top, "diff", "--name-only"], **kwargs)
            if res_u.returncode == 0:
                files.update(
                    canon_path(os.path.join(top, ln.strip())) for ln in (res_u.stdout or "").splitlines() if ln.strip()
                )
        return sorted(files)
    except Exception:
        return []


def _parse_git_commit_invocation(seg: str, cwd: str) -> tuple[str, bool, bool, list[str]]:
    """
    Parse a `git ... commit ...` segment.
    Returns (effective_repo_cwd, commit_all_flag, has_explicit_paths, explicit_canon_paths).
    """
    from redlines_core import _peel_command_wrappers, _safe_tokenize

    toks = _peel_command_wrappers(_safe_tokenize(seg))
    eff_cwd = cwd or os.getcwd()

    # Scan global git flags before `commit` (e.g. `git -C /path/to/repo commit ...`)
    c_idx = -1
    i = 0
    while i < len(toks):
        low = toks[i].lower()
        if low == "commit":
            c_idx = i
            break
        if toks[i] == "-C" and i + 1 < len(toks):
            cand = toks[i + 1]
            eff_cwd = cand if is_abs_path(cand) else os.path.join(eff_cwd, cand)
            i += 2
            continue
        if toks[i] in {"-c", "--git-dir", "--work-tree"} and i + 1 < len(toks):
            i += 2
            continue
        i += 1

    if c_idx == -1:
        return eff_cwd, False, False, []

    rest = toks[c_idx + 1 :]
    explicit: list[str] = []
    commit_all = False
    skip_next = False
    after_dd = False
    for tok in rest:
        if skip_next:
            skip_next = False
            continue
        if after_dd:
            explicit.append(tok)
            continue
        if tok == "--":
            after_dd = True
            continue
        if tok in {"-m", "-F", "--file", "--author", "--date", "-c", "-C", "-t", "--template", "-S"}:
            skip_next = True
            continue
        if tok == "--all" or (tok.startswith("-") and not tok.startswith("--") and "a" in tok[1:]):
            commit_all = True
            # Combined flag ending in `m` or `F` like `-am "msg"` consumes next token as message!
            if tok[-1] in {"m", "F", "c", "C", "t", "S"}:
                skip_next = True
            continue
        if tok.startswith("-"):
            if not tok.startswith("--") and len(tok) > 2 and tok[-1] in {"m", "F"}:
                skip_next = True
            continue
        explicit.append(tok)

    if not explicit:
        return eff_cwd, commit_all, False, []
    out: list[str] = []
    for p in explicit:
        full = p if is_abs_path(p) else os.path.join(eff_cwd, p)
        out.append(canon_path(full))
    return eff_cwd, commit_all, True, out


def _check_git_commit_gates(
    seg: str,
    cwd: str,
    state: dict[str, Any],
    memory_root: Path | None = None,
) -> tuple[str, str, str] | None:
    """
    Enforce triple git commit gate across both current session AND cross-agent worktree ledger:
    1. shared_staged_commit: prevent accidentally committing foreign staged files outside tracked edits
    2. unverified_commit_gate: every edited code file being committed must match verified_hashes or HMAC worktree receipts
    3. ui_visual_delivery_gate: in Orca, UI file edits require a fresh (<512KB) HTML visual artifact
    """
    from project_resolver import find_git_toplevel
    from redlines_core import find_verified_worktree_hashes

    eff_repo_cwd, commit_all, has_explicit, explicit_targets = _parse_git_commit_invocation(seg, cwd)
    wt_top = find_git_toplevel(eff_repo_cwd) or eff_repo_cwd
    wt_ledger = load_worktree_ledger(wt_top, memory_root)

    session_edited: dict[str, str] = dict(state.get("edited_files") or {})
    edited: dict[str, str] = {**dict(wt_ledger.get("edited_files") or {}), **session_edited}

    rcpt_hashes = {
        **find_verified_worktree_hashes(eff_repo_cwd),
        **(find_verified_worktree_hashes(wt_top) if wt_top and canon_path(wt_top) != canon_path(eff_repo_cwd) else {}),
    }
    verified: dict[str, str] = {
        **dict(wt_ledger.get("verified_hashes") or {}),
        **dict(state.get("verified_hashes") or {}),
        **rcpt_hashes,
    }
    ui_edited: dict[str, float] = {
        **dict(wt_ledger.get("ui_edited_files") or {}),
        **dict(state.get("ui_edited_files") or {}),
    }

    if not edited and not ui_edited:
        return None

    staged = _git_staged_files(eff_repo_cwd, include_unstaged_tracked=commit_all)

    if has_explicit:
        targets = set(explicit_targets)
    elif staged:
        foreign = [s for s in staged if s not in edited]
        if foreign and len(session_edited) > 0:
            foreign_code = [
                f for f in foreign if Path(f).suffix.lower() in {".ts", ".tsx", ".js", ".jsx", ".py", ".go", ".rs", ".css"}
            ]
            if foreign_code:
                return (
                    "deny",
                    "shared_staged_commit",
                    f"Staged area contains files outside tracked edits ({Path(foreign_code[0]).name}). "
                    "Commit explicitly with `git commit -m '...' -- <your-files>` to avoid mixing concurrent edits.",
                )
        targets = set(staged)
    else:
        targets = set(edited.keys())

    # 1. Unverified code file SHA-256 gate
    unverified: list[str] = []
    for fp in sorted(targets & set(edited.keys())):
        cur_sha = _file_sha256(fp)
        if not cur_sha:
            continue
        if verified.get(fp) != cur_sha:
            unverified.append(Path(fp).name)

    if unverified:
        verify_hint = (
            "Run `cm check` (or real project tests) after your latest edits before committing."
            if is_huginn_installed()
            else "Run your project's test suite (`pytest` / `vitest` / `tsc` / `cargo test` / `go test`) after your latest edits before committing."
        )
        return (
            "deny",
            "unverified_commit_gate",
            f"Unverified code edits detected ({', '.join(unverified[:4])}). {verify_hint}",
        )

    # 2. Orca UI visual delivery gate
    ui_targets = targets & set(ui_edited.keys())
    in_orca = bool(os.environ.get("ORCA_CLI_COMMAND") or os.environ.get("ORCA_CHAT_SCRATCH_DIR"))
    if in_orca and ui_targets:
        latest_ui_edit = max(float(ui_edited[f]) for f in ui_targets)
        vis_file = str(state.get("ui_visual_file") or "")
        vis_ok = False
        if vis_file and Path(vis_file).exists():
            try:
                st = Path(vis_file).stat()
                if st.st_size <= 512 * 1024 and (st.st_mtime + 0.05) >= latest_ui_edit:
                    vis_ok = True
            except OSError:
                pass
        if not vis_ok:
            # Also check ORCA_CHAT_SCRATCH_DIR for any fresh <512KB .html
            sdir = get_orca_scratch_dir()
            if sdir and sdir.exists():
                for hp in sdir.rglob("*.html"):
                    try:
                        st = hp.stat()
                        if st.st_size <= 512 * 1024 and (st.st_mtime + 0.05) >= latest_ui_edit:
                            vis_ok = True
                            break
                    except OSError:
                        pass
        if not vis_ok:
            return (
                "deny",
                "ui_visual_delivery_gate",
                f"UI files modified ({', '.join(Path(x).name for x in sorted(ui_targets)[:3])}) without a fresh Orca visual comparison HTML (<512KB). "
                "Run `cm ui /route --after` before committing.",
            )

    return None


def _check_blind_module_edit(
    fpath: str,
    cwd: str,
    state: dict[str, Any],
    session_id: str,
    memory_root: Path,
) -> tuple[str, str] | None:
    """Block first un-read edit to a path covered by a module pitfall card, delivering the full card."""
    from project_resolver import project_paths, resolve_path
    from redact import scrub
    from search import get_meta, parse_frontmatter

    proj = resolve_path(fpath, memory_root=memory_root) or resolve_path(cwd, memory_root=memory_root)
    if not proj:
        return None
    pdir = str(proj.get("dir", ""))
    mod_dir = memory_root / "projects" / pdir / "modules"
    if not mod_dir.is_dir():
        return None

    cp = canon_path(fpath)
    rel = cp
    for pr in project_paths(proj):
        prc = canon_path(pr)
        if cp.startswith(prc + "/"):
            rel = cp[len(prc) + 1 :]
            break

    read_mods = set(state.get("read_modules") or [])
    warned = set(state.get("blind_warned_modules") or [])

    for md in sorted(mod_dir.glob("*.md")):
        mod_key = f"{pdir}/modules/{md.stem}"
        if mod_key in read_mods or mod_key in warned:
            continue
        fm, body = parse_frontmatter(md.read_text(encoding="utf-8", errors="replace"))
        pref = str(get_meta(fm, "module", "") or "").replace("\\", "/").strip("/").lower()
        if pref and (rel == pref or rel.startswith(pref + "/")):
            warned.add(mod_key)
            state["blind_warned_modules"] = sorted(warned)
            save_session_state(session_id, cwd, state, memory_root)
            title = str(get_meta(fm, "title", md.stem))
            snippet = scrub(body.strip())[:1400]
            return (
                "blind_edit_guard",
                f"Module pitfall card `{mod_key}` ({title}) governs `{pref}`. Read its red-light rules first, then re-apply edit:\n\n{snippet}",
            )
    return None


def evaluate_pre_tool_use(
    harness: str,
    payload: dict[str, Any],
    memory_root: Path | None = None,
) -> dict[str, Any]:
    root = memory_root or get_memory_root()
    tool_name, args = extract_tool(payload)
    tool_low = tool_name.lower()
    cwd = str(payload.get("cwd") or payload.get("workspaceRoot") or "")
    session_id = str(payload.get("conversationId") or payload.get("session_id") or payload.get("sessionId") or "")
    perm_mode = str(payload.get("permission_mode") or payload.get("permissionMode") or "").lower()
    auto_approve = perm_mode in {"bypasspermissions", "always-approve", "always_approve", "yolo"}

    # ---- FAST PATH (<15ms): Read-only tools only check receipt vault & Redline 12 ----
    if tool_low in READ_ONLY_TOOLS:
        fpath = extract_file_path(args)
        if fpath:
            cp = canon_path(fpath)
            rcp = canon_path(get_receipt_dir())
            tmp_ses = canon_path(root / ".config" / ".tmp" / "agy-sessions")
            if cp == rcp or cp.startswith(rcp + "/") or cp == tmp_ses or cp.startswith(tmp_ses + "/"):
                append_friction("deny", "protected_vault_read", tool_name, memory_root=root)
                return format_decision(harness, "deny", f"Blocked read access to protected Muninn vault: {cp}")
            # Check private protected dirs from both policy.json and muninn.json
            for cfg_p in (get_policy_file(root), root / ".config" / "muninn.json"):
                if cfg_p.exists():
                    try:
                        priv = json.loads(cfg_p.read_text(encoding="utf-8")).get("protected_private_dirs") or []
                        for d in priv:
                            dc = canon_path(d)
                            if dc and (cp == dc or cp.startswith(dc + "/")):
                                append_friction("deny", "policy_private_dir", tool_name, memory_root=root)
                                return format_decision(harness, "deny", f"Policy: Protected private directory blocked: {cp}")
                    except Exception:
                        pass
        return format_decision(harness, "allow")

    # Lazy import heavy modules only for mutating/shell/MCP tools
    try:
        from project_resolver import resolve_path
        from redact import has_live_secret
        from redlines_core import (
            RecursionLimitExceeded,
            UnclosedQuoteRisk,
            advisory_draft_prefixes,
            check_command_segment,
            check_path_redline,
            check_url_redline,
            under_any,
            unpack_command_segments,
        )
    except Exception as exc:
        # Fail-Closed #2: redlines_core load failure
        return format_decision(harness, "deny", f"Fail-closed: Muninn guard core failed to load ({exc}).")

    target_hint_path = extract_file_path(args) or cwd
    proj_rec = (resolve_path(target_hint_path, memory_root=root) if target_hint_path else None) or (
        resolve_path(cwd, memory_root=root) if cwd else None
    )
    proj_name = str(proj_rec.get("dir")) if proj_rec else "_unknown"
    proj_priv = bool(proj_rec.get("private")) if proj_rec else False
    state = load_session_state(session_id, cwd, root)
    sandbox_mode, curator_proj = _detect_sandbox_mode(payload, state, cwd)

    # ---- MCP Browser Tool Guard ----
    if MCP_BROWSER_TOOL_RE.search(tool_low):
        if sandbox_mode in {"curator", "strict"}:
            append_friction("deny", "sandbox_browser_blocked", tool_name, proj_name, proj_priv, root)
            return format_decision(harness, "deny", f"Sandbox ({sandbox_mode}) forbids external browser tool `{tool_name}`.")
        url_cand = str(args.get("url") or args.get("URL") or args.get("href") or "")
        if url_cand:
            hit = check_url_redline(url_cand)
            if hit:
                append_friction("deny", hit[0], tool_name, proj_name, proj_priv, root)
                return format_decision(harness, "deny", hit[1])

    # ---- FILE WRITE / EDIT TOOLS ----
    if tool_low in EDIT_TOOLS:
        fpath = extract_file_path(args)
        norm_p = canon_path(fpath) if fpath else ""

        # Sandbox enforcement
        if sandbox_mode == "strict":
            append_friction("deny", "strict_bot_readonly", tool_name, proj_name, proj_priv, root)
            return format_decision(harness, "deny", "Strict read-only Bot sandbox forbids file writes.")
        if sandbox_mode == "curator":
            if not curator_proj or "/" in curator_proj or "\\" in curator_proj or ".." in curator_proj:
                append_friction("deny", "curator_missing_project", tool_name, proj_name, proj_priv, root)
                return format_decision(harness, "deny", "Fail-closed: Curator sandbox requires explicit MUNINN_CURATOR_PROJECT.")
            cid_env = os.environ.get("MUNINN_CURATOR_CID", "").strip()
            if cid_env:
                try:
                    cs = json.loads((root / ".config" / "curator-state.json").read_text(encoding="utf-8"))
                    p_cs = (cs.get("projects") or {}).get(curator_proj) or {}
                    if cid_env in (p_cs.get("superseded") or []):
                        append_friction("deny", "curator_cid_superseded", tool_name, proj_name, proj_priv, root)
                        return format_decision(harness, "deny", f"Curator lease {cid_env} was superseded.")
                except Exception:
                    pass
            allowed_base = canon_path(root / "projects" / curator_proj)
            if not under_any(norm_p, [allowed_base]):
                append_friction("deny", "curator_write_boundary", tool_name, proj_name, proj_priv, root)
                return format_decision(harness, "deny", f"Curator sandbox only allows writes inside {allowed_base}.")
        elif sandbox_mode == "advisory":
            in_active_workspace = bool(cwd and under_any(norm_p, [canon_path(cwd)]))
            if in_active_workspace or not under_any(norm_p, advisory_draft_prefixes()):
                append_friction("force_ask", "advisory_bot_confirm", tool_name, proj_name, proj_priv, root)
                return format_decision(
                    harness,
                    "force_ask",
                    f"Advisory Bot modifying source file outside draft dirs ({Path(fpath).name}); owner confirmation required.",
                    auto_approve=auto_approve,
                )

        # Protected vault / raw memory write check (strictly requires authenticated curator sandbox)
        allow_mem = sandbox_mode == "curator"
        p_hit = check_path_redline(fpath, allow_memory_write=allow_mem)
        if p_hit:
            append_friction("deny", p_hit[0], tool_name, proj_name, proj_priv, root)
            return format_decision(harness, "deny", p_hit[1])

        # Live secret check (except .env* and our own guard/redact/test files)
        if (
            norm_p
            and not norm_p.endswith(".env")
            and ".env." not in norm_p
            and "privacy_audit" not in norm_p
            and "muninn_guard" not in norm_p
            and "redact.py" not in norm_p
            and "run_tests.py" not in norm_p
            and "redlines_core" not in norm_p
        ):
            written = extract_written_text(args)
            if written and has_live_secret(written):
                append_friction("deny", "live_secret_in_file", tool_name, proj_name, proj_priv, root)
                return format_decision(
                    harness,
                    "deny",
                    f"Detected live API/payment/private key written to {Path(fpath).name}. Store secrets in .env or Cloudflare Secrets.",
                )

        # Module pitfall blind_edit_guard
        if fpath and sandbox_mode != "curator":
            b_hit = _check_blind_module_edit(fpath, cwd, state, session_id, root)
            if b_hit:
                append_friction("deny", b_hit[0], tool_name, proj_name, proj_priv, root)
                return format_decision(harness, "deny", b_hit[1])

        return format_decision(harness, "allow")

    # ---- SHELL TOOLS ----
    if tool_low in SHELL_TOOLS:
        cmd = extract_command(args)
        if not cmd:
            return format_decision(harness, "allow")

        # Sandbox shell restrictions
        if sandbox_mode == "strict":
            if not re.match(r"(?i)^\s*(git\s+(status|log|diff|show|grep)\b|rg\b|dir\b|ls\b|get-childitem\b|get-content\b|python\b.*--version)", cmd):
                append_friction("deny", "strict_bot_shell_blocked", tool_name, proj_name, proj_priv, root)
                return format_decision(harness, "deny", "Strict read-only Bot sandbox only permits read-only inspection commands.")
        elif sandbox_mode == "curator":
            if re.search(r"(?i)\b(curl|wget|invoke-webrequest|iwr|irm|agent-browser|playwright|chrome-devtools|git(?:\s+(?:-C\s+\S+|-c\s+\S+))*\s+(push|commit|reset|checkout|clean))\b", cmd):
                append_friction("deny", "curator_shell_blocked", tool_name, proj_name, proj_priv, root)
                return format_decision(harness, "deny", "Curator sandbox forbids network, browser, and git mutation commands.")

        # Multi-layer AST unpacking (Fail-Closed #3 & #4)
        try:
            segments = unpack_command_segments(cmd, initial_cwd=cwd)
        except RecursionLimitExceeded as exc:
            append_friction("force_ask", "recursion_limit", tool_name, proj_name, proj_priv, root)
            return format_decision(harness, "force_ask", f"Fail-closed: {exc}", auto_approve=auto_approve)
        except UnclosedQuoteRisk as exc:
            append_friction("deny", "unclosed_quote_risk", tool_name, proj_name, proj_priv, root)
            return format_decision(harness, "deny", f"Fail-closed: {exc}")

        # Evaluate every unpacked segment
        pending_ask: tuple[str, str] | None = None
        for seg, eff_cwd in segments:
            hit = check_command_segment(seg, eff_cwd)
            if hit:
                dec, rule_id, reason = hit
                if dec == "deny":
                    append_friction("deny", rule_id, tool_name, proj_name, proj_priv, root)
                    return format_decision(harness, "deny", reason)
                if pending_ask is None:
                    pending_ask = (rule_id, reason)

            # Check git commit triple verification gate (except inside curator/memory repo)
            if re.search(r"(?i)\bgit\b[^\n]*\bcommit\b", seg) and not re.search(r"(?i)--dry-run\b|--help\b", seg):
                if canon_path(eff_cwd or cwd) != canon_path(root):
                    g_hit = _check_git_commit_gates(seg, eff_cwd or cwd, state, memory_root=root)
                    if g_hit:
                        dec, rule_id, reason = g_hit
                        append_friction(dec, rule_id, tool_name, proj_name, proj_priv, root)
                        return format_decision(harness, dec, reason)

        if pending_ask:
            rule_id, reason = pending_ask
            append_friction("force_ask", rule_id, tool_name, proj_name, proj_priv, root)
            # Remote git push / gh merge keep auto_approve=False for Claude compatibility with test_poteto_guard
            use_auto = auto_approve and rule_id not in {"git_push_remote", "gh_merge_or_release"}
            return format_decision(harness, "force_ask", reason, auto_approve=use_auto)

    return format_decision(harness, "allow")


def main() -> int:
    ap = argparse.ArgumentParser(description="Muninn Unified PreToolUse Guardrail")
    ap.add_argument("--harness", choices=["antigravity", "claude", "codex", "grok"], default="antigravity")
    ap.add_argument("--selftest", action="store_true")
    args = ap.parse_args()

    if args.selftest:
        # Delegate to unified run_tests.py
        import subprocess as _sp

        rt = Path(__file__).parent / "run_tests.py"
        return _sp.call([sys.executable, "-X", "utf8", str(rt), "--quiet"])

    try:
        raw = sys.stdin.read()
        if not raw.strip():
            # Fail-Closed #1: empty JSON input
            out = format_decision(args.harness, "deny", "Fail-closed: empty PreToolUse hook payload.")
            sys.stdout.write(json.dumps(out, ensure_ascii=False) + "\n")
            return 0
        payload = json.loads(raw)
        if not isinstance(payload, dict):
            out = format_decision(args.harness, "deny", "Fail-closed: non-object PreToolUse hook payload.")
            sys.stdout.write(json.dumps(out, ensure_ascii=False) + "\n")
            return 0
        out = evaluate_pre_tool_use(args.harness, payload)
    except json.JSONDecodeError:
        out = format_decision(args.harness, "deny", "Fail-closed: malformed JSON PreToolUse hook payload.")
    except Exception as exc:
        # Fail-Closed #5: top-level unexpected exception
        out = format_decision(args.harness, "deny", f"Fail-closed: unexpected Muninn guard error ({exc}).")

    sys.stdout.write(json.dumps(out, ensure_ascii=False) + "\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
