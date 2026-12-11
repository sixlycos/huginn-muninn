// Minimal 40-line STDIO LanguageClient bridge for VS Code / Cursor / Windsurf.
// Spawns `cm lsp` over STDIO and terminates cleanly when the editor window closes.
const vscode = require('vscode');
const { LanguageClient, TransportKind } = require('vscode-languageclient/node');

let client = null;

function activate() {
  const cfg = vscode.workspace.getConfiguration('cm.lsp');
  const command = cfg.get('path') || 'cm';

  const serverOptions = {
    command,
    args: ['lsp'],
    transport: TransportKind.stdio,
  };

  const clientOptions = {
    documentSelector: [
      { scheme: 'file', language: 'typescript' },
      { scheme: 'file', language: 'typescriptreact' },
      { scheme: 'file', language: 'javascript' },
      { scheme: 'file', language: 'javascriptreact' },
      { scheme: 'file', language: 'vue' },
      { scheme: 'file', language: 'svelte' },
      { scheme: 'file', language: 'astro' },
      { scheme: 'file', language: 'python' },
      { scheme: 'file', language: 'rust' },
      { scheme: 'file', language: 'go' },
      { scheme: 'file', language: 'java' },
      { scheme: 'file', language: 'c' },
      { scheme: 'file', language: 'cpp' },
      { scheme: 'file', language: 'csharp' },
    ],
  };

  client = new LanguageClient('cm-lsp', 'cm Polyglot Instant Check', serverOptions, clientOptions);
  client.start();
}

function deactivate() {
  return client ? client.stop() : undefined;
}

module.exports = { activate, deactivate };
