#!/usr/bin/env python3
"""
Standalone OS, lock, redaction, redline, and HMAC receipt primitives for Huginn (`cm`).

Allows `packages/huginn` (`cm` CLI + 8 micro-playbooks) to run 100% independently
when installed via `--component huginn` without `packages/muninn`. When Muninn is
also installed (`--component both`), `cm_core` automatically delegates to Muninn's
shared `policy.json` and `platform_compat` modules.
"""
from __future__ import annotations

import hashlib
import hmac
import json
import os
import re
import secrets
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
    def __init__(self, lock_path: str, holder: dict[str, Any] | None = None) -> None:
        self.lock_path = lock_path
        self.holder = holder or {}
        pid = self.holder.get("pid")
        extra = f" (held by pid={pid})" if pid else ""
        super().__init__(f"Lock busy: {lock_path}{extra}")


class RecursionLimitExceeded(RuntimeError):
    pass


class UnclosedQuoteRisk(RuntimeError):
    pass


def decode_file_uri(uri: str) -> str:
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


def get_hq_root() -> Path:
    for var in ("HUGINN_MUNINN_HOME", "AI_HQ_DIR"):
        env = os.environ.get(var, "").strip()
        if env:
            return Path(env)
    return Path.home() / ".huginn-muninn"


def get_memory_root() -> Path:
    for var in ("MUNINN_MEMORY_ROOT", "MEMORY_ROOT"):
        env = os.environ.get(var, "").strip()
        if env:
            return Path(env)
    return get_hq_root() / "memory"


def get_receipt_dir() -> Path:
    env = os.environ.get("MUNINN_RECEIPT_DIR", "").strip()
    return Path(env) if env else (Path.home() / ".cache" / "muninn-receipts")


def get_huginn_root() -> Path:
    env = os.environ.get("HUGINN_ROOT", "").strip()
    if env:
        return Path(env)
    here = Path(__file__).resolve().parent.parent
    if (here / "scripts" / "cm_core.py").exists():
        return here
    return Path.home() / ".agents" / "skills" / "huginn"


def get_orca_scratch_dir() -> Path | None:
    env = os.environ.get("ORCA_CHAT_SCRATCH_DIR", "").strip()
    if env:
        return Path(env)
    bases: list[Path] = []
    if IS_WINDOWS:
        appdata = os.environ.get("APPDATA", "").strip()
        if appdata:
            bases.append(Path(appdata) / "orca")
    elif IS_MACOS:
        bases.append(Path.home() / "Library" / "Application Support" / "orca")
    else:
        xdg = os.environ.get("XDG_CONFIG_HOME", "").strip()
        bases.append((Path(xdg) if xdg else Path.home() / ".config") / "orca")
    for b in bases:
        p = b / "chat-scratch"
        if p.exists():
            return p
    return None


def get_python_exe() -> str:
    if sys.executable and Path(sys.executable).exists() and "WindowsApps" not in sys.executable:
        return sys.executable
    for cand in (shutil.which("python3"), shutil.which("python")):
        if cand and Path(cand).exists() and "WindowsApps" not in cand:
            return cand
    return "python" if IS_WINDOWS else "python3"


def get_orca_exe() -> str | None:
    env = os.environ.get("ORCA_CLI_COMMAND", "").strip()
    if env and Path(env).exists():
        return env
    cands: list[str | Path | None] = []
    if IS_WINDOWS:
        cands.extend([
            Path.home() / "AppData" / "Local" / "Programs" / "orca" / "resources" / "bin" / "orca.exe",
            shutil.which("orca.exe"),
            shutil.which("orca"),
        ])
    elif IS_MACOS:
        cands.extend([
            Path("/Applications/Orca.app/Contents/Resources/bin/orca"),
            shutil.which("orca"),
        ])
    else:
        cands.append(shutil.which("orca"))
    for c in cands:
        if c and Path(str(c)).exists():
            return str(c)
    return None


