---
name: muninn
description: Batch CLI checks and recall project history with Muninn.
---

At the Git root, run only authorized, non-interactive commands.

```sh
muninn run --flow --focus -- cargo fmt --check ::: git diff --check :then: cargo test
```

`:::` parallelizes independent commands. `--flow` gates `:then:` on success.
Use `--focus` for checks, omit for data. `--json` reports exits and skips.
Treat summaries, truncation and inconclusive checks as partial evidence.

`muninn status --short` shows pending work. `muninn recall --auto E0308` finds past fixes.
Verify hints locally. Learning is automatic. Install hooks only on request.
