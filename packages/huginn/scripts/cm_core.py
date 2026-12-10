#!/usr/bin/env python3
"""
Huginn Code Mode Core Engine (cm_core.py) — Cross-Platform (macOS / Windows / Linux).

Shares HMAC-SHA256 receipt vault, cross-platform locks, redlines, and canon_path with Muninn.
Provides:
- 3-tier ordered concurrency slot locks (L1 heavy-check -> L2 dev-server -> L3 webkit)
- Signal-safe process-tree execution (killpg on POSIX; CREATE_NEW_PROCESS_GROUP + taskkill /F /T on Windows)
- O(1) secret-hint short-circuit output sanitizer & UTF-8 boundary truncation
- Full-stack repository detection (nextjs / nuxt / sveltekit / astro / vite / wrangler / static / go / python / node)
- Dual-OS same-repo dev server discovery (registry + lsof/ps on POSIX or netstat/CIM on Windows)
- Cross-subdir aligned HMAC receipt emission with anti-cross-repo pollution guards
- Zero-path anonymized telemetry with 5000-line rotation
"""
from __future__ import annotations

import contextlib
import json
import os
import re
import shutil
import signal
import socket
import subprocess
import sys
import threading
import time
from pathlib import Path
from typing import Any, Iterator


def _resolve_muninn_bin() -> Path | None:
    """Resolve Muninn's shared bin directory if installed; return None in standalone Huginn mode."""
    if os.environ.get("HUGINN_STANDALONE") == "1":
        return None
    env_bin = os.environ.get("MUNINN_BIN", "").strip()
    if env_bin and (Path(env_bin) / "platform_compat.py").exists():
        return Path(env_bin)
    repo_sibling = Path(__file__).resolve().parents[2] / "muninn" / "bin"
    if (repo_sibling / "platform_compat.py").exists():
        return repo_sibling
    hq_env = os.environ.get("HUGINN_MUNINN_HOME") or os.environ.get("AI_HQ_DIR")
    hq_root = Path(hq_env) if hq_env else (Path.home() / ".huginn-muninn")
    try:
        inst = hq_root / "install.json"
        if inst.exists():
            mb = str(json.loads(inst.read_text(encoding="utf-8")).get("muninn_bin") or "").strip()
            if mb and (Path(mb) / "platform_compat.py").exists():
                return Path(mb)
    except Exception:
        pass
    mem_env = os.environ.get("MUNINN_MEMORY_ROOT") or os.environ.get("MEMORY_ROOT")
    mem_root = Path(mem_env) if mem_env else (hq_root / "memory")
    cand = mem_root / ".config" / "bin"
    return cand if (cand / "platform_compat.py").exists() else None


_RESOLVED_MUNINN_BIN = _resolve_muninn_bin()
HAS_MUNINN = _RESOLVED_MUNINN_BIN is not None
_MUNINN_BIN = _RESOLVED_MUNINN_BIN or (Path(__file__).resolve().parent / "_standalone_muninn_absent")

if HAS_MUNINN and _RESOLVED_MUNINN_BIN is not None:
    if str(_RESOLVED_MUNINN_BIN) not in sys.path:
        sys.path.insert(0, str(_RESOLVED_MUNINN_BIN))
    import project_resolver  # type: ignore  # noqa: E402
    import redact  # type: ignore  # noqa: E402
    import redlines_core  # type: ignore  # noqa: E402
    from platform_compat import (  # type: ignore  # noqa: E402
        FileLock,
        IS_WINDOWS,
        LockBusyError,
        atomic_write_json,
        canon_path,
        decode_subprocess_bytes,
        get_huginn_root,
        get_memory_root,
        get_orca_exe,
        get_python_exe,
        is_pid_alive,
        safe_subprocess_env,
        terminate_process_tree,
    )
else:
    import cm_standalone as _sa  # noqa: E402

    project_resolver = _sa.StandaloneProjectResolver  # type: ignore
    redact = _sa.StandaloneRedact  # type: ignore
    redlines_core = _sa.StandaloneRedlinesCore  # type: ignore
    FileLock = _sa.FileLock
    IS_WINDOWS = _sa.IS_WINDOWS
    LockBusyError = _sa.LockBusyError
    atomic_write_json = _sa.atomic_write_json
    canon_path = _sa.canon_path
    decode_subprocess_bytes = _sa.decode_subprocess_bytes
    get_huginn_root = _sa.get_huginn_root
    get_memory_root = _sa.get_memory_root
    get_orca_exe = _sa.get_orca_exe
    get_python_exe = _sa.get_python_exe
    is_pid_alive = _sa.is_pid_alive
    safe_subprocess_env = _sa.safe_subprocess_env
    terminate_process_tree = _sa.terminate_process_tree