def decode_subprocess_bytes(raw: bytes) -> str:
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
        "cp1252", "windows-1252", "latin-1", "latin1", "iso-8859-1",
        "iso8859-1", "cp437", "cp850", "ascii", "us-ascii", "ansi_x3.4-1968",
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


def atomic_write_json(path: str | Path, data: Any, indent: int | None = 2) -> None:
    dst = Path(path)
    dst.parent.mkdir(parents=True, exist_ok=True)
    text = json.dumps(data, ensure_ascii=False, indent=indent) + "\n"
    fd, tmp_name = tempfile.mkstemp(prefix=f".{dst.name}.", suffix=".tmp", dir=str(dst.parent))
    try:
        with os.fdopen(fd, "w", encoding="utf-8", newline="\n") as fh:
            fh.write(text)
        delay = 0.015
        for attempt in range(5):
            try:
                os.replace(tmp_name, str(dst))
                break
            except OSError:
                if attempt == 4:
                    raise
                time.sleep(delay)
                delay = min(delay * 2.0, 0.12)
    finally:
        if os.path.exists(tmp_name):
            try:
                os.unlink(tmp_name)
            except OSError:
                pass


class FileLock:
    def __init__(self, lock_path: str | Path, timeout: float = 10.0, poll_interval: float = 0.04) -> None:
        self.lock_path = Path(lock_path)
        self.holder_path = Path(f"{self.lock_path}.holder.json")
        self.timeout = max(0.0, float(timeout))
        self.poll_interval = max(0.01, float(poll_interval))
        self._fd: int | None = None

    def acquire(self) -> None:
        if self._fd is not None:
            return
        self.lock_path.parent.mkdir(parents=True, exist_ok=True)
        flags = os.O_RDWR | os.O_CREAT | (getattr(os, "O_BINARY", 0) if IS_WINDOWS else 0)
        fd = os.open(str(self.lock_path), flags, 0o600)
        try:
            if os.fstat(fd).st_size == 0:
                os.write(fd, b"0")
        except OSError:
            pass
        deadline = time.monotonic() + self.timeout
        while True:
            try:
                if IS_WINDOWS:
                    os.lseek(fd, 0, os.SEEK_SET)
                    msvcrt.locking(fd, msvcrt.LK_NBLCK, 1)
                else:
                    fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                self._fd = fd
                try:
                    atomic_write_json(self.holder_path, {"pid": os.getpid(), "ts": time.time()}, indent=None)
                except Exception:
                    pass
                return
            except OSError:
                if time.monotonic() >= deadline:
                    os.close(fd)
                    holder = {}
                    try:
                        if self.holder_path.exists():
                            holder = json.loads(self.holder_path.read_text(encoding="utf-8"))
                    except Exception:
                        pass
                    raise LockBusyError(str(self.lock_path), holder)
                time.sleep(self.poll_interval)

    def release(self) -> None:
        fd = self._fd
        if fd is None:
            return
        self._fd = None
        try:
            if self.holder_path.exists():
                self.holder_path.unlink()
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

    def __exit__(self, *_args: Any) -> None:
        self.release()


def terminate_process_tree(pid: int, timeout: float = 2.0) -> bool:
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
    import signal

    try:
        os.killpg(pid, signal.SIGTERM)
    except Exception:
        try:
            os.kill(pid, signal.SIGTERM)
        except OSError:
            return False
    time.sleep(min(0.8, max(0.05, timeout)))
    try:
        os.killpg(pid, signal.SIGKILL)
    except Exception:
        try:
            os.kill(pid, signal.SIGKILL)
        except OSError:
            pass
    return True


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


# ---------------------------------------------------------------------------
# Drop-in standalone namespaces: project_resolver, redact, redlines_core
# ---------------------------------------------------------------------------

