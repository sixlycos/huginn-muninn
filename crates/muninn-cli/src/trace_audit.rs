#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::env;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

use chrono::Utc;
use muninn_polyglot::causal::{
    resolve_confined_workspace_file, AffectedVerifier, CausalWorkspaceGraph, VerifierKind,
};
use serde::{Deserialize, Serialize};

const MAX_FOOTPRINT_VERIFIERS: usize = 128;
const MAX_FILES_PER_FOOTPRINT: usize = 2048;
const MAX_TRACE_FILE_BYTES: u64 = 512 * 1024;

const PYTHON_SITECUSTOMIZE: &str = r#"import atexit, importlib.machinery, importlib.util, os, sys
_ROOT = os.environ.get("MUNINN_AUDIT_WS_ROOT", "")
_OUT = os.environ.get("MUNINN_AUDIT_TRACE_DIR", "")
_SELF_DIR = os.path.realpath(os.path.dirname(__file__))
_SEEN = set()

if _ROOT and _OUT and hasattr(sys, "addaudithook"):
    try:
        _REAL_ROOT = os.path.realpath(_ROOT)
    except Exception:
        _REAL_ROOT = _ROOT
    _PREFIX = _REAL_ROOT if _REAL_ROOT.endswith(os.sep) else _REAL_ROOT + os.sep

    def _record_candidate(raw_path):
        if not raw_path or len(_SEEN) >= 2048:
            return
        try:
            rp = os.path.realpath(raw_path)
            if rp.endswith(".pyc"):
                try:
                    src = importlib.util.source_from_cache(rp)
                    if src and os.path.isfile(src):
                        rp = os.path.realpath(src)
                except Exception:
                    pass
            if rp.startswith(_PREFIX):
                rel = rp[len(_PREFIX):].replace("\\", "/")
                if (
                    "/__pycache__/" not in f"/{rel}"
                    and not rel.startswith((".git/", ".venv/", "venv/", ".muninn/", ".cm/", ".raven/"))
                ):
                    _SEEN.add(rel)
        except Exception:
            pass

    def _muninn_hook(event, args):
        if event == "open" and args:
            target = args[0]
            if isinstance(target, int):
                return
            try:
                _record_candidate(os.fsdecode(target))
            except Exception:
                pass

    sys.addaudithook(_muninn_hook)

    @atexit.register
    def _muninn_flush():
        try:
            for mod in list(sys.modules.values()):
                if mod is None:
                    continue
                mf = getattr(mod, "__file__", None)
                if mf:
                    _record_candidate(mf)
                spec = getattr(mod, "__spec__", None)
                orig = getattr(spec, "origin", None) if spec is not None else None
                if orig and orig not in ("built-in", "frozen"):
                    _record_candidate(orig)
            if _SEEN:
                out_path = os.path.join(_OUT, f"py-{os.getpid()}.txt")
                with open(out_path, "w", encoding="utf-8") as fh:
                    fh.write("\n".join(sorted(_SEEN)) + "\n")
        except Exception:
            pass

# Chain-load any downstream user/venv `sitecustomize.py` so coverage/venv hooks remain intact!
try:
    _rest_paths = [
        p for p in sys.path
        if p and os.path.realpath(p) != _SELF_DIR
    ]
    _next_spec = importlib.machinery.PathFinder.find_spec("sitecustomize", _rest_paths)
    if _next_spec is not None and _next_spec.loader is not None:
        _next_mod = importlib.util.module_from_spec(_next_spec)
        sys.modules["sitecustomize"] = _next_mod
        _next_spec.loader.exec_module(_next_mod)
except Exception:
    pass
"#;

