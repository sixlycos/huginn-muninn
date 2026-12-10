---
name: muninn-curator
description: Muninn on-demand & scheduled memory curator skill. Activate when the user asks to curate/organize project memory (`muninn curate`) or during scheduled `[MUNINN-CURATOR-AUTO]` runs. Enforces the 9 curator invariants, single-project write boundary, and claim/start/done protocol.
---

# Muninn Memory Curator Skill (On-Demand & Scheduled)

Curate project memory **on demand** whenever the user asks (no background cron required), or during optional scheduled `[MUNINN-CURATOR-AUTO]` runs.

## Execution Flow

1. Claim an on-demand curation lease for the target project (or next eligible project):
   ```bash
   muninn curate --json
   # Target a specific project or force an immediate pass even with 0 new logs:
   muninn curate --project <project-slug> --force --json
   ```
   *(Fallback if `muninn` shim is not yet on `PATH`: `python3 -X utf8 "$MUNINN_BIN/muninn_cli.py" curate --json`, or `python` on Windows.)*
   - If `dispatch` is `false` (and the user did not request `--force`), report that memory is already clean and stop.
2. Read the generated dispatch brief (`brief`) and `curator.md` in the memory vault.
3. Immediately run `start_cmd` to activate your 30-minute curation lease (`cid`).
4. Read-only inspect the project codebase if needed to verify whether facts in recent logs are still current.
5. Edit **only** files inside `memory_dir` (`projects/<dir>/`):
   - Distill durable decisions, lessons, practices, and module pitfalls into flat cards (`<slug>.md` or `modules/<mod>.md`).
   - Do **not** delete any `profile:` card.
   - Do **not** rewrite lesson or module card body prose (append `keywords:` synonyms only).
   - Keep `MEMORY.md` within `<= 200` lines and `<= 25,000` characters, with exact plain-text group headers under `### 未了事项` (no `####` or `**`), zero bare 7-40 hex commit hashes under `### 现状`, and all un-upgraded repeat lessons listed under `### 未了事项`.
6. Prepend the completion entry matching `own_title` verbatim at the top of `journal.md`.
7. Run `done_cmd` to execute the 9-invariant contract verifier, advance curator state, rebuild the SQLite FTS5 index, and commit locally in the memory repository.
