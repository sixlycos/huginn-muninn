# Security & Privacy Model

## 1. Hard Sovereignty Boundaries

- **Pure-Rust, zero `unsafe`**: All workspace crates enable `#![forbid(unsafe_code)]`.
- **Hands off remote workflows**: `muninn` never intercepts, wraps, or prompts on `git push`, `ssh`, `gh`, `wrangler`, or deployment commands.
- **Strictly local destructive command safety**: `muninn-rules` checks only local catastrophic commands (e.g., filesystem root wipes, hard working-tree resets, writing live private keys/API tokens into tracked files).
- **100% offline runtime & zero daemons**: `muninn hook` executes synchronously on demand and exits immediately; no background network calls or resident servers.

## 2. Per-Worktree State & Secret Redaction

- Worktree state is stored locally under `<git-dir>/muninn/` (`writes.json`, `failures.json`, `denials.json`, `reverts.json`, `pin.json`, `delivered.json`, `pin_delivered.json`, `timeline.json`, `cochange.bin`, `index.bin`) and is never staged into commits.
- Recorded shell command failures (`failures.json`) scrub common secret patterns (tokens, bearer headers, key-value credentials, PEM blocks) before persisting or injecting into a new session's blackbox.
- Automatic hook snapshots skip untracked files larger than 1 MiB and never push refs to any remote.

## 3. Secret Scanning in CI

This repository runs `gitleaks/gitleaks-action@v2` in GitHub Actions (`.github/workflows/ci.yml`) to prevent hardcoded secrets or personal credentials from entering Git history.

## 4. Reporting Vulnerabilities

If you find a safety bypass, state-isolation bug, or secret-redaction leak, please open a minimal proof-of-concept issue or private security advisory with the exact hook payload and expected vs. actual output.
