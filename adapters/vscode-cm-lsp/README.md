# `vscode-cm-lsp` — Minimal VS Code / Cursor / Windsurf Bridge

This folder contains a transparent ~45-line STDIO LSP client that connects **VS Code**, **Cursor**, or **Windsurf** to `cm lsp`.

- **Zero telemetry, zero network requests, zero background daemon**: `cm lsp` runs as a child STDIO process of your editor window and exits the instant your editor closes.
- Set `"cm.lsp.path"` in `.vscode/settings.json` if `cm` is not already in your system `PATH`.
