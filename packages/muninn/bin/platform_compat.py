#!/usr/bin/env python3
"""
Cross-platform OS primitives for Huginn & Muninn (macOS, Windows, Linux).

Provides unified behavior across POSIX and Windows:
- Canonical forward-slash paths (realpath + normcase on Windows) to prevent path/drive-letter drift
- Exclusive sidecar FileLock: fcntl.flock on POSIX, 1-byte msvcrt.locking on Windows
  (holder metadata written to sidecar .holder.json so inspection never hits PermissionError)
- Defender/AV-safe atomic replace & write with exponential backoff
- Reliable process-tree termination (killpg SIGTERM->SIGKILL on POSIX; taskkill /F /T on Windows)
- Dual-OS discovery for Python, Orca CLI, Orca chat-scratch, memory vault, and policy files
"""
from __future__ import annotations

import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.parse
import urllib.request
from pathlib import Path
from typing import Any

IS_WINDOWS = os.name == "nt"
IS_MACOS = sys.platform == "darwin"

if IS_WINDOWS:
    import msvcrt
else:
    import fcntl


class LockBusyError(RuntimeError):
    """Raised when a non-blocking or timed-out lock cannot be acquired."""

    def __init__(self, lock_path: str, holder: dict[str, Any] | None = None) -> None:
        self.lock_path = lock_path
        self.holder = holder or {}
        pid = self.holder.get("pid")
        extra = f" (held by pid={pid})" if pid else ""
        super().__init__(f"Lock busy: {lock_path}{extra}")


def is_abs_path(p: str) -> bool:
    if not p:
        return False
    s = p.strip()
    if os.path.isabs(s):
        return True
    if re.match(r"^[A-Za-z]:[\\/]", s):
        return True
    if s.startswith("/") or s.startswith("\\\\"):
        return True
    return False


def decode_file_uri(uri: str) -> str:
    """Decode file:///C:/Users/dev/... or file:///path into an OS path."""
    raw = uri.strip()
    if not raw.lower().startswith("file:"):
        return raw
    parsed = urllib.parse.urlparse(raw)
    path_part = parsed.path or ""
    if parsed.netloc and parsed.netloc.lower() != "localhost":
        path_part = f"//{parsed.netloc}{path_part}"
    try:
        decoded = urllib.request.url2pathname(path_part)
    except Exception:
        decoded = urllib.parse.unquote(path_part)
    if re.match(r"^/[A-Za-z]:", decoded):
        decoded = decoded[1:]
    return decoded


def canon_path(p: str | Path) -> str:
    """
    Canonical normalized path with forward slashes (case-folded on Windows).
    Safe for both existing and non-existing paths.
    """
    raw = str(p or "").strip()
    if not raw:
        return ""
    if raw.lower().startswith("file:"):
        raw = decode_file_uri(raw)
    expanded = os.path.expanduser(raw)
    try:
        real = os.path.realpath(expanded)
    except OSError:
        real = os.path.abspath(expanded)
    norm = os.path.normcase(real).replace("\\", "/")
    if len(norm) > 1 and not re.match(r"^[a-zA-Z]:/$", norm):
        norm = norm.rstrip("/")
    return norm


def canon_display_path(p: str | Path) -> str:
    """Forward-slash realpath preserving original casing for human display."""
    raw = str(p or "").strip()
    if not raw:
        return ""
    expanded = os.path.expanduser(raw)
    try:
        real = os.path.realpath(expanded)
    except OSError:
        real = os.path.abspath(expanded)
    out = real.replace("\\", "/")
    if len(out) > 1 and not re.match(r"^[A-Za-z]:/$", out):
        out = out.rstrip("/")
    return out


def get_hq_root() -> Path:
    for var in ("HUGINN_MUNINN_HOME", "AI_HQ_DIR"):
        env = os.environ.get(var, "").strip()
        if env:
            return Path(env)
    return Path.home() / ".huginn-muninn"


# Backwards-compatible alias
get_ai_hq_root = get_hq_root


def _read_install_manifest() -> dict[str, Any]:
    p = get_hq_root() / "install.json"
    try:
        if p.exists():
            data = json.loads(p.read_text(encoding="utf-8"))
            if isinstance(data, dict):
                return data
    except Exception:
        pass
    return {}


