#!/usr/bin/env python3
"""
Muninn Redlines Core, Cross-Shell AST Unpacker & HMAC-SHA256 Receipt Vault (redlines_core.py).

Cross-platform (macOS / Windows / Linux) support for bash, zsh, PowerShell, and cmd.
Separates universal engineering safety invariants (always-on) from user-defined
local policies loaded from `<memory_root>/.config/policy.json` (never committed).
"""
from __future__ import annotations

import sys as _sys
from pathlib import Path as _Path
if str(_Path(__file__).resolve().parent) not in _sys.path:
    _sys.path.insert(0, str(_Path(__file__).resolve().parent))

import hashlib
import hmac
import json
import os
import re
import secrets
import shlex
import tempfile
import time
import urllib.parse
from pathlib import Path
from typing import Any

from platform_compat import (
    IS_WINDOWS,
    atomic_write_json,
    canon_path,
    decode_file_uri,
    get_hq_root,
    get_memory_root,
    get_orca_data_dirs,
    get_policy_file,
    get_receipt_dir,
    is_abs_path,
)

MAX_UNPACK_DEPTH = 3


def protected_state_paths() -> list[str]:
    """Protected vault & internal state paths (hard-denied to all AI tools)."""
    mem_cfg = get_memory_root() / ".config"
    paths = [
        canon_path(get_receipt_dir()),
        canon_path(mem_cfg / ".tmp" / "agy-sessions"),
        canon_path(mem_cfg / ".tmp" / "agy-mod-state"),
        canon_path(mem_cfg / ".tmp" / "wt-ledgers"),
    ]
    return [p for p in paths if p]


def under_any(path_str: str, prefixes: list[str]) -> bool:
    if not path_str:
        return False
    cp = canon_path(path_str)
    for pref in prefixes:
        if not pref:
            continue
        p = pref.rstrip("/")
        if cp == p or cp.startswith(p + "/"):
            return True
    return False


def safe_rm_prefixes() -> list[str]:
    prefixes = [
        canon_path(tempfile.gettempdir()),
        "/tmp",
        "/var/tmp",
    ]
    return [p for p in prefixes if p]


def advisory_draft_prefixes() -> list[str]:
    out = list(safe_rm_prefixes())
    for base in get_orca_data_dirs():
        out.append(canon_path(base / "chat-scratch"))
        out.append(canon_path(base / "agy-sessions"))
    scratch_env = os.environ.get("ORCA_CHAT_SCRATCH_DIR", "").strip()
    if scratch_env:
        out.append(canon_path(scratch_env))
    return [p for p in out if p]


# ---------------------------------------------------------------------------
# HMAC-SHA256 Receipt Vault
# ---------------------------------------------------------------------------

def cwd_tag(target_cwd: str) -> str:
    cp = canon_path(target_cwd)
    return hashlib.sha1(cp.encode("utf-8")).hexdigest()[:12]


def _harden_receipt_dir_acl(rdir: Path) -> None:
    rdir.mkdir(parents=True, exist_ok=True)
    if IS_WINDOWS:
        marker = rdir / ".dacl_locked"
        if not marker.exists():
            user = os.environ.get("USERNAME", "").strip()
            if user:
                try:
                    import subprocess

                    res = subprocess.run(
                        ["icacls", str(rdir), "/inheritance:r", "/grant:r", f"{user}:(OI)(CI)F"],
                        capture_output=True,
                        timeout=5,
                        creationflags=subprocess.CREATE_NO_WINDOW,
                    )
                    if res.returncode == 0:
                        marker.write_text("1\n", encoding="utf-8")
                except Exception:
                    pass
    else:
        try:
            os.chmod(rdir, 0o700)
        except OSError:
            pass


def _ensure_receipt_key(receipt_dir: Path | None = None) -> bytes:
    from platform_compat import FileLock

    rdir = receipt_dir or get_receipt_dir()
    _harden_receipt_dir_acl(rdir)
    key_file = rdir / ".key"
    if key_file.exists():
        raw = key_file.read_bytes()
        if len(raw) >= 32:
            return raw[:32]

    with FileLock(rdir / ".key.lock", timeout=5.0):
        if key_file.exists():
            raw = key_file.read_bytes()
            if len(raw) >= 32:
                return raw[:32]
        key = secrets.token_bytes(32)
        tmp = rdir / f".key.{os.getpid()}.tmp"
        tmp.write_bytes(key)
        if not IS_WINDOWS:
            try:
                os.chmod(tmp, 0o600)
            except OSError:
                pass
        os.replace(tmp, key_file)
        return key


def compute_tree_fingerprint(file_hashes: dict[str, str]) -> str:
    if not file_hashes:
        return ""
    items = "\n".join(f"{canon_path(k)}:{v}" for k, v in sorted(file_hashes.items()) if k and v)
    return hashlib.sha256(items.encode("utf-8")).hexdigest()


def sign_payload(payload: dict[str, Any], key: bytes) -> str:
    canonical = json.dumps(
        payload, sort_keys=True, ensure_ascii=False, separators=(",", ":")
    ).encode("utf-8")
    return hmac.new(key, canonical, hashlib.sha256).hexdigest()


