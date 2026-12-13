# Security & Privacy Model

## 1. Hard Sovereignty Boundaries

- **Pure-Rust, zero `unsafe`**: All workspace crates enable `#![forbid(unsafe_code)]`.
- Hooks leave pushes, SSH and deployments under the developer's control. Treat `muninn run` as permission to run each supplied program. Do not blanket-approve the runner in an IDE. It inherits the calling user's environment and privileges and provides no sandbox or timeout. Command output can contain sensitive data. The runner does not save logs or redact its previews.
- **Strictly local destructive command safety**: `muninn-rules` checks only local catastrophic commands (e.g., filesystem root wipes, hard working-tree resets, writing live private keys/API tokens into tracked files).
- **100% offline runtime & zero daemons**: `muninn hook` executes synchronously on demand and exits immediately; no background network calls or resident servers.

## 2. Per-Worktree State & Secret Redaction

- Worktree state is stored locally under `<git-dir>/muninn/` (`writes.json`, `failures.json`, `denials.json`, `reverts.json`, `pin.json`, `delivered.json`, `pin_delivered.json`, `timeline.json`, `cochange.bin`, `index.bin`) and is never staged into commits.
- Recorded shell command failures (`failures.json`) scrub common token, bearer and key-value patterns. This is best effort. Host tools, shell history and installed hooks may record commands independently.
- Explicit project facts live in `<common-git-dir>/muninn/memory/`, shared by worktrees. Explicit `--global` facts live in `~/.muninn/memory/` (or the configured Muninn home) and can appear in any local project. The CLI rejects common credential patterns on save. Keep secrets out of keys, facts and arguments.
- `current.json` and `archive/*.json` are local plaintext. Archiving retires a fact from automatic recall and preserves the original. Removing hooks leaves these records intact. Hooks compare prompt text in memory and persist a delivery digest, never the prompt. A matching fact can become visible to the IDE and its model.
- Automatic learning uses separate plaintext `learned.json` files in the same two memory directories. The project file can contain a session digest, relative source/test names, compiler codes, standard commands, timestamps and revisions. The learner never copies raw logs, prompts, patches or arbitrary command lines. The existing worktree failure ledger is separate.
- By default, only confirmed commands from a [fixed list](./crates/muninn-cli/src/memory/recipe.rs) and matching Rust or TypeScript diagnostic codes can enter the shared file with evidence and revision metadata. The destination must match the project type. A package script can execute different code in each checkout. Treat suggestions as history and review commands locally. Muninn never runs a suggestion automatically.
- Set `MUNINN_LEARN=project` in the calling process to prevent reading or updating shared automatic records, or `MUNINN_LEARN=off` to disable automatic learning and retrieval. These controls preserve existing data, manual notes and worktree signals. Uninstalling hooks leaves the standalone runner available.
- Automatic hook snapshots skip untracked files larger than 1 MiB and never push refs to any remote.

## 3. Secret Scanning in CI

This repository runs `gitleaks/gitleaks-action@v2` in GitHub Actions (`.github/workflows/ci.yml`) to prevent hardcoded secrets or personal credentials from entering Git history.

## 4. Reporting Vulnerabilities

If you find a safety bypass, state-isolation bug, or secret-redaction leak, please open a minimal proof-of-concept issue or private security advisory with the exact hook payload and expected vs. actual output.
