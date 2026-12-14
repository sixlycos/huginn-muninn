---
name: muninn
description: Run multiple CLI commands in one tool call and recall verified fixes.
---

At the Git root, batch up to 16 non-interactive commands. Authorize each one.

```sh
muninn run --limit 256 -- git status -sb ::: git diff --stat ::: git log -1 --oneline
muninn run --flow --focus -- cargo fmt --check ::: git diff --check :then: cargo test
```

`:::` runs independent commands in parallel (4 workers by default). `--flow` gates `:then:` on success.
For data, use `--limit` (bytes per command). For checks, use `--focus`. `--json` reports exits and skips.
Treat summaries, truncation and inconclusive checks as partial evidence.

`muninn status --short` shows pending work. `muninn recall --auto E0308` finds past fixes.
Verify hints locally. Learning is automatic. Install hooks only on request.