def write_receipt(
    kind: str,
    target_cwd: str,
    ok: bool,
    verified: bool,
    executed_checks: int = 0,
    ui_visual_file: str | None = None,
    file_hashes: dict[str, str] | None = None,
    tree_fp: str = "",
    receipt_dir: Path | None = None,
    ts: float | None = None,
) -> Path:
    rdir = receipt_dir or get_receipt_dir()
    key = _ensure_receipt_key(rdir)
    cp = canon_path(target_cwd)
    tag = cwd_tag(cp)
    cur_ts = float(ts if ts is not None else time.time())
    norm_hashes = {canon_path(k): str(v) for k, v in (file_hashes or {}).items() if k and v}
    eff_fp = tree_fp or compute_tree_fingerprint(norm_hashes)

    payload: dict[str, Any] = {
        "kind": kind,
        "cwd": cp,
        "ok": bool(ok),
        "verified": bool(verified),
        "ts": cur_ts,
        "pid": os.getpid(),
        "executed_checks": int(executed_checks),
    }
    if ui_visual_file:
        payload["ui_visual_file"] = canon_path(ui_visual_file)
    if norm_hashes:
        payload["file_hashes"] = norm_hashes
    if eff_fp:
        payload["tree_fp"] = eff_fp

    sig = sign_payload(payload, key)
    doc = {"payload": payload, "sig": sig}
    out_path = rdir / f"latest-{kind}-{tag}.json"
    atomic_write_json(out_path, doc, indent=2)

    if ok and verified:
        wt_dir = rdir / "wt" / tag
        wt_dir.mkdir(parents=True, exist_ok=True)
        slot = eff_fp[:16] if eff_fp else f"ts{int(cur_ts * 1000)}"
        atomic_write_json(wt_dir / f"{kind}-{slot}.json", doc, indent=2)
        try:
            existing = sorted(wt_dir.glob("*.json"), key=lambda p: p.stat().st_mtime, reverse=True)
            for old_p in existing[20:]:
                old_p.unlink(missing_ok=True)
        except OSError:
            pass
    return out_path


def _verify_receipt_doc(
    doc: Any,
    key: bytes,
    expected_cwd: str,
    max_age_sec: float,
    kind: str | None = None,
    now: float | None = None,
) -> dict[str, Any] | None:
    if not isinstance(doc, dict):
        return None
    payload = doc.get("payload")
    sig = str(doc.get("sig") or "")
    if not isinstance(payload, dict) or not sig:
        return None
    if not hmac.compare_digest(sig, sign_payload(payload, key)):
        return None
    if kind and payload.get("kind") != kind:
        return None
    if canon_path(str(payload.get("cwd") or "")) != expected_cwd:
        return None
    if not (payload.get("ok") is True and payload.get("verified") is True):
        return None
    cur_now = float(now if now is not None else time.time())
    age = cur_now - float(payload.get("ts") or 0.0)
    if age < -5.0 or age > float(max_age_sec):
        return None
    return payload


def read_latest_verified_receipt(
    kind: str,
    target_cwd: str,
    max_age_sec: float = 180.0,
    receipt_dir: Path | None = None,
    now: float | None = None,
) -> dict[str, Any] | None:
    """Verify HMAC signature, freshness, and ok+verified flags for a receipt."""
    rdir = receipt_dir or get_receipt_dir()
    key_file = rdir / ".key"
    if not key_file.exists():
        return None
    try:
        key = key_file.read_bytes()[:32]
        if len(key) < 32:
            return None
    except OSError:
        return None

    cp = canon_path(target_cwd)
    rpath = rdir / f"latest-{kind}-{cwd_tag(cp)}.json"
    if not rpath.exists():
        return None
    try:
        return _verify_receipt_doc(json.loads(rpath.read_text(encoding="utf-8")), key, cp, max_age_sec, kind=kind, now=now)
    except Exception:
        return None


def find_verified_worktree_hashes(
    target_cwd: str,
    max_age_sec: float = 600.0,
    receipt_dir: Path | None = None,
    now: float | None = None,
) -> dict[str, str]:
    """Aggregate all HMAC-verified `{canon_file_path: sha256}` across recent worktree receipts."""
    rdir = receipt_dir or get_receipt_dir()
    key_file = rdir / ".key"
    if not key_file.exists():
        return {}
    try:
        key = key_file.read_bytes()[:32]
        if len(key) < 32:
            return {}
    except OSError:
        return {}

    cp = canon_path(target_cwd)
    tag = cwd_tag(cp)
    verified_map: dict[str, str] = {}
    candidates: list[Path] = []
    wt_dir = rdir / "wt" / tag
    if wt_dir.is_dir():
        candidates.extend(sorted(wt_dir.glob("*.json"), key=lambda p: p.stat().st_mtime))
    for k in ("check", "ui", "server"):
        lp = rdir / f"latest-{k}-{tag}.json"
        if lp.exists():
            candidates.append(lp)

    for cand in candidates:
        try:
            payload = _verify_receipt_doc(json.loads(cand.read_text(encoding="utf-8")), key, cp, max_age_sec, kind=None, now=now)
            if payload and isinstance(payload.get("file_hashes"), dict):
                for fp, sha in payload["file_hashes"].items():
                    if fp and sha:
                        verified_map[canon_path(str(fp))] = str(sha)
        except Exception:
            continue
    return verified_map


# ---------------------------------------------------------------------------
# Cross-Shell Multi-Layer Command Unpacker (bash / zsh / PowerShell / cmd)
# ---------------------------------------------------------------------------

class RecursionLimitExceeded(Exception):
    """Fail-closed when nested shell/script wrapping exceeds MAX_UNPACK_DEPTH."""


