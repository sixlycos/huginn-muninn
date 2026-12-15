---
name: muninn
description: Code slices, affected tests, batch commands and twin contracts.
---

Start at the Git root:

```sh
muninn slice SYMBOL_OR_PATH
muninn verify --json
muninn contract check
muninn impact --commits 10
```

Slice shows code, types, callers and tests. Inferred links are hints.
Verify runs affected checks or reuses proofs. Preserve project setup and report gaps.
Exit 0 includes preflight, checks only or no linked tests. Exit 4 means a named test lacks evidence. Failures take priority (1).
`contract export` lists candidates. Only use `contract twin ... --shared` with explicit owner approval.

Batch up to 16 non-interactive commands:

```sh
muninn run --limit 256 -- git status -sb ::: git diff --stat
muninn run --flow --focus -- cargo fmt --check :then: cargo test
```