_MEM_ROOT = get_memory_root()

LOCK_ORDER = {"heavy-check": 1, "dev-server": 2, "ui-browser": 3, "webkit": 3}
DEBUG_PORTS = {9222, 9223, 9229, 9230}
MAX_TELEMETRY_LINES = 5000

_ACTIVE_PIDS: set[int] = set()


class LockOrderError(RuntimeError):
    """Raised when acquiring locks out of strict L1 -> L2 -> L3 order."""


def _lock_dir() -> Path:
    env = os.environ.get("HUGINN_LOCK_DIR", "").strip()
    return Path(env) if env else (Path.home() / ".cache" / "huginn-locks")


def _server_reg_dir() -> Path:
    env = os.environ.get("HUGINN_SERVER_DIR", "").strip()
    return Path(env) if env else (Path.home() / ".cache" / "huginn-servers")


@contextlib.contextmanager
def ordered_lock(name: str, timeout: float = 30.0, scope_cwd: str | Path | None = None) -> Iterator[None]:
    """
    3-tier ordered concurrency slot lock: L1 heavy-check -> L2 dev-server -> L3 webkit.
    - Supports nested re-entry of already-held lock via HUGINN_HELD_LOCKS env var.
    - Raises LockOrderError on inverse lock order to prevent deadlocks.
    - When `name == 'heavy-check'` and `scope_cwd` is given, locks per-worktree AND claims one
      of 2 machine-wide slots (`heavy-slot-{0,1}.lock`) so independent worktrees run in parallel
      without starving machine RAM.
    """
    import hashlib

    if name not in LOCK_ORDER:
        raise ValueError(f"Unknown lock tier: {name}")
    level = LOCK_ORDER[name]
    held_raw = os.environ.get("HUGINN_HELD_LOCKS", "").strip()
    held = [x for x in held_raw.split(",") if x in LOCK_ORDER]
    if name in held:
        yield
        return
    max_held = max((LOCK_ORDER[x] for x in held), default=0)
    if level < max_held:
        raise LockOrderError(
            f"Lock order violation: cannot acquire L{level} '{name}' while holding {held} (max L{max_held})."
        )

    acquired_locks: list[FileLock] = []
    ldir = _lock_dir()
    try:
        if name == "heavy-check" and scope_cwd is not None:
            wt_top = project_resolver.find_git_toplevel(str(scope_cwd)) or canon_path(scope_cwd)
            wt_tag = hashlib.sha1(canon_path(wt_top).encode("utf-8")).hexdigest()[:12]
            wt_lk = FileLock(ldir / f"heavy-wt-{wt_tag}.lock", timeout=timeout)
            wt_lk.acquire()
            acquired_locks.append(wt_lk)

            deadline = time.monotonic() + max(0.05, float(timeout))
            slot_lk: FileLock | None = None
            while True:
                for slot_idx in (0, 1):
                    cand = FileLock(ldir / f"heavy-slot-{slot_idx}.lock", timeout=0.02)
                    try:
                        cand.acquire()
                        slot_lk = cand
                        break
                    except LockBusyError:
                        continue
                if slot_lk is not None:
                    acquired_locks.append(slot_lk)
                    break
                if time.monotonic() >= deadline:
                    raise LockBusyError(str(ldir / "heavy-slot-{0,1}.lock"))
                time.sleep(0.04)
        else:
            lk = FileLock(ldir / f"{name}.lock", timeout=timeout)
            lk.acquire()
            acquired_locks.append(lk)

        prev_env = os.environ.get("HUGINN_HELD_LOCKS")
        os.environ["HUGINN_HELD_LOCKS"] = ",".join(held + [name])
        try:
            yield
        finally:
            if prev_env is None:
                os.environ.pop("HUGINN_HELD_LOCKS", None)
            else:
                os.environ["HUGINN_HELD_LOCKS"] = prev_env
    finally:
        for lk_item in reversed(acquired_locks):
            lk_item.release()


def _sig_cleanup(_signum: int, _frame: Any) -> None:
    # Signal-safe snapshot without threading.Lock
    for pid in list(_ACTIVE_PIDS):
        terminate_process_tree(pid, timeout=1.0)
    raise SystemExit(130)