class UnclosedQuoteRisk(Exception):
    """Fail-closed when an unclosed quote hides sensitive command keywords."""


_SENSITIVE_KEYWORDS_RE = re.compile(
    r"(?i)(muninn-receipts|rm\s+-rf|remove-item|drop\s+table|git\s+push|"
    r"wrangler|google\.com/search|adsense|search\.google\.com|\.env|"
    r"node_tls_reject_unauthorized|--autoconnect|reset\s+--hard)"
)


def _split_top_level_chains(cmd: str) -> list[str]:
    """Split shell command on ;, &&, ||, |, newline while respecting quotes and parens."""
    parts: list[str] = []
    buf: list[str] = []
    in_sq = False
    in_dq = False
    paren_depth = 0
    i = 0
    n = len(cmd)
    while i < n:
        ch = cmd[i]
        if ch == "`" and in_dq and i + 1 < n:
            buf.append(ch)
            buf.append(cmd[i + 1])
            i += 2
            continue
        if ch == "'" and not in_dq:
            in_sq = not in_sq
            buf.append(ch)
            i += 1
            continue
        if ch == '"' and not in_sq:
            in_dq = not in_dq
            buf.append(ch)
            i += 1
            continue
        if not in_sq and not in_dq:
            if ch == "(":
                paren_depth += 1
            elif ch == ")" and paren_depth > 0:
                paren_depth -= 1
            if paren_depth == 0:
                if ch in ";\r\n":
                    seg = "".join(buf).strip()
                    if seg:
                        parts.append(seg)
                    buf = []
                    i += 1
                    continue
                if ch in "&|" and i + 1 < n and cmd[i + 1] == ch:
                    seg = "".join(buf).strip()
                    if seg:
                        parts.append(seg)
                    buf = []
                    i += 2
                    continue
                if ch == "|":
                    seg = "".join(buf).strip()
                    if seg:
                        parts.append(seg)
                    buf = []
                    i += 1
                    continue
        buf.append(ch)
        i += 1

    if in_sq or in_dq:
        if _SENSITIVE_KEYWORDS_RE.search(cmd):
            raise UnclosedQuoteRisk("Unclosed quote with sensitive keywords detected (fail-closed).")
    seg = "".join(buf).strip()
    if seg:
        parts.append(seg)
    return parts


def _safe_tokenize(seg: str) -> list[str]:
    """Tokenize a single shell segment without losing Windows backslashes."""
    protected = re.sub(r"\\(?=[A-Za-z0-9_.\-\s]|$)", lambda m: "\x00", seg)
    try:
        toks = shlex.split(protected, posix=True)
        return [t.replace("\x00", "\\") for t in toks]
    except ValueError:
        if _SENSITIVE_KEYWORDS_RE.search(seg):
            raise UnclosedQuoteRisk("Malformed quoting around sensitive command.")
        return seg.split()


def _extract_command_substitutions(seg: str) -> list[str]:
    """Extract inner commands from $(...) blocks and POSIX `...` backtick substitutions."""
    out: list[str] = []
    i = 0
    n = len(seg)
    in_sq = False
    while i < n:
        ch = seg[i]
        if ch == "'" and (i == 0 or seg[i - 1] != "\\"):
            in_sq = not in_sq
            i += 1
            continue
        if not in_sq and ch == "$" and i + 1 < n and seg[i + 1] == "(":
            depth = 1
            j = i + 2
            while j < n and depth > 0:
                if seg[j] == "(":
                    depth += 1
                elif seg[j] == ")":
                    depth -= 1
                j += 1
            if depth == 0:
                inner = seg[i + 2 : j - 1].strip()
                if inner:
                    out.append(inner)
                i = j
                continue
        if not in_sq and ch == "`":
            j = seg.find("`", i + 1)
            if j != -1:
                inner_bt = seg[i + 1 : j].strip()
                # Treat as command substitution when non-empty and contains command-like tokens
                if inner_bt and re.search(r"[A-Za-z0-9_./\\-]+\s+\S+", inner_bt):
                    out.append(inner_bt)
                i = j + 1
                continue
        i += 1
    return out


def _peel_command_wrappers(toks: list[str]) -> list[str]:
    """Strip leading VAR=val assignments and wrapper utilities (env, sudo, command, nohup, nice, time)."""
    idx = 0
    n = len(toks)
    wrappers = {"env", "sudo", "command", "nohup", "nice", "time", "stdbuf"}
    while idx < n:
        tok = toks[idx]
        # Leading KEY=VALUE assignment
        if re.match(r"^[A-Za-z_][A-Za-z0-9_]*=", tok):
            idx += 1
            continue
        head = Path(tok.strip("\"'")).name.lower()
        if head in wrappers:
            idx += 1
            while idx < n:
                flag = toks[idx]
                if re.match(r"^[A-Za-z_][A-Za-z0-9_]*=", flag):
                    idx += 1
                    continue
                if head == "sudo" and flag in {"-u", "-g", "-C", "-D", "-R", "-p"} and idx + 1 < n:
                    idx += 2
                    continue
                if head == "env" and flag in {"-u", "-C", "-S"} and idx + 1 < n:
                    idx += 2
                    continue
                if head == "nice" and flag == "-n" and idx + 1 < n:
                    idx += 2
                    continue
                if flag.startswith("-"):
                    idx += 1
                    continue
                break
            continue
        break
    return toks[idx:]


