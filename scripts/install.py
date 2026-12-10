#!/usr/bin/env python3
"""
Cross-platform installer & uninstaller for Huginn & Muninn (macOS, Windows, Linux).

Safe & reversible by default:
- Supports `--dry-run` on both install (`--apply`) and `--uninstall` to preview every file change.
- Never overwrites existing user memory files (MEMORY.md, journal.md, policy.json, projects.json).
- `--apply` non-destructively merges Muninn MCP & 5 lifecycle Hooks into Antigravity, Claude Code,
  and Codex configs, creating a one-time `<file>.muninn.bak` backup before first edit.
- `--uninstall` cleanly strips only Muninn/Huginn hooks, MCP entries, skill links, and `cm` shims
  while keeping all unrelated user MCP servers, hooks, and your `memory/` vault untouched.
"""
from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import stat
import subprocess
import sys
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parent.parent
IS_WINDOWS = os.name == "nt"

MUNINN_HOOK_SCRIPTS = (
    "muninn_session_start.py",
    "muninn_pre_invocation.py",
    "muninn_guard.py",
    "muninn_post_tool.py",
    "muninn_stop.py",
)
VALID_HARNESSES = ("antigravity", "claude", "codex")
TOML_START_MARKER = "# >>> huginn-muninn start >>>"
TOML_END_MARKER = "# <<< huginn-muninn end <<<"


def _home_dir() -> Path:
    test_home = os.environ.get("HUGINN_MUNINN_TEST_HOME", "").strip()
    if test_home:
        return Path(test_home)
    return Path.home()


def _resolve_python() -> str:
    if sys.executable and Path(sys.executable).exists() and "WindowsApps" not in sys.executable:
        return sys.executable
    return shutil.which("python3") or shutil.which("python") or ("python" if IS_WINDOWS else "python3")


def _hq_root(home: Path | None = None) -> Path:
    env = os.environ.get("HUGINN_MUNINN_HOME", "").strip()
    return Path(env) if env else ((home or _home_dir()) / ".huginn-muninn")


