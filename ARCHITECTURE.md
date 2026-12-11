# Architecture (`cm` v3.1 — Pure Rust Universal Edition)

`cm` is a single native Rust executable (`#!(forbid(unsafe_code))`) with **zero external runtime dependencies** (`0` Python, `0` Playwright, `0` Node daemon, `0` resident MCP server).

## 1. Three Hard Sovereignty Boundaries (Anti-Jobs)

1. **Hands off remote workflows**: `cm` **never** intercepts, wraps, or blocks `git push`, `ssh`, `gh`, `wrangler`, or deployment commands. Pushing and deploying belong strictly to the developer.
2. **No silent config edits**: `cm init` with no flags is 100% read-only. Every hook or editor config write requires an explicit flag (`--claude`, `--codex`, `--antigravity`, `--zed-lsp`, `--vscode-lsp`, `--git-hook`, `--project-rules`) and creates a `.cm.bak` backup first.
3. **100% offline runtime & zero ghost processes**: `cm hook` executes synchronously in `<5 ms` and exits. `cm lsp` binds strictly to the host editor's STDIO pipe and exits immediately on `EOF` or `exit`.

## 2. Crate Layout (`crates/cm-*`)

| Crate | Responsibility |
|---|---|
| [`crates/cm-protocol`](./crates/cm-protocol) | Shared types, hook JSON wire formatters (Claude Code, Codex, Antigravity, Grok), and cross-platform canonical path normalization. |
| [`crates/cm-polyglot`](./crates/cm-polyglot) | Monorepo sub-project auto-sensing (`package.json`, `tsconfig.json`, `Cargo.toml`, `pyproject.toml`, `go.mod`, `pom.xml`, `build.gradle`, `*.csproj`, `CMakeLists.txt`), 10 built-in static Tree-sitter AST languages (`TS`, `TSX`, `JS`, `Vue/Svelte/Astro <script>`, `Python`, `Rust`, `Go`, `Java`, `C`, `C++`, `C#`), 30+ extended language telemetry, and **import-proven** cross-file caller signature verification (`0%` same-name false positives). |
| [`crates/cm-rules`](./crates/cm-rules) | Dual-layer readable TOML rules (`~/.cm/rules.toml` + optional `.cm/rules.toml`) with `$VAR` / `$$$` code templates (AST comment-masked), passive human-override candidate observation (`~/.cm/candidates.toml`, active only after explicit `cm rules approve`), and strictly local file/command safety checks. |
| [`crates/cm-timeline`](./crates/cm-timeline) | `<5 ms` zero-copy working-tree snapshots using an isolated shadow `GIT_INDEX_FILE` (`.git/cm/temp.index`) + `git write-tree` + `refs/cm/checkpoints/<seq>` (`git log` is never touched; `cm undo` preserves live handwritten uncommitted edits onto the `cm redo` stack, preserving exact LF/CRLF bytes). Also manages `cm sandbox` disposable worktrees. |
| [`crates/cm-lsp`](./crates/cm-lsp) | Standard STDIO Language Server (`cm lsp`) publishing instant rule and cross-file caller diagnostics to VS Code, Cursor, Windsurf, Zed, and Neovim. |
| [`crates/cm-web`](./crates/cm-web) | Local dev-server reuse & fast-fail readiness probe (`404`/`500` stop in `<1 s`, clean process-tree teardown via `taskkill /F /T` / `kill`) + direct Chrome/Edge raw CDP WebSocket dual-viewport (`390x844` & `1440x900`) screenshot & `<512 KB` HTML visual comparison. |
| [`crates/cm-cli`](./crates/cm-cli) | Single-binary `cm` command-line entrypoint, UTF-8 BOM / UTF-16LE resilient hook handler, `.git/cm/handoff.md` branch-scoped cross-ADE handoff notes, and pure-Rust `cm audit-privacy` scanner. |

## 3. Legacy Python Archive

The legacy v2.x Python implementation is permanently archived under Git tag [`v2.x-python-legacy`](https://github.com/sixlycos/huginn-muninn/tree/v2.x-python-legacy).
