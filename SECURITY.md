# Security & Privacy Model

## 1. Code vs. Policy Separation

This repository contains **only generic engine code, tests, and sanitized templates**. Machine-specific or personal security boundaries belong strictly in your local vault's `.config/policy.json` (or `MUNINN_POLICY_FILE`), never in public Git history:

```json
{
  "forbidden_domains": ["internal-admin.example.invalid"],
  "forbidden_ssh_hosts": ["prod-bastion"],
  "protected_private_dirs": ["~/PrivateVault"],
  "blocked_ports": []
}
```

Universal engineering safety invariants remain active regardless of `policy.json`:
- Blocks catastrophic filesystem wipes, destructive SQL (`DROP`/`TRUNCATE`/unfiltered `DELETE`), staging secret files (`.env*`, `*.pem`, `*.key`), disabling TLS verification, and `git commit --amend`/`--no-verify`.
- Requires confirmation (`force_ask`) for one-way doors: remote `git push`, `git push --force`, `git reset --hard`, production deployments without `--dry-run`, cross-workspace recursive deletes, and GitHub merges/releases.
- Hard-denies all AI access to `~/.cache/muninn-receipts/` and internal session state files.
- Fails closed on malformed hook JSON, nested shell unpacking beyond 3 layers, unclosed quotes containing sensitive keywords, or uncaught guard exceptions.

## 2. Automated Pre-Commit Privacy Gate

To prevent accidental leaks when contributing or maintaining a public fork:
- Run `python3 -X utf8 scripts/privacy_audit.py` (automatically wired into `.githooks/pre-commit`).
- You can create a gitignored `.privacy-denylist.local` file in the repository root with one regex per line for any personal usernames, domains, or internal project names you never want committed.

## 3. Secret Redaction

All Muninn search outputs, module L1 summaries, panel details, and Huginn command logs pass through `redact.py` (3-stage redaction covering key/value assignments, PEM blocks & live token prefixes, and URL credentials/query secrets).

## 4. Reporting Vulnerabilities

If you find a guard bypass, receipt forgery vector, or privacy leak in this codebase, please open a minimal proof-of-concept issue or private security advisory describing the exact tool payload and expected vs. actual decision.