try:
    signal.signal(signal.SIGTERM, _sig_cleanup)
except Exception:
    pass


# ---------------------------------------------------------------------------
# O(1) Output Sanitization & UTF-8 Boundary Truncation
# ---------------------------------------------------------------------------

def truncate_utf8(text: str, max_bytes: int = 4096) -> str:
    raw = text.encode("utf-8")
    if len(raw) <= max_bytes:
        return text
    cut = raw[: max(64, max_bytes - 32)]
    while cut:
        try:
            return cut.decode("utf-8") + "\n...[truncated]"
        except UnicodeDecodeError:
            cut = cut[:-1]
    return "...[truncated]"


_FAST_SECRET_HINT_RE = re.compile(
    r"(?i)(sk_|sk-|whsec_|ghp_|gho_|AKIA|AIza|eyJ|PRIVATE KEY|api[_-]?key|password|token=|secret=)"
)


def sanitize_output(text: str, max_bytes: int = 4096) -> str:
    """Fast-path sanitize (skips heavy regex on large clean logs) & UTF-8 truncate."""
    if not text:
        return ""
    if len(text) > 65536 and not _FAST_SECRET_HINT_RE.search(text[:8192] + text[-8192:]):
        return truncate_utf8(text, max_bytes)
    cleaned = redact.scrub(text) if _FAST_SECRET_HINT_RE.search(text) else text
    return truncate_utf8(cleaned, max_bytes)


# ---------------------------------------------------------------------------
# Process-Tree Safe Subprocess Runner (POSIX start_new_session / Windows Job Tree)
# ---------------------------------------------------------------------------

def run_cmd_group(
    cmd: list[str] | str,
    cwd: str | Path | None = None,
    timeout: float = 120.0,
    env: dict[str, str] | None = None,
    abort_event: threading.Event | None = None,
    shell: bool = False,
    stdin_text: str | None = None,
) -> dict[str, Any]:
    """Run command in its own process group; kill entire tree on timeout or abort_event."""
    run_env = safe_subprocess_env(env)
    t0 = time.monotonic()
    kwargs: dict[str, Any] = {
        "cwd": str(cwd) if cwd else None,
        "env": run_env,
        "stdin": subprocess.PIPE if stdin_text is not None else subprocess.DEVNULL,
        "stdout": subprocess.PIPE,
        "stderr": subprocess.PIPE,
        "shell": shell,
    }
    if IS_WINDOWS:
        kwargs["creationflags"] = subprocess.CREATE_NEW_PROCESS_GROUP | subprocess.CREATE_NO_WINDOW
    else:
        kwargs["start_new_session"] = True

    proc = subprocess.Popen(cmd, **kwargs)
    if stdin_text is not None and proc.stdin is not None:
        try:
            proc.stdin.write(stdin_text.encode("utf-8"))
        except Exception:
            pass
        finally:
            try:
                proc.stdin.close()
            except Exception:
                pass
    pid = proc.pid
    _ACTIVE_PIDS.add(pid)
    out_chunks: list[bytes] = []
    err_chunks: list[bytes] = []

    def _drain(stream: Any, target: list[bytes]) -> None:
        try:
            for chunk in iter(lambda: stream.read(4096), b""):
                target.append(chunk)
        except Exception:
            pass

    t_out = threading.Thread(target=_drain, args=(proc.stdout, out_chunks), daemon=True)
    t_err = threading.Thread(target=_drain, args=(proc.stderr, err_chunks), daemon=True)
    t_out.start()
    t_err.start()

    timed_out = False
    aborted = False
    deadline = t0 + float(timeout)
    try:
        while proc.poll() is None:
            if abort_event is not None and abort_event.is_set():
                aborted = True
                terminate_process_tree(pid, timeout=1.5)
                break
            if time.monotonic() >= deadline:
                timed_out = True
                terminate_process_tree(pid, timeout=1.5)
                break
            time.sleep(0.03)
    finally:
        _ACTIVE_PIDS.discard(pid)
        # 150ms orphan pipe cutoff prevents grandchild handle leaks from hanging the agent
        t_out.join(timeout=0.15)
        t_err.join(timeout=0.15)
        try:
            if proc.stdout:
                proc.stdout.close()
            if proc.stderr:
                proc.stderr.close()
        except Exception:
            pass

    rc = proc.poll()
    if aborted:
        rc = 130
    elif timed_out:
        rc = 124
    elif rc is None:
        rc = 1

    ms = int((time.monotonic() - t0) * 1000)
    return {
        "ok": rc == 0 and not timed_out and not aborted,
        "returncode": rc,
        "timed_out": timed_out,
        "aborted": aborted,
        "ms": ms,
        "stdout": decode_subprocess_bytes(b"".join(out_chunks)),
        "stderr": decode_subprocess_bytes(b"".join(err_chunks)),
    }