def _decode_ps_encoded_command(b64_token: str) -> str:
    """Decode PowerShell -EncodedCommand (UTF-16LE Base64); fail-closed on malformed payload."""
    import base64

    cleaned = b64_token.strip().strip("\"'")
    try:
        raw = base64.b64decode(cleaned, validate=True)
        return raw.decode("utf-16le", errors="replace")
    except Exception:
        raise UnclosedQuoteRisk("Malformed PowerShell -EncodedCommand payload (fail-closed).")


def unpack_command_segments(
    cmd: str, initial_cwd: str = "", depth: int = 0
) -> list[tuple[str, str]]:
    """
    Unpack a command string into [(segment_text, effective_cwd), ...].
    Recursively inspects sh/bash/zsh/cmd/powershell -c/-enc, wrappers (env/sudo/nohup),
    python/node -c/-e, $(...), `...`, heredocs, and cm batch --cmd / cm server --check.
    Raises RecursionLimitExceeded past depth 3.
    """
    if depth > MAX_UNPACK_DEPTH:
        raise RecursionLimitExceeded(f"Command nesting exceeded {MAX_UNPACK_DEPTH} layers.")

    cur_cwd = canon_path(initial_cwd) if initial_cwd else ""
    results: list[tuple[str, str]] = []

    # Extract multi-line heredoc bodies before line-splitting
    for hd_m in re.finditer(r"<<-?\s*['\"]?([A-Za-z0-9_]+)['\"]?[^\n]*\n([\s\S]*?)\n\1(?:\s|$)", cmd):
        hd_body = hd_m.group(2).strip()
        if hd_body:
            results.extend(unpack_command_segments(hd_body, cur_cwd, depth + 1))

    # Detect pipe-to-interpreter BEFORE `_split_top_level_chains` splits away `|`
    if re.search(
        r"""\|\s*(?:env\s+)*(?:(?:ba|z|da|k)?sh|pwsh|powershell(?:\.exe)?|cmd(?:\.exe)?|python3?(?:\.exe)?|node(?:\.exe)?|iex|invoke-expression)(?:\s|$|;|\|)""",
        cmd,
        re.I,
    ):
        results.append(("__MUNINN_PIPE_TO_INTERPRETER__", cur_cwd))

    for seg in _split_top_level_chains(cmd):
        results.append((seg, cur_cwd))
        raw_toks = _safe_tokenize(seg)
        toks = _peel_command_wrappers(raw_toks)
        if not toks:
            continue

        head = Path(toks[0].strip("\"'")).name.lower()
        if head in {"cd", "set-location", "sl", "push-location", "pushd"} and len(toks) >= 2:
            target = toks[1]
            if target.lower() in {"-path", "-literalpath"} and len(toks) >= 3:
                target = toks[2]
            if target and not target.startswith("-"):
                if is_abs_path(target):
                    cur_cwd = canon_path(target)
                elif cur_cwd:
                    cur_cwd = canon_path(os.path.join(cur_cwd, target))

        for sub in _extract_command_substitutions(seg):
            results.extend(unpack_command_segments(sub, cur_cwd, depth + 1))

        inner_payloads: list[str] = []
        if head in {"sh", "bash", "zsh", "dash", "pwsh", "powershell", "powershell.exe", "cmd", "cmd.exe"}:
            is_ps = head in {"pwsh", "powershell", "powershell.exe"}
            for idx, tok in enumerate(toks[1:], start=1):
                low = tok.lower()
                if is_ps and re.match(r"^-(?:e|ec|enc|enco|encod|encode|encoded|encodedc|encodedco|encodedcom|encodedcomm|encodedcomma|encodedcomman|encodedcommand)$", low) and idx + 1 < len(toks):
                    inner_payloads.append(_decode_ps_encoded_command(toks[idx + 1]))
                    break
                if low in {"-c", "/c", "-command"} or (is_ps and re.match(r"^-(?:c|co|com|comm|comma|comman|command)$", low)):
                    if idx + 1 < len(toks):
                        inner_payloads.append(" ".join(toks[idx + 1 :]))
                        break
        elif head in {"python", "python.exe", "python3", "python3.exe", "py", "node", "node.exe"}:
            for idx, tok in enumerate(toks[1:], start=1):
                if tok in {"-c", "-e", "--eval"} and idx + 1 < len(toks):
                    inner_payloads.append(toks[idx + 1])
                    break
        elif head in {"cm", "cm.cmd", "cm.ps1"} and len(toks) >= 2:
            subcmd = toks[1].lower()
            if subcmd in {"batch", "server"}:
                for idx, tok in enumerate(toks[2:], start=2):
                    if tok in {"--cmd", "--check"} and idx + 1 < len(toks):
                        raw_inner = toks[idx + 1]
                        if "::" in raw_inner and re.match(r"^[A-Za-z0-9_.-]{1,32}::", raw_inner):
                            raw_inner = raw_inner.split("::", 1)[1]
                        inner_payloads.append(raw_inner)

        for inner in inner_payloads:
            if inner.strip():
                results.extend(unpack_command_segments(inner, cur_cwd, depth + 1))

    return results


# ---------------------------------------------------------------------------
# Universal Engineering Redlines + Externalizable User Policy (policy.json)
# ---------------------------------------------------------------------------

CLOUD_IMDS_HOSTS = (
    "169.254.169.254",
    "fd00:ec2::254",
    "[fd00:ec2::254]",
    "metadata.google.internal",
    "100.100.100.200",
)

