---
name: muninn
description: Causal code slices, affected-cone verify, batch commands, and twin contracts.
---

At the Git root, orient in one turn before reading full files:

```sh
muninn slice SYMBOL_OR_PATH
muninn verify
muninn contract check
muninn impact --commits 10
```

`slice` returns focal code, types, call sites, twins, and tests in ~1,400 tokens.
`verify` runs only affected targets (including Python/Node dynamic file reads), reuses Merkle proofs, and diffs failures against green baselines.
Read `verify --json` status and gaps. Exit 0 can mean preflight, checks only or no linked tests. Exit 4 marks a named test without evidence. Preserve project test setup and report missing checks. Exit 1 takes priority for actual failures.
Treat inferred slice links as review suggestions. `contract export` only reviews candidates. Use `contract twin ... --shared` for a pair only after explicit owner confirmation.

For parallel reads or checks (up to 16 non-interactive commands):

```sh
muninn run --limit 256 -- git status -sb ::: git diff --stat
muninn run --flow --focus -- cargo fmt --check :then: cargo test
```