def get_memory_root() -> Path:
    for var in ("MUNINN_MEMORY_ROOT", "MEMORY_ROOT"):
        env = os.environ.get(var, "").strip()
        if env:
            return Path(env)
    manifest_mem = str(_read_install_manifest().get("memory_root") or "").strip()
    if manifest_mem:
        return Path(manifest_mem)
    return get_hq_root() / "memory"


def get_policy_file(memory_root: Path | None = None) -> Path:
    env = os.environ.get("MUNINN_POLICY_FILE", "").strip()
    if env:
        return Path(env)
    root = memory_root or get_memory_root()
    return root / ".config" / "policy.json"


def get_receipt_dir() -> Path:
    env = os.environ.get("MUNINN_RECEIPT_DIR", "").strip()
    if env:
        return Path(env)
    return Path.home() / ".cache" / "muninn-receipts"


def get_huginn_root() -> Path:
    env = os.environ.get("HUGINN_ROOT", "").strip()
    if env:
        return Path(env)
    manifest_hr = str(_read_install_manifest().get("huginn_root") or "").strip()
    if manifest_hr and Path(manifest_hr).exists():
        return Path(manifest_hr)
    # In-repo monorepo layout: packages/muninn/bin/platform_compat.py -> packages/huginn
    repo_cand = Path(__file__).resolve().parents[2] / "huginn"
    if (repo_cand / "scripts" / "cm_core.py").exists():
        return repo_cand
    hq_cand = get_hq_root() / "skills" / "huginn"
    if hq_cand.exists():
        return hq_cand
    return Path.home() / ".agents" / "skills" / "huginn"


def is_huginn_installed() -> bool:
    """Return True if Huginn (`cm` CLI) is installed/enabled alongside Muninn."""
    if os.environ.get("MUNINN_STANDALONE") == "1":
        return False
    manifest = _read_install_manifest()
    if "huginn_enabled" in manifest:
        return bool(manifest.get("huginn_enabled"))
    if shutil.which("cm"):
        return True
    hr = get_huginn_root()
    return (hr / "scripts" / "cm_cli.py").exists()


def get_orca_data_dirs() -> list[Path]:
    """Return candidate Orca application data directories for the current OS."""
    dirs: list[Path] = []
    if IS_WINDOWS:
        appdata = os.environ.get("APPDATA", "").strip()
        if appdata:
            dirs.append(Path(appdata) / "orca")
    elif IS_MACOS:
        dirs.append(Path.home() / "Library" / "Application Support" / "orca")
    else:
        xdg = os.environ.get("XDG_CONFIG_HOME", "").strip()
        dirs.append((Path(xdg) if xdg else Path.home() / ".config") / "orca")
    return dirs


def get_orca_scratch_dir() -> Path | None:
    env = os.environ.get("ORCA_CHAT_SCRATCH_DIR", "").strip()
    if env:
        return Path(env)
    for base in get_orca_data_dirs():
        p = base / "chat-scratch"
        if p.exists():
            return p
    return None


def get_python_exe() -> str:
    if sys.executable and Path(sys.executable).exists() and "WindowsApps" not in sys.executable:
        return sys.executable
    candidates = [shutil.which("python3"), shutil.which("python")]
    for cand in candidates:
        if cand and Path(cand).exists() and "WindowsApps" not in cand:
            return cand
    return "python" if IS_WINDOWS else "python3"


def get_orca_exe() -> str | None:
    env = os.environ.get("ORCA_CLI_COMMAND", "").strip()
    if env and Path(env).exists():
        return env
    candidates: list[str | Path | None] = []
    if IS_WINDOWS:
        candidates.extend([
            Path.home() / "AppData" / "Local" / "Programs" / "orca" / "resources" / "bin" / "orca.exe",
            shutil.which("orca.exe"),
            shutil.which("orca"),
        ])
    elif IS_MACOS:
        candidates.extend([
            Path("/Applications/Orca.app/Contents/Resources/bin/orca"),
            Path.home() / "Applications" / "Orca.app" / "Contents" / "Resources" / "bin" / "orca",
            shutil.which("orca"),
        ])
    else:
        candidates.append(shutil.which("orca"))

    for cand in candidates:
        if cand and Path(str(cand)).exists():
            return str(cand)
    return None


