---
name: muninn
description: Code context, affected checks, local review and batch commands.
---

Choose at the Git root. Keep project rules and required checks.

- Known edit and test? Use the project command directly.
- Unclear callers or scope? `muninn slice SYMBOL_OR_PATH` shows code, callers and tests.
- To check affected work, run `muninn verify`. Use `muninn verify --fast` only for a preview without running tests. Avoid doing both routinely.
- Inspect gaps and locale hints. Exit 0 can mean no tests. Exit 4 means missing named evidence. Failures take priority (1).
- Inferred links are advisory. `contract export` lists candidates. `contract twin ... --shared` needs explicit owner approval.
- When asked to recall, audit, pin, delete or clean up cross-project memories, use `muninn cortex` (`list`, `search <query>`, `pin <id>`, `drop <id>`, `prune`, `dashboard <file.html>`).

Batch independent reads:

```sh
muninn run --limit 256 -- git status -sb ::: git diff --stat
```
