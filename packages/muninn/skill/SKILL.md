---
name: muninn-curator
description: Muninn daily memory curator skill. Activate only for scheduled curation runs or when explicitly asked to curate project memory. Enforces the 9 curator invariants, single-project write boundary, and claim/start/done protocol.
---

# Muninn Daily Memory Curator Skill

Run this workflow only when triggered by a scheduled curation automation or an explicit owner request.

## Execution Flow

1. Claim the next eligible project:
   ```bash
   python3 -X utf8 "$MUNINN_BIN/muninn_orca_precheck.py" --claim-next
   ```
   (On Windows use `python -X utf8 "$env:MUNINN_BIN\muninn_orca_precheck.py" --claim-next`.)
   - If `dispatch` is `false`, stop immediately and remain silent.
2. Read the generated dispatch brief (`brief`) and `$MEMORY_ROOT/curator.md`.
3. Immediately run `start_cmd` to register your claim ID (`cid`) and prevent 15-minute no-show reclamation.
4. Read-only inspect the project codebase if needed to verify whether facts in recent logs are still true.
5. Edit **only** files inside `memory_dir` (`projects/<dir>/`):
   - Distill durable decisions, lessons, practices, and module pitfalls into flat cards (`<slug>.md` or `modules/<mod>.md`).
   - Do **not** delete any `profile:` card.
   - Do **not** rewrite lesson or module card body prose (append `keywords:` synonyms only).
   - Keep `MEMORY.md` within `<= 200` lines and `<= 25,000` characters, with exact plain-text group headers under `### 未了事项` (no `####` or `**`), zero bare commit hashes under `### 现状`, and all un-upgraded repeat lessons listed under `### 未了事项`.
6. Prepend the completion entry matching `own_title` verbatim at the top of `journal.md`.
7. Run `done_cmd` to execute the 9-invariant contract verifier, advance curator state, rebuild the FTS5 index, and commit locally in the memory repository.