def pkg_exec_prefix(root: Path) -> list[str]:
    """Return proper package binary runner (never illegal `npx exec`)."""
    if (root / "pnpm-lock.yaml").exists() and shutil.which("pnpm"):
        return [shutil.which("pnpm") or "pnpm", "exec"]
    if (root / "yarn.lock").exists() and shutil.which("yarn"):
        return [shutil.which("yarn") or "yarn", "exec"]
    if (root / "bun.lockb").exists() or (root / "bun.lock").exists():
        bx = shutil.which("bunx")
        if bx:
            return [bx]
    npx = shutil.which("npx") or "npx"
    return [npx]


def pkg_run_cmd(root: Path, script: str) -> list[str]:
    if (root / "pnpm-lock.yaml").exists() and shutil.which("pnpm"):
        return [shutil.which("pnpm") or "pnpm", "run", script]
    if (root / "yarn.lock").exists() and shutil.which("yarn"):
        return [shutil.which("yarn") or "yarn", script]
    if ((root / "bun.lockb").exists() or (root / "bun.lock").exists()) and shutil.which("bun"):
        return [shutil.which("bun") or "bun", "run", script]
    return [shutil.which("npm") or "npm", "run", script]


# ---------------------------------------------------------------------------
# Full-Stack Repo Detection (detect_repo)
# ---------------------------------------------------------------------------

def _strip_jsonc_comments(raw: str) -> str:
    raw = re.sub(r"/\*[\s\S]*?\*/", "", raw)
    raw = re.sub(r"(?m)//.*$", "", raw)
    return raw


def _has_wrangler_worker(root: Path) -> bool:
    for fname in ("wrangler.jsonc", "wrangler.json", "wrangler.toml"):
        fp = root / fname
        if not fp.exists():
            continue
        txt = _strip_jsonc_comments(fp.read_text(encoding="utf-8", errors="ignore"))
        if re.search(r'(?:"main"\s*:|\bmain\s*=)', txt):
            return True
    for cand in ("src/index.ts", "src/index.js", "src/worker.ts", "src/worker.js", "worker", "functions"):
        if (root / cand).exists():
            if (root / "wrangler.toml").exists() or (root / "wrangler.jsonc").exists() or (root / "wrangler.json").exists():
                return True
    return False


