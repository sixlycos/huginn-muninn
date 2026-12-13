# Contributing to Huginn & Muninn

## Development Principles

1. **Pure Rust, `#![forbid(unsafe_code)]`**: Keep the runtime single-binary, 100% offline, and free of background daemons or Python/Node runtime dependencies.
2. **Prove every fix**: Bug fixes must start with a failing regression test before applying the minimal fix.
3. **Never touch real user configs in tests**: Use isolated temporary directories (`MUNINN_TEST_HOME` / `tempfile::TempDir`) for hook installation and uninstall tests.
4. **Zero personal data**: Never commit real usernames, local drive paths, private project names, tokens, or real domain names (enforced by `gitleaks` in CI).

## Local Verification Gate

Run the full Rust verification suite before opening a PR:

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo run --quiet --locked --bin muninn -- demo
```

The CLI embeds [the agent skill](./skills/muninn/SKILL.md) at build time. Keep its examples short, authorized and runnable. The [benchmark notes](./docs/BENCHMARKS.md) explain how to compare runtime and output separately.

When changing the read-only Orca sidebar plugin (`adapters/orca-plugin`):

```bash
orca plugin test adapters/orca-plugin
```
