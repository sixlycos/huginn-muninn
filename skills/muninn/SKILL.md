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
`contract` manages zero-shell twin rules (`.muninn/contracts.toml`).

For parallel reads or checks (up to 16 non-interactive commands):

```sh
muninn run --limit 256 -- git status -sb ::: git diff --stat
muninn run --flow --focus -- cargo fmt --check :then: cargo test
```