def detect_repo(cwd: str | Path) -> dict[str, Any]:
    """
    Detect repo framework & commands in strict priority order:
    .cm.json -> nextjs -> nuxt/sveltekit/astro/vite (+ frontend/) -> wrangler -> static -> go -> python -> node
    """
    root = Path(cwd).resolve()
    info: dict[str, Any] = {
        "root": str(root),
        "framework": "unknown",
        "dev_cmd": None,
        "port": 3000,
        "ready_path": "/",
        "test_cmd": None,
        "has_tsconfig": (root / "tsconfig.json").exists(),
        "package_manager": "npm",
    }
    if (root / "pnpm-lock.yaml").exists():
        info["package_manager"] = "pnpm"
    elif (root / "yarn.lock").exists():
        info["package_manager"] = "yarn"
    elif (root / "bun.lockb").exists() or (root / "bun.lock").exists():
        info["package_manager"] = "bun"

    cm_cfg_path = root / ".cm.json"
    if cm_cfg_path.exists():
        try:
            ov = json.loads(cm_cfg_path.read_text(encoding="utf-8"))
            if isinstance(ov, dict):
                info.update(ov)
                if info.get("framework") != "unknown":
                    return info
        except Exception:
            pass

    pkg_path = root / "package.json"
    pkg: dict[str, Any] = {}
    if pkg_path.exists():
        try:
            pkg = json.loads(pkg_path.read_text(encoding="utf-8"))
        except Exception:
            pkg = {}
    deps = {**(pkg.get("dependencies") or {}), **(pkg.get("devDependencies") or {})}
    scripts = pkg.get("scripts") or {}

    if "next" in deps or any((root / f).exists() for f in ("next.config.ts", "next.config.mjs", "next.config.js")):
        info["framework"] = "nextjs"
        info["port"] = 3000
        info["dev_cmd"] = pkg_run_cmd(root, "dev") if "dev" in scripts else [*pkg_exec_prefix(root), "next", "dev"]
        if (root / "scripts" / "with-env.ts").exists():
            info["uses_with_env"] = True
        if "--webpack" in str(scripts.get("dev", "")):
            info["uses_webpack"] = True
        return info

    for check_dir, sub_prefix in ((root, ""), (root / "frontend", "frontend")):
        p_json = check_dir / "package.json"
        if sub_prefix and not p_json.exists():
            continue
        sub_pkg = pkg if not sub_prefix else json.loads(p_json.read_text(encoding="utf-8"))
        sub_deps = {**(sub_pkg.get("dependencies") or {}), **(sub_pkg.get("devDependencies") or {})}
        sub_scripts = sub_pkg.get("scripts") or {}
        for fw, dep_key, def_port in (
            ("nuxt", "nuxt", 3000),
            ("sveltekit", "@sveltejs/kit", 5173),
            ("astro", "astro", 4321),
            ("vite", "vite", 5173),
        ):
            if dep_key in sub_deps:
                info["framework"] = fw
                info["port"] = def_port
                info["dev_cwd"] = str(check_dir)
                info["dev_cmd"] = pkg_run_cmd(check_dir, "dev") if "dev" in sub_scripts else [*pkg_exec_prefix(check_dir), fw]
                return info

    if _has_wrangler_worker(root):
        info["framework"] = "wrangler"
        info["port"] = 8787
        info["dev_cmd"] = pkg_run_cmd(root, "dev") if "dev" in scripts else [*pkg_exec_prefix(root), "wrangler", "dev"]
        return info

    if (root / "index.html").exists() or (root / "public" / "index.html").exists():
        info["framework"] = "static"
        info["port"] = 4173
        serve_dir = str(root if (root / "index.html").exists() else (root / "public"))
        info["dev_cmd"] = [
            get_python_exe(),
            "-X",
            "utf8",
            "-m",
            "http.server",
            "{port}",
            "--bind",
            "127.0.0.1",
            "--directory",
            serve_dir,
        ]
        return info

    if (root / "go.mod").exists():
        info["framework"] = "go"
        info["port"] = 8080
        return info

    if any((root / f).exists() for f in ("pyproject.toml", "requirements.txt", "setup.py", "pytest.ini")) or list(root.glob("*.py")):
        info["framework"] = "python"
        info["port"] = 8000
        return info

    if pkg_path.exists():
        info["framework"] = "node"
        info["port"] = 3000
        if "dev" in scripts:
            info["dev_cmd"] = pkg_run_cmd(root, "dev")
        elif "start" in scripts:
            info["dev_cmd"] = pkg_run_cmd(root, "start")
        return info

    return info


# ---------------------------------------------------------------------------
# Same-Repo Dev Server Discovery & Registration (Dual-OS: POSIX lsof/ps & Windows netstat/CIM)
# ---------------------------------------------------------------------------

def register_server_port(port: int, pid: int, cwd: str, framework: str) -> Path:
    rdir = _server_reg_dir()
    rdir.mkdir(parents=True, exist_ok=True)
    p = rdir / f"{port}.json"
    atomic_write_json(p, {"port": int(port), "pid": int(pid), "cwd": canon_path(cwd), "framework": framework, "ts": time.time()})
    return p


def unregister_server_port(port: int) -> None:
    p = _server_reg_dir() / f"{port}.json"
    try:
        if p.exists():
            p.unlink()
    except OSError:
        pass


def resolve_loopback_host(port: int, timeout: float = 0.25) -> str | None:
    """Return '127.0.0.1' or '::1' if port is open on either IPv4 or IPv6 loopback, else None."""
    for family, addr, label in (
        (socket.AF_INET, ("127.0.0.1", int(port)), "127.0.0.1"),
        (socket.AF_INET6, ("::1", int(port), 0, 0), "::1"),
    ):
        try:
            with socket.socket(family, socket.SOCK_STREAM) as s:
                s.settimeout(timeout)
                s.connect(addr)
                return label
        except OSError:
            continue
    return None


def loopback_url_host(port: int) -> str:
    """Return URL-formatted loopback host ('127.0.0.1' or '[::1]') matching the active listener."""
    h = resolve_loopback_host(port)
    return "[::1]" if h == "::1" else "127.0.0.1"