class StandaloneProjectResolver:
    @staticmethod
    def find_git_toplevel(path_str: str) -> str | None:
        if not path_str:
            return None
        p = Path(path_str)
        target = p if p.is_dir() else p.parent
        if not target.exists():
            return None
        kwargs: dict[str, Any] = {"capture_output": True, "text": True, "timeout": 4.0}
        if IS_WINDOWS:
            kwargs["creationflags"] = subprocess.CREATE_NO_WINDOW
        try:
            res = subprocess.run(["git", "-C", str(target), "rev-parse", "--show-toplevel"], **kwargs)
            if res.returncode == 0 and res.stdout.strip():
                return canon_path(res.stdout.strip())
        except Exception:
            pass
        return None


class StandaloneRedact:
    _PEM_RE = re.compile(r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z0-9 ]*PRIVATE KEY-----")
    _TOK_RE = re.compile(
        r"\b(sk_(?:live|test)_[A-Za-z0-9]{16,}|sk-[A-Za-z0-9_-]{20,}|whsec_[A-Za-z0-9]{16,}|"
        r"gh[pousr]_[A-Za-z0-9]{20,}|AKIA[0-9A-Z]{16}|AIza[0-9A-Za-z_-]{30,}|"
        r"eyJ[A-Za-z0-9_-]{10,}\.eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,})\b"
    )
    _KV_RE = re.compile(r"(?i)\b(api[_-]?key|secret|password|access[_-]?token|token)\s*([=:])\s*([^\s\"'&]{8,})")

    @classmethod
    def scrub(cls, text: str) -> str:
        if not text:
            return ""
        out = cls._PEM_RE.sub("[REDACTED_PRIVATE_KEY]", text)
        out = cls._TOK_RE.sub("[REDACTED_TOKEN]", out)
        out = cls._KV_RE.sub(r"\1\2[REDACTED]", out)
        return out


