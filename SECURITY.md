# Security & Privacy Model

## 1. Hard Sovereignty Boundaries

- **Pure-Rust, zero `unsafe`**: All workspace crates enable `#![forbid(unsafe_code)]`.
- Treat every program supplied to `muninn run` as a separate permission decision, including later `:then:` groups. Children inherit the caller's environment and privileges. The runner provides no sandbox or timeout. On Windows it may resolve `npm.cmd`, `pnpm.cmd` or `yarn.cmd` from absolute PATH entries if the executable is missing and arguments use a restricted character set. Review the local package scripts.
- Command previews may contain sensitive data. `--focus` selects relevant lines and can fall back to raw excerpts. It does not redact output. The runner keeps no log files. A historical hint grants no permission to edit or execute anything.
- **Strictly local destructive command safety**: `muninn-rules` checks only local catastrophic commands (e.g., filesystem root wipes, hard working-tree resets, writing live private keys/API tokens into tracked files).
- **100% offline runtime & zero daemons**: `muninn hook` executes synchronously on demand and exits immediately; no background network calls or resident servers.

## 2. Per-Worktree State & Secret Redaction

- Worktree state is stored locally under `<git-dir>/muninn/` (`writes.json`, `failures.json`, `denials.json`, `reverts.json`, `pin.json`, `delivered.json`, `pin_delivered.json`, `timeline.json`, `cochange.bin`, `index.bin`) and is never staged into commits.
- Recorded shell command failures (`failures.json`) scrub common token, bearer and key-value patterns. This is best effort. Host tools, shell history and installed hooks may record commands independently.
- Explicit project facts live in `<common-git-dir>/muninn/memory/`, shared by worktrees. Explicit `--global` facts live in `~/.muninn/memory/` (or the configured Muninn home) and can appear in any local project. The CLI rejects common credential patterns on save. Keep secrets out of keys, facts and arguments.
- `current.json` and `archive/*.json` are local plaintext. Archiving retires a fact from automatic recall and preserves the original. Removing hooks leaves these records intact. Hooks compare prompt text in memory and persist a delivery digest, never the prompt. A matching fact can become visible to the IDE and its model.
- Automatic learning uses separate plaintext `learned.json` files in the same two memory directories. Project records can contain hashed session, worktree and file identifiers, relative source/test names, locations, compiler codes, exit codes, standard commands, [focused Cargo test commands](./crates/muninn-cli/src/memory/target.rs) including package and target names, timestamps and revisions. Local recovery checks read the named source file (up to 300 KiB) to compare content hashes and inspect syntax. Raw logs, prompts, source text, patches and arbitrary command lines stay out of these files. The worktree failure ledger is separate.
- By default, compatible projects on this machine can reuse confirmed [standard commands](./crates/muninn-cli/src/memory/recipe.rs) and compiler rechecks. Two matching recoveries can also share a [known type pair](./crates/muninn-cli/src/diagnostic.rs) and an [allowlisted edit](./crates/muninn-cli/src/memory/repair.rs) such as `String(x)`. The shared automatic file contains evidence and revision metadata, never project paths, file hashes, identifiers from source or test names. Hooks may expose a matching hint to the host and its model.
- `demo --html` uses isolated examples. `recall --html` writes a local snapshot only to a new HTML file. It can include relative paths, compiler sites, check history, abstract edits and timestamps. It omits manual notes, raw logs, source text and digests. Review it before sharing or adding it to version control. The file remains readable even if the source records later expire.
- Set `MUNINN_LEARN=project` in the calling process to prevent reading or updating shared automatic records, or `MUNINN_LEARN=off` to disable automatic learning and retrieval. These controls preserve existing data, manual notes and worktree signals. Uninstalling hooks leaves the standalone runner available.
- Automatic hook snapshots skip untracked files larger than 1 MiB and never push refs to any remote.

## 3. Secret Scanning in CI

This repository runs `gitleaks/gitleaks-action@v2` in GitHub Actions (`.github/workflows/ci.yml`) to prevent hardcoded secrets or personal credentials from entering Git history.

## 4. Reporting Vulnerabilities

If you find a safety bypass, state-isolation bug, or secret-redaction leak, please open a minimal proof-of-concept issue or private security advisory with the exact hook payload and expected vs. actual output.