GOOGLE_AUTOMATION_DOMAINS = (
    "google.com/search",
    "adsense.google.com",
    "search.google.com",
    "analytics.google.com",
    "console.cloud.google.com",
    "accounts.google.com",
    "ads.google.com",
)

BROWSER_CLI_RE = re.compile(
    r"(?i)\b(agent-browser|playwright|chrome-devtools|puppeteer|selenium|orca\s+(tab|goto|click|fill|snapshot))\b"
)

SAFE_EXTERNAL_DELETE_SEGMENTS = (
    "/.next",
    "/.open-next",
    "/node_modules",
    "/dist",
    "/build",
    "/.turbo",
    "/temp",
    "/tmp",
)

_EXFIL_PREFIXES = (
    r"\.env\b|"
    + "sk" + r"_live_|"
    + "wh" + r"sec_|"
    + "sk" + r"-proj-|"
    + "sk" + r"-ant-|"
    + "gh" + r"p_[A-Za-z0-9]{20,}|"
    + "AK" + r"IA[0-9A-Z]{16}"
)

# Matches `git` plus any global flags (`-C <dir>`, `-c k=v`, `--git-dir=...`, `--work-tree=...`, `--no-pager`) before subcommand
GIT_CMD_PREFIX = (
    r"git(?:\s+(?:-C\s+(?:\"[^\"]+\"|'[^']+'|\S+)|-c\s+(?:\"[^\"]+\"|'[^']+'|\S+)|"
    r"--git-dir(?:=\S+|\s+\S+)|--work-tree(?:=\S+|\s+\S+)|--no-pager|--bare))*\s+"
)

CATASTROPHIC_RULES: list[tuple[str, re.Pattern[str], str]] = [
    (
        "root_fs_wipe",
        re.compile(
            r"(?i)(rm\s+-[a-z]*r[a-z]*f[a-z]*\s+(/|~|\$HOME|[A-Za-z]:\\?)\s*($|[;&|])|"
            r"Remove-Item\b[^\n]*-Recurse[^\n]*([\"']?([A-Za-z]:\\?|[A-Za-z]:\\Users\\[^\\/\s\"']+|\$env:USERPROFILE)[\"']?\s*($|[;&|\r\n]))|"
            r"(rmdir|rd)\s+/s\b[^\n]*([\"']?([A-Za-z]:\\?|[A-Za-z]:\\Users\\[^\\/\s\"']+)[\"']?\s*($|[;&|]))|"
            r"\b(Format-Volume|Clear-Disk|Stop-Computer)\b)"
        ),
        "Blocked catastrophic filesystem or disk wipe command.",
    ),
    (
        "db_destruction",
        re.compile(r"(?i)\b(DROP\s+DATABASE|DROP\s+TABLE|TRUNCATE\s+TABLE)\b"),
        "Blocked destructive SQL statement (DROP/TRUNCATE). Use explicit migration & user approval.",
    ),
    (
        "db_unfiltered_delete",
        re.compile(r"(?i)\bDELETE\s+FROM\s+[`\"'\w\.]+\s*(;|\"|'|$)"),
        "Blocked unfiltered DELETE FROM without WHERE clause.",
    ),
    (
        "secret_network_exfil",
        re.compile(r"(?i)(curl|invoke-webrequest|iwr|irm|invoke-restmethod|wget)\b[^\n]*(" + _EXFIL_PREFIXES + ")"),
        "Blocked potential secret exfiltration via network command.",
    ),
    (
        "git_stage_secret_file",
        re.compile(
            r"(?i)\b" + GIT_CMD_PREFIX + r"add\b[^\n]*(\s-[a-z]*f[a-z]*\s+[^\n]*\.env|"
            r"\s[\"']?([^\s\"']*[/\\])?(\.env(\.[a-z0-9._-]+)?|credentials\.json|[A-Za-z0-9_.-]*-key\.md|[^\s\"']+\.(pem|key))[\"']?(\s|$))"
        ),
        "Blocked staging secret/env/key file into Git (.env*, credentials.json, *.pem, *.key).",
    ),
    (
        "tls_disabled",
        re.compile(r"(?i)(NODE_TLS_REJECT_UNAUTHORIZED\s*=\s*0|\bcurl\b[^\n]*\s(-k|--insecure)\b)"),
        "Policy: Disabling TLS verification is forbidden.",
    ),
    (
        "forbidden_autoconnect",
        re.compile(r"(?i)--autoConnect\b"),
        "Policy: Chrome --autoConnect takeover is forbidden.",
    ),
    (
        "git_commit_bypass_or_amend",
        re.compile(r"(?i)\b" + GIT_CMD_PREFIX + r"commit\b[^\n]*(\s--no-verify\b|\s-n\b|\s--amend\b)"),
        "Policy: git commit --amend / --no-verify (-n) is forbidden; create a new verified commit.",
    ),
]