def _write_or_log(path: Path, content: str, dry_run: bool, executable: bool = False) -> None:
    if dry_run:
        print(f"  [dry-run] write {path}")
        return
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(content, encoding="utf-8", newline="\n")
    if executable and not IS_WINDOWS:
        mode = path.stat().st_mode
        path.chmod(mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
    print(f"  [ok] wrote {path}")


def _backup_once(path: Path, dry_run: bool) -> Path | None:
    if not path.exists():
        return None
    bak = Path(str(path) + ".muninn.bak")
    if bak.exists():
        return bak
    if dry_run:
        print(f"  [dry-run] backup {path} -> {bak}")
        return bak
    shutil.copy2(path, bak)
    print(f"  [ok] backed up {path} -> {bak}")
    return bak


def _load_json_dict(path: Path) -> dict[str, Any]:
    if not path.exists():
        return {}
    raw = path.read_text(encoding="utf-8").strip()
    if not raw:
        return {}
    data = json.loads(raw)
    if not isinstance(data, dict):
        raise ValueError(f"Expected JSON object in {path}")
    return data


def _is_muninn_hook_item(item: Any) -> bool:
    if not isinstance(item, dict):
        return False
    cmd = str(item.get("command") or "")
    return any(script in cmd for script in MUNINN_HOOK_SCRIPTS)


def _strip_muninn_hooks_from_map(hooks_map: Any) -> tuple[dict[str, Any], int]:
    if not isinstance(hooks_map, dict):
        return {}, 0
    cleaned: dict[str, Any] = {}
    removed = 0
    for event_name, groups in hooks_map.items():
        if not isinstance(groups, list):
            cleaned[event_name] = groups
            continue
        kept_groups: list[Any] = []
        for grp in groups:
            if isinstance(grp, dict) and isinstance(grp.get("hooks"), list):
                kept_inner: list[Any] = []
                for h in grp["hooks"]:
                    if _is_muninn_hook_item(h):
                        removed += 1
                    else:
                        kept_inner.append(h)
                if kept_inner:
                    new_grp = dict(grp)
                    new_grp["hooks"] = kept_inner
                    kept_groups.append(new_grp)
            elif _is_muninn_hook_item(grp):
                removed += 1
            else:
                kept_groups.append(grp)
        if kept_groups:
            cleaned[event_name] = kept_groups
    return cleaned, removed


def _merge_hooks_map(existing_hooks: Any, desired_hooks: dict[str, list[Any]]) -> dict[str, Any]:
    base, _ = _strip_muninn_hooks_from_map(existing_hooks)
    for event_name, new_groups in desired_hooks.items():
        cur = list(base.get(event_name) or [])
        cur.extend(new_groups)
        base[event_name] = cur
    return base


def _render_template_text(rel_path: str, python_exe: str, memory_root: Path) -> str:
    muninn_bin = (REPO_ROOT / "packages" / "muninn" / "bin").as_posix()
    py_posix = Path(python_exe).as_posix()
    mem_posix = memory_root.as_posix()
    src = REPO_ROOT / "adapters" / "harnesses" / rel_path
    return (
        src.read_text(encoding="utf-8")
        .replace("<PYTHON>", py_posix)
        .replace("<MUNINN_BIN>", muninn_bin)
        .replace("<MEMORY_ROOT>", mem_posix)
    )


def _strip_codex_muninn_toml(text: str) -> tuple[str, bool]:
    orig = text
    # 1. Strip marker-delimited block
    marker_re = re.compile(
        rf"(?ms)^\s*{re.escape(TOML_START_MARKER)}.*?^{re.escape(TOML_END_MARKER)}\s*\n?"
    )
    out = marker_re.sub("", text)
    # 2. Strip any unmarked [mcp_servers.muninn] and [mcp_servers.muninn.env] tables
    table_re = re.compile(
        r"(?ms)^\[mcp_servers\.muninn(?:\.env)?\]\s*\n(?:(?!\s*\[).*\n?)*"
    )
    out = table_re.sub("", out)
    out = re.sub(r"\n{3,}", "\n\n", out).rstrip()
    if out:
        out += "\n"
    return out, (out != orig)


def write_install_manifest(hq_dir: Path, memory_root: Path, dry_run: bool) -> None:
    manifest = {
        "repo_root": str(REPO_ROOT),
        "memory_root": str(memory_root),
        "muninn_bin": str(REPO_ROOT / "packages" / "muninn" / "bin"),
        "huginn_root": str(REPO_ROOT / "packages" / "huginn"),
    }
    _write_or_log(hq_dir / "install.json", json.dumps(manifest, ensure_ascii=False, indent=2) + "\n", dry_run)


def install_cm_shims(bin_dir: Path, python_exe: str, memory_root: Path, dry_run: bool) -> None:
    cm_cli = REPO_ROOT / "packages" / "huginn" / "scripts" / "cm_cli.py"
    muninn_bin = REPO_ROOT / "packages" / "muninn" / "bin"
    huginn_root = REPO_ROOT / "packages" / "huginn"

    if IS_WINDOWS:
        cmd_body = (
            "@echo off\r\n"
            "setlocal\r\n"
            f'if not defined MUNINN_MEMORY_ROOT set "MUNINN_MEMORY_ROOT={memory_root}"\r\n'
            f'if not defined MUNINN_BIN set "MUNINN_BIN={muninn_bin}"\r\n'
            f'if not defined HUGINN_ROOT set "HUGINN_ROOT={huginn_root}"\r\n'
            f'"{python_exe}" -X utf8 "{cm_cli}" %*\r\n'
            "exit /b %ERRORLEVEL%\r\n"
        )
        ps1_body = (
            f'if (-not $env:MUNINN_MEMORY_ROOT) {{ $env:MUNINN_MEMORY_ROOT = "{memory_root}" }}\n'
            f'if (-not $env:MUNINN_BIN) {{ $env:MUNINN_BIN = "{muninn_bin}" }}\n'
            f'if (-not $env:HUGINN_ROOT) {{ $env:HUGINN_ROOT = "{huginn_root}" }}\n'
            f'& "{python_exe}" -X utf8 "{cm_cli}" @args\n'
            "exit $LASTEXITCODE\n"
        )
        _write_or_log(bin_dir / "cm.cmd", cmd_body, dry_run)
        _write_or_log(bin_dir / "cm.ps1", ps1_body, dry_run)
    else:
        sh_body = (
            "#!/usr/bin/env sh\n"
            f'export MUNINN_MEMORY_ROOT="${{MUNINN_MEMORY_ROOT:-{memory_root}}}"\n'
            f'export MUNINN_BIN="${{MUNINN_BIN:-{muninn_bin}}}"\n'
            f'export HUGINN_ROOT="${{HUGINN_ROOT:-{huginn_root}}}"\n'
            f'exec "{python_exe}" -X utf8 "{cm_cli}" "$@"\n'
        )
        _write_or_log(bin_dir / "cm", sh_body, dry_run, executable=True)


def _link_skill_pair(skills_dir: Path, dry_run: bool, quiet_header: bool = False) -> None:
    if not quiet_header:
        print(f"\n[2/5] Linking Huginn & Muninn skills into {skills_dir}...")
    pairs = [
        ("huginn", REPO_ROOT / "packages" / "huginn"),
        ("muninn-curator", REPO_ROOT / "packages" / "muninn" / "skill"),
    ]
    for name, target in pairs:
        dst = skills_dir / name
        if dst.exists() or dst.is_symlink():
            print(f"  [skip] skill already present: {dst}")
            continue
        if dry_run:
            kind = "junction" if IS_WINDOWS else "symlink"
            print(f"  [dry-run] {kind} {dst} -> {target}")
            continue
        skills_dir.mkdir(parents=True, exist_ok=True)
        if IS_WINDOWS:
            res = subprocess.run(
                ["cmd", "/c", "mklink", "/J", str(dst), str(target)],
                capture_output=True,
                text=True,
            )
            if res.returncode == 0:
                print(f"  [ok] linked NTFS junction {dst} -> {target}")
            else:
                shutil.copytree(target, dst)
                print(f"  [ok] copied skill {dst} (junction fallback)")
        else:
            os.symlink(str(target), str(dst), target_is_directory=True)
            print(f"  [ok] symlinked {dst} -> {target}")


def link_skills(skills_dir: Path, dry_run: bool) -> None:
    _link_skill_pair(skills_dir, dry_run, quiet_header=False)


def _safe_remove_skill_link(dst: Path, repo_target: Path, dry_run: bool) -> None:
    if not dst.exists() and not dst.is_symlink():
        return
    if dry_run:
        print(f"  [dry-run] unlink skill {dst}")
        return
    if dst.is_symlink():
        dst.unlink()
        print(f"  [ok] removed symlink {dst}")
        return
    if IS_WINDOWS:
        try:
            # os.rmdir removes NTFS directory junctions WITHOUT touching target contents
            os.rmdir(dst)
            print(f"  [ok] removed NTFS junction {dst}")
            return
        except OSError:
            pass
    # Physical copy fallback: only rmtree if realpath is strictly distinct from repo_target
    try:
        if os.path.realpath(dst) != os.path.realpath(repo_target):
            shutil.rmtree(dst)
            print(f"  [ok] removed copied skill directory {dst}")
    except OSError as exc:
        print(f"  [warn] could not remove {dst}: {exc}")


def init_memory_vault(memory_root: Path, python_exe: str, dry_run: bool) -> None:
    starter = REPO_ROOT / "templates" / "memory-starter"
    print(f"\n[3/5] Initializing memory vault at {memory_root} (non-destructive)...")
    for src in sorted(starter.rglob("*")):
        if not src.is_file():
            continue
        rel = src.relative_to(starter)
        target_name = rel.name.replace(".example.json", ".json")
        dst = memory_root / rel.parent / target_name
        if dst.exists():
            print(f"  [skip] exists: {dst}")
            continue
        if dry_run:
            print(f"  [dry-run] copy {src.relative_to(REPO_ROOT)} -> {dst}")
            continue
        dst.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(src, dst)
        print(f"  [ok] created {dst}")

    curator_dst = memory_root / "curator.md"
    if not curator_dst.exists():
        curator_src = REPO_ROOT / "packages" / "muninn" / "curator.md"
        if dry_run:
            print(f"  [dry-run] copy curator.md -> {curator_dst}")
        else:
            curator_dst.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(curator_src, curator_dst)
            print(f"  [ok] created {curator_dst}")

    if not dry_run:
        if not (memory_root / ".git").exists() and shutil.which("git"):
            subprocess.run(["git", "-C", str(memory_root), "init", "-b", "main"], capture_output=True)
            print(f"  [ok] initialized local git repo in {memory_root}")

        sync_py = REPO_ROOT / "packages" / "muninn" / "bin" / "muninn_sync.py"
        env = os.environ.copy()
        env["MUNINN_MEMORY_ROOT"] = str(memory_root)
        env["PYTHONUTF8"] = "1"
        res = subprocess.run([python_exe, "-X", "utf8", str(sync_py), "--quiet", "--skip-git"], env=env, capture_output=True)
        if res.returncode == 0:
            print(f"  [ok] built initial SQLite FTS5 v5 index at {memory_root / '.config' / 'index.sqlite'}")


def render_harness_snippets(memory_root: Path, python_exe: str, out_dir: Path, dry_run: bool) -> None:
    print(f"\n[4/5] Rendering harness config snippets into {out_dir}...")
    src_root = REPO_ROOT / "adapters" / "harnesses"
    for src in sorted(src_root.rglob("*")):
        if not src.is_file():
            continue
        rel = src.relative_to(src_root)
        content = _render_template_text(rel.as_posix(), python_exe, memory_root)
        dst = out_dir / rel.parent / rel.name.replace(".example", "")
        _write_or_log(dst, content, dry_run)


def _select_harnesses(home: Path, only_arg: str) -> list[str]:
    if only_arg.strip():
        chosen: list[str] = []
        for raw in only_arg.split(","):
            t = raw.strip().lower()
            if not t:
                continue
            if t == "claude-code":
                t = "claude"
            if t not in VALID_HARNESSES:
                raise ValueError(f"Unknown harness '{raw}' in --only (expected: antigravity,claude,codex)")
            if t not in chosen:
                chosen.append(t)
        return chosen

    detected: list[str] = []
    if (home / ".gemini").exists() or shutil.which("agy"):
        detected.append("antigravity")
    if (home / ".claude").exists() or (home / ".claude.json").exists() or shutil.which("claude"):
        detected.append("claude")
    if (home / ".codex").exists() or shutil.which("codex"):
        detected.append("codex")
    return detected if detected else list(VALID_HARNESSES)


def apply_harness_configs(
    home: Path,
    memory_root: Path,
    python_exe: str,
    targets: list[str],
    no_hooks: bool,
    no_link_skills: bool,
    dry_run: bool,
) -> None:
    print(f"\n[Apply] Merging non-destructive harness configs for: {', '.join(targets)}...")
    mcp_tpl = json.loads(_render_template_text("antigravity/mcp_config.example.json", python_exe, memory_root))
    muninn_mcp_entry = mcp_tpl["mcpServers"]["muninn"]

    if "antigravity" in targets:
        agy_cfg = home / ".gemini" / "config"
        mcp_path = agy_cfg / "mcp_config.json"
        _backup_once(mcp_path, dry_run)
        mcp_doc = _load_json_dict(mcp_path)
        servers = dict(mcp_doc.get("mcpServers") or {})
        servers["muninn"] = muninn_mcp_entry
        mcp_doc["mcpServers"] = servers
        _write_or_log(mcp_path, json.dumps(mcp_doc, ensure_ascii=False, indent=2) + "\n", dry_run)

        if not no_hooks:
            hooks_path = agy_cfg / "hooks.json"
            _backup_once(hooks_path, dry_run)
            hooks_doc = _load_json_dict(hooks_path)
            desired_agy = json.loads(_render_template_text("antigravity/hooks.example.json", python_exe, memory_root))["hooks"]
            hooks_doc["hooks"] = _merge_hooks_map(hooks_doc.get("hooks"), desired_agy)
            _write_or_log(hooks_path, json.dumps(hooks_doc, ensure_ascii=False, indent=2) + "\n", dry_run)

        if not no_link_skills:
            _link_skill_pair(agy_cfg / "skills", dry_run, quiet_header=True)

    if "claude" in targets:
        claude_dir = home / ".claude"
        settings_path = claude_dir / "settings.json"
        _backup_once(settings_path, dry_run)
        settings_doc = _load_json_dict(settings_path)
        claude_tpl = json.loads(_render_template_text("claude-code/settings.example.json", python_exe, memory_root))
        c_servers = dict(settings_doc.get("mcpServers") or {})
        c_servers["muninn"] = muninn_mcp_entry
        settings_doc["mcpServers"] = c_servers
        if not no_hooks:
            settings_doc["hooks"] = _merge_hooks_map(settings_doc.get("hooks"), claude_tpl["hooks"])
        _write_or_log(settings_path, json.dumps(settings_doc, ensure_ascii=False, indent=2) + "\n", dry_run)

        claude_json = home / ".claude.json"
        if claude_json.exists():
            _backup_once(claude_json, dry_run)
            cj_doc = _load_json_dict(claude_json)
            cj_servers = dict(cj_doc.get("mcpServers") or {})
            cj_servers["muninn"] = muninn_mcp_entry
            cj_doc["mcpServers"] = cj_servers
            _write_or_log(claude_json, json.dumps(cj_doc, ensure_ascii=False, indent=2) + "\n", dry_run)

        if not no_link_skills:
            _link_skill_pair(claude_dir / "skills", dry_run, quiet_header=True)

    if "codex" in targets:
        codex_dir = home / ".codex"
        toml_path = codex_dir / "config.toml"
        _backup_once(toml_path, dry_run)
        existing_toml = toml_path.read_text(encoding="utf-8") if toml_path.exists() else ""
        cleaned_toml, _ = _strip_codex_muninn_toml(existing_toml)
        snippet_lines = [
            line
            for line in _render_template_text("codex/config.example.toml", python_exe, memory_root).splitlines()
            if not line.strip().startswith("# Example ")
        ]
        block = f"{TOML_START_MARKER}\n" + "\n".join(snippet_lines).strip() + f"\n{TOML_END_MARKER}\n"
        merged_toml = (cleaned_toml.rstrip() + "\n\n" + block) if cleaned_toml.strip() else block
        _write_or_log(toml_path, merged_toml, dry_run)

        if not no_link_skills:
            _link_skill_pair(codex_dir / "skills", dry_run, quiet_header=True)


def run_uninstall(
    home: Path,
    hq_dir: Path,
    memory_root: Path,
    bin_dir: Path,
    skills_dir: Path,
    only_arg: str,
    dry_run: bool,
) -> int:
    print(f"Huginn & Muninn Uninstaller ({sys.platform})")
    targets = _select_harnesses(home, only_arg) if only_arg.strip() else list(VALID_HARNESSES)

    # 1. Strip Muninn MCP & Hooks from harness config files
    json_targets: list[tuple[Path, bool, bool]] = []
    if "antigravity" in targets:
        json_targets.append((home / ".gemini" / "config" / "mcp_config.json", True, False))
        json_targets.append((home / ".gemini" / "config" / "hooks.json", False, True))
    if "claude" in targets:
        json_targets.append((home / ".claude" / "settings.json", True, True))
        json_targets.append((home / ".claude.json", True, False))

    for jpath, strip_mcp, strip_hooks in json_targets:
        if not jpath.exists():
            continue
        doc = _load_json_dict(jpath)
        changed = False
        if strip_mcp and isinstance(doc.get("mcpServers"), dict) and "muninn" in doc["mcpServers"]:
            del doc["mcpServers"]["muninn"]
            if not doc["mcpServers"]:
                del doc["mcpServers"]
            changed = True
        if strip_hooks and isinstance(doc.get("hooks"), dict):
            cleaned_hooks, removed_count = _strip_muninn_hooks_from_map(doc["hooks"])
            if removed_count > 0:
                if cleaned_hooks:
                    doc["hooks"] = cleaned_hooks
                else:
                    del doc["hooks"]
                changed = True
        if changed:
            _write_or_log(jpath, json.dumps(doc, ensure_ascii=False, indent=2) + "\n", dry_run)

    if "codex" in targets:
        toml_path = home / ".codex" / "config.toml"
        if toml_path.exists():
            cleaned_toml, changed = _strip_codex_muninn_toml(toml_path.read_text(encoding="utf-8"))
            if changed:
                _write_or_log(toml_path, cleaned_toml, dry_run)

    # 2. Remove skill symlinks / junctions
    skill_roots = [
        skills_dir,
        home / ".gemini" / "config" / "skills",
        home / ".claude" / "skills",
        home / ".codex" / "skills",
    ]
    seen_roots: set[str] = set()
    for sroot in skill_roots:
        key = str(sroot)
        if key in seen_roots:
            continue
        seen_roots.add(key)
        _safe_remove_skill_link(sroot / "huginn", REPO_ROOT / "packages" / "huginn", dry_run)
        _safe_remove_skill_link(sroot / "muninn-curator", REPO_ROOT / "packages" / "muninn" / "skill", dry_run)

    # 3. Remove `cm` shims (only if created by Huginn)
    for shim_name in ("cm", "cm.cmd", "cm.ps1"):
        shim = bin_dir / shim_name
        if not shim.exists():
            continue
        try:
            txt = shim.read_text(encoding="utf-8", errors="ignore")
        except OSError:
            continue
        if "cm_cli.py" in txt:
            if dry_run:
                print(f"  [dry-run] remove shim {shim}")
            else:
                shim.unlink()
                print(f"  [ok] removed shim {shim}")

    # 4. Remove install.json manifest (never touch user's memory vault!)
    manifest_p = hq_dir / "install.json"
    if manifest_p.exists():
        if dry_run:
            print(f"  [dry-run] remove {manifest_p}")
        else:
            manifest_p.unlink()
            print(f"  [ok] removed {manifest_p}")

    print(f"  [keep] preserved memory vault at {memory_root} (delete manually if no longer wanted)")
    return 0


def enable_repo_hooks(dry_run: bool) -> None:
    print("\n[5/5] Configuring repository pre-commit privacy gate (.githooks)...")
    if dry_run:
        print(f"  [dry-run] git -C {REPO_ROOT} config core.hooksPath .githooks")
        return
    if (REPO_ROOT / ".git").exists() and shutil.which("git"):
        subprocess.run(["git", "-C", str(REPO_ROOT), "config", "core.hooksPath", ".githooks"], check=False)
        print("  [ok] core.hooksPath -> .githooks")


def run_doctor(memory_root: Path, bin_dir: Path) -> int:
    import sqlite3

    checks: list[tuple[str, bool, str]] = []
    py_ok = sys.version_info >= (3, 10)
    checks.append(("python_version", py_ok, sys.version.split()[0]))

    fts_ok = False
    try:
        con = sqlite3.connect(":memory:")
        con.execute("CREATE VIRTUAL TABLE _fts_probe USING fts5(body)")
        con.close()
        fts_ok = True
    except Exception as exc:
        checks.append(("sqlite_fts5", False, str(exc)))
    if fts_ok:
        checks.append(("sqlite_fts5", True, f"SQLite {sqlite3.sqlite_version} FTS5 enabled"))

    git_path = shutil.which("git")
    checks.append(("git_cli", bool(git_path), git_path or "missing"))

    cm_shim = (bin_dir / "cm.cmd") if IS_WINDOWS else (bin_dir / "cm")
    cm_on_path = shutil.which("cm")
    checks.append(("cm_shim", cm_shim.exists() or bool(cm_on_path), str(cm_on_path or cm_shim)))

    checks.append(("memory_vault", (memory_root / ".config").is_dir(), str(memory_root)))
    checks.append(("fts5_index", (memory_root / ".config" / "index.sqlite").exists(), "index.sqlite"))

    all_ok = all(ok for _, ok, _ in checks[:3])
    print(json.dumps({"ok": all_ok, "checks": [{"name": n, "ok": o, "detail": d} for n, o, d in checks]}, indent=2))
    return 0 if all_ok else 1


def main(argv: list[str] | None = None) -> int:
    home = _home_dir()
    ap = argparse.ArgumentParser(description="Install or uninstall Huginn & Muninn locally (macOS / Windows / Linux)")
    ap.add_argument(
        "--memory-root",
        default=str(_hq_root(home) / "memory"),
        help="Target directory for your private local Muninn memory vault",
    )
    ap.add_argument(
        "--bin-dir",
        default=str(home / ".local" / "bin"),
        help="Directory on PATH where the `cm` CLI shim will be installed",
    )
    ap.add_argument(
        "--skills-dir",
        default=str(home / ".agents" / "skills"),
        help="Agent skills directory where huginn & muninn-curator will be linked",
    )
    ap.add_argument(
        "--apply",
        action="store_true",
        help="Non-destructively merge Muninn MCP & Hooks into Antigravity/Claude/Codex (writes .muninn.bak backups)",
    )
    ap.add_argument(
        "--only",
        default="",
        help="Comma-separated harness subset for --apply / --uninstall: antigravity,claude,codex",
    )
    ap.add_argument("--no-hooks", action="store_true", help="With --apply, wire MCP & skills only (skip lifecycle hooks)")
    ap.add_argument("--no-link-skills", action="store_true", help="Skip linking skills into skills directories")
    ap.add_argument(
        "--uninstall",
        action="store_true",
        help="Cleanly remove Muninn/Huginn hooks, MCP entries, skill links, and cm shim (preserves memory vault)",
    )
    ap.add_argument("--doctor", action="store_true", help="Check Python, SQLite FTS5, git, cm shim, and vault health")
    ap.add_argument("--dry-run", action="store_true", help="Preview all actions without modifying disk")
    args = ap.parse_args(argv)

    python_exe = _resolve_python()
    hq_dir = _hq_root(home).resolve()
    memory_root = Path(os.path.expanduser(args.memory_root)).resolve()
    bin_dir = Path(os.path.expanduser(args.bin_dir)).resolve()
    skills_dir = Path(os.path.expanduser(args.skills_dir)).resolve()

    if args.doctor:
        return run_doctor(memory_root, bin_dir)

    if args.uninstall:
        return run_uninstall(home, hq_dir, memory_root, bin_dir, skills_dir, args.only, args.dry_run)

    try:
        targets = _select_harnesses(home, args.only) if args.apply else []
    except ValueError as exc:
        print(f"Error: {exc}", file=sys.stderr)
        return 2

    print(f"Huginn & Muninn Installer ({sys.platform})")
    print(f"  Repo root   : {REPO_ROOT}")
    print(f"  Python      : {python_exe}")
    print(f"  Home config : {hq_dir}")
    print(f"  Memory root : {memory_root}")
    print(f"  CLI bin dir : {bin_dir}")

    print("\n[1/5] Writing install manifest & `cm` CLI shim...")
    write_install_manifest(hq_dir, memory_root, args.dry_run)
    install_cm_shims(bin_dir, python_exe, memory_root, args.dry_run)
    if not args.no_link_skills:
        link_skills(skills_dir, args.dry_run)
    init_memory_vault(memory_root, python_exe, args.dry_run)
    render_harness_snippets(memory_root, python_exe, memory_root / ".config" / "rendered-harnesses", args.dry_run)
    enable_repo_hooks(args.dry_run)

    if args.apply:
        apply_harness_configs(
            home=home,
            memory_root=memory_root,
            python_exe=python_exe,
            targets=targets,
            no_hooks=args.no_hooks,
            no_link_skills=args.no_link_skills,
            dry_run=args.dry_run,
        )

    print("\nDone! Next steps:")
    print(f"  1. Ensure {bin_dir} is on your PATH, then run: cm selftest")
    print(f"  2. Edit {memory_root / '.config' / 'projects.json'} and policy.json for your local repos.")
    if not args.apply:
        print("  3. Run `python3 -X utf8 scripts/install.py --apply` to auto-wire Antigravity / Claude Code / Codex")
        print(f"     (or merge {memory_root / '.config' / 'rendered-harnesses'} manually).")
    else:
        print("  3. Restart your AI harness session; roll back anytime with `python3 -X utf8 scripts/install.py --uninstall`.")
    print("  4. (Optional) If you use Orca Desktop: orca plugin install adapters/orca-plugin")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
