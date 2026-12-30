---
name: muninn
description: Code context, affected checks, local memory vault, Merkle undo and batch commands.
---

Choose at the Git root. Keep project rules and required checks.

- Known edit and test? Run the project command or `h` (`check`, `test`, `build`).
- Unclear callers? `muninn slice SYMBOL_OR_PATH` shows code, types, callers and tests.
- Verify affected work with `muninn verify` (`--fast` previews only). Exit 0 may mean no tests; 4 means missing evidence; 1 is failure.
- Markdown memory vault: `muninn memory` (`status`, `search`, `show`, `upsert`, `validate`).
- Cross-project genes: `muninn cortex` (`list`, `search`, `pin`, `drop`, `prune`, `dashboard`).
- Local undo: `muninn checkpoint`, `timeline`, `undo`, `redo`.

```sh
muninn run --limit 256 -- git status -sb ::: git diff --stat
```
