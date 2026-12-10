#!/usr/bin/env python3
"""
Cross-platform installer for Huginn & Muninn (macOS, Windows, Linux).

Safe by default:
- Supports --dry-run to preview all planned changes without writing anything.
- Never overwrites existing user memory files (MEMORY.md, journal.md, policy.json, projects.json).
- Installs the `cm` CLI wrapper into ~/.local/bin (cm on POSIX; cm.cmd & cm.ps1 on Windows).
- Initializes a starter memory vault under ~/.huginn-muninn/memory (or --memory-root).
- Emits ready-to-paste harness config snippets with resolved paths for Antigravity, Claude Code, and Codex.
"""
from __future__ import annotations

import argparse
import os
import shutil
import stat
import subprocess
import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
IS_WINDOWS = os.name == "nt"


def _resolve_python() -> str:
    if sys.executable and Path(sys.executable).exists() and "WindowsApps" not in sys.executable:
        return sys.executable
    return shutil.which("python3") or shutil.which("python") or ("python" if IS_WINDOWS else "python3")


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


def init_memory_vault(memory_root: Path, dry_run: bool) -> None:
    starter = REPO_ROOT / "templates" / "memory-starter"
    print(f"\n[2/4] Initializing memory vault at {memory_root} (non-destructive)...")
    for src in sorted(starter.rglob("*")):
        if not src.is_file():
            continue
        rel = src.relative_to(starter)
        # Strip .example from starter config templates on first init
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

    if not dry_run and not (memory_root / ".git").exists() and shutil.which("git"):
        subprocess.run(["git", "-C", str(memory_root), "init", "-b", "main"], capture_output=True)
        print(f"  [ok] initialized local git repo in {memory_root}")


def render_harness_snippets(memory_root: Path, python_exe: str, out_dir: Path, dry_run: bool) -> None:
    muninn_bin = (REPO_ROOT / "packages" / "muninn" / "bin").as_posix()
    py_posix = Path(python_exe).as_posix()
    mem_posix = memory_root.as_posix()

    print(f"\n[3/4] Rendering harness config snippets into {out_dir}...")
    src_root = REPO_ROOT / "adapters" / "harnesses"
    for src in sorted(src_root.rglob("*")):
        if not src.is_file():
            continue
        rel = src.relative_to(src_root)
        content = (
            src.read_text(encoding="utf-8")
            .replace("<PYTHON>", py_posix)
            .replace("<MUNINN_BIN>", muninn_bin)
            .replace("<MEMORY_ROOT>", mem_posix)
        )
        dst = out_dir / rel.parent / rel.name.replace(".example", "")
        _write_or_log(dst, content, dry_run)


def enable_repo_hooks(dry_run: bool) -> None:
    print("\n[4/4] Configuring repository pre-commit privacy gate (.githooks)...")
    if dry_run:
        print(f"  [dry-run] git -C {REPO_ROOT} config core.hooksPath .githooks")
        return
    if (REPO_ROOT / ".git").exists() and shutil.which("git"):
        subprocess.run(["git", "-C", str(REPO_ROOT), "config", "core.hooksPath", ".githooks"], check=False)
        print("  [ok] core.hooksPath -> .githooks")


def main() -> int:
    ap = argparse.ArgumentParser(description="Install Huginn & Muninn locally (macOS / Windows / Linux)")
    ap.add_argument(
        "--memory-root",
        default=str(Path.home() / ".huginn-muninn" / "memory"),
        help="Target directory for your private local Muninn memory vault",
    )
    ap.add_argument(
        "--bin-dir",
        default=str(Path.home() / ".local" / "bin"),
        help="Directory on PATH where the `cm` CLI shim will be installed",
    )
    ap.add_argument("--dry-run", action="store_true", help="Preview all actions without modifying disk")
    args = ap.parse_args()

    python_exe = _resolve_python()
    memory_root = Path(os.path.expanduser(args.memory_root)).resolve()
    bin_dir = Path(os.path.expanduser(args.bin_dir)).resolve()

    print(f"Huginn & Muninn Installer ({sys.platform})")
    print(f"  Repo root   : {REPO_ROOT}")
    print(f"  Python      : {python_exe}")
    print(f"  Memory root : {memory_root}")
    print(f"  CLI bin dir : {bin_dir}")

    print("\n[1/4] Installing `cm` CLI shim...")
    install_cm_shims(bin_dir, python_exe, memory_root, args.dry_run)
    init_memory_vault(memory_root, args.dry_run)
    render_harness_snippets(memory_root, python_exe, memory_root / ".config" / "rendered-harnesses", args.dry_run)
    enable_repo_hooks(args.dry_run)

    print("\nDone! Next steps:")
    print(f"  1. Ensure {bin_dir} is on your PATH, then run: cm selftest")
    print(f"  2. Edit {memory_root / '.config' / 'projects.json'} and policy.json for your local repos.")
    print(f"  3. Merge the generated snippets in {memory_root / '.config' / 'rendered-harnesses'} into your AI harness.")
    print("  4. (Optional) If you use Orca Desktop: orca plugin install adapters/orca-plugin")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
