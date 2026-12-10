#!/usr/bin/env python3
"""
Muninn PostToolUse & Verification Receipt Stamper (muninn_post_tool.py).

Responsibilities:
1. Code edits -> compute disk SHA-256, update edited_files[fp], IMMEDIATELY invalidate
   verified_hashes[fp], track ui_edited_files[fp] for UI files, flag payment/auth paths.
2. File reads -> if matching a module pitfall card prefix, record in read_modules and deliver
   <=400 char L1 red-light summary.
3. Shell verification pass ->
   - cm check|ui|server (non --report-only): verify HMAC-SHA256 receipt (max_age_sec=300),
     stamp verified_hashes for session's edited_files & record ui_visual_file if <512KB Orca HTML.
   - Direct native test/build commands (pytest, vitest, jest, go test, cargo test, tsc, etc.)
     excluding false-positive "Ran 0 tests" / "0 passed": stamp verified_hashes (does NOT clear UI gate).
4. Tool failure -> zero-path friction telemetry + 3x repeat-failure escalation hint.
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
import sys
import time
from pathlib import Path
from typing import Any

from muninn_guard import (
    EDIT_TOOLS,
    READ_ONLY_TOOLS,
    SHELL_TOOLS,
    append_friction,
    extract_command,
    extract_file_path,
    extract_tool,
    load_session_state,
    save_session_state,
)
from platform_compat import canon_path, get_hq_root, get_memory_root

CODE_EXTENSIONS = {
    ".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs", ".py", ".go", ".rs",
    ".sql", ".css", ".scss", ".html", ".vue", ".svelte", ".astro", ".prisma",
}

UI_EXTENSIONS = {".tsx", ".jsx", ".vue", ".svelte", ".astro", ".html", ".css", ".scss"}

TEST_FILE_RE = re.compile(r"(?i)(\.test\.|\.spec\.|__tests__|[/\\]tests?[/\\]|_test\.py$|_test\.go$)")

MONEY_AUTH_PATH_RE = re.compile(
    r"(?i)(stripe|paddle|lemonsqueezy|webhook|checkout|billing|payment|entitlement|subscription|paywall|better-auth|[/\\]auth[/\\.]|auth\.ts)"
)

CM_VERIFY_RE = re.compile(r"(?i)(?:^|[;&|]\s*)(?:cm(?:\.cmd|\.ps1)?)\s+(check|ui|server)\b")

NATIVE_VERIFY_RE = re.compile(
    r"(?i)\b("
    r"tsc\b|typecheck|type-check|next\s+build|vite\s+build|"
    r"pnpm\s+(run\s+)?(build|build:fast|test|lint|check|typecheck|type-check)|"
    r"npm\s+(run\s+)?(build|build:fast|test|lint|check|typecheck)|"
    r"bun\s+(run\s+)?(build|test|lint|check)|"
    r"vitest|jest|pytest|unittest|py_compile|ruff\s+check|eslint|oxlint|biome\s+check|"
    r"playwright\s+test|run_tests\.py|cm_selftest\.py|run_all_tests\.py|"
    r"cargo\s+(test|check)|go\s+test|"
    r"orca(?:\.exe)?\s+plugin\s+(test|check)|"
    r"wrangler\s+.*--dry-run|cf\s+.*--dry-run"
    r")"
)

ZERO_TEST_RE = re.compile(r"(?i)(Ran 0 tests|\b0 passed\b|no tests ran|collected 0 items)")


def _is_code_file(path_str: str) -> bool:
    if not path_str:
        return False
    norm = canon_path(path_str)
    hq_c = canon_path(get_hq_root())
    ignored_prefixes = (
        f"{hq_c}/backups/",
        f"{hq_c}/state/",
        f"{hq_c}/telemetry/",
    )
    if any(norm.startswith(p) for p in ignored_prefixes):
        return False
    if any(seg in norm for seg in ("/node_modules/", "/orca/chat-scratch/")):
        return False
    return Path(norm).suffix.lower() in CODE_EXTENSIONS


def _is_ui_file(path_str: str) -> bool:
    if not _is_code_file(path_str):
        return False
    norm = canon_path(path_str)
    if TEST_FILE_RE.search(norm):
        return False
    return Path(norm).suffix.lower() in UI_EXTENSIONS


def _sha256_disk(path_str: str) -> str:
    try:
        return hashlib.sha256(Path(path_str).read_bytes()).hexdigest()
    except OSError:
        return ""


def _load_cfg() -> dict[str, Any]:
    defaults = {
        "stop_gate_enabled": True,
        "money_auth_strict_stop": True,
        "repeat_failure_threshold": 3,
    }
    p = get_hq_root() / "config.json"
    try:
        if p.exists():
            data = json.loads(p.read_text(encoding="utf-8"))
            if isinstance(data, dict):
                defaults.update(data)
    except Exception:
        pass
    return defaults


def _deliver_module_l1_on_read(
    fpath: str,
    cwd: str,
    state: dict[str, Any],
    memory_root: Path,
) -> str | None:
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
    for md in sorted(mod_dir.glob("*.md")):
        mod_key = f"{pdir}/modules/{md.stem}"
        fm, body = parse_frontmatter(md.read_text(encoding="utf-8", errors="replace"))
        pref = str(get_meta(fm, "module", "") or "").replace("\\", "/").strip("/").lower()
        if not pref or not (rel == pref or rel.startswith(pref + "/")):
            continue
        if mod_key in read_mods:
            return None
        read_mods.add(mod_key)
        state["read_modules"] = sorted(read_mods)

        title = str(get_meta(fm, "title", md.stem))
        m_red = re.search(r"(?m)^##\s*(?:红灯禁区|Red-?Light[^\n]*)\n([\s\S]*?)(?=^##\s|\Z)", body, re.I)
        focus = m_red.group(1).strip() if m_red else body.strip()
        summary = f"[Muninn Module L1 · {mod_key} ({title})] " + scrub(re.sub(r"\s+", " ", focus))
        return summary[:400]
    return None


def _stamp_edited_under(state: dict[str, Any], scope_dir: str | None = None) -> None:
    edited: dict[str, str] = dict(state.get("edited_files") or {})
    verified: dict[str, str] = dict(state.get("verified_hashes") or {})
    scope_c = canon_path(scope_dir) if scope_dir else ""
    for fp in list(edited.keys()):
        if scope_c and not (fp == scope_c or fp.startswith(scope_c + "/")):
            continue
        cur = _sha256_disk(fp)
        if cur:
            edited[fp] = cur
            verified[fp] = cur
    state["edited_files"] = edited
    state["verified_hashes"] = verified
    all_verified = all(verified.get(fp) == sha for fp, sha in edited.items())
    if all_verified:
        state["verified_after_edit"] = True
        state["last_verify_ts"] = time.time()
        state["edited_code_files"] = []
        state["touched_money_or_auth"] = False


def _extract_cm_cwd_arg(cmd: str) -> str:
    m = re.search(r"""(?:^|\s)--cwd(?:\s+|=)(?:"([^"]+)"|'([^']+)'|(\S+))""", cmd)
    if not m:
        return ""
    return (m.group(1) or m.group(2) or m.group(3) or "").strip()