const NODE_PRELOAD_MJS: &str = r#"import fs from 'node:fs';
import fsp from 'node:fs/promises';
import Module, { syncBuiltinESMExports } from 'node:module';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const rawRoot = process.env.MUNINN_AUDIT_WS_ROOT || '';
const outDir = process.env.MUNINN_AUDIT_TRACE_DIR || '';
if (rawRoot && outDir) {
  let realRoot = rawRoot;
  try { realRoot = fs.realpathSync(rawRoot); } catch {}
  const prefix = realRoot.endsWith(path.sep) ? realRoot : realRoot + path.sep;
  const origRealpathSync = fs.realpathSync.bind(fs);
  const origWriteFileSync = fs.writeFileSync.bind(fs);
  const seen = new Set();

  const recordPath = (candidate) => {
    if (!candidate || seen.size >= 2048) return;
    try {
      let str = '';
      if (typeof candidate === 'string') {
        str = candidate.startsWith('file://') ? fileURLToPath(candidate) : candidate;
      } else if (Buffer.isBuffer(candidate)) {
        str = candidate.toString('utf8');
      } else if (candidate instanceof URL && candidate.protocol === 'file:') {
        str = fileURLToPath(candidate);
      }
      if (!str) return;
      const rp = origRealpathSync(str);
      if (rp.startsWith(prefix)) {
        const rel = rp.slice(prefix.length).split(path.sep).join('/');
        if (
          !rel.startsWith('.git/') &&
          !rel.startsWith('node_modules/') &&
          !rel.startsWith('.wrangler/') &&
          !rel.startsWith('.cloudflare/') &&
          !rel.startsWith('.muninn/') &&
          !rel.startsWith('.cm/') &&
          !rel.startsWith('.raven/')
        ) {
          seen.add(rel);
        }
      }
    } catch {}
  };

  for (const method of ['readFileSync', 'readFile', 'openSync', 'open', 'createReadStream']) {
    if (typeof fs[method] === 'function') {
      const orig = fs[method];
      fs[method] = function (file, ...rest) {
        recordPath(file);
        return orig.call(this, file, ...rest);
      };
    }
  }
  for (const method of ['readFile', 'open']) {
    if (typeof fsp[method] === 'function') {
      const orig = fsp[method];
      fsp[method] = function (file, ...rest) {
        recordPath(file);
        return orig.call(this, file, ...rest);
      };
    }
  }
  try { syncBuiltinESMExports(); } catch {}

  if (typeof Module._load === 'function' && typeof Module._resolveFilename === 'function') {
    const origLoad = Module._load;
    Module._load = function (request, parent, isMain) {
      try {
        const resolved = Module._resolveFilename(request, parent, isMain);
        if (typeof resolved === 'string') recordPath(resolved);
      } catch {}
      return origLoad.apply(this, arguments);
    };
  }

  // Intentionally avoid synchronous `Module.registerHooks({ load / resolve })`:
  // in Node 22.15+, registering any sync ESM hook forces `#loadSync`, bypassing async
  // `Module.register(...)` TypeScript loaders (`tsx`, `ts-node/esm`) and throwing
  // `ERR_INVALID_RETURN_PROPERTY_VALUE` on `.ts` / `.tsx` test files.

  process.on('exit', () => {
    try {
      if (Module._cache) {
        for (const cachedPath of Object.keys(Module._cache)) {
          recordPath(cachedPath);
        }
      }
      if (seen.size > 0) {
        const dest = path.join(outDir, `node-${process.pid}.txt`);
        origWriteFileSync(dest, Array.from(seen).sort().join('\n') + '\n', 'utf8');
      }
    } catch {}
  });
}
"#;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FootprintEntry {
    pub verifier_id: String,
    /// Anchor test/source files so dynamic data changes wake up the exact affected test targets!
    pub trigger_seeds: Vec<String>,
    pub traced_files: Vec<String>,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DynamicFootprintStore {
    pub entries: BTreeMap<String, FootprintEntry>,
}

impl DynamicFootprintStore {
    fn path(git_dir: &Path) -> PathBuf {
        git_dir.join("muninn").join("dynamic-footprints.json")
    }

    pub fn load(git_dir: &Path) -> Self {
        fs::read(Self::path(git_dir))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, git_dir: &Path) {
        let p = Self::path(git_dir);
        if let Some(parent) = p.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(bytes) = serde_json::to_vec_pretty(self) {
            let tmp = p.with_extension(format!("tmp.{}", std::process::id()));
            if fs::write(&tmp, bytes).is_ok() && fs::rename(&tmp, &p).is_err() {
                let _ = fs::remove_file(&p);
                let _ = fs::rename(&tmp, &p);
            }
        }
    }

    /// Return synthetic trigger seeds for verifiers whose runtime trace previously read any file in `dirty_files`.
    pub fn seeds_for_dynamic_inputs(&self, dirty_files: &[String]) -> Vec<String> {
        if dirty_files.is_empty() {
            return Vec::new();
        }
        let dirty_set: BTreeSet<String> =
            dirty_files.iter().map(|f| f.replace('\\', "/")).collect();
        let mut seeds = BTreeSet::new();
        for entry in self.entries.values() {
            if entry.traced_files.iter().any(|tf| dirty_set.contains(tf)) {
                for s in &entry.trigger_seeds {
                    if !s.is_empty() {
                        seeds.insert(s.clone());
                    }
                }
            }
        }
        seeds.into_iter().collect()
    }

