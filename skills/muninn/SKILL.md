---
name: muninn
description: Batch commands and recall verified fixes.
---

At the Git root, authorize each command. Up to 16, non-interactive.

```sh
muninn run --limit 256 -- git status -sb ::: git diff --stat
muninn run --flow --focus -- cargo fmt --check ::: git diff --check :then: cargo test
```

`:::` runs in parallel. `--flow` gates `:then:` on success.
Use `--focus` for checks, plain previews for data. `--json` gives exits and skips.
Git `visible_lines` / `total_lines` count complete rows when known.
Truncated output cannot prove absence. Never expand or retry without approval.

`muninn status --short` shows pending work. Verify `muninn recall --auto E0308` hints locally.
Install hooks only on request. After 4.x, each auto test needs a fresh passing trial and explicit approval.