ONE_WAY_DOOR_RULES: list[tuple[str, re.Pattern[str], str]] = [
    (
        "git_force_push",
        re.compile(r"(?i)\b" + GIT_CMD_PREFIX + r"push\b[^\n]*(\s--force\b|\s-f\b|\s--force-with-lease\b|\s\+[A-Za-z0-9_./-]+)"),
        "Irreversible Git force push detected. Confirm explicitly before rewriting remote history.",
    ),
    (
        "git_hard_reset",
        re.compile(
            r"(?i)\b" + GIT_CMD_PREFIX + r"(reset\s+--hard|clean\s+-[a-z]*f[a-z]*d|checkout\s+--\s+\.|branch\s+-D\s+(main|master)\b|stash\s+clear\b)"
        ),
        "Destructive Git state loss detected (reset --hard / clean -fd / branch -D main / stash clear).",
    ),
    (
        "prod_deploy_no_dryrun",
        re.compile(
            r"(?i)\b("
            r"wrangler\s+(deploy|publish|delete|secret\s+(put|delete)|d1\s+(execute|migrations\s+apply)\b[^\n]*--remote|d1\s+delete|r2\s+(bucket|object)\s+delete|kv[:\s]+(namespace|key)\s+delete)|"
            r"vercel\s+(--prod|deploy\s+--prod)|"
            r"cf\s+(?!cli\s+search\b|schema\b)[^\n]*\b(create|update|set|put|patch|delete|destroy|purge|deploy|remove|rm|edit)\b|"
            r"prisma\s+migrate\s+(reset|deploy)|"
            r"drizzle-kit\s+(push\b[^\n]*--force|drop\b)|"
            r"(npm|pnpm)\s+publish\b"
            r")"
        ),
        "Production/Cloud/DB/Package mutation detected without --dry-run. Run --dry-run first and confirm impact with user.",
    ),
    (
        "git_push_remote",
        re.compile(r"(?i)\b" + GIT_CMD_PREFIX + r"push\b"),
        "Remote git push requires explicit user confirmation.",
    ),
    (
        "gh_merge_or_release",
        re.compile(r"(?i)\bgh\s+(pr\s+merge|release\s+create|repo\s+delete)\b"),
        "GitHub remote mutation (merge/release/delete) requires explicit user confirmation.",
    ),
]


def load_policy() -> dict[str, Any]:
    """
    Load machine-local custom redlines from policy.json (fallback to muninn.json):
    - forbidden_domains: list[str]
    - forbidden_ssh_hosts: list[str]
    - protected_private_dirs: list[str]
    - blocked_ports: list[int]
    """
    merged: dict[str, Any] = {}
    for p in (get_memory_root() / ".config" / "muninn.json", get_policy_file()):
        try:
            if p.exists():
                data = json.loads(p.read_text(encoding="utf-8"))
                if isinstance(data, dict):
                    merged.update(data)
        except Exception:
            continue
    return merged


def parse_ip_flexible(host: str) -> Any | None:
    """
    Parse standard, decimal-integer (`2852039166`), octal/hex dotted (`0251.0376.0251.0376`, `0x7f.1`),
    shorthand (`127.1`), or IPv4-mapped IPv6 (`::ffff:169.254.169.254`) literals into an `ipaddress` object.
    Unwraps `.ipv4_mapped` automatically so `::ffff:127.0.0.1` is classified as IPv4 loopback.
    """
    import ipaddress
    import socket
    import struct

    h = (host or "").strip().strip("[]").lower()
    if not h:
        return None
    if "%" in h:
        h = h.split("%", 1)[0]

    ip_obj: Any = None
    try:
        ip_obj = ipaddress.ip_address(h)
    except ValueError:
        # Handle decimal integer (`2130706433`), hex (`0x7f000001`), octal/shorthand dotted (`0251.0376.0251.0376`, `127.1`)
        if re.match(r"^(?:0x[0-9a-f]+|\d+)(?:\.(?:0x[0-9a-f]+|\d+)){0,3}$", h):
            parts = h.split(".")
            try:
                nums = [int(p, 16) if p.startswith("0x") else (int(p, 8) if (len(p) > 1 and p.startswith("0")) else int(p, 10)) for p in parts]
                val: int | None = None
                if len(nums) == 1 and 0 <= nums[0] <= 0xFFFFFFFF:
                    val = nums[0]
                elif len(nums) == 2 and 0 <= nums[0] <= 0xFF and 0 <= nums[1] <= 0xFFFFFF:
                    val = (nums[0] << 24) | nums[1]
                elif len(nums) == 3 and all(0 <= x <= 0xFF for x in nums[:2]) and 0 <= nums[2] <= 0xFFFF:
                    val = (nums[0] << 24) | (nums[1] << 16) | nums[2]
                elif len(nums) == 4 and all(0 <= x <= 0xFF for x in nums):
                    val = (nums[0] << 24) | (nums[1] << 16) | (nums[2] << 8) | nums[3]
                if val is not None:
                    ip_obj = ipaddress.IPv4Address(val)
            except ValueError:
                pass
        if ip_obj is None:
            try:
                packed = socket.inet_aton(h)
                ip_obj = ipaddress.IPv4Address(struct.unpack("!I", packed)[0])
            except OSError:
                return None

    mapped = getattr(ip_obj, "ipv4_mapped", None)
    return mapped if mapped is not None else ip_obj


def classify_ip_ssrf_risk(ip_obj: Any, block_loopback_and_private: bool = False) -> tuple[str, str] | None:
    """Check a parsed IPv4/IPv6 object against cloud IMDS, link-local, CGNAT, unspecified, and loopback/private ranges."""
    import ipaddress

    eff = getattr(ip_obj, "ipv4_mapped", None) or ip_obj
    cgnat_net = ipaddress.ip_network("100.64.0.0/10")
    aws_v6_imds = ipaddress.ip_network("fd00:ec2::254/128")

    if eff.is_link_local or (eff.version == 4 and eff in cgnat_net) or (eff.version == 6 and eff in aws_v6_imds):
        return ("ssrf_cloud_imds_blocked", f"SSRF Guard: Cloud metadata / link-local IP ({eff}) is blocked.")
    if eff.is_unspecified or eff.is_multicast:
        return ("ssrf_special_ip_blocked", f"SSRF Guard: Unspecified/multicast IP ({eff}) is blocked.")
    if block_loopback_and_private and (eff.is_loopback or eff.is_private):
        return ("ssrf_cross_origin_loopback_redirect", f"SSRF Guard: Loopback/private IP ({eff}) blocked on external target.")
    return None


