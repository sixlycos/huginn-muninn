#!/usr/bin/env node
// Compatibility entry point for @sixlycos/cm. New installs use the native muninn CLI.
const { spawnSync } = require('node:child_process');
const path = require('node:path');
const os = require('node:os');
const fs = require('node:fs');

const ext = process.platform === 'win32' ? '.exe' : '';
const dirs = [
  ...(process.env.PATH || '').split(path.delimiter).filter(path.isAbsolute),
  path.join(os.homedir(), '.local', 'bin'),
  path.join(os.homedir(), '.cargo', 'bin'),
];
const candidates = [
  path.join(__dirname, `cm-native${ext}`),
  ...['muninn', 'cm'].flatMap(name => dirs.map(dir => path.join(dir, name + ext))),
];

// On Unix a global npm install can put a symlink to this launcher on PATH.
const self = fs.realpathSync(__filename);
const bin = candidates.find(file => fs.statSync(file, { throwIfNoEntry: false })?.isFile()
  && fs.realpathSync(file) !== self);
if (!bin) {
  console.error('[cm] Install muninn from https://github.com/sixlycos/huginn-muninn/releases or run `cargo install --locked --path crates/muninn-cli --bin muninn` from the checkout.');
  process.exit(1);
}
if (path.basename(bin) === 'muninn' + ext && !process.argv.includes('--json')) {
  console.error('cm is now muninn. Please update your scripts.');
}
const result = spawnSync(bin, process.argv.slice(2), { stdio: 'inherit' });
if (result.error) console.error(`[cm] ${result.error.message}`);
process.exit(result.status ?? 1);
