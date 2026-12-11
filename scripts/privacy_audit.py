#!/usr/bin/env python3
"""
Huginn & Muninn Public-Repo Privacy & Secret Audit Gate (scripts/privacy_audit.py).

Mechanically blocks accidental leaks before they enter public Git history:
1. Real OS user home paths (/Users/<name>/, C:\\Users\\<name>\\ outside safe placeholders)
2. Non-portable local drive project paths (e.g. D:\\Work..., E:\\Projects...)
3. Live API keys, tokens, PEM private keys, and Orca pairing codes
4. Optional owner-local `.privacy-denylist.local` (gitignored, 1 regex per line)
   and `--extra-deny <regex>` CLI flags for machine-specific terms.

Exit codes:
  0 = clean (zero findings)
  1 = findings detected (blocks pre-commit / CI)
"""
from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parent.parent

SAFE_PLACEHOLDER_USERS = {
    "user",
    "username",
    "yourname",
    "your-user",
    "alice",
    "bob",
    "dev",
    "developer",
    "runner",
    "example",
    "test",
    "admin",
    "<user>",
    "<username>",
}

SKIP_DIR_PARTS = {
    ".git",
    "node_modules",
    "__pycache__",
    ".pytest_cache",
    ".venv",
    ".orca",
    "dist",
    "target",
    ".raven",
}

TEXT_EXTENSIONS = {
    ".py", ".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs", ".rs", ".sql",
    ".json", ".jsonc", ".toml", ".yml", ".yaml",
    ".md", ".txt", ".sh", ".ps1", ".cmd", ".bat",
    ".css", ".html", ".gitignore", "",
}


def _build_secret_rules() -> list[tuple[str, re.Pattern[str]]]:
    # Build prefixes dynamically so the scanner itself stays clean under static checks
    pem_hdr = "-----BEGIN " + "(?:RSA |EC |OPENSSH |DSA )?PRIVATE" + " KEY-----"
    return [
        ("pem_private_key", re.compile(pem_hdr)),
        ("live_stripe_key", re.compile(r"\b" + "sk" + r"_live_[A-Za-z0-9]{16,}")),
        ("openai_proj_key", re.compile(r"\b" + "sk" + r"-proj-[A-Za-z0-9_-]{20,}")),
        ("anthropic_key", re.compile(r"\b" + "sk" + r"-ant-[A-Za-z0-9_-]{20,}")),
        ("github_pat", re.compile(r"\b" + "gh" + r"[po]_[A-Za-z0-9]{20,}")),
        ("aws_access_key", re.compile(r"\b" + "AK" + r"IA[0-9A-Z]{16}\b")),
        ("google_api_key", re.compile(r"\b" + "AI" + r"za[0-9A-Za-z_-]{30,}")),
        ("webhook_secret", re.compile(r"\b" + "wh" + r"sec_[A-Za-z0-9]{16,}")),
        ("orca_pairing_code", re.compile(r"orca://pair\?[^\s\"']+")),
    ]


SECRET_RULES = _build_secret_rules()
MAC_USER_PATH_RE = re.compile(r"/Users/([A-Za-z0-9._-]+)/")
WIN_USER_PATH_RE = re.compile(r"(?i)[A-Za-z]:[/\\]{1,2}Users[/\\]{1,2}([A-Za-z0-9._-]+)[/\\]")
LOCAL_DRIVE_PROJ_RE = re.compile(r"(?i)\b([D-Z]:[/\\]{1,2}[A-Za-z0-9_.-]{3,}[/\\])")


def _list_staged_files(repo: Path) -> list[Path]:
    res = subprocess.run(
        ["git", "-C", str(repo), "diff", "--cached", "--name-only", "--diff-filter=ACMR"],
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
    )
    if res.returncode != 0:
        return []
    out: list[Path] = []
    for line in res.stdout.splitlines():
        rel = line.strip()
        if rel:
            p = repo / rel
            if p.is_file():
                out.append(p)
    return out


def _list_repo_files(repo: Path) -> list[Path]:
    files: list[Path] = []
    for p in sorted(repo.rglob("*")):
        if not p.is_file():
            continue
        rel = p.relative_to(repo)
        if any(part in SKIP_DIR_PARTS for part in rel.parts):
            continue
        if rel.name == ".privacy-denylist.local":
            continue
        if p.suffix.lower() not in TEXT_EXTENSIONS:
            continue
        files.append(p)
    return files