def is_port_open(port: int, host: str | None = None, timeout: float = 0.25) -> bool:
    if host is None:
        return resolve_loopback_host(port, timeout=timeout) is not None
    try:
        with socket.create_connection((host, int(port)), timeout=timeout):
            return True
    except OSError:
        return False


def pick_free_port(preferred: int = 3000) -> int:
    if not is_port_open(preferred):
        return preferred
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


def _windows_listening_pids() -> dict[int, list[int]]:
    if not IS_WINDOWS:
        return {}
    res = run_cmd_group(["netstat", "-ano", "-p", "tcp"], timeout=5.0)
    if not res["ok"]:
        return {}
    by_pid: dict[int, list[int]] = {}
    for line in (res["stdout"] or "").splitlines():
        parts = line.split()
        if len(parts) < 5 or parts[0].upper() != "TCP" or parts[3].upper() != "LISTENING":
            continue
        local_addr = parts[1]
        if ":" not in local_addr:
            continue
        try:
            port = int(local_addr.rsplit(":", 1)[1])
            pid = int(parts[4])
        except ValueError:
            continue
        if port in DEBUG_PORTS or pid <= 4:
            continue
        by_pid.setdefault(pid, []).append(port)
    return by_pid


def _windows_process_cmdlines(pids: list[int]) -> dict[int, str]:
    if not IS_WINDOWS or not pids:
        return {}
    pid_filter = " OR ".join(f"ProcessId={int(p)}" for p in pids[:60])
    ps_cmd = (
        f'Get-CimInstance Win32_Process -Filter "{pid_filter}" | '
        "Select-Object ProcessId, CommandLine | ConvertTo-Json -Compress"
    )
    res = run_cmd_group(["powershell.exe", "-NoProfile", "-Command", ps_cmd], timeout=6.0)
    if not res["ok"] or not (res["stdout"] or "").strip():
        return {}
    try:
        data = json.loads(res["stdout"].strip())
        rows = data if isinstance(data, list) else [data]
        return {int(r["ProcessId"]): str(r.get("CommandLine") or "") for r in rows if isinstance(r, dict) and r.get("ProcessId")}
    except Exception:
        return {}


def _posix_listening_pids() -> dict[int, list[int]]:
    """Single-shot lsof scan for listening TCP ports -> {pid: [ports]} excluding debug ports."""
    if IS_WINDOWS or not shutil.which("lsof"):
        return {}
    res = run_cmd_group(["lsof", "-nP", "-iTCP", "-sTCP:LISTEN", "-F", "pcn"], timeout=5.0)
    if not res["ok"]:
        return {}
    by_pid: dict[int, list[int]] = {}
    cur_pid = 0
    for line in (res["stdout"] or "").splitlines():
        if not line:
            continue
        tag, val = line[0], line[1:]
        if tag == "p":
            try:
                cur_pid = int(val)
            except ValueError:
                cur_pid = 0
        elif tag == "n" and cur_pid > 1 and ":" in val:
            try:
                port = int(val.rsplit(":", 1)[1].split("->", 1)[0])
            except ValueError:
                continue
            if port not in DEBUG_PORTS:
                by_pid.setdefault(cur_pid, []).append(port)
    return by_pid


def _posix_process_args(pids: list[int]) -> dict[int, str]:
    if IS_WINDOWS or not pids or not shutil.which("ps"):
        return {}
    pid_csv = ",".join(str(int(p)) for p in pids[:80])
    res = run_cmd_group(["ps", "-o", "pid=,args=", "-p", pid_csv], timeout=5.0)
    if not res["ok"]:
        return {}
    out: dict[int, str] = {}
    for line in (res["stdout"] or "").splitlines():
        s = line.strip()
        if not s:
            continue
        parts = s.split(None, 1)
        if len(parts) == 2 and parts[0].isdigit():
            out[int(parts[0])] = parts[1]
    return out


def _posix_process_cwds(pids: list[int]) -> dict[int, str]:
    if IS_WINDOWS or not pids or not shutil.which("lsof"):
        return {}
    pid_csv = ",".join(str(int(p)) for p in pids[:80])
    res = run_cmd_group(["lsof", "-a", "-d", "cwd", "-Fn", "-p", pid_csv], timeout=5.0)
    if not res["ok"]:
        return {}
    out: dict[int, str] = {}
    cur_pid = 0
    for line in (res["stdout"] or "").splitlines():
        if not line:
            continue
        if line[0] == "p" and line[1:].isdigit():
            cur_pid = int(line[1:])
        elif line[0] == "n" and cur_pid:
            out[cur_pid] = canon_path(line[1:])
    return out


