#!/usr/bin/env node
// Thin CLI launcher delegating directly to the native `cm` binary (`0` resident Node runtime).
const { spawnSync } = require('node:child_process');
const path = require('node:path');
const os = require('node:os');
const fs = require('node:fs');

const ext = process.platform === 'win32' ? '.exe' : '';
const candidates = [
  path.join(__dirname, `cm-native${ext}`),
  path.join(os.homedir(), '.local', 'bin', `cm${ext}`),
  path.join(os.homedir(), '.cargo', 'bin', `cm${ext}`),
];

const bin = candidates.find((p) => fs.existsSync(p)) || `cm${ext}`;
const res = spawnSync(bin, process.argv.slice(2), { stdio: 'inherit' });
if (res.error) {
  console.error(`[cm] Native binary not found (${res.error.message}). Download from https://github.com/sixlycos/huginn-muninn/releases or run \`cargo install --path crates/cm-cli\`.`);
  process.exit(1);
}
process.exit(res.status ?? 0);