def _load_extra_denylist(repo: Path, cli_patterns: list[str]) -> list[tuple[str, re.Pattern[str]]]:
    rules: list[tuple[str, re.Pattern[str]]] = []
    local_file = repo / ".privacy-denylist.local"
    raw_lines: list[str] = []
    if local_file.exists():
        raw_lines.extend(local_file.read_text(encoding="utf-8", errors="ignore").splitlines())
    raw_lines.extend(cli_patterns)
    for idx, line in enumerate(raw_lines, 1):
        s = line.strip()
        if not s or s.startswith("#"):
            continue
        try:
            rules.append((f"custom_deny_{idx}", re.compile(s, re.IGNORECASE)))
        except re.error:
            rules.append((f"custom_deny_{idx}", re.compile(re.escape(s), re.IGNORECASE)))
    return rules


def scan_file(
    fpath: Path,
    repo: Path,
    extra_rules: list[tuple[str, re.Pattern[str]]],
) -> list[dict[str, Any]]:
    findings: list[dict[str, Any]] = []
    rel = fpath.relative_to(repo).as_posix()
    try:
        text = fpath.read_text(encoding="utf-8")
    except (OSError, UnicodeDecodeError):
        return findings

    for lineno, line in enumerate(text.splitlines(), 1):
        # Allow explicit audit-safe annotation only on synthetic test lines
        if "privacy-audit: ignore" in line:
            continue

        for rule_id, pat in SECRET_RULES:
            if pat.search(line):
                findings.append({"file": rel, "line": lineno, "rule": rule_id, "snippet": line.strip()[:120]})

        for m in MAC_USER_PATH_RE.finditer(line):
            uname = m.group(1).lower()
            if uname not in SAFE_PLACEHOLDER_USERS:
                findings.append(
                    {"file": rel, "line": lineno, "rule": "macos_home_path", "snippet": line.strip()[:120]}
                )

        for m in WIN_USER_PATH_RE.finditer(line):
            uname = m.group(1).lower()
            if uname not in SAFE_PLACEHOLDER_USERS:
                findings.append(
                    {"file": rel, "line": lineno, "rule": "windows_home_path", "snippet": line.strip()[:120]}
                )

        for m in LOCAL_DRIVE_PROJ_RE.finditer(line):
            sample = m.group(1).lower()
            # Ignore generic doc examples using D:\example or similar
            if any(tok in sample for tok in ("example", "placeholder", "demo", "sample", "work\\repo", "work/repo")):
                continue
            findings.append(
                {"file": rel, "line": lineno, "rule": "local_drive_path", "snippet": line.strip()[:120]}
            )

        for rule_id, pat in extra_rules:
            if pat.search(line):
                findings.append({"file": rel, "line": lineno, "rule": rule_id, "snippet": line.strip()[:120]})

    return findings


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="Public-repo privacy & secret audit gate")
    ap.add_argument("--staged", action="store_true", help="Scan only git staged files (for pre-commit)")
    ap.add_argument("--extra-deny", action="append", default=[], help="Extra regex pattern to forbid")
    ap.add_argument("--json", action="store_true", help="Emit JSON output")
    ap.add_argument("--repo", default=str(REPO_ROOT), help="Repository root to scan")
    args = ap.parse_args(argv)

    repo = Path(args.repo).resolve()
    files = _list_staged_files(repo) if args.staged else _list_repo_files(repo)
    extra_rules = _load_extra_denylist(repo, args.extra_deny)

    all_findings: list[dict[str, Any]] = []
    for f in files:
        all_findings.extend(scan_file(f, repo, extra_rules))

    if args.json:
        print(
            json.dumps(
                {"ok": len(all_findings) == 0, "scanned_files": len(files), "findings": all_findings},
                ensure_ascii=False,
                indent=2,
            )
        )
    else:
        if all_findings:
            print(f"[privacy-audit] FAIL: {len(all_findings)} finding(s) across {len(files)} file(s):")
            for item in all_findings[:50]:
                print(f"  - {item['file']}:{item['line']} [{item['rule']}] {item['snippet']}")
        else:
            print(f"[privacy-audit] PASS: {len(files)} file(s) scanned, 0 leaks.")

    return 0 if not all_findings else 1


if __name__ == "__main__":
    raise SystemExit(main())