def _deobfuscate_shell_text(text: str) -> str:
    """Strip PowerShell intra-word backticks (e.g. Rem`ove-Item, i`e`x) and POSIX intra-word backslash escapes (r\\m)."""
    # Strip backtick between word/hyphen chars
    s = re.sub(r"(?<=[A-Za-z0-9_-])`(?=[A-Za-z0-9_-])", "", text)
    # Strip backslash inside command identifier tokens (avoiding Windows path separators like C:\foo)
    s = re.sub(r"(?:^|(?<=[\s;|&(]))([A-Za-z])\\([A-Za-z_-]+)", r"\1\2", s)
    return s


def check_url_redline(url: str) -> tuple[str, str] | None:
    """Return (rule_id, reason) if URL violates browser/network redlines, else None."""
    if not url:
        return None
    decoded = urllib.parse.unquote(url).strip()
    low = decoded.lower()
    policy = load_policy()

    if low.startswith("file:"):
        target = decode_file_uri(decoded)
        if under_any(target, protected_state_paths()):
            return ("protected_vault_uri", f"Blocked file:// access to protected Muninn state: {target}")
        priv = [canon_path(x) for x in (policy.get("protected_private_dirs") or [])]
        if priv and under_any(target, priv):
            return ("policy_private_dir", f"Policy: Blocked file:// access to protected directory: {target}")

    try:
        parsed_u = urllib.parse.urlsplit(decoded if "://" in decoded else f"http://{decoded}")
        u_host = (parsed_u.hostname or "").strip()
        if u_host:
            ip_lit = parse_ip_flexible(u_host)
            if ip_lit is not None:
                ip_hit = classify_ip_ssrf_risk(ip_lit, block_loopback_and_private=False)
                if ip_hit:
                    return ip_hit
    except Exception:
        pass

    for imds in CLOUD_IMDS_HOSTS:
        if imds in low:
            return ("ssrf_cloud_imds_blocked", f"SSRF Guard: Cloud instance metadata endpoint ({imds}) is blocked.")

    for dom in GOOGLE_AUTOMATION_DOMAINS:
        if dom in low:
            return ("google_automation_blocked", f"Policy: Automated browser access to Google domain ({dom}) is forbidden.")

    for dom in policy.get("forbidden_domains") or []:
        if dom and str(dom).lower() in low:
            return ("policy_forbidden_domain", f"Policy: Forbidden domain ({dom}) is blocked.")
    return None


def check_path_redline(path_str: str, allow_memory_write: bool = False) -> tuple[str, str] | None:
    """Check if accessing/writing a filesystem path violates protected vaults or policies."""
    if not path_str:
        return None
    cp = canon_path(path_str)
    if not cp:
        return None

    if under_any(cp, protected_state_paths()):
        return ("protected_vault_path", f"Blocked direct access to Muninn protected vault/state: {cp}")

    policy = load_policy()
    priv = [canon_path(x) for x in (policy.get("protected_private_dirs") or [])]
    if priv and under_any(cp, priv):
        return ("policy_private_dir", f"Policy: Protected private directory cannot be accessed: {cp}")

    if not allow_memory_write:
        mem_projects = canon_path(get_memory_root() / "projects")
        if under_any(cp, [mem_projects]):
            return (
                "raw_memory_write",
                "Daily sessions must not raw-edit Muninn memory Markdown; use Muninn MCP tools (memory_record_card / memory_mark_done).",
            )
    return None


def detect_cross_workspace_delete(seg: str, cwd: str) -> str | None:
    if not cwd:
        return None
    if not re.search(
        r"(?i)(Remove-Item\b[^\n]*-Recurse|\bri\b[^\n]*-Recurse|\brm\s+-[a-z]*r[a-z]*f?|\b(rmdir|rd)\s+/s\b)",
        seg,
    ):
        return None
    cwd_c = canon_path(cwd)
    safe_prefs = safe_rm_prefixes()
    hq_state = canon_path(get_hq_root() / "state")
    if hq_state:
        safe_prefs.append(hq_state)

    candidates: list[str] = []
    # Windows drive paths
    for m in re.finditer(r"([A-Za-z]:[\\/][^\"'\s;&|]+)", seg):
        candidates.append(m.group(1).rstrip("\\/"))
    # POSIX absolute paths (preceded by whitespace or quote)
    for m in re.finditer(r"(?:^|[\s\"'])(/[A-Za-z0-9_.-][^\"'\s;&|]*)", seg):
        candidates.append(m.group(1).rstrip("/"))

    for raw_target in candidates:
        t_c = canon_path(raw_target)
        if any(seg_ok in t_c for seg_ok in SAFE_EXTERNAL_DELETE_SEGMENTS):
            continue
        if under_any(t_c, safe_prefs):
            continue
        if not (t_c == cwd_c or t_c.startswith(cwd_c + "/")):
            return f"Recursive delete targets path outside active workspace ({raw_target} outside {cwd})."
    return None