class StandaloneRedlinesCore:
    RecursionLimitExceeded = RecursionLimitExceeded
    UnclosedQuoteRisk = UnclosedQuoteRisk

    CLOUD_IMDS_HOSTS = (
        "169.254.169.254",
        "fd00:ec2::254",
        "[fd00:ec2::254]",
        "metadata.google.internal",
        "100.100.100.200",
    )
    GOOGLE_AUTOMATION_DOMAINS = (
        "google.com/search",
        "www.google.com/search",
        "adsense.google.com",
        "search.google.com",
        "analytics.google.com",
        "console.cloud.google.com",
        "accounts.google.com",
    )

    @staticmethod
    def get_orca_scratch_dir() -> Path | None:
        return get_orca_scratch_dir()

    @staticmethod
    def _ensure_key(rdir: Path) -> bytes:
        rdir.mkdir(parents=True, exist_ok=True)
        try:
            if not IS_WINDOWS:
                os.chmod(rdir, 0o700)
        except OSError:
            pass
        kp = rdir / ".key"
        if kp.exists():
            data = kp.read_bytes()
            if len(data) >= 32:
                return data[:32]
        key = secrets.token_bytes(32)
        kp.write_bytes(key)
        try:
            if not IS_WINDOWS:
                os.chmod(kp, 0o600)
        except OSError:
            pass
        return key

    @staticmethod
    def _cwd_tag(target_cwd: str) -> str:
        return hashlib.sha1(canon_path(target_cwd).encode("utf-8")).hexdigest()[:12]

    @classmethod
    def write_receipt(
        cls,
        kind: str,
        target_cwd: str,
        ok: bool,
        verified: bool,
        executed_checks: int = 0,
        ui_visual_file: str | None = None,
        ts: float | None = None,
        receipt_dir: Path | None = None,
    ) -> Path:
        rdir = receipt_dir or get_receipt_dir()
        key = cls._ensure_key(rdir)
        payload: dict[str, Any] = {
            "kind": kind,
            "cwd": canon_path(target_cwd),
            "ok": bool(ok),
            "verified": bool(verified),
            "ts": round(float(ts if ts is not None else time.time()), 3),
            "pid": os.getpid(),
            "executed_checks": int(executed_checks),
        }
        if ui_visual_file:
            payload["ui_visual_file"] = canon_path(ui_visual_file)
        canonical = json.dumps(payload, sort_keys=True, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
        sig = hmac.new(key, canonical, hashlib.sha256).hexdigest()
        out_path = rdir / f"latest-{kind}-{cls._cwd_tag(target_cwd)}.json"
        atomic_write_json(out_path, {"payload": payload, "sig": sig}, indent=2)
        return out_path

    @classmethod
    def read_latest_verified_receipt(
        cls,
        kind: str,
        target_cwd: str,
        max_age_sec: float = 180.0,
        receipt_dir: Path | None = None,
    ) -> dict[str, Any] | None:
        rdir = receipt_dir or get_receipt_dir()
        kp = rdir / ".key"
        rp = rdir / f"latest-{kind}-{cls._cwd_tag(target_cwd)}.json"
        if not kp.exists() or not rp.exists():
            return None
        try:
            key = kp.read_bytes()[:32]
            doc = json.loads(rp.read_text(encoding="utf-8"))
            payload = doc.get("payload")
            sig = str(doc.get("sig") or "")
            if not isinstance(payload, dict) or not sig:
                return None
            canonical = json.dumps(payload, sort_keys=True, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
            expected = hmac.new(key, canonical, hashlib.sha256).hexdigest()
            if not hmac.compare_digest(sig, expected):
                return None
            if not (payload.get("ok") and payload.get("verified")):
                return None
            if (time.time() - float(payload.get("ts", 0))) > max_age_sec:
                return None
            return payload
        except Exception:
            return None

    @classmethod
    def check_url_redline(cls, url: str) -> tuple[str, str] | None:
        if not url:
            return None
        decoded = urllib.parse.unquote(url).strip()
        low = decoded.lower()
        if low.startswith("file:"):
            target = canon_path(decode_file_uri(decoded))
            rcp = canon_path(get_receipt_dir())
            if target == rcp or target.startswith(rcp + "/"):
                return ("protected_vault_uri", f"Blocked file:// access to receipt vault: {target}")
        for imds in cls.CLOUD_IMDS_HOSTS:
            if imds in low:
                return ("ssrf_cloud_imds_blocked", f"SSRF Guard: Cloud instance metadata endpoint ({imds}) is blocked.")
        for dom in cls.GOOGLE_AUTOMATION_DOMAINS:
            if dom in low:
                return ("google_automation_blocked", f"Policy: Automated browser access to Google domain ({dom}) is forbidden.")
        return None

    @classmethod
    def check_path_redline(cls, path_str: str, allow_memory_write: bool = True) -> tuple[str, str] | None:
        if not path_str:
            return None
        cp = canon_path(path_str)
        rcp = canon_path(get_receipt_dir())
        if cp == rcp or cp.startswith(rcp + "/"):
            return ("protected_vault_path", f"Blocked direct access to protected receipt vault: {cp}")
        return None

    @classmethod
    def unpack_command_segments(cls, cmd: str, initial_cwd: str = "") -> list[tuple[str, str]]:
        parts = [p.strip() for p in re.split(r"(?:&&|\|\||;|\|)", cmd) if p.strip()]
        return [(p, initial_cwd) for p in parts]

    @classmethod
    def check_command_segment(cls, seg: str, effective_cwd: str) -> tuple[str, str, str] | None:
        low = urllib.parse.unquote(seg).lower()
        for imds in cls.CLOUD_IMDS_HOSTS:
            if imds in low:
                return ("deny", "ssrf_cloud_imds_blocked", f"SSRF Guard: Cloud instance metadata endpoint ({imds}) is blocked.")
        if re.search(r"(?i)\brm\s+-[a-z]*r[a-z]*f?\s+/(?:\s|$)", seg) or re.search(
            r"(?i)\bRemove-Item\b[^\n]*-Recurse[^\n]*[A-Za-z]:\\(?:\s|$)", seg
        ):
            return ("deny", "root_fs_wipe", "Blocked catastrophic root filesystem delete.")
        return None