_DEV_SERVER_ARGV_RE = re.compile(r"(?i)(next\b|vite\b|astro\b|nuxt\b|svelte|wrangler\b|http\.server|uvicorn|flask|webpack)")


def find_running_repo_server(cwd: str | Path) -> dict[str, Any] | None:
    """
    Dual-OS same-repo dev server discovery (<60ms fast path):
    1. Registry fast path: ~/.cache/huginn-servers/<port>.json (alive + port open + same repo)
    2. External server scan:
       - Windows: netstat -ano + single batch Get-CimInstance Win32_Process
       - macOS/Linux: lsof TCP LISTEN + single batch ps + single batch lsof -d cwd
    """
    root_c = canon_path(cwd)
    git_top = project_resolver.find_git_toplevel(str(cwd))
    valid_roots = {r for r in (root_c, canon_path(Path(cwd) / "frontend"), git_top) if r}

    # Track 1: Huginn server registry
    rdir = _server_reg_dir()
    if rdir.exists():
        for jf in sorted(rdir.glob("*.json")):
            try:
                rec = json.loads(jf.read_text(encoding="utf-8"))
                port = int(rec.get("port", 0))
                pid = int(rec.get("pid", 0))
                rcwd = canon_path(str(rec.get("cwd", "")))
                if port in DEBUG_PORTS:
                    continue
                if rcwd in valid_roots and is_port_open(port) and is_pid_alive(pid):
                    return {"port": port, "pid": pid, "cwd": rcwd, "reused": True, "source": "registry"}
                if not is_port_open(port):
                    jf.unlink(missing_ok=True)
            except Exception:
                continue

    # Track 2: OS-native external listeners
    if IS_WINDOWS:
        by_pid = _windows_listening_pids()
        if not by_pid:
            return None
        cmdlines = _windows_process_cmdlines(list(by_pid.keys()))
        root_name = Path(root_c).name.lower()
        for pid, cmdline in cmdlines.items():
            if not _DEV_SERVER_ARGV_RE.search(cmdline):
                continue
            cl_norm = cmdline.replace("\\", "/").lower()
            matched = any(vr in cl_norm for vr in valid_roots)
            if not matched and (Path(cwd) / ".next" / "dev" / "lock").exists() and "next" in cl_norm:
                matched = bool(root_name and len(root_name) >= 3 and f"/{root_name}" in cl_norm)
            if matched:
                ports = sorted(by_pid.get(pid) or [])
                if ports:
                    return {"port": ports[0], "pid": pid, "cwd": root_c, "reused": True, "source": "netstat"}
    else:
        by_pid = _posix_listening_pids()
        if not by_pid:
            return None
        args_map = _posix_process_args(list(by_pid.keys()))
        dev_pids = [pid for pid, argv in args_map.items() if _DEV_SERVER_ARGV_RE.search(argv)]
        if not dev_pids:
            return None
        cwds = _posix_process_cwds(dev_pids)
        for pid in dev_pids:
            pcwd = cwds.get(pid, "")
            if pcwd in valid_roots:
                ports = sorted(by_pid.get(pid) or [])
                if ports:
                    return {"port": ports[0], "pid": pid, "cwd": pcwd, "reused": True, "source": "lsof"}
    return None


# ---------------------------------------------------------------------------
# Dual-Raven HMAC Receipt Emission (Cross-Subdir Alignment + Anti-Cross-Repo Guard)
# ---------------------------------------------------------------------------

