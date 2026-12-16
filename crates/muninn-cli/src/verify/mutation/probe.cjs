'use strict';
// Preloaded only in a disposable copy. Return values live in this process.
// Match objects by identity. Never enumerate fields or invoke an extra getter.
const {readFileSync, writeFileSync} = require('node:fs');
const {isProxy} = require('node:util').types;
const {threadId} = require('node:worker_threads');
const {join} = require('node:path');
const {createHmac} = require('node:crypto');
const target = process.env.MUNINN_FLOW_TARGET;
const sign = data => createHmac('sha256',process.env.MUNINN_FLOW_SESSION).update(data).digest('hex');
// A per-session allowlist restricts the change to the same observed inputs.
// It never contains original values or test expressions.
const [subset, wiring] = JSON.parse(readFileSync(join(__dirname, 'selection.json'),'utf8'));
const selected = new Set(subset);
const producers = new Map(), consumers = new Map();
for (const [from,to] of wiring) {
  producers.set(from,new Map());
  consumers.set(to,new Map());
}
// Keep at most two examples per kind. A single actual transfer (even
// one producing an empty result) vetoes a missing-connection hint.
const reached = new Set(), active = new Set();
function record(groups,id,value) {
  const kind = table(value);
  if (!kind || !groups.has(id)) return;
  const samples = groups.get(id);
  if (!samples.has(kind)) samples.set(kind, new Set());
  const set = samples.get(kind);
  if (set.size < 2) set.add(value);
}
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
  active.add(id);
  if (consumers.has(id)) {
    record(consumers,id,args[0]);
    const origin = table(args[0])?.get(args[0]);
    if (origin) reached.add(origin.owner + '/' + id);
  }
  let match;
  for (const arg of args) {
    const slot = table(arg)?.get(arg);
    if (!slot || slot.owner === id) continue;
    if (slot.owner < 0 || (match && match !== slot)) return;
    match = slot;
  }
  return match;
}

// Only the control run contributes transfer evidence. Values never enter
// the transcript. A separate object with identical fields has no origin.
const returned = new WeakMap(), reads = new Map();
let fieldCount = 0, truncated = false;
// The holder belongs to this invocation. Only operands actually evaluated
// for this output participate. Multiple reads cannot identify one origin.
const inputs = new WeakMap();
function operand(fields, site, key, original, receiver, value) {
  if (truncated || target !== 'observe') return value;
  const source = receiver === original && returned.get(receiver)?.find(f => f.key === key);
  if (inputs.has(fields) || !source) inputs.set(fields,null);
  else inputs.set(fields,{site,source,value});
  return value;
}
function put(fields, site, key, value) {
  if (target === 'observe' && !truncated) {
    if (++fieldCount > 50000) truncated = true;
    else {
      const input = inputs.get(fields);
      inputs.delete(fields);
      let path = [];
      if (input && input.site === site) {
        const source = input.source;
        path = [...source.path.slice(-3),{site:source.site, retained:Object.is(source.value,input.value),
          converted:!Object.is(input.value,value)}];
      }
      fields.push({site,key,value,path});
    }
  }
  return value;
}
function read(site, key, original, receiver, value, expected) {
  if (truncated || target !== 'observe' || receiver !== original) return value;
  const fields = returned.get(receiver);
  if (!fields) return value;
  const output = fields.find(f => f.key === key);
  if (!output) return value;
  const pair = [...output.path.map(p=>p.site),output.site,site].join('/');
  if (!reads.has(pair)) {
    if (reads.size >= 128) {truncated = true; return value;}
    reads.set(pair, {from:output.site,to:site,count:0,same:0,matched:0,
      path:output.path.map(p=>({site:p.site,retained:0,converted:0}))});
  }
  const fact = reads.get(pair);
  if (++fact.count > 50000) truncated = true;
  for (let i=0; i<output.path.length; i++) {
    if (output.path[i].retained) fact.path[i].retained++;
    if (output.path[i].converted) fact.path[i].converted++;
  }
  if (Object.is(output.value, value)) fact.same++;
  if (value === expected) fact.matched++;
  return value;
}

function leave(id, input, value, fields) {
  if (overflow) return value;
  const index = table(value);
  if (fields?.length && index === objects) returned.set(value,fields);
  if (producers.has(id)) record(producers,id,value);
  let output;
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
    output = index.get(value);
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
    edge = {from:input.owner, to:id, op, samples:new Map(), changes:0, calls:0};
    edges.set(key, edge);
  }
  edge.calls++;
  let sample = edge.samples.get(input);
  if (!sample) {
    sample = {line:0, compared:false, op, changed:false};
    edge.samples.set(input, sample);
  }
  // Do not attach the assertion of a shared return value to an arbitrary input.
  if (output && output.owner === id) {
    if (output.sample && output.sample !== sample) {
      output.sample.compared = true;
      sample.compared = true;
    }
    output.sample = sample;
  }
  if (target !== key || (selected.size && !selected.has(input.tag))) return value;
  sample.changed = true;
  edge.changes++;
  return op === 'empty_array' ? [] : '';
}

// Always return the original operand. Neither run changes the assertion.
function check(value, line, kind) {
  const slot = table(value)?.get(value);
  if (slot && slot.owner >= 0 && slot.sample) {
    const s = slot.sample;
    if (kind === 'compared') s.compared = true;
    if ((kind === 'array' && s.op === 'empty_array') ||
        (kind === 'text' && s.op === 'empty_string')) s.line ||= line;
  }
  return value;
}

Object.defineProperty(globalThis, '__muninnFlow', {value: Object.freeze({enter, leave, check, put, read, operand})});
process.once('exit', () => {
  if (!calls) return;
  const observed = [];
  for (const {from,to,op,samples,changes,calls} of edges.values()) {
    const inputs = Array.from(samples.keys());
    if (inputs.some(x => x.owner !== from)) continue;
    const signature = sign(inputs.map(x => x.tag).sort().join('/'));
    const weak = inputs.filter(x => samples.get(x).line && !samples.get(x).compared);
    const line = weak.length ? samples.get(weak[0]).line : 0;
    const compared = inputs.filter(x => samples.get(x).compared).length;
    const changed = inputs.filter(x => samples.get(x).changed).length;
    // Pure cohorts need no filter. Never emit a truncated selection.
    const subset = weak.length !== inputs.length && weak.length <= 128 ? weak.map(x=>x.tag) : [];
    observed.push({from,to,op,distinct:inputs.length,changes,calls,signature,
        line,compared,changed,weak:weak.length,subset});
  }
  const unobserved = wiring.filter(([from,to,site]) => {
    if (active.has(site) || reached.has(from+'/'+to) || reached.has('-1/'+to)) return false;
    for (const [kind,set] of producers.get(from)) {
      if (set.size >= 2 && consumers.get(to).get(kind)?.size >= 2 &&
          Array.from(set).every(v => kind.get(v)?.owner === from)) return true;
    }
    return false;
  });
  try {
    writeFileSync(trace, JSON.stringify({overflow,observed,unobserved,fields:truncated ? [] : Array.from(reads.values())}), {flag:'wx',mode:0o600});
  } catch { /* Missing observations are inconclusive. */ }
});
