#!/usr/bin/env python3
"""
Cross-platform installer for Huginn & Muninn (macOS, Windows, Linux).

Safe by default:
- Supports --dry-run to preview all planned changes without writing anything.
- Never overwrites existing user memory files (MEMORY.md, journal.md, policy.json, projects.json).
- Writes ~/.huginn-muninn/install.json so all 5 Hooks, MCP, cm CLI, and Orca plugin resolve custom
  --memory-root paths deterministically without shell-specific inline env prefixes.
- Installs the `cm` CLI wrapper into ~/.local/bin (cm on POSIX; cm.cmd & cm.ps1 on Windows).
- Links `huginn` and `muninn-curator` skills into ~/.agents/skills (POSIX symlink / Windows NTFS junction).
- Initializes a starter memory vault, builds the initial SQLite FTS5 index, and emits ready-to-merge
  harness config snippets for Antigravity, Claude Code, and Codex.
"""
from __future__ import annotations

import argparse
import json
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


def _hq_root() -> Path:
    env = os.environ.get("HUGINN_MUNINN_HOME", "").strip()
    return Path(env) if env else (Path.home() / ".huginn-muninn")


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


def link_skills(skills_dir: Path, dry_run: bool) -> None:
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

        # Build initial SQLite FTS5 index & hint-index.json immediately
        sync_py = REPO_ROOT / "packages" / "muninn" / "bin" / "muninn_sync.py"
        env = os.environ.copy()
        env["MUNINN_MEMORY_ROOT"] = str(memory_root)
        env["PYTHONUTF8"] = "1"
        res = subprocess.run([python_exe, "-X", "utf8", str(sync_py), "--quiet", "--skip-git"], env=env, capture_output=True)
        if res.returncode == 0:
            print(f"  [ok] built initial SQLite FTS5 v5 index at {memory_root / '.config' / 'index.sqlite'}")


def render_harness_snippets(memory_root: Path, python_exe: str, out_dir: Path, dry_run: bool) -> None:
    muninn_bin = (REPO_ROOT / "packages" / "muninn" / "bin").as_posix()
    py_posix = Path(python_exe).as_posix()
    mem_posix = memory_root.as_posix()

    print(f"\n[4/5] Rendering harness config snippets into {out_dir}...")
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


def main() -> int:
    ap = argparse.ArgumentParser(description="Install Huginn & Muninn locally (macOS / Windows / Linux)")
    ap.add_argument(
        "--memory-root",
        default=str(_hq_root() / "memory"),
        help="Target directory for your private local Muninn memory vault",
    )
    ap.add_argument(
        "--bin-dir",
        default=str(Path.home() / ".local" / "bin"),
        help="Directory on PATH where the `cm` CLI shim will be installed",
    )
    ap.add_argument(
        "--skills-dir",
        default=str(Path.home() / ".agents" / "skills"),
        help="Agent skills directory where huginn & muninn-curator will be linked",
    )
    ap.add_argument("--no-link-skills", action="store_true", help="Skip linking skills into --skills-dir")
    ap.add_argument("--doctor", action="store_true", help="Check Python, SQLite FTS5, git, cm shim, and vault health")
    ap.add_argument("--dry-run", action="store_true", help="Preview all actions without modifying disk")
    args = ap.parse_args()

    python_exe = _resolve_python()
    hq_dir = _hq_root().resolve()
    memory_root = Path(os.path.expanduser(args.memory_root)).resolve()
    bin_dir = Path(os.path.expanduser(args.bin_dir)).resolve()
    skills_dir = Path(os.path.expanduser(args.skills_dir)).resolve()

    if args.doctor:
        return run_doctor(memory_root, bin_dir)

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

    print("\nDone! Next steps:")
    print(f"  1. Ensure {bin_dir} is on your PATH, then run: cm selftest")
    print(f"  2. Edit {memory_root / '.config' / 'projects.json'} and policy.json for your local repos.")
    print(f"  3. Merge the generated snippets in {memory_root / '.config' / 'rendered-harnesses'} into your AI harness.")
    print("  4. (Optional) If you use Orca Desktop: orca plugin install adapters/orca-plugin")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