def evaluate_post_tool_use(
    harness: str,
    payload: dict[str, Any],
    is_failure: bool = False,
    memory_root: Path | None = None,
) -> dict[str, Any]:
    root = memory_root or get_memory_root()
    tool_name, args = extract_tool(payload)
    tool_low = tool_name.lower()
    session_id = str(payload.get("conversationId") or payload.get("session_id") or payload.get("sessionId") or "")
    cwd = str(payload.get("cwd") or payload.get("workspaceRoot") or "")
    err = str(payload.get("error") or "")
    output_text = str(payload.get("tool_response") or payload.get("output") or payload.get("result") or "")
    failed = is_failure or bool(err.strip())

    state = load_session_state(session_id, cwd, root)

    # 1. Read file -> Module L1 red-light delivery
    if tool_low in READ_ONLY_TOOLS and not failed:
        fpath = extract_file_path(args)
        if fpath:
            hint = _deliver_module_l1_on_read(fpath, cwd, state, root)
            if hint:
                if harness == "antigravity":
                    pending = list(state.get("pending_hints") or [])
                    if hint not in pending:
                        pending.append(hint)
                    state["pending_hints"] = pending[-5:]
                save_session_state(session_id, cwd, state, root)
                if harness in {"claude", "grok", "codex"}:
                    return {
                        "hookSpecificOutput": {
                            "hookEventName": "PostToolUse",
                            "additionalContext": hint,
                        }
                    }
        return {}

    # 2. Code file edit -> SHA-256 track & invalidate verified_hashes
    if tool_low in EDIT_TOOLS and not failed:
        fpath = extract_file_path(args)
        if _is_code_file(fpath):
            cp = canon_path(fpath)
            cur_sha = _sha256_disk(fpath) or hashlib.sha256(str(time.time()).encode()).hexdigest()
            edited = dict(state.get("edited_files") or {})
            verified = dict(state.get("verified_hashes") or {})
            if edited.get(cp) != cur_sha:
                edited[cp] = cur_sha
                verified.pop(cp, None)
            state["edited_files"] = edited
            state["verified_hashes"] = verified

            if _is_ui_file(fpath):
                ui_ed = dict(state.get("ui_edited_files") or {})
                ui_ed[cp] = time.time()
                state["ui_edited_files"] = ui_ed

            name = Path(fpath).name
            files = list(state.get("edited_code_files") or [])
            if name not in files:
                files.append(name)
            state["edited_code_files"] = files[-20:]
            state["last_code_edit_ts"] = time.time()
            state["verified_after_edit"] = False
            if MONEY_AUTH_PATH_RE.search(fpath):
                state["touched_money_or_auth"] = True
            save_session_state(session_id, cwd, state, root)
        return {}

    # 3. Shell verification pass -> HMAC receipt check or native verify stamp
    if tool_low in SHELL_TOOLS and not failed:
        cmd = extract_command(args)
        if cmd:
            m_cm = CM_VERIFY_RE.search(cmd)
            if m_cm and "--report-only" not in cmd:
                from redlines_core import read_latest_verified_receipt

                cm_sub = m_cm.group(1).lower()
                explicit_cwd = _extract_cm_cwd_arg(cmd)
                target_dir = explicit_cwd or cwd or os.getcwd()
                receipt = read_latest_verified_receipt(cm_sub, target_dir, max_age_sec=300.0)
                if not receipt and explicit_cwd:
                    receipt = read_latest_verified_receipt(cm_sub, cwd or os.getcwd(), max_age_sec=300.0)
                if receipt:
                    _stamp_edited_under(state, scope_dir=str(receipt.get("cwd") or target_dir))
                    vis = str(receipt.get("ui_visual_file") or "")
                    if vis and Path(vis).exists():
                        try:
                            st = Path(vis).stat()
                            if st.st_size <= 512 * 1024:
                                state["ui_visual_file"] = canon_path(vis)
                                state["last_ui_visual_ts"] = st.st_mtime
                        except OSError:
                            pass
                    save_session_state(session_id, cwd, state, root)
                return {}

            if NATIVE_VERIFY_RE.search(cmd) and not ZERO_TEST_RE.search(output_text):
                _stamp_edited_under(state, scope_dir=None)
                save_session_state(session_id, cwd, state, root)
                return {}

    # 4. Tool failure -> friction telemetry + 3x repeat-failure alert
    if failed:
        summary = err[:180] if err else (extract_command(args)[:180] or extract_file_path(args))
        append_friction("tool_failure", tool_low, tool_name, memory_root=root)

        cfg = _load_cfg()
        threshold = int(cfg.get("repeat_failure_threshold", 3))
        sig_raw = f"{tool_low}:{re.sub(r'\\d+', '#', summary[:80])}"
        sig = hashlib.sha256(sig_raw.encode("utf-8", errors="ignore")).hexdigest()[:12]
        fcounts = dict(state.get("failure_counts") or {})
        fcounts[sig] = int(fcounts.get(sig, 0)) + 1
        state["failure_counts"] = fcounts
        save_session_state(session_id, cwd, state, root)

        if threshold > 0 and fcounts[sig] == threshold:
            msg = (
                f"[Muninn Friction Alert] Tool failure ({tool_name}) repeated {threshold} times in this session. "
                "Stop retrying blindly, verify your assumptions first, and record a lesson once resolved."
            )
            if harness in {"claude", "grok", "codex"}:
                return {
                    "hookSpecificOutput": {
                        "hookEventName": "PostToolUse",
                        "additionalContext": msg,
                    }
                }
            pending = list(state.get("pending_hints") or [])
            pending.append(msg)
            state["pending_hints"] = pending[-5:]
            save_session_state(session_id, cwd, state, root)

    return {}


def main() -> int:
    ap = argparse.ArgumentParser(description="Muninn PostToolUse Hook")
    ap.add_argument("--harness", choices=["antigravity", "claude", "codex", "grok"], default="antigravity")
    ap.add_argument("--failure", action="store_true")
    args = ap.parse_args()
    try:
        raw = sys.stdin.read()
        payload = json.loads(raw) if raw.strip() else {}
        if not isinstance(payload, dict):
            payload = {}
        out = evaluate_post_tool_use(args.harness, payload, is_failure=args.failure)
    except Exception:
        out = {}
    sys.stdout.write(json.dumps(out, ensure_ascii=False) + "\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