def decode_subprocess_bytes(raw: bytes) -> str:
    """
    Decode child process stdout/stderr bytes without mojibake on CJK/legacy Windows consoles.
    1. Try strict UTF-8 first.
    2. Honor HUGINN_FALLBACK_ENCODING (set to 'none' to disable fallback).
    3. Prioritize active Windows CJK ACP / multi-byte CJK codepages before single-byte Latin
       fallbacks (so cp1252 runners never swallow valid GB18030/CP932 pairs as mojibake, while
       isolated Western accents like 'Accès refusé.' still fall through cleanly to cp1252).
    """
    if not raw:
        return ""
    try:
        return raw.decode("utf-8")
    except UnicodeDecodeError:
        pass

    fb_env = os.environ.get("HUGINN_FALLBACK_ENCODING", "").strip()
    if fb_env.lower() == "none":
        return raw.decode("utf-8", errors="replace")

    import locale

    single_byte_latin = {
        "cp1252",
        "windows-1252",
        "latin-1",
        "latin1",
        "iso-8859-1",
        "iso8859-1",
        "cp437",
        "cp850",
        "ascii",
        "us-ascii",
        "ansi_x3.4-1968",
    }

    candidates: list[str] = []
    if fb_env:
        candidates.append(fb_env)

    if IS_WINDOWS:
        try:
            import ctypes

            acp = int(ctypes.windll.kernel32.GetACP())
            if acp == 54936:
                candidates.append("gb18030")
            elif acp in {936, 932, 949, 950}:
                candidates.append(f"cp{acp}")
        except Exception:
            pass

    pref = (locale.getpreferredencoding(False) or "").strip()
    if pref and pref.lower() not in single_byte_latin:
        candidates.append(pref)

    candidates.extend(["gb18030", "cp932", "cp949", "cp950"])

    if pref and pref.lower() in single_byte_latin:
        candidates.append(pref)
    candidates.append("cp1252")

    seen: set[str] = set()
    for enc in candidates:
        key = enc.lower()
        if not key or key in seen or key in {"utf-8", "utf8", "cp65001"}:
            continue
        seen.add(key)
        try:
            return raw.decode(enc)
        except (LookupError, UnicodeDecodeError):
            continue
    return raw.decode("utf-8", errors="replace")


def safe_subprocess_env(extra: dict[str, str] | None = None) -> dict[str, str]:
    env = os.environ.copy()
    env["PYTHONUTF8"] = "1"
    env["PYTHONIOENCODING"] = "utf-8"
    if extra:
        env.update(extra)
    return env


def atomic_replace(src: str | Path, dst: str | Path, retries: int = 5) -> None:
    """Replace dst with src, retrying transient Windows AV/Defender PermissionError."""
    src_p = str(src)
    dst_p = str(dst)
    delay = 0.015
    last_exc: Exception | None = None
    for attempt in range(retries):
        try:
            os.replace(src_p, dst_p)
            return
        except (PermissionError, OSError) as exc:
            last_exc = exc
            if attempt + 1 >= retries:
                raise
            time.sleep(delay)
            delay = min(delay * 2.0, 0.12)
    if last_exc:
        raise last_exc


def atomic_write_text(path: str | Path, content: str, encoding: str = "utf-8") -> None:
    dst = Path(path)
    dst.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp_name = tempfile.mkstemp(prefix=f".{dst.name}.", suffix=".tmp", dir=str(dst.parent))
    try:
        with os.fdopen(fd, "w", encoding=encoding, newline="\n") as fh:
            fh.write(content)
            fh.flush()
            try:
                os.fsync(fh.fileno())
            except OSError:
                pass
        atomic_replace(tmp_name, dst)
    except Exception:
        try:
            os.unlink(tmp_name)
        except OSError:
            pass
        raise


def atomic_write_json(path: str | Path, data: Any, indent: int = 2) -> None:
    text = json.dumps(data, ensure_ascii=False, indent=indent) + "\n"
    atomic_write_text(path, text)


def _holder_path(lock_path: Path) -> Path:
    return lock_path.with_suffix(lock_path.suffix + ".holder.json")


def read_lock_holder(lock_path: str | Path) -> dict[str, Any]:
    hp = _holder_path(Path(lock_path))
    try:
        if hp.exists():
            data = json.loads(hp.read_text(encoding="utf-8"))
            if isinstance(data, dict):
                pid = int(data.get("pid") or 0)
                if pid > 0 and not is_pid_alive(pid):
                    try:
                        hp.unlink()
                    except OSError:
                        pass
                    return {}
                return data
    except Exception:
        pass
    return {}


