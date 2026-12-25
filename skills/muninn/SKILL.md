---
name: muninn
description: Code context, affected checks, local review and batch commands.
---

Choose at the Git root. Keep project rules and required checks.

- Known edit and test? Use the project command directly.
- Unclear callers or scope? `muninn slice SYMBOL_OR_PATH` shows code, callers and tests.
- Check affected work with `muninn verify` (`--fast` previews only; avoid running both).
- Inspect gaps and locale hints. Exit 0 can mean no tests; 4 means missing evidence; 1 is failure.
- Inferred links are advisory. `contract export` lists candidates; `--shared` needs owner approval.
- Recall or curate memories with `muninn cortex` (`list`, `search`, `pin`, `drop`, `prune`, `dashboard`).

Batch independent reads:

```sh
muninn run --limit 256 -- git status -sb ::: git diff --stat
```
