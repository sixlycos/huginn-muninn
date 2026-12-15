'use strict';
// Preloaded only in a disposable copy. Return values live in this process.
// Strings match by value, objects by identity. Do not inspect object fields.
const {writeFileSync} = require('node:fs');
const {isProxy} = require('node:util').types;
const {threadId} = require('node:worker_threads');
const {join} = require('node:path');
const {createHmac} = require('node:crypto');
const target = process.env.MUNINN_FLOW_TARGET;
const sign = data => createHmac('sha256',process.env.MUNINN_FLOW_SESSION).update(data).digest('hex');
const trace = join(__dirname, 'observed', process.pid + '-' + threadId + '.json');
const text = new Map();
const objects = new WeakMap();
const edges = new Map();
let calls = 0, tokens = 0, overflow = false;

function table(value) {
  if (typeof value === 'string' && value.length >= 4 && value.length <= 2048) return text;
  if (typeof value === 'object' && value !== null) return objects;
}

// Capture the match at entry. Values produced *inside* this call do not
// establish a producer for its input. Decline ambiguous arguments.
function enter(id, args) {
  if (++calls > 50000) overflow = true;
  if (overflow) return;
  let match;
  for (const arg of args) {
    const slot = table(arg)?.get(arg);
    if (!slot || slot.owner === id) continue;
    if (slot.owner < 0 || (match && match !== slot)) return;
    match = slot;
  }
  return match;
}

function leave(id, input, value) {
  if (overflow) return value;
  const index = table(value);
  if (index) {
    const prev = index.get(value);
    if (!prev) {
      if (++tokens > 4096) { overflow = true; return value; }
      // A per-diagnostic signature detects different inputs with equal counts.
      // Never inspect or serialize object contents.
      const tag = index === text ? sign('s' + value) : 'o' + tokens;
      index.set(value, {owner: id, tag});
    } else if (prev.owner !== id) {
      prev.owner = -1;
    }
  }
  if (!input || input.owner < 0) return value;
  let op;
  if (typeof value === 'string' && value.length) op = 'empty_string';
  else if (!isProxy(value) && Array.isArray(value) && value.length) op = 'empty_array';
  else return value;

  const key = input.owner + '/' + id + '/' + op;
  let edge = edges.get(key);
  if (!edge) {
    if (edges.size >= 128) { overflow = true; return value; }
    edge = {from:input.owner, to:id, op, samples:new Set(), changes:0, calls:0};
    edges.set(key, edge);
  }
  edge.calls++;
  edge.samples.add(input);
  if (target !== key) return value;
  edge.changes++;
  return op === 'empty_array' ? [] : '';
}

Object.defineProperty(globalThis, '__muninnFlow', {value: Object.freeze({enter, leave})});
process.once('exit', () => {
  if (!calls) return;
  const observed = [];
  for (const {from,to,op,samples,changes,calls} of edges.values()) {
    const tags = Array.from(samples, x => x.tag).sort();
    if (Array.from(samples).some(x => x.owner !== from)) continue;
    const signature = sign(tags.join('/'));
    observed.push({from,to,op,distinct:tags.length,changes,calls,signature});
  }
  try {
    writeFileSync(trace, JSON.stringify({overflow,observed}), {flag:'wx',mode:0o600});
  } catch { /* Missing observations are inconclusive. */ }
});