def check_command_segment(seg: str, effective_cwd: str) -> tuple[str, str, str] | None:
    """
    Evaluate a single unpacked shell segment.
    Returns (decision: 'deny'|'force_ask', rule_id, reason) or None if allowed.
    """
    if seg == "__MUNINN_PIPE_TO_INTERPRETER__":
        return (
            "force_ask",
            "dynamic_exec_confirm",
            "Pipe-to-interpreter execution (`| sh` / `| powershell` / `| python`) requires explicit human confirmation.",
        )

    decoded = _deobfuscate_shell_text(urllib.parse.unquote(seg))
    low = decoded.lower()
    policy = load_policy()

    # 1. Protected vault / state paths referenced in shell command (NO text exemption!)
    if "muninn-receipts" in low:
        return ("deny", "protected_vault_cmd", "Blocked shell access to Muninn protected receipt vault.")
    for vp in protected_state_paths():
        if vp in low:
            return ("deny", "protected_vault_cmd", "Blocked shell access to Muninn protected receipt vault/state.")

    # 2. Custom policy blocked ports / SSH hosts / forbidden domains & SSRF URLs
    for url_m in re.finditer(r"https?://[^\s\"'<>]+", decoded, re.I):
        u_hit = check_url_redline(url_m.group(0))
        if u_hit and u_hit[0] != "google_automation_blocked":
            return ("deny", u_hit[0], u_hit[1])
    for port in policy.get("blocked_ports") or []:
        pstr = str(port).strip()
        if pstr.isdigit() and re.search(rf"(?i)(--remote-debugging-port\s*=?\s*{pstr}\b|(?:127\.0\.0\.1|localhost):{pstr}\b)", decoded):
            return ("deny", "policy_blocked_port", f"Policy: Blocked local proxy/debug port {pstr}.")

    for host in policy.get("forbidden_ssh_hosts") or []:
        h = str(host).strip()
        if h and re.search(rf"(?i)\b(ssh|scp|rsync)\b[^\n]*\b{re.escape(h)}\b", decoded):
            return ("deny", "policy_forbidden_ssh_host", f"Policy: Restricted SSH host ({h}) is blocked.")

    for imds in CLOUD_IMDS_HOSTS:
        if imds in low:
            return ("deny", "ssrf_cloud_imds_blocked", f"SSRF Guard: Cloud instance metadata endpoint ({imds}) is blocked.")

    for dom in policy.get("forbidden_domains") or []:
        d = str(dom).strip().lower()
        if d and d in low:
            return ("deny", "policy_forbidden_domain", f"Policy: Forbidden domain ({dom}) is blocked.")

    # 3. Browser automation against Google / forbidden domains
    if BROWSER_CLI_RE.search(decoded):
        for url_m in re.finditer(r"(?:https?|file)://[^\s\"'<>]+", decoded, re.I):
            hit = check_url_redline(url_m.group(0))
            if hit:
                return ("deny", hit[0], hit[1])
        for dom in GOOGLE_AUTOMATION_DOMAINS:
            if dom in low:
                return ("deny", "google_automation_blocked", f"Policy: Automated browser access to {dom} is forbidden.")

    # 4. Readonly / git commit message exemption for SQL words
    is_readonly_or_commit = bool(
        re.match(
            r"(?i)^\s*(" + GIT_CMD_PREFIX + r"(grep|log|diff|show|status|commit)\b|rg\b|grep\b|select-string\b|get-content\b|cf\s+(cli\s+search|schema)\b)",
            seg,
        )
    )

    # 5. Catastrophic hard denies
    for rule_id, pattern, msg in CATASTROPHIC_RULES:
        if is_readonly_or_commit and rule_id in {"db_destruction", "db_unfiltered_delete"}:
            continue
        if pattern.search(decoded):
            return ("deny", rule_id, msg)

    # 6. Redirection write into ~/.claude (distinguish > from numeric comparison like `5 > 2`)
    if re.search(r"(?i)(?:^|[^\d])\s*>{1,2}\s*[\"']?[^\s\"']*(?:\.claude[/\\]|~[/\\]\.claude)", decoded):
        return ("deny", "protected_claude_dir", "Policy: Direct shell write into ~/.claude is forbidden.")

    # 7. Dynamic shell evaluation (`eval`, PowerShell `iex` / `Invoke-Expression`) -> Fail-Closed force_ask
    if not is_readonly_or_commit and re.search(r"(?i)(?:^|[;&|(\s])(?:eval\s+|iex\b|invoke-expression\b)", decoded):
        return (
            "force_ask",
            "dynamic_exec_confirm",
            "Dynamic code evaluation (`eval` / `Invoke-Expression`) requires explicit human approval.",
        )

    # 8. Cross-workspace recursive delete -> force_ask
    if not is_readonly_or_commit:
        xdel = detect_cross_workspace_delete(decoded, effective_cwd)
        if xdel:
            return ("force_ask", "cross_workspace_delete", xdel)

    # 8. One-way doors -> force_ask (respect --dry-run / --help)
    has_dry_run = bool(re.search(r"(?i)--dry-run\b|--help\b|\s-h\b", decoded))
    for rule_id, pattern, msg in ONE_WAY_DOOR_RULES:
        if is_readonly_or_commit:
            continue
        if has_dry_run and rule_id in {"prod_deploy_no_dryrun", "git_push_remote", "gh_merge_or_release"}:
            continue
        if pattern.search(decoded):
            return ("force_ask", rule_id, msg)

    return None