    pub fn record_passing_trace(
        &mut self,
        verifier: &AffectedVerifier,
        traced_files: Vec<String>,
        graph: &CausalWorkspaceGraph,
    ) -> bool {
        if traced_files.is_empty() {
            return false;
        }
        let mut trigger_seeds: Vec<String> = if verifier.kind == VerifierKind::StandaloneScript {
            verifier
                .id
                .split_once(':')
                .map(|(_, rel)| vec![rel.to_string()])
                .unwrap_or_default()
        } else if verifier.kind == VerifierKind::NodeTestFiles {
            verifier
                .id
                .splitn(3, ':')
                .nth(2)
                .map(|csv| {
                    csv.split(',')
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default()
        } else {
            traced_files
                .iter()
                .filter(|f| graph.files.get(*f).is_some_and(|n| n.is_test_file))
                .cloned()
                .collect()
        };
        if trigger_seeds.is_empty() {
            if let Some(any_ast) = traced_files
                .iter()
                .find(|f| graph.files.contains_key(*f))
                .or_else(|| {
                    verifier
                        .cone_files
                        .iter()
                        .find(|f| graph.files.contains_key(*f))
                })
                .or_else(|| traced_files.first())
            {
                trigger_seeds.push(any_ast.clone());
            }
        }

        if self.entries.len() >= MAX_FOOTPRINT_VERIFIERS && !self.entries.contains_key(&verifier.id)
        {
            if let Some(first_key) = self.entries.keys().next().cloned() {
                self.entries.remove(&first_key);
            }
        }
        self.entries.insert(
            verifier.id.clone(),
            FootprintEntry {
                verifier_id: verifier.id.clone(),
                trigger_seeds,
                traced_files,
                updated_at_ms: Utc::now().timestamp_millis(),
            },
        );
        true
    }

    pub fn refined_cone_files(
        &self,
        ws_root: &Path,
        verifier: &AffectedVerifier,
        graph: &CausalWorkspaceGraph,
    ) -> Option<Vec<String>> {
        if !matches!(
            verifier.kind,
            VerifierKind::PytestFiles
                | VerifierKind::NodeTestFiles
                | VerifierKind::ZoneCommand
                | VerifierKind::StandaloneScript
        ) {
            return None;
        }
        let is_typecheck = verifier.program == "tsc"
            || verifier
                .args
                .iter()
                .any(|a| a.contains("tsc") || a.contains("typecheck") || a.contains("type-check"));
        if is_typecheck {
            return None;
        }

        let entry = self.entries.get(&verifier.id)?;
        if entry.traced_files.is_empty() {
            return None;
        }

        let mut refined = BTreeSet::new();
        let mut ast_queue = VecDeque::new();

        for tf in &entry.traced_files {
            if refined.insert(tf.clone()) && graph.files.contains_key(tf) {
                ast_queue.push_back(tf.clone());
            }
        }

        let zone_prefix = if verifier.cwd_rel.is_empty() || verifier.cwd_rel == "." {
            String::new()
        } else {
            format!("{}/", verifier.cwd_rel)
        };
        if matches!(
            verifier.kind,
            VerifierKind::StandaloneScript | VerifierKind::NodeTestFiles
        ) {
            for cf in &verifier.cone_files {
                if refined.insert(cf.clone()) && graph.files.contains_key(cf) {
                    ast_queue.push_back(cf.clone());
                }
            }
        } else {
            for (rel, fnode) in &graph.files {
                let in_zone = zone_prefix.is_empty() || rel.starts_with(&zone_prefix);
                if in_zone && fnode.is_test_file && refined.insert(rel.clone()) {
                    ast_queue.push_back(rel.clone());
                }
            }
        }

        while let Some(cur) = ast_queue.pop_front() {
            if let Some(node) = graph.files.get(&cur) {
                for imp in &node.imports {
                    if refined.insert(imp.target_file.clone()) {
                        ast_queue.push_back(imp.target_file.clone());
                    }
                }
                for asset in &node.embedded_assets {
                    if refined.insert(asset.clone()) && graph.files.contains_key(asset) {
                        ast_queue.push_back(asset.clone());
                    }
                }
            }
        }

        const MANIFEST_NAMES: &[&str] = &[
            "package.json",
            "tsconfig.json",
            "jsconfig.json",
            "pnpm-lock.yaml",
            "package-lock.json",
            "yarn.lock",
            "bun.lock",
            "bun.lockb",
            "pyproject.toml",
            "pytest.ini",
            "setup.cfg",
            "uv.lock",
            "requirements.txt",
            "conftest.py",
        ];
        for mf in MANIFEST_NAMES {
            let rel = if zone_prefix.is_empty() {
                mf.to_string()
            } else {
                format!("{zone_prefix}{mf}")
            };
            if ws_root.join(&rel).is_file() {
                refined.insert(rel);
            }
        }

        Some(refined.into_iter().collect())
    }
}

pub struct AuditHarnessPaths {
    pub trace_dir: PathBuf,
}

pub fn attach_runtime_file_auditors(
    cmd: &mut Command,
    ws_root: &Path,
    scratch_root: &Path,
    verifier: &AffectedVerifier,
) -> Option<AuditHarnessPaths> {
    let is_py_or_node = matches!(
        verifier.kind,
        VerifierKind::PytestFiles
            | VerifierKind::NodeTestFiles
            | VerifierKind::ZoneCommand
            | VerifierKind::StandaloneScript
    );
    if !is_py_or_node {
        return None;
    }

    let audit_dir = scratch_root.join("muninn_audit");
    let trace_dir = scratch_root.join("muninn_traces");
    fs::create_dir_all(&audit_dir).ok()?;
    fs::create_dir_all(&trace_dir).ok()?;

    let py_hook = audit_dir.join("sitecustomize.py");
    fs::write(&py_hook, PYTHON_SITECUSTOMIZE.as_bytes()).ok()?;

    let node_hook = audit_dir.join("preload.mjs");
    fs::write(&node_hook, NODE_PRELOAD_MJS.as_bytes()).ok()?;

    let canon_ws = fs::canonicalize(ws_root).unwrap_or_else(|_| ws_root.to_path_buf());
    cmd.env("MUNINN_AUDIT_WS_ROOT", &canon_ws);
    cmd.env("MUNINN_AUDIT_TRACE_DIR", &trace_dir);

    let sep = if cfg!(windows) { ";" } else { ":" };
    let new_py_path = match env::var("PYTHONPATH") {
        Ok(prev) if !prev.is_empty() => format!("{}{sep}{prev}", audit_dir.display()),
        _ => audit_dir.display().to_string(),
    };
    cmd.env("PYTHONPATH", new_py_path);

    if let Some(file_url) = path_to_encoded_file_url(&node_hook) {
        let flag = format!("--import {file_url}");
        let new_node_opts = match env::var("NODE_OPTIONS") {
            Ok(prev) if !prev.trim().is_empty() => format!("{prev} {flag}"),
            _ => flag,
        };
        cmd.env("NODE_OPTIONS", new_node_opts);
    }

    Some(AuditHarnessPaths { trace_dir })
}

/// Strict RFC 3986 byte-level percent-encoding so UTF-8 non-ASCII characters (e.g. Chinese usernames),
/// spaces, quotes, and special characters in `TMPDIR` work identically across macOS, Linux, and Windows.
pub fn path_to_encoded_file_url(path: &Path) -> Option<String> {
    let canon = fs::canonicalize(path).ok()?;
    let raw = canon.to_string_lossy().replace('\\', "/");
    let stripped = raw.strip_prefix("//?/").unwrap_or(&raw);
    let mut encoded = String::with_capacity(stripped.len() + 24);
    if !stripped.starts_with('/') {
        encoded.push('/');
    }
    for b in stripped.as_bytes() {
        match *b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' | b':' => {
                encoded.push(*b as char)
            }
            other => encoded.push_str(&format!("%{other:02X}")),
        }
    }
    Some(format!("file://{encoded}"))
}

