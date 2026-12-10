#!/usr/bin/env python3
"""
Modular, Agent-First Installer & Uninstaller for Huginn & Muninn (macOS, Windows, Linux).

Supports installing Huginn (`cm`), Muninn (`muninn` + FTS5 MCP + Hooks), or Both together:
  python3 -X utf8 scripts/install.py --component both   --apply --verify --json
  python3 -X utf8 scripts/install.py --component huginn --apply --verify --json
  python3 -X utf8 scripts/install.py --component muninn --apply --verify --json

Reversible anytime (preserves user memory vault & unrelated MCP servers/hooks):
  python3 -X utf8 scripts/install.py --uninstall [--component both|huginn|muninn]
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
VALID_COMPONENTS = ("both", "huginn", "muninn")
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


def _normalize_component(raw: str) -> str:
    c = (raw or "both").strip().lower()
    if c == "all":
        return "both"
    if c not in VALID_COMPONENTS:
        raise ValueError(f"Unknown --component '{raw}' (expected: both, huginn, muninn)")
    return c


class InstallLog:
    def __init__(self, quiet: bool = False) -> None:
        self.quiet = quiet
        self.shims: list[str] = []
        self.skills_linked: list[str] = []
        self.configs_updated: list[str] = []
        self.backups_created: list[str] = []
        self.removed: list[str] = []

    def info(self, msg: str) -> None:
        if not self.quiet:
            print(msg)


def _write_file(
    path: Path,
    content: str,
    dry_run: bool,
    log: InstallLog,
    executable: bool = False,
    category: str = "config",
) -> None:
    if category == "shim":
        log.shims.append(str(path))
    elif category == "config":
        log.configs_updated.append(str(path))
    if dry_run:
        log.info(f"  [dry-run] write {path}")
        return
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(content, encoding="utf-8", newline="\n")
    if executable and not IS_WINDOWS:
        mode = path.stat().st_mode
        path.chmod(mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
    log.info(f"  [ok] wrote {path}")


def _backup_once(path: Path, dry_run: bool, log: InstallLog) -> Path | None:
    if not path.exists():
        return None
    bak = Path(str(path) + ".muninn.bak")
    if bak.exists():
        return bak
    log.backups_created.append(str(bak))
    if dry_run:
        log.info(f"  [dry-run] backup {path} -> {bak}")
        return bak
    shutil.copy2(path, bak)
    log.info(f"  [ok] backed up {path} -> {bak}")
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
    args = item.get("args")
    if isinstance(args, list):
        cmd += " " + " ".join(str(x) for x in args)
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
    marker_re = re.compile(rf"(?ms)^\s*{re.escape(TOML_START_MARKER)}.*?^{re.escape(TOML_END_MARKER)}\s*\n?")
    out = marker_re.sub("", text)
    table_re = re.compile(r"(?ms)^\[mcp_servers\.muninn(?:\.env)?\]\s*\n(?:(?!\s*\[).*\n?)*")
    out = table_re.sub("", out)
    out = re.sub(r"\n{3,}", "\n\n", out).rstrip()
    if out:
        out += "\n"
    return out, (out != orig)


def _is_dir_on_path(bin_dir: Path) -> bool:
    norm_target = os.path.normcase(os.path.realpath(str(bin_dir))).rstrip("\\/")
    for entry in os.environ.get("PATH", "").split(os.pathsep):
        if not entry.strip():
            continue
        try:
            if os.path.normcase(os.path.realpath(entry.strip())).rstrip("\\/") == norm_target:
                return True
        except OSError:
            continue
    return False


def write_install_manifest(
    hq_dir: Path,
    memory_root: Path,
    want_huginn: bool,
    want_muninn: bool,
    dry_run: bool,
    log: InstallLog,
) -> dict[str, Any]:
    mp = hq_dir / "install.json"
    prev = _load_json_dict(mp) if mp.exists() else {}
    h_en = True if want_huginn else bool(prev.get("huginn_enabled", False))
    m_en = True if want_muninn else bool(prev.get("muninn_enabled", False))
    manifest = {
        "repo_root": str(REPO_ROOT),
        "memory_root": str(memory_root) if m_en else str(prev.get("memory_root") or ""),
        "muninn_bin": str(REPO_ROOT / "packages" / "muninn" / "bin") if m_en else "",
        "huginn_root": str(REPO_ROOT / "packages" / "huginn") if h_en else "",
        "huginn_enabled": h_en,
        "muninn_enabled": m_en,
    }
    _write_file(mp, json.dumps(manifest, ensure_ascii=False, indent=2) + "\n", dry_run, log, category="manifest")
    return manifest


def _install_one_cli_shim(
    bin_dir: Path,
    cli_name: str,
    script_path: Path,
    python_exe: str,
    memory_root: Path,
    standalone_huginn: bool,
    dry_run: bool,
    log: InstallLog,
) -> None:
    muninn_bin = REPO_ROOT / "packages" / "muninn" / "bin"
    huginn_root = REPO_ROOT / "packages" / "huginn"

    if IS_WINDOWS:
        env_lines_cmd = [f'if not defined HUGINN_ROOT set "HUGINN_ROOT={huginn_root}"\r\n']
        env_lines_ps1 = [f'if (-not $env:HUGINN_ROOT) {{ $env:HUGINN_ROOT = "{huginn_root}" }}\n']
        if standalone_huginn:
            env_lines_cmd.append('if not defined HUGINN_STANDALONE set "HUGINN_STANDALONE=1"\r\n')
            env_lines_ps1.append('if (-not $env:HUGINN_STANDALONE) { $env:HUGINN_STANDALONE = "1" }\n')
        else:
            env_lines_cmd.append(f'if not defined MUNINN_MEMORY_ROOT set "MUNINN_MEMORY_ROOT={memory_root}"\r\n')
            env_lines_cmd.append(f'if not defined MUNINN_BIN set "MUNINN_BIN={muninn_bin}"\r\n')
            env_lines_ps1.append(f'if (-not $env:MUNINN_MEMORY_ROOT) {{ $env:MUNINN_MEMORY_ROOT = "{memory_root}" }}\n')
            env_lines_ps1.append(f'if (-not $env:MUNINN_BIN) {{ $env:MUNINN_BIN = "{muninn_bin}" }}\n')

        cmd_body = (
            "@echo off\r\nsetlocal\r\n"
            + "".join(env_lines_cmd)
            + f'"{python_exe}" -X utf8 "{script_path}" %*\r\nexit /b %ERRORLEVEL%\r\n'
        )
        ps1_body = (
            "".join(env_lines_ps1)
            + f'& "{python_exe}" -X utf8 "{script_path}" @args\nexit $LASTEXITCODE\n'
        )
        _write_file(bin_dir / f"{cli_name}.cmd", cmd_body, dry_run, log, category="shim")
        _write_file(bin_dir / f"{cli_name}.ps1", ps1_body, dry_run, log, category="shim")
    else:
        env_sh = [f'export HUGINN_ROOT="${{HUGINN_ROOT:-{huginn_root}}}"\n']
        if standalone_huginn:
            env_sh.append('export HUGINN_STANDALONE="${HUGINN_STANDALONE:-1}"\n')
        else:
            env_sh.append(f'export MUNINN_MEMORY_ROOT="${{MUNINN_MEMORY_ROOT:-{memory_root}}}"\n')
            env_sh.append(f'export MUNINN_BIN="${{MUNINN_BIN:-{muninn_bin}}}"\n')
        sh_body = "#!/usr/bin/env sh\n" + "".join(env_sh) + f'exec "{python_exe}" -X utf8 "{script_path}" "$@"\n'
        _write_file(bin_dir / cli_name, sh_body, dry_run, log, executable=True, category="shim")


def install_shims(
    bin_dir: Path,
    python_exe: str,
    memory_root: Path,
    want_huginn: bool,
    want_muninn: bool,
    muninn_active: bool,
    dry_run: bool,
    log: InstallLog,
) -> None:
    if want_huginn:
        _install_one_cli_shim(
            bin_dir=bin_dir,
            cli_name="cm",
            script_path=REPO_ROOT / "packages" / "huginn" / "scripts" / "cm_cli.py",
            python_exe=python_exe,
            memory_root=memory_root,
            standalone_huginn=not muninn_active,
            dry_run=dry_run,
            log=log,
        )
    if want_muninn:
        _install_one_cli_shim(
            bin_dir=bin_dir,
            cli_name="muninn",
            script_path=REPO_ROOT / "packages" / "muninn" / "bin" / "muninn_cli.py",
            python_exe=python_exe,
            memory_root=memory_root,
            standalone_huginn=False,
            dry_run=dry_run,
            log=log,
        )


def _link_skills_for_components(
    skills_dir: Path,
    want_huginn: bool,
    want_muninn: bool,
    dry_run: bool,
    log: InstallLog,
    header: str = "",
) -> None:
    if header:
        log.info(header)
    pairs: list[tuple[str, Path]] = []
    if want_huginn:
        pairs.append(("huginn", REPO_ROOT / "packages" / "huginn"))
    if want_muninn:
        pairs.append(("muninn-curator", REPO_ROOT / "packages" / "muninn" / "skill"))

    for name, target in pairs:
        dst = skills_dir / name
        if dst.exists() or dst.is_symlink():
            log.skills_linked.append(str(dst))
            log.info(f"  [skip] skill already present: {dst}")
            continue
        log.skills_linked.append(str(dst))
        if dry_run:
            kind = "junction" if IS_WINDOWS else "symlink"
            log.info(f"  [dry-run] {kind} {dst} -> {target}")
            continue
        skills_dir.mkdir(parents=True, exist_ok=True)
        if IS_WINDOWS:
            res = subprocess.run(["cmd", "/c", "mklink", "/J", str(dst), str(target)], capture_output=True, text=True)
            if res.returncode == 0:
                log.info(f"  [ok] linked NTFS junction {dst} -> {target}")
            else:
                shutil.copytree(target, dst)
                log.info(f"  [ok] copied skill {dst} (junction fallback)")
        else:
            os.symlink(str(target), str(dst), target_is_directory=True)
            log.info(f"  [ok] symlinked {dst} -> {target}")


def _safe_remove_skill_link(dst: Path, repo_target: Path, dry_run: bool, log: InstallLog) -> None:
    if not dst.exists() and not dst.is_symlink():
        return
    log.removed.append(str(dst))
    if dry_run:
        log.info(f"  [dry-run] unlink skill {dst}")
        return
    if dst.is_symlink():
        dst.unlink()
        log.info(f"  [ok] removed symlink {dst}")
        return
    if IS_WINDOWS:
        try:
            os.rmdir(dst)
            log.info(f"  [ok] removed NTFS junction {dst}")
            return
        except OSError:
            pass
    try:
        if os.path.realpath(dst) != os.path.realpath(repo_target):
            shutil.rmtree(dst)
            log.info(f"  [ok] removed copied skill directory {dst}")
    except OSError as exc:
        log.info(f"  [warn] could not remove {dst}: {exc}")


def init_memory_vault(memory_root: Path, python_exe: str, dry_run: bool, log: InstallLog) -> None:
    starter = REPO_ROOT / "templates" / "memory-starter"
    log.info(f"\n[Vault] Initializing Muninn memory vault at {memory_root} (non-destructive)...")
    for src in sorted(starter.rglob("*")):
        if not src.is_file():
            continue
        rel = src.relative_to(starter)
        target_name = rel.name.replace(".example.json", ".json")
        dst = memory_root / rel.parent / target_name
        if dst.exists():
            log.info(f"  [skip] exists: {dst}")
            continue
        if dry_run:
            log.info(f"  [dry-run] copy {src.relative_to(REPO_ROOT)} -> {dst}")
            continue
        dst.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(src, dst)
        log.info(f"  [ok] created {dst}")

    curator_dst = memory_root / "curator.md"
    if not curator_dst.exists():
        curator_src = REPO_ROOT / "packages" / "muninn" / "curator.md"
        if dry_run:
            log.info(f"  [dry-run] copy curator.md -> {curator_dst}")
        else:
            curator_dst.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(curator_src, curator_dst)
            log.info(f"  [ok] created {curator_dst}")

    if not dry_run:
        if not (memory_root / ".git").exists() and shutil.which("git"):
            subprocess.run(["git", "-C", str(memory_root), "init", "-b", "main"], capture_output=True)
            log.info(f"  [ok] initialized local git repo in {memory_root}")

        sync_py = REPO_ROOT / "packages" / "muninn" / "bin" / "muninn_sync.py"
        env = os.environ.copy()
        env["MUNINN_MEMORY_ROOT"] = str(memory_root)
        env["PYTHONUTF8"] = "1"
        res = subprocess.run([python_exe, "-X", "utf8", str(sync_py), "--quiet", "--skip-git"], env=env, capture_output=True)
        if res.returncode == 0:
            log.info(f"  [ok] built initial SQLite FTS5 v5 index at {memory_root / '.config' / 'index.sqlite'}")


def render_harness_snippets(memory_root: Path, python_exe: str, out_dir: Path, dry_run: bool, log: InstallLog) -> None:
    log.info(f"\n[Snippets] Rendering harness config snippets into {out_dir}...")
    src_root = REPO_ROOT / "adapters" / "harnesses"
    for src in sorted(src_root.rglob("*")):
        if not src.is_file():
            continue
        rel = src.relative_to(src_root)
        content = _render_template_text(rel.as_posix(), python_exe, memory_root)
        dst = out_dir / rel.parent / rel.name.replace(".example", "")
        _write_file(dst, content, dry_run, log, category="snippet")


def _select_harnesses(home: Path, only_arg: str) -> list[str]:
    if only_arg.strip():
        chosen: list[str] = []
        for raw in only_arg.split(","):
            t = raw.strip().lower()
            if not t:
                continue
            if t == "claude-code":
                t = "claude"
            if t == "agy":
                t = "antigravity"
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
    want_huginn: bool,
    want_muninn: bool,
    no_hooks: bool,
    no_link_skills: bool,
    dry_run: bool,
    log: InstallLog,
) -> None:
    log.info(f"\n[Apply] Configuring harnesses ({', '.join(targets)}) for component(s)...")
    mcp_tpl = json.loads(_render_template_text("antigravity/mcp_config.example.json", python_exe, memory_root))
    muninn_mcp_entry = mcp_tpl["mcpServers"]["muninn"]

    if "antigravity" in targets:
        agy_cfg = home / ".gemini" / "config"
        if want_muninn:
            mcp_path = agy_cfg / "mcp_config.json"
            _backup_once(mcp_path, dry_run, log)
            mcp_doc = _load_json_dict(mcp_path)
            servers = dict(mcp_doc.get("mcpServers") or {})
            servers["muninn"] = muninn_mcp_entry
            mcp_doc["mcpServers"] = servers
            _write_file(mcp_path, json.dumps(mcp_doc, ensure_ascii=False, indent=2) + "\n", dry_run, log)

            if not no_hooks:
                hooks_path = agy_cfg / "hooks.json"
                _backup_once(hooks_path, dry_run, log)
                hooks_doc = _load_json_dict(hooks_path)
                # Clean any legacy nested `hooks` Muninn entries while preserving other named bundles
                if isinstance(hooks_doc.get("hooks"), dict):
                    cleaned_legacy, _ = _strip_muninn_hooks_from_map(hooks_doc["hooks"])
                    if cleaned_legacy:
                        hooks_doc["hooks"] = cleaned_legacy
                    else:
                        del hooks_doc["hooks"]
                desired_agy = json.loads(_render_template_text("antigravity/hooks.example.json", python_exe, memory_root))
                hooks_doc["muninn"] = desired_agy["muninn"]
                _write_file(hooks_path, json.dumps(hooks_doc, ensure_ascii=False, indent=2) + "\n", dry_run, log)

        if not no_link_skills:
            _link_skills_for_components(agy_cfg / "skills", want_huginn, want_muninn, dry_run, log)

    if "claude" in targets:
        claude_dir = home / ".claude"
        if want_muninn:
            settings_path = claude_dir / "settings.json"
            _backup_once(settings_path, dry_run, log)
            settings_doc = _load_json_dict(settings_path)
            claude_tpl = json.loads(_render_template_text("claude-code/settings.example.json", python_exe, memory_root))
            c_servers = dict(settings_doc.get("mcpServers") or {})
            c_servers["muninn"] = muninn_mcp_entry
            settings_doc["mcpServers"] = c_servers
            if not no_hooks:
                settings_doc["hooks"] = _merge_hooks_map(settings_doc.get("hooks"), claude_tpl["hooks"])
            _write_file(settings_path, json.dumps(settings_doc, ensure_ascii=False, indent=2) + "\n", dry_run, log)

            # Claude Code CLI global user MCP registry (~/.claude.json)
            claude_json = home / ".claude.json"
            _backup_once(claude_json, dry_run, log)
            cj_doc = _load_json_dict(claude_json)
            cj_servers = dict(cj_doc.get("mcpServers") or {})
            cj_servers["muninn"] = muninn_mcp_entry
            cj_doc["mcpServers"] = cj_servers
            _write_file(claude_json, json.dumps(cj_doc, ensure_ascii=False, indent=2) + "\n", dry_run, log)

        if not no_link_skills:
            _link_skills_for_components(claude_dir / "skills", want_huginn, want_muninn, dry_run, log)

    if "codex" in targets:
        codex_dir = home / ".codex"
        if want_muninn:
            toml_path = codex_dir / "config.toml"
            _backup_once(toml_path, dry_run, log)
            existing_toml = toml_path.read_text(encoding="utf-8") if toml_path.exists() else ""
            cleaned_toml, _ = _strip_codex_muninn_toml(existing_toml)
            snippet_lines = [
                line
                for line in _render_template_text("codex/config.example.toml", python_exe, memory_root).splitlines()
                if not line.strip().startswith("# Example ")
            ]
            block = f"{TOML_START_MARKER}\n" + "\n".join(snippet_lines).strip() + f"\n{TOML_END_MARKER}\n"
            merged_toml = (cleaned_toml.rstrip() + "\n\n" + block) if cleaned_toml.strip() else block
            _write_file(toml_path, merged_toml, dry_run, log)

            if not no_hooks:
                codex_hooks_path = codex_dir / "hooks.json"
                _backup_once(codex_hooks_path, dry_run, log)
                ch_doc = _load_json_dict(codex_hooks_path)
                codex_hooks_tpl = json.loads(_render_template_text("codex/hooks.example.json", python_exe, memory_root))
                ch_doc["hooks"] = _merge_hooks_map(ch_doc.get("hooks"), codex_hooks_tpl["hooks"])
                _write_file(codex_hooks_path, json.dumps(ch_doc, ensure_ascii=False, indent=2) + "\n", dry_run, log)

        if not no_link_skills:
            _link_skills_for_components(codex_dir / "skills", want_huginn, want_muninn, dry_run, log)


def run_live_verification(
    python_exe: str,
    bin_dir: Path,
    memory_root: Path,
    want_huginn: bool,
    want_muninn: bool,
) -> tuple[bool, list[dict[str, Any]]]:
    """End-to-end live verification of installed shims, FTS5 vault, STDIO MCP JSON-RPC, and 3-harness Hook contracts."""
    checks: list[dict[str, Any]] = []
    env = os.environ.copy()
    env["PYTHONUTF8"] = "1"
    if want_muninn:
        env["MUNINN_MEMORY_ROOT"] = str(memory_root)

    if want_huginn:
        cm_shim = (bin_dir / "cm.cmd") if IS_WINDOWS else (bin_dir / "cm")
        cmd = ["cmd.exe", "/d", "/c", str(cm_shim), "--help"] if IS_WINDOWS else [str(cm_shim), "--help"]
        r = subprocess.run(cmd, env=env, capture_output=True, text=True, timeout=15)
        ok = r.returncode == 0 and '"ok":true' in (r.stdout or "").replace(" ", "")
        checks.append({"name": "huginn_cm_shim", "ok": ok, "detail": (r.stdout or r.stderr).strip()[:140]})

    if want_muninn:
        m_shim = (bin_dir / "muninn.cmd") if IS_WINDOWS else (bin_dir / "muninn")
        cmd_m = ["cmd.exe", "/d", "/c", str(m_shim), "status", "--json"] if IS_WINDOWS else [str(m_shim), "status", "--json"]
        rm = subprocess.run(cmd_m, env=env, capture_output=True, text=True, timeout=15)
        m_ok = False
        try:
            m_ok = rm.returncode == 0 and bool(json.loads(rm.stdout).get("ok"))
        except Exception:
            m_ok = False
        checks.append({"name": "muninn_cli_status", "ok": m_ok, "detail": f"exit={rm.returncode}"})

        # STDIO MCP JSON-RPC 2.0 initialize + tools/list handshake
        mcp_py = REPO_ROOT / "packages" / "muninn" / "bin" / "muninn_mcp.py"
        rpc_in = (
            json.dumps({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}})
            + "\n"
            + json.dumps({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}})
            + "\n"
        )
        rmcp = subprocess.run(
            [python_exe, "-X", "utf8", str(mcp_py)],
            input=rpc_in,
            env=env,
            capture_output=True,
            text=True,
            timeout=15,
        )
        tool_count = 0
        for ln in (rmcp.stdout or "").splitlines():
            if '"tools"' in ln:
                try:
                    tool_count = len(json.loads(ln)["result"]["tools"])
                except Exception:
                    pass
        checks.append({"name": "muninn_mcp_jsonrpc", "ok": tool_count >= 7, "detail": f"{tool_count} tools exposed"})

        # Verify PreToolUse Hook JSON contract for Antigravity, Claude Code, and Codex
        guard_py = REPO_ROOT / "packages" / "muninn" / "bin" / "muninn_guard.py"
        for hname in ("antigravity", "claude", "codex"):
            sample_in = json.dumps(
                {
                    "toolCall": {"name": "read_file", "args": {"Path": str(REPO_ROOT / "README.md")}},
                    "tool_name": "Read",
                    "tool_input": {"file_path": str(REPO_ROOT / "README.md")},
                }
            )
            rg = subprocess.run(
                [python_exe, "-X", "utf8", str(guard_py), "--harness", hname],
                input=sample_in,
                env=env,
                capture_output=True,
                text=True,
                timeout=15,
            )
            g_ok = False
            try:
                parsed = json.loads((rg.stdout or "").strip())
                g_ok = rg.returncode == 0 and isinstance(parsed, dict)
            except Exception:
                g_ok = False
            checks.append({"name": f"hook_contract_{hname}", "ok": g_ok, "detail": (rg.stdout or "").strip()[:80]})

    return all(c["ok"] for c in checks), checks


def run_uninstall(
    home: Path,
    hq_dir: Path,
    memory_root: Path,
    bin_dir: Path,
    skills_dir: Path,
    component: str,
    only_arg: str,
    dry_run: bool,
    log: InstallLog,
) -> dict[str, Any]:
    rm_huginn = component in {"both", "huginn"}
    rm_muninn = component in {"both", "muninn"}
    log.info(f"Huginn & Muninn Uninstaller ({sys.platform}, component={component})")
    targets = _select_harnesses(home, only_arg) if only_arg.strip() else list(VALID_HARNESSES)

    # 1. Strip Muninn MCP & Hooks if uninstalling Muninn
    if rm_muninn:
        if "antigravity" in targets:
            agy_mcp = home / ".gemini" / "config" / "mcp_config.json"
            if agy_mcp.exists():
                doc = _load_json_dict(agy_mcp)
                if isinstance(doc.get("mcpServers"), dict) and "muninn" in doc["mcpServers"]:
                    del doc["mcpServers"]["muninn"]
                    if not doc["mcpServers"]:
                        del doc["mcpServers"]
                    _write_file(agy_mcp, json.dumps(doc, ensure_ascii=False, indent=2) + "\n", dry_run, log)

            agy_hooks = home / ".gemini" / "config" / "hooks.json"
            if agy_hooks.exists():
                hdoc = _load_json_dict(agy_hooks)
                changed = False
                if "muninn" in hdoc:
                    del hdoc["muninn"]
                    changed = True
                if isinstance(hdoc.get("hooks"), dict):
                    cl, cnt = _strip_muninn_hooks_from_map(hdoc["hooks"])
                    if cnt > 0:
                        if cl:
                            hdoc["hooks"] = cl
                        else:
                            del hdoc["hooks"]
                        changed = True
                if changed:
                    _write_file(agy_hooks, json.dumps(hdoc, ensure_ascii=False, indent=2) + "\n", dry_run, log)

        if "claude" in targets:
            for jpath, strip_hooks in ((home / ".claude" / "settings.json", True), (home / ".claude.json", False)):
                if not jpath.exists():
                    continue
                doc = _load_json_dict(jpath)
                changed = False
                if isinstance(doc.get("mcpServers"), dict) and "muninn" in doc["mcpServers"]:
                    del doc["mcpServers"]["muninn"]
                    if not doc["mcpServers"]:
                        del doc["mcpServers"]
                    changed = True
                if strip_hooks and isinstance(doc.get("hooks"), dict):
                    cl, cnt = _strip_muninn_hooks_from_map(doc["hooks"])
                    if cnt > 0:
                        if cl:
                            doc["hooks"] = cl
                        else:
                            del doc["hooks"]
                        changed = True
                if changed:
                    _write_file(jpath, json.dumps(doc, ensure_ascii=False, indent=2) + "\n", dry_run, log)

        if "codex" in targets:
            toml_path = home / ".codex" / "config.toml"
            if toml_path.exists():
                cleaned_toml, changed = _strip_codex_muninn_toml(toml_path.read_text(encoding="utf-8"))
                if changed:
                    _write_file(toml_path, cleaned_toml, dry_run, log)

            codex_hooks = home / ".codex" / "hooks.json"
            if codex_hooks.exists():
                cdoc = _load_json_dict(codex_hooks)
                if isinstance(cdoc.get("hooks"), dict):
                    cl, cnt = _strip_muninn_hooks_from_map(cdoc["hooks"])
                    if cnt > 0:
                        if cl:
                            cdoc["hooks"] = cl
                        else:
                            del cdoc["hooks"]
                        _write_file(codex_hooks, json.dumps(cdoc, ensure_ascii=False, indent=2) + "\n", dry_run, log)

    # 2. Remove skill links for selected component(s)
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
        if rm_huginn:
            _safe_remove_skill_link(sroot / "huginn", REPO_ROOT / "packages" / "huginn", dry_run, log)
        if rm_muninn:
            _safe_remove_skill_link(sroot / "muninn-curator", REPO_ROOT / "packages" / "muninn" / "skill", dry_run, log)

    # 3. Remove CLI shims
    shim_specs: list[tuple[str, str]] = []
    if rm_huginn:
        shim_specs.extend([("cm", "cm_cli.py"), ("cm.cmd", "cm_cli.py"), ("cm.ps1", "cm_cli.py")])
    if rm_muninn:
        shim_specs.extend([("muninn", "muninn_cli.py"), ("muninn.cmd", "muninn_cli.py"), ("muninn.ps1", "muninn_cli.py")])

    for shim_name, marker in shim_specs:
        shim = bin_dir / shim_name
        if not shim.exists():
            continue
        try:
            txt = shim.read_text(encoding="utf-8", errors="ignore")
        except OSError:
            continue
        if marker in txt:
            log.removed.append(str(shim))
            if dry_run:
                log.info(f"  [dry-run] remove shim {shim}")
            else:
                shim.unlink()
                log.info(f"  [ok] removed shim {shim}")

    # 4. Update or remove install.json manifest (never touch user's memory vault)
    manifest_p = hq_dir / "install.json"
    if manifest_p.exists():
        prev = _load_json_dict(manifest_p)
        rem_h = False if rm_huginn else bool(prev.get("huginn_enabled"))
        rem_m = False if rm_muninn else bool(prev.get("muninn_enabled"))
        if not rem_h and not rem_m:
            log.removed.append(str(manifest_p))
            if dry_run:
                log.info(f"  [dry-run] remove {manifest_p}")
            else:
                manifest_p.unlink()
                log.info(f"  [ok] removed {manifest_p}")
        else:
            prev["huginn_enabled"] = rem_h
            prev["muninn_enabled"] = rem_m
            _write_file(manifest_p, json.dumps(prev, ensure_ascii=False, indent=2) + "\n", dry_run, log, category="manifest")

    log.info(f"  [keep] preserved memory vault at {memory_root} (delete manually if no longer wanted)")
    return {
        "ok": True,
        "action": "uninstall",
        "dry_run": dry_run,
        "component": component,
        "harnesses": targets,
        "removed": log.removed,
        "configs_updated": log.configs_updated,
        "preserved_memory_root": str(memory_root),
    }


def enable_repo_hooks(dry_run: bool, log: InstallLog) -> None:
    log.info("\n[GitHooks] Configuring repository pre-commit privacy gate (.githooks)...")
    if dry_run:
        log.info(f"  [dry-run] git -C {REPO_ROOT} config core.hooksPath .githooks")
        return
    if (REPO_ROOT / ".git").exists() and shutil.which("git"):
        subprocess.run(["git", "-C", str(REPO_ROOT), "config", "core.hooksPath", ".githooks"], check=False)
        log.info("  [ok] core.hooksPath -> .githooks")


def run_doctor(memory_root: Path, bin_dir: Path, component: str = "both") -> int:
    import sqlite3

    want_huginn = component in {"both", "huginn"}
    want_muninn = component in {"both", "muninn"}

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

    if want_huginn:
        cm_shim = (bin_dir / "cm.cmd") if IS_WINDOWS else (bin_dir / "cm")
        cm_on_path = shutil.which("cm")
        checks.append(("cm_shim", cm_shim.exists() or bool(cm_on_path), str(cm_on_path or cm_shim)))

    if want_muninn:
        m_shim = (bin_dir / "muninn.cmd") if IS_WINDOWS else (bin_dir / "muninn")
        m_on_path = shutil.which("muninn")
        checks.append(("muninn_shim", m_shim.exists() or bool(m_on_path), str(m_on_path or m_shim)))
        checks.append(("memory_vault", (memory_root / ".config").is_dir(), str(memory_root)))
        checks.append(("fts5_index", (memory_root / ".config" / "index.sqlite").exists(), "index.sqlite"))

    all_ok = all(ok for _, ok, _ in checks[:3])
    print(json.dumps({"ok": all_ok, "component": component, "checks": [{"name": n, "ok": o, "detail": d} for n, o, d in checks]}, indent=2))
    return 0 if all_ok else 1


def main(argv: list[str] | None = None) -> int:
    home = _home_dir()
    ap = argparse.ArgumentParser(description="Modular installer & uninstaller for Huginn & Muninn (macOS / Windows / Linux)")
    ap.add_argument(
        "--component",
        default="both",
        help="Which raven(s) to install or uninstall: both (default), huginn (`cm` only), or muninn (memory + guard only)",
    )
    ap.add_argument(
        "--memory-root",
        default=str(_hq_root(home) / "memory"),
        help="Target directory for your private local Muninn memory vault",
    )
    ap.add_argument(
        "--bin-dir",
        default=str(home / ".local" / "bin"),
        help="Directory on PATH where `cm` and/or `muninn` CLI shims will be installed",
    )
    ap.add_argument(
        "--skills-dir",
        default=str(home / ".agents" / "skills"),
        help="Shared agent skills directory",
    )
    ap.add_argument(
        "--apply",
        action="store_true",
        help="Non-destructively wire Antigravity / Claude Code / Codex configs (creates .muninn.bak backups)",
    )
    ap.add_argument(
        "--only",
        default="",
        help="Comma-separated harness subset for --apply / --uninstall: antigravity,claude,codex",
    )
    ap.add_argument("--no-hooks", action="store_true", help="With Muninn --apply, wire MCP & skills only (skip lifecycle hooks)")
    ap.add_argument("--no-link-skills", action="store_true", help="Skip linking skills into skills directories")
    ap.add_argument(
        "--register-repo",
        default="",
        help="Optional local repository path to immediately register into Muninn projects.json",
    )
    ap.add_argument(
        "--verify",
        action="store_true",
        help="Run end-to-end live verification of installed shims, MCP JSON-RPC, and 3-harness Hook contracts",
    )
    ap.add_argument("--json", action="store_true", help="Emit deterministic machine-readable JSON output for AI agents")
    ap.add_argument(
        "--uninstall",
        action="store_true",
        help="Cleanly remove selected component(s) while preserving unrelated configs and memory vault",
    )
    ap.add_argument("--doctor", action="store_true", help="Check Python, SQLite FTS5, git, shims, and vault health")
    ap.add_argument("--dry-run", action="store_true", help="Preview all actions without modifying disk")
    args = ap.parse_args(argv)

    try:
        component = _normalize_component(args.component)
    except ValueError as exc:
        if args.json:
            print(json.dumps({"ok": False, "error": str(exc)}))
        else:
            print(f"Error: {exc}", file=sys.stderr)
        return 2

    python_exe = _resolve_python()
    hq_dir = _hq_root(home).resolve()
    memory_root = Path(os.path.expanduser(args.memory_root)).resolve()
    bin_dir = Path(os.path.expanduser(args.bin_dir)).resolve()
    skills_dir = Path(os.path.expanduser(args.skills_dir)).resolve()
    log = InstallLog(quiet=args.json)

    if args.doctor:
        return run_doctor(memory_root, bin_dir, component=component)

    if args.uninstall:
        try:
            un_res = run_uninstall(home, hq_dir, memory_root, bin_dir, skills_dir, component, args.only, args.dry_run, log)
        except ValueError as exc:
            if args.json:
                print(json.dumps({"ok": False, "error": str(exc)}))
            else:
                print(f"Error: {exc}", file=sys.stderr)
            return 2
        if args.json:
            print(json.dumps(un_res, ensure_ascii=False, indent=2))
        return 0

    try:
        targets = _select_harnesses(home, args.only) if args.apply else []
    except ValueError as exc:
        if args.json:
            print(json.dumps({"ok": False, "error": str(exc)}))
        else:
            print(f"Error: {exc}", file=sys.stderr)
        return 2

    want_huginn = component in {"both", "huginn"}
    want_muninn = component in {"both", "muninn"}

    log.info(f"Huginn & Muninn Installer ({sys.platform}, component={component})")
    log.info(f"  Repo root   : {REPO_ROOT}")
    log.info(f"  Python      : {python_exe}")
    log.info(f"  Component   : {component}")
    log.info(f"  Home config : {hq_dir}")
    if want_muninn:
        log.info(f"  Memory root : {memory_root}")
    log.info(f"  CLI bin dir : {bin_dir}")

    log.info("\n[Shims] Writing install manifest & CLI shim(s)...")
    manifest = write_install_manifest(hq_dir, memory_root, want_huginn, want_muninn, args.dry_run, log)
    install_shims(
        bin_dir=bin_dir,
        python_exe=python_exe,
        memory_root=memory_root,
        want_huginn=want_huginn,
        want_muninn=want_muninn,
        muninn_active=bool(manifest.get("muninn_enabled")),
        dry_run=args.dry_run,
        log=log,
    )

    if not args.no_link_skills:
        _link_skills_for_components(
            skills_dir,
            want_huginn=want_huginn,
            want_muninn=want_muninn,
            dry_run=args.dry_run,
            log=log,
            header=f"\n[Skills] Linking selected skill(s) into {skills_dir}...",
        )

    registered_repo: dict[str, Any] | None = None
    if want_muninn:
        init_memory_vault(memory_root, python_exe, args.dry_run, log)
        render_harness_snippets(memory_root, python_exe, memory_root / ".config" / "rendered-harnesses", args.dry_run, log)
        if args.register_repo.strip() and not args.dry_run:
            sys.path.insert(0, str(REPO_ROOT / "packages" / "muninn" / "bin"))
            import muninn_cli  # noqa: E402

            registered_repo = muninn_cli.register_project(args.register_repo.strip(), memory_root=memory_root)
            log.info(f"  [ok] registered repo '{registered_repo['dir']}' -> {registered_repo['path']}")

    enable_repo_hooks(args.dry_run, log)

    if args.apply:
        apply_harness_configs(
            home=home,
            memory_root=memory_root,
            python_exe=python_exe,
            targets=targets,
            want_huginn=want_huginn,
            want_muninn=want_muninn,
            no_hooks=args.no_hooks,
            no_link_skills=args.no_link_skills,
            dry_run=args.dry_run,
            log=log,
        )

    verify_ok = True
    verify_checks: list[dict[str, Any]] = []
    if args.verify and not args.dry_run:
        log.info("\n[Verify] Running end-to-end live verification...")
        verify_ok, verify_checks = run_live_verification(python_exe, bin_dir, memory_root, want_huginn, want_muninn)
        for chk in verify_checks:
            tag = "ok" if chk["ok"] else "FAIL"
            log.info(f"  [{tag}] {chk['name']}: {chk['detail']}")

    bin_on_path = _is_dir_on_path(bin_dir)
    py_cmd = "python" if IS_WINDOWS else "python3"
    rollback_cmd = f'{py_cmd} -X utf8 "{REPO_ROOT / "scripts" / "install.py"}" --uninstall --component {component}'

    if args.json:
        summary = {
            "ok": verify_ok,
            "action": "install",
            "dry_run": args.dry_run,
            "component": component,
            "harnesses_applied": targets,
            "shims": log.shims,
            "bin_dir": str(bin_dir),
            "bin_on_path": bin_on_path,
            "skills_linked": log.skills_linked,
            "configs_updated": log.configs_updated,
            "backups_created": log.backups_created,
            "memory_root": str(memory_root) if want_muninn else None,
            "registered_repo": registered_repo,
            "verification": {"ran": bool(args.verify and not args.dry_run), "ok": verify_ok, "checks": verify_checks},
            "rollback_cmd": rollback_cmd,
        }
        print(json.dumps(summary, ensure_ascii=False, indent=2))
        return 0 if verify_ok else 1

    log.info("\nDone! Next steps:")
    if not bin_on_path:
        log.info(f"  * Add {bin_dir} to your PATH (or invoke shims directly: {', '.join(log.shims)}).")
    if want_huginn:
        log.info("  * Huginn CLI ready: `cm check`, `cm ui`, `cm server`, `cm batch`, `cm selftest`")
    if want_muninn:
        log.info("  * Muninn CLI ready: `muninn register <repo>`, `muninn status`, `muninn curate` (on-demand!)")
    log.info(f"  * Clean rollback anytime: {rollback_cmd}")
    return 0 if verify_ok else 1


if __name__ == "__main__":
    raise SystemExit(main())