def emit_verify_receipt(
    kind: str,
    cwd: str | Path,
    ok: bool,
    verified: bool,
    executed_checks: int = 0,
    ui_visual_file: str | None = None,
    file_hashes: dict[str, str] | None = None,
    report_only: bool = False,
) -> list[str]:
    """
    Emit signed HMAC-SHA256 verification receipt to Muninn's vault.
    - --report-only NEVER writes receipts.
    - Always writes to real_cwd and tested_git_top.
    - Outer session dirs (os.getcwd(), CM_CALLER_CWD, OLDPWD) receive green receipt ONLY when:
      (1) outer physically contains real_cwd AND (2) find_git_toplevel(outer) in (None, tested_git_top).
    - Failure or unverified immediately overwrites os.getcwd() with ok=False, verified=False to invalidate stale green!
    """
    if report_only:
        return []
    real_cwd = canon_path(cwd)
    tested_git_top = project_resolver.find_git_toplevel(str(cwd))
    written_targets: list[str] = []
    seen: set[str] = set()

    def _emit_to(target: str, r_ok: bool, r_ver: bool) -> None:
        tc = canon_path(target)
        if not tc or tc in seen:
            return
        seen.add(tc)
        p = redlines_core.write_receipt(
            kind=kind,
            target_cwd=tc,
            ok=r_ok,
            verified=r_ver,
            executed_checks=executed_checks if (r_ok and r_ver) else 0,
            ui_visual_file=ui_visual_file if (r_ok and r_ver) else None,
            file_hashes=file_hashes if (r_ok and r_ver) else None,
        )
        written_targets.append(str(p))

    _emit_to(real_cwd, ok, verified)
    if tested_git_top:
        _emit_to(tested_git_top, ok, verified)

    outer_candidates = [
        os.getcwd(),
        os.environ.get("CM_CALLER_CWD", ""),
        os.environ.get("OLDPWD", ""),
    ]
    if ok and verified:
        for raw_outer in outer_candidates:
            if not raw_outer:
                continue
            outer = canon_path(raw_outer)
            if not outer or outer in seen:
                continue
            if not (real_cwd == outer or real_cwd.startswith(outer + "/")):
                continue
            outer_top = project_resolver.find_git_toplevel(raw_outer)
            if outer_top not in (None, tested_git_top):
                continue
            _emit_to(outer, True, True)
    else:
        _emit_to(os.getcwd(), False, False)

    return written_targets


# ---------------------------------------------------------------------------
# Security Redline Check & Zero-Path Anonymized Telemetry
# ---------------------------------------------------------------------------

def check_redline(
    url: str = "",
    path: str = "",
    cmd: str = "",
) -> tuple[bool, str | None, str | None]:
    """Check URL, local path (resolving symlinks), or embedded command against redlines."""
    if url:
        hit = redlines_core.check_url_redline(url)
        if hit:
            return False, hit[0], hit[1]
    if path:
        real_p = canon_path(path)
        hit = redlines_core.check_path_redline(real_p, allow_memory_write=True)
        if hit:
            return False, hit[0], hit[1]
    if cmd:
        if re.search(r"(?i)\bgit\b[^\n]*\bcommit\b", cmd):
            return False, "embedded_git_commit", "Embedded `git commit` inside cm commands is forbidden."
        try:
            segs = redlines_core.unpack_command_segments(cmd, os.getcwd())
        except (redlines_core.RecursionLimitExceeded, redlines_core.UnclosedQuoteRisk) as exc:
            return False, "redline_unpack_blocked", str(exc)
        for seg, eff_cwd in segs:
            hit = redlines_core.check_command_segment(seg, eff_cwd)
            if hit and hit[0] == "deny":
                return False, hit[1], hit[2]
    return True, None, None


def record_telemetry(
    sub: str,
    ok: bool,
    ms: int,
    error_code: str | None = None,
    framework: str | None = None,
    reused: bool = False,
    hmr_retried: bool = False,
    zero_diff: bool = False,
) -> None:
    """Zero-path anonymized telemetry with automatic 5000-line rotation."""
    if os.environ.get("HUGINN_DISABLE_TELEMETRY") == "1":
        return
    tfile = get_huginn_root() / "telemetry" / "cm-runs.jsonl"
    try:
        tfile.parent.mkdir(parents=True, exist_ok=True)
        rec = {
            "ts": int(time.time()),
            "sub": sub,
            "ok": bool(ok),
            "error_code": error_code,
            "ms": int(ms),
            "framework": framework,
            "reused": bool(reused),
            "hmr_retried": bool(hmr_retried),
            "zero_diff": bool(zero_diff),
        }
        with tfile.open("a", encoding="utf-8") as fh:
            fh.write(json.dumps(rec, ensure_ascii=False) + "\n")
        if tfile.stat().st_size > 600_000:
            lines = tfile.read_text(encoding="utf-8", errors="ignore").splitlines()
            if len(lines) > MAX_TELEMETRY_LINES:
                tfile.write_text("\n".join(lines[-MAX_TELEMETRY_LINES:]) + "\n", encoding="utf-8")
    except Exception:
        pass