fn is_ignored_rel_prefix(rel: &str) -> bool {
    rel.starts_with(".git/")
        || rel.starts_with("node_modules/")
        || rel.starts_with("target/")
        || rel.starts_with(".wrangler/")
        || rel.starts_with(".cloudflare/")
        || rel.starts_with(".muninn/")
        || rel.starts_with(".cm/")
        || rel.starts_with(".raven/")
        || rel.contains("/__pycache__/")
        || rel.starts_with("__pycache__/")
}

pub fn harvest_confined_reads(ws_root: &Path, harness: Option<&AuditHarnessPaths>) -> Vec<String> {
    let Some(h) = harness else {
        return Vec::new();
    };
    let Ok(rd) = fs::read_dir(&h.trace_dir) else {
        return Vec::new();
    };
    let mut verified = BTreeSet::new();
    for entry in rd.flatten() {
        // Refuse symlinks, FIFOs, and device nodes inside the trace folder!
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_file() || ft.is_symlink() {
            continue;
        }
        let Ok(f) = fs::File::open(entry.path()) else {
            continue;
        };
        let mut content = String::new();
        if f.take(MAX_TRACE_FILE_BYTES)
            .read_to_string(&mut content)
            .is_err()
        {
            continue;
        }
        for line in content.lines() {
            if verified.len() >= MAX_FILES_PER_FOOTPRINT {
                break;
            }
            if let Some((clean_rel, _)) = resolve_confined_workspace_file(ws_root, line) {
                if !is_ignored_rel_prefix(&clean_rel) {
                    verified.insert(clean_rel);
                }
            }
        }
    }
    verified.into_iter().collect()
}
