# Architecture Reference

This document details the engineering invariants behind **Huginn & Muninn**.

---

## 1. Dual-Raven Verification Receipt Handshake

### Vault & Key Material
- Directory: `~/.cache/muninn-receipts/` (`0o700`, override with `MUNINN_RECEIPT_DIR`), unconditionally blocked from all AI read/write/shell tools by `redlines_core.py`.
- Key: `.key` (`0o600`), 32 random bytes generated via `secrets.token_bytes(32)`.
- Receipt path: `latest-<kind>-<cwd_tag>.json`, where `kind` is `check | ui | server` and `cwd_tag = sha1(canon_path(target_cwd)).hexdigest()[:12]`.

### Signed Payload Schema
```json
{
  "payload": {
    "kind": "check",
    "cwd": "/abs/canonical/repo",
    "ok": true,
    "verified": true,
    "ts": 1765320012.345,
    "pid": 48291,
    "executed_checks": 2,
    "ui_visual_file": "/optional/chat-scratch/cm-compare-a1b2c3.html"
  },
  "sig": "<64-hex HMAC-SHA256 over canonical sorted compact JSON>"
}
```

### Cross-Subdir Alignment & Anti-Cross-Repo Isolation
When `cm` runs inside a subdirectory `real_cwd` of a Git repository `tested_git_top`:
1. Receipts are always written for `real_cwd` and `tested_git_top`.
2. Outer session directories (`os.getcwd()`, `CM_CALLER_CWD`, `OLDPWD`) receive a green receipt **only if**:
   - `outer` physically contains `real_cwd`, **and**
   - `find_git_toplevel(outer) in (None, tested_git_top)` (prevents passing tests in `/tmp/demo` or `RepoB` from stamping an outer `RepoA`).
3. Failed or unverified runs (`--before`, `0` changed files, `--help`) overwrite caller `cwd` with `ok: false, verified: false`, immediately invalidating stale green receipts. `--report-only` never writes receipts.

### Lifecycle Enforcement (`PostToolUse` -> `PreToolUse`)
1. **Edit invalidation**: Editing a code file records its real disk `SHA-256` in `edited_files[fp]` and removes `fp` from `verified_hashes`. UI extensions also timestamp `ui_edited_files[fp]`.
2. **Stamping**: Successful `cm check|ui|server` triggers `read_latest_verified_receipt(..., max_age_sec=300)` using `hmac.compare_digest`. Valid receipts stamp current disk hashes into `verified_hashes` (and record `ui_visual_file` if `<=512KB`).
3. **Commit gate**: `muninn_guard.py` intercepts `git commit`, computes the intersection of `edited_files` and explicit commit targets (supporting concurrent multi-session commits in one repo), and denies commits if any target's disk `SHA-256 != verified_hashes[fp]` or if an edited UI file lacks a fresher `<512KB` visual comparison HTML.

---

## 2. Huginn (`cm`) Execution Core

- **Strict Subcommand Vocabulary**: Guessed aliases (`test`, `verify`, `tsc`, `shot`, `dev`, `probe`, `prose`, `run`) exit `2` with a single-line hint instead of silently aliasing, ensuring `muninn_post_tool.py` always sees canonical subcommand names.
- **3-Tier Ordered Concurrency Slot Locks**: `L1 heavy-check -> L2 dev-server -> L3 webkit` via `~/.cache/huginn-locks/*.lock`. Re-entrant within the same level via `HUGINN_HELD_LOCKS`; acquiring a lower level while holding a higher level raises `LockOrderError`.
- **Full-Stack Repo Detection**: `.cm.json` -> `nextjs` -> `nuxt/sveltekit/astro/vite` (including `frontend/`) -> `wrangler` (checked before `static` so full-stack Workers with `public/index.html` are never misclassified) -> `static` -> `go` -> `python` -> `node`.
- **0-Test Static Fallback**: Repos without matching unit tests run targeted static validation (`tsc --noEmit`, `py_compile`, `node --check`, `go vet`, `json.load`) so small repos still get a real verification receipt.
- **Fast-Fail Server Probes**: After TCP bind, consecutive `4xx` responses (2x) fail fast with `READY_ROUTE_404`/`4XX` and consecutive `5xx` responses (3x) fail fast with `COMPILE_OR_RUNTIME_ERROR`.

---

## 3. Muninn Memory Vault & Guard

### Vault Layout
```text
<MEMORY_ROOT>/
├── curator.md
├── projects/<dir>/
│   ├── MEMORY.md          # <=200 lines & <=25,000 chars; <!-- auto:cards --> + ## 简报
│   ├── journal.md         # Reverse-chronological 14-day rolling log
│   ├── <slug>.md          # Flat cards (决策 / 教训 / 做法 / 参考)
│   ├── modules/<mod>.md   # Path-bound module pitfall cards (L1 read / L2 blind-edit guard)
│   └── archive/YYYY-MM.md # Auto-archived logs >14 days old (searchable at 0.5x weight)
└── .config/
    ├── muninn.json        # Budget & lifecycle config
    ├── policy.json        # Machine-local private redlines (never committed publicly)
    ├── projects.json      # Cross-repo registry (deepest prefix -> worktree -> git remote -> outer)
    ├── muninn-bots.json   # Strict / advisory / curator bot sandboxes
    ├── index.sqlite       # SQLite FTS5 v5 (WAL + contentless_delete + zlib 600-char previews)
    ├── curator-state.json # Claim / start / done / noshow / stuck state machine
    └── muninn-friction.jsonl
```

### 9 Curator Invariants (`curator_contract.py`)
1. Single-project write boundary (`projects/<dir>/` only).
2. Zero deletion of `profile:` cards.
3. No body rewrites on lesson or module cards (only synonym additions in `keywords:`).
4. `MEMORY.md` strictly within `<=200` lines and `<=25,000` characters.
5. No bare 7–40 char git commit hashes inside `### 现状`.
6. Plain-text pending group headers under `### 未了事项` (no `####` or `**` decoration).
7. Every un-upgraded repeat lesson must appear under `### 未了事项`.
8. Exact `own_title` match at the top of `journal.md`.
9. Superseded claim IDs (`cid`) cannot finalize handoff.

---

## 4. Dual-OS Compatibility Matrix (`platform_compat.py`)

| Primitive | macOS / Linux (POSIX) | Windows 11 (PowerShell 5.1 + Node 22) |
|---|---|---|
| Canonical paths | `realpath` + `/` | `realpath` + `normcase` + `/` |
| Exclusive locks | `fcntl.flock(LOCK_EX \| LOCK_NB)` | 1-byte `msvcrt.locking` on offset 0 + sidecar `.holder.json` |
| Process tree kill | `start_new_session` + `killpg(SIGTERM -> SIGKILL)` | `CREATE_NEW_PROCESS_GROUP` + `taskkill /F /T /PID` |
| Dev server scan | Registry + single `lsof` + `ps` + `lsof -d cwd` | Registry + `netstat -ano` + batch `Get-CimInstance Win32_Process` |
| Scheduler audit | `launchctl list` | `schtasks /Query /FO CSV /NH` |
| SQLite rebuild | `sqlite3.Connection.backup()` | `sqlite3.Connection.backup()` (avoids locked `os.replace`) |
| Orca CLI spawn | Direct binary (`/Applications/Orca.app/.../orca`) | Direct `orca.exe` / `python.exe` (avoids Node 22 `.cmd` `EINVAL`) |
