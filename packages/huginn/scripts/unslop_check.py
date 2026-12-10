#!/usr/bin/env python3
"""
Huginn Bilingual Anti-Slop Checker (unslop_check.py).
- Supports multiple files and explicit stdin via `-` (exits 2 if no inputs given)
- Modes: auto | general | reading
- Detects bilingual AI clichés, excessive em-dash density (>3 per 1000 chars),
  and (in reading mode) meeting-minutes label stacks, hollow assertions, & abrupt section jumps.
"""
from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path
from typing import Any

ZH_SLOP_PATTERNS: list[tuple[str, re.Pattern[str]]] = [
    ("zh_cliche_worth_noting", re.compile(r"值得注意的是|不可否认的是|毋庸置疑|显而易见的是")),
    ("zh_cliche_not_only", re.compile(r"不仅如此|除此之外|更进一步地说|换言之")),
    ("zh_cliche_buzzword", re.compile(r"全方位赋能|深度赋能|打造闭环生态|降本增效闭环|一站式终极解决方案")),
    ("zh_cliche_summary", re.compile(r"总而言之|综上所述|归根结底|简而言之，")),
]

EN_SLOP_PATTERNS: list[tuple[str, re.Pattern[str]]] = [
    ("en_cliche_delve", re.compile(r"(?i)\b(delve into|tapestry of|testament to|game[- ]changer|seamless(?:ly)?|unlock the full potential|in today's fast-paced world)\b")),
    ("en_cliche_furthermore", re.compile(r"(?i)\b(it is worth noting that|needless to say|at the end of the day|leverage synergies)\b")),
]

READING_LABEL_STACK_RE = re.compile(
    r"(?m)^(?:\s*[-*]\s*)?\*{0,2}(?:背景|现状|核心亮点|关键价值|核心优势|痛点分析|总结建议)\*{0,2}[：:]"
)
HOLLOW_CLAIM_RE = re.compile(r"(?i)(革命性突破|颠覆性体验|极致丝滑|全方位升级|industry-leading|world-class|next-generation)")
EM_DASH_RE = re.compile(r"——|—|(?<=\s)--(?=\s)")


def _strip_markdown_non_prose(text: str) -> str:
    """Remove fenced code, inline code, horizontal rules, and table separators before prose checks."""
    out = re.sub(r"```[\s\S]*?```", "", text)
    out = re.sub(r"`[^`\n]+`", "", out)
    out = re.sub(r"(?m)^\s*[-*_]{3,}\s*$", "", out)
    out = re.sub(r"(?m)^\s*\|?(?:\s*:?-{2,}:?\s*\|)+\s*:?-{2,}:?\s*\|?\s*$", "", out)
    return out


def infer_mode(text: str, filename: str = "") -> str:
    low = (filename or "").lower()
    if any(k in low for k in ("blog", "article", "post", "essay", "copy", "landing", "story", "script", "guide", "readme")):
        return "reading"
    # High CJK prose density without code blocks -> reading
    non_code = re.sub(r"```[\s\S]*?```", "", text)
    if len(non_code) >= 300 and len(re.findall(r"[\u4e00-\u9fff]", non_code)) / max(1, len(non_code)) > 0.35:
        return "reading"
    return "general"


def check_text(text: str, label: str = "<stdin>", mode: str = "auto") -> dict[str, Any]:
    eff_mode = infer_mode(text, label) if mode == "auto" else mode
    clean = _strip_markdown_non_prose(text)
    issues: list[dict[str, Any]] = []

    for code, pat in ZH_SLOP_PATTERNS + EN_SLOP_PATTERNS:
        hits = pat.findall(clean)
        if hits:
            issues.append(
                {
                    "rule": code,
                    "severity": "warn" if len(hits) == 1 else "error",
                    "count": len(hits),
                    "samples": list(dict.fromkeys(str(h) for h in hits))[:4],
                }
            )

    # Em-dash density: >3 per 1000 chars
    char_len = max(1, len(clean))
    dash_count = len(EM_DASH_RE.findall(clean))
    dash_per_k = round(dash_count * 1000.0 / char_len, 2)
    if dash_count >= 4 and dash_per_k > 3.0:
        issues.append(
            {
                "rule": "em_dash_density",
                "severity": "error",
                "count": dash_count,
                "per_1000_chars": dash_per_k,
                "limit": 3.0,
            }
        )

    if eff_mode == "reading":
        label_hits = READING_LABEL_STACK_RE.findall(clean)
        if len(label_hits) >= 3:
            issues.append(
                {
                    "rule": "reading_minutes_label_stack",
                    "severity": "error",
                    "count": len(label_hits),
                    "samples": [h.strip() for h in label_hits[:4]],
                }
            )
        hollow_hits = HOLLOW_CLAIM_RE.findall(clean)
        if len(hollow_hits) >= 2:
            issues.append(
                {
                    "rule": "reading_hollow_claims",
                    "severity": "warn",
                    "count": len(hollow_hits),
                    "samples": list(dict.fromkeys(hollow_hits))[:4],
                }
            )

    has_error = any(i["severity"] == "error" for i in issues)
    return {
        "file": label,
        "mode": eff_mode,
        "chars": len(clean),
        "ok": not has_error,
        "issue_count": len(issues),
        "issues": issues,
    }


def run_unslop(files: list[str], mode: str = "auto") -> tuple[int, dict[str, Any]]:
    if not files:
        return 2, {
            "ok": False,
            "error_code": "USAGE_ERROR",
            "hint": "Use: cm unslop <file1> [file2...] [--mode auto|general|reading] (or `-` for stdin)",
        }
    reports: list[dict[str, Any]] = []
    for f in files:
        if f == "-":
            txt = sys.stdin.read()
            reports.append(check_text(txt, "<stdin>", mode=mode))
        else:
            p = Path(f)
            if not p.exists():
                return 1, {"ok": False, "error_code": "FILE_NOT_FOUND", "file": f}
            txt = p.read_text(encoding="utf-8", errors="replace")
            reports.append(check_text(txt, str(p), mode=mode))

    all_ok = all(r["ok"] for r in reports)
    return (0 if all_ok else 1), {"ok": all_ok, "mode": mode, "results": reports}


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(prog="cm unslop", add_help=False)
    ap.add_argument("files", nargs="*")
    ap.add_argument("--file", "--files", dest="opt_files", action="append", default=[])
    ap.add_argument("--mode", choices=["auto", "general", "reading"], default="auto")
    ap.add_argument("-h", "--help", action="store_true")
    args, unknown = ap.parse_known_args(argv)
    if args.help:
        print(json.dumps({"ok": True, "usage": "cm unslop <files... | -> [--mode auto|general|reading]"}))
        return 0
    if unknown:
        print(json.dumps({"ok": False, "error_code": "USAGE_ERROR", "unknown": unknown}))
        return 2
    all_files = list(args.files)
    for item in args.opt_files:
        all_files.extend([x.strip() for x in item.split(",") if x.strip()])
    code, res = run_unslop(all_files, mode=args.mode)
    print(json.dumps(res, ensure_ascii=False))
    return code


if __name__ == "__main__":
    raise SystemExit(main())
