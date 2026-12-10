# Contributing to Huginn & Muninn

## Development Principles

1. **Zero third-party Python dependencies**: Both `packages/huginn` and `packages/muninn` run on Python 3.10+ stdlib only.
2. **Dual-OS parity**: Any OS primitive (locks, process trees, paths, server scans, schedulers) belongs in `packages/muninn/bin/platform_compat.py` or OS-branched helpers in `cm_core.py` / `worker.ts`, tested across macOS, Windows, and Linux.
3. **Prove every fix**: Bug fixes must add a failing regression test first (in `packages/muninn/bin/run_tests.py`, `packages/huginn/scripts/cm_selftest.py`, or `adapters/orca-plugin/src/*.test.ts`).
4. **Zero personal data**: Never commit real usernames, local drive paths, private project names, tokens, or real domain names.

## Local Setup & Verification

Enable the pre-commit privacy hook:

```bash
git config core.hooksPath .githooks
```

Run the full verification suite before opening a PR:

```bash
python3 -X utf8 scripts/run_all_tests.py
```

Check your own machine-specific denylist (optional, gitignored):

```bash
# Add local patterns (one regex per line) to .privacy-denylist.local
python3 -X utf8 scripts/privacy_audit.py
```