class FileLock:
    """
    Cross-platform exclusive sidecar file lock:
    - Windows: msvcrt.locking on byte 0 (mandatory 1-byte lock)
    - POSIX (macOS / Linux): fcntl.flock(LOCK_EX | LOCK_NB)
    Holder PID metadata is kept in <lock>.holder.json so non-owners can inspect without PermissionError.
    """

    def __init__(self, path: str | Path, timeout: float = 10.0, poll_interval: float = 0.03) -> None:
        self.path = Path(path)
        self.timeout = max(0.0, float(timeout))
        self.poll_interval = max(0.005, float(poll_interval))
        self._fd: int | None = None

    def acquire(self) -> None:
        if self._fd is not None:
            return
        self.path.parent.mkdir(parents=True, exist_ok=True)
        flags = os.O_RDWR | os.O_CREAT | (getattr(os, "O_BINARY", 0) if IS_WINDOWS else 0)
        fd = os.open(str(self.path), flags, 0o600)

        deadline = time.monotonic() + self.timeout
        while True:
            try:
                if IS_WINDOWS:
                    os.lseek(fd, 0, os.SEEK_SET)
                    msvcrt.locking(fd, msvcrt.LK_NBLCK, 1)
                else:
                    fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                try:
                    if os.fstat(fd).st_size == 0:
                        os.lseek(fd, 0, os.SEEK_SET)
                        os.write(fd, b"\0")
                except OSError:
                    pass
                self._fd = fd
                try:
                    atomic_write_json(
                        _holder_path(self.path),
                        {"pid": os.getpid(), "ts": time.time(), "lock": str(self.path)},
                        indent=None,
                    )
                except Exception:
                    pass
                return
            except (OSError, BlockingIOError):
                if time.monotonic() >= deadline:
                    os.close(fd)
                    raise LockBusyError(str(self.path), read_lock_holder(self.path))
                time.sleep(self.poll_interval)

    def release(self) -> None:
        fd = self._fd
        self._fd = None
        if fd is None:
            return
        try:
            hp = _holder_path(self.path)
            if hp.exists():
                hp.unlink()
        except OSError:
            pass
        try:
            if IS_WINDOWS:
                os.lseek(fd, 0, os.SEEK_SET)
                msvcrt.locking(fd, msvcrt.LK_UNLCK, 1)
            else:
                fcntl.flock(fd, fcntl.LOCK_UN)
        except OSError:
            pass
        finally:
            try:
                os.close(fd)
            except OSError:
                pass

    def __enter__(self) -> "FileLock":
        self.acquire()
        return self

    def __exit__(self, _exc_type: Any, _exc: Any, _tb: Any) -> None:
        self.release()


def terminate_process_tree(pid: int, timeout: float = 2.0) -> bool:
    """Reliably terminate a process and all its children across Windows and POSIX."""
    if pid <= 0:
        return False
    if IS_WINDOWS:
        try:
            res = subprocess.run(
                ["taskkill", "/F", "/T", "/PID", str(pid)],
                capture_output=True,
                text=True,
                timeout=max(1.0, timeout),
                creationflags=subprocess.CREATE_NO_WINDOW,
            )
            return res.returncode == 0
        except Exception:
            return False
    else:
        import signal

        try:
            os.killpg(pid, signal.SIGTERM)
        except ProcessLookupError:
            return True
        except PermissionError:
            try:
                os.kill(pid, signal.SIGTERM)
            except OSError:
                return False
        except OSError:
            try:
                os.kill(pid, signal.SIGTERM)
            except OSError:
                return False

        time.sleep(min(0.8, max(0.05, timeout)))
        try:
            os.killpg(pid, signal.SIGKILL)
            return True
        except ProcessLookupError:
            return True
        except Exception:
            try:
                os.kill(pid, signal.SIGKILL)
                return True
            except ProcessLookupError:
                return True
            except Exception:
                return False


def is_pid_alive(pid: int) -> bool:
    if pid <= 0:
        return False
    if IS_WINDOWS:
        try:
            res = subprocess.run(
                ["tasklist", "/FI", f"PID eq {pid}", "/NH", "/FO", "CSV"],
                capture_output=True,
                text=True,
                timeout=3,
                creationflags=subprocess.CREATE_NO_WINDOW,
            )
            return f'"{pid}"' in (res.stdout or "")
        except Exception:
            return False
    try:
        os.kill(pid, 0)
        return True
    except PermissionError:
        return True
    except OSError:
        return False
