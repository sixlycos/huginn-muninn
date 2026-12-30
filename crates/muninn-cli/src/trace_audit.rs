#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::env;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

use chrono::Utc;
use muninn_polyglot::causal::{
    resolve_confined_workspace_file, AffectedVerifier, CausalWorkspaceGraph, VerifierKind,
};
use serde::{Deserialize, Serialize};

const MAX_FOOTPRINT_VERIFIERS: usize = 256;
const MAX_FILES_PER_FOOTPRINT: usize = 4096;
const MAX_TRACE_FILE_BYTES: u64 = 1024 * 1024;
const OVERFLOW_SENTINEL: &str = "__MUNINN_OVERFLOW__";
static FOOTPRINT_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

const PYTHON_SITECUSTOMIZE: &str = r#"import atexit, importlib.machinery, importlib.util, os, sys
_ROOT = os.environ.get("MUNINN_AUDIT_WS_ROOT", "")
_OUT = os.environ.get("MUNINN_AUDIT_TRACE_DIR", "")
_SELF_DIR = os.path.realpath(os.path.dirname(__file__))
_SEEN = set()
_OVERFLOW = False
_FLUSHED = False

if _ROOT and _OUT and hasattr(sys, "addaudithook"):
    try:
        _REAL_ROOT = os.path.realpath(_ROOT)
    except Exception:
        _REAL_ROOT = _ROOT
    _PREFIX = _REAL_ROOT if _REAL_ROOT.endswith(os.sep) else _REAL_ROOT + os.sep

    def _record_candidate(raw_path):
        global _OVERFLOW
        if not raw_path:
            return
        if len(_SEEN) >= 4096:
            _OVERFLOW = True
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
                    rel
                    and "/__pycache__/" not in f"/{rel}"
                    and not rel.startswith((".git/", ".venv/", "venv/", ".muninn/", ".cm/", ".raven/", ".orca/"))
                ):
                    if os.path.isdir(rp):
                        _SEEN.add(f"dir:{rel}")
                    else:
                        _SEEN.add(rel)
        except Exception:
            pass

    def _muninn_hook(event, args):
        if event in ("open", "os.listdir", "os.scandir") and args:
            target = args[0]
            if target is None or isinstance(target, int):
                return
            try:
                _record_candidate(os.fsdecode(target))
            except Exception:
                pass

    sys.addaudithook(_muninn_hook)

    def _muninn_flush():
        global _FLUSHED
        if _FLUSHED:
            return
        _FLUSHED = True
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
            if _SEEN or _OVERFLOW:
                out_path = os.path.join(_OUT, f"py-{os.getpid()}.txt")
                lines = ["__MUNINN_OVERFLOW__"] if _OVERFLOW else sorted(_SEEN)
                with open(out_path, "w", encoding="utf-8") as fh:
                    fh.write("\n".join(lines) + "\n")
        except Exception:
            pass

    atexit.register(_muninn_flush)

    # Ensure `multiprocessing` worker processes calling `os._exit()` still flush dynamic reads!
    _orig_os_exit = getattr(os, "_exit", None)
    if callable(_orig_os_exit):
        def _muninn_os_exit(code=0):
            try:
                _muninn_flush()
            except Exception:
                pass
            _orig_os_exit(code)
        os._exit = _muninn_os_exit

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
import { threadId } from 'node:worker_threads';

const rawRoot = process.env.MUNINN_AUDIT_WS_ROOT || '';
const outDir = process.env.MUNINN_AUDIT_TRACE_DIR || '';
if (rawRoot && outDir) {
  let realRoot = rawRoot;
  try { realRoot = fs.realpathSync(rawRoot); } catch {}
  const prefix = realRoot.endsWith(path.sep) ? realRoot : realRoot + path.sep;
  const origRealpathSync = fs.realpathSync.bind(fs);
  const origStatSync = fs.statSync.bind(fs);
  const origWriteFileSync = fs.writeFileSync.bind(fs);
  const seen = new Set();
  let overflow = false;

  const recordPath = (candidate, isDirHint = false) => {
    if (!candidate) return;
    if (seen.size >= 4096) {
      overflow = true;
      return;
    }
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
          rel &&
          !rel.startsWith('.git/') &&
          !rel.startsWith('node_modules/') &&
          !rel.startsWith('.wrangler/') &&
          !rel.startsWith('.cloudflare/') &&
          !rel.startsWith('.muninn/') &&
          !rel.startsWith('.cm/') &&
          !rel.startsWith('.raven/') &&
          !rel.startsWith('.orca/')
        ) {
          let isDir = isDirHint;
          if (!isDir) {
            try { isDir = origStatSync(rp).isDirectory(); } catch {}
          }
          seen.add(isDir ? `dir:${rel}` : rel);
        }
      }
    } catch {}
  };

  for (const method of ['readFileSync', 'readFile', 'openSync', 'open', 'createReadStream', 'existsSync', 'statSync']) {
    if (typeof fs[method] === 'function') {
      const orig = fs[method];
      fs[method] = function (file, ...rest) {
        recordPath(file, false);
        return orig.call(this, file, ...rest);
      };
    }
  }
  for (const method of ['readdirSync', 'readdir', 'opendirSync', 'opendir']) {
    if (typeof fs[method] === 'function') {
      const orig = fs[method];
      fs[method] = function (dir, ...rest) {
        recordPath(dir, true);
        return orig.call(this, dir, ...rest);
      };
    }
  }
  for (const method of ['readFile', 'open', 'stat']) {
    if (typeof fsp[method] === 'function') {
      const orig = fsp[method];
      fsp[method] = function (file, ...rest) {
        recordPath(file, false);
        return orig.call(this, file, ...rest);
      };
    }
  }
  for (const method of ['readdir', 'opendir']) {
    if (typeof fsp[method] === 'function') {
      const orig = fsp[method];
      fsp[method] = function (dir, ...rest) {
        recordPath(dir, true);
        return orig.call(this, dir, ...rest);
      };
    }
  }
  try { syncBuiltinESMExports(); } catch {}

  if (typeof Module._load === 'function' && typeof Module._resolveFilename === 'function') {
    const origLoad = Module._load;
    Module._load = function (request, parent, isMain) {
      try {
        const resolved = Module._resolveFilename(request, parent, isMain);
        if (typeof resolved === 'string') recordPath(resolved, false);
      } catch {}
      return origLoad.apply(this, arguments);
    };
  }

  // Intentionally avoid synchronous `Module.registerHooks({ load / resolve })`:
  // in Node 22.15+, registering any sync ESM hook forces `#loadSync`, bypassing async
  // `Module.register(...)` TypeScript loaders (`tsx`, `ts-node/esm`).
  // Note: include `threadId` in trace filename so `worker_threads` pools (e.g. Vitest)
  // never overwrite worker file traces when the main coordinator thread exits last!
  process.on('exit', () => {
    try {
      if (Module._cache) {
        for (const cachedPath of Object.keys(Module._cache)) {
          recordPath(cachedPath, false);
        }
      }
      if (seen.size > 0 || overflow) {
        const dest = path.join(outDir, `node-${process.pid}-${threadId}.txt`);
        const payload = overflow ? '__MUNINN_OVERFLOW__\n' : Array.from(seen).sort().join('\n') + '\n';
        origWriteFileSync(dest, payload, 'utf8');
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

    pub fn load_shared(common_git_dir: &Path, worktree_git_dir: &Path) -> Self {
        if let Ok(bytes) = fs::read(Self::path(common_git_dir)) {
            if let Ok(parsed) = serde_json::from_slice(&bytes) {
                return parsed;
            }
        }
        Self::load(worktree_git_dir)
    }

    pub fn save(&self, git_dir: &Path) {
        let p = Self::path(git_dir);
        if let Some(parent) = p.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(bytes) = serde_json::to_vec_pretty(self) {
            let seq = FOOTPRINT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let tmp = p.with_extension(format!("tmp.{}.{seq}", std::process::id()));
            if fs::write(&tmp, bytes).is_ok() && fs::rename(&tmp, &p).is_err() {
                let _ = fs::remove_file(&tmp);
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
        if is_typecheck_verifier(verifier) {
            return self.entries.remove(&verifier.id).is_some();
        }
        if traced_files.iter().any(|t| t == OVERFLOW_SENTINEL) {
            // Trace overflowed >4096 files: remove any shrunk footprint so Merkle falls back fail-closed to full cone!
            return self.entries.remove(&verifier.id).is_some();
        }
        if traced_files.is_empty() {
            return false;
        }
        let mut trigger_seeds: Vec<String> = if verifier.kind == VerifierKind::StandaloneScript {
            verifier
                .id
                .split_once(':')
                .map(|(_, rel)| vec![rel.to_string()])
                .unwrap_or_default()
        } else if matches!(
            verifier.kind,
            VerifierKind::NodeTestFiles | VerifierKind::PytestFiles
        ) {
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
            if let Some(oldest_key) = self
                .entries
                .iter()
                .min_by_key(|(_, e)| e.updated_at_ms)
                .map(|(k, _)| k.clone())
            {
                self.entries.remove(&oldest_key);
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
        if is_typecheck_verifier(verifier) {
            return None;
        }

        let entry = self.entries.get(&verifier.id)?;
        if entry.traced_files.is_empty() {
            return None;
        }

        let mut refined = BTreeSet::new();
        let mut ast_queue = VecDeque::new();

        if verifier.kind == VerifierKind::NodeTestFiles {
            // A trace can miss a preload or a configured test group input. Keep the
            // project entry's static inputs alongside the observed runtime reads.
            refined.extend(verifier.cone_files.iter().cloned());
        }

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
        if verifier.kind == VerifierKind::StandaloneScript {
            if let Some((_, entry_rel)) = verifier.id.split_once(':') {
                if refined.insert(entry_rel.to_string()) && graph.files.contains_key(entry_rel) {
                    ast_queue.push_back(entry_rel.to_string());
                }
            }
        } else if matches!(
            verifier.kind,
            VerifierKind::NodeTestFiles | VerifierKind::PytestFiles
        ) {
            for target_file in verifier.display_target_labels() {
                if graph.files.contains_key(&target_file) && refined.insert(target_file.clone()) {
                    ast_queue.push_back(target_file);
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

fn node_supports_env_import_option() -> bool {
    static SUPPORTED: OnceLock<bool> = OnceLock::new();
    *SUPPORTED.get_or_init(|| {
        let Ok(out) = Command::new("node").arg("--version").output() else {
            return false;
        };
        if !out.status.success() {
            return false;
        }
        let ver = String::from_utf8_lossy(&out.stdout);
        let nums: Vec<u32> = ver
            .trim()
            .trim_start_matches('v')
            .split('.')
            .filter_map(|p| p.parse::<u32>().ok())
            .collect();
        match (nums.first().copied(), nums.get(1).copied()) {
            (Some(maj), _) if maj >= 19 => true,
            (Some(18), Some(min)) if min >= 19 => true,
            _ => false,
        }
    })
}

fn verifier_uses_node(verifier: &AffectedVerifier) -> bool {
    if matches!(verifier.kind, VerifierKind::NodeTestFiles) {
        return true;
    }
    if verifier.id.starts_with("node.")
        || verifier.id.starts_with("zone.node/ts.")
        || verifier.id.starts_with("zone.typescript.")
    {
        return true;
    }
    let base = verifier
        .program
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(&verifier.program)
        .to_ascii_lowercase();
    matches!(
        base.trim_end_matches(".cmd").trim_end_matches(".exe"),
        "node" | "npm" | "pnpm" | "yarn" | "bun" | "npx" | "vitest" | "jest" | "tsx"
    )
}

pub fn is_typecheck_verifier(verifier: &AffectedVerifier) -> bool {
    let base = verifier
        .program
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(&verifier.program)
        .to_ascii_lowercase();
    let base_clean = base.trim_end_matches(".cmd").trim_end_matches(".exe");
    base_clean == "tsc"
        || verifier.args.iter().any(|a| {
            let al = a.to_ascii_lowercase();
            al == "tsc"
                || al.ends_with("/tsc")
                || al.ends_with("\\tsc")
                || al.contains("typecheck")
                || al.contains("type-check")
                || al == "--noemit"
        })
}

pub fn attach_runtime_file_auditors(
    cmd: &mut Command,
    ws_root: &Path,
    scratch_root: &Path,
    verifier: &AffectedVerifier,
) -> Option<AuditHarnessPaths> {
    if is_typecheck_verifier(verifier) {
        return None;
    }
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

    // Let each runtime realpath both sides of its comparison. On Windows,
    // Rust canonicalize adds a verbatim prefix that Python preserves only on
    // the root, so ordinary open() paths would never match. Harvesting still
    // checks every recorded file against the canonical workspace.
    cmd.env("MUNINN_AUDIT_WS_ROOT", std::path::absolute(ws_root).ok()?);
    cmd.env("MUNINN_AUDIT_TRACE_DIR", &trace_dir);

    let sep = if cfg!(windows) { ";" } else { ":" };
    let new_py_path = match env::var("PYTHONPATH") {
        Ok(prev) if !prev.is_empty() => format!("{}{sep}{prev}", audit_dir.display()),
        _ => audit_dir.display().to_string(),
    };
    cmd.env("PYTHONPATH", new_py_path);

    if verifier_uses_node(verifier) && node_supports_env_import_option() {
        if let Some(file_url) = path_to_encoded_file_url(&node_hook) {
            let flag = format!("--import {file_url}");
            let new_node_opts = match env::var("NODE_OPTIONS") {
                Ok(prev) if !prev.trim().is_empty() => format!("{prev} {flag}"),
                _ => flag,
            };
            cmd.env("NODE_OPTIONS", new_node_opts);
        }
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
            let trimmed = line.trim();
            if trimmed == OVERFLOW_SENTINEL {
                return vec![OVERFLOW_SENTINEL.to_string()];
            }
            if verified.len() >= MAX_FILES_PER_FOOTPRINT {
                return vec![OVERFLOW_SENTINEL.to_string()];
            }
            if let Some(dir_rel) = trimmed.strip_prefix("dir:") {
                let clean_dir = dir_rel.trim_start_matches("./").replace('\\', "/");
                if !clean_dir.is_empty()
                    && !clean_dir.contains("..")
                    && !clean_dir.starts_with('/')
                    && !is_ignored_rel_prefix(&format!("{clean_dir}/"))
                    && ws_root.join(&clean_dir).is_dir()
                {
                    verified.insert(format!("dir:{clean_dir}"));
                }
                continue;
            }
            if let Some((clean_rel, _)) = resolve_confined_workspace_file(ws_root, trimmed) {
                if !is_ignored_rel_prefix(&clean_rel) {
                    verified.insert(clean_rel);
                }
            }
        }
    }
    verified.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::thread;

    use super::*;

    fn dummy_verifier(id: &str) -> AffectedVerifier {
        AffectedVerifier {
            id: id.to_string(),
            kind: VerifierKind::StandaloneScript,
            cwd_rel: ".".to_string(),
            program: "node".to_string(),
            args: vec!["test.mjs".to_string()],
            reason: "test".to_string(),
            cone_files: vec!["test.mjs".to_string()],
        }
    }

    #[test]
    fn footprint_store_evicts_oldest_updated_at_ms_not_alphabetical_first() {
        let dir = tempfile::TempDir::new().unwrap();
        let graph = CausalWorkspaceGraph::build(dir.path());
        let mut store = DynamicFootprintStore::default();

        // Populate `"aaa-newest"` with a recent timestamp and `"zzz-oldest"` with `updated_at_ms = 10`
        store.entries.insert(
            "aaa-newest".to_string(),
            FootprintEntry {
                verifier_id: "aaa-newest".to_string(),
                trigger_seeds: vec!["a.js".to_string()],
                traced_files: vec!["a.js".to_string()],
                updated_at_ms: 9_000_000,
            },
        );
        store.entries.insert(
            "zzz-oldest".to_string(),
            FootprintEntry {
                verifier_id: "zzz-oldest".to_string(),
                trigger_seeds: vec!["z.js".to_string()],
                traced_files: vec!["z.js".to_string()],
                updated_at_ms: 10,
            },
        );
        for i in 0..(MAX_FOOTPRINT_VERIFIERS - 2) {
            let id = format!("mid-{i:04}");
            store.entries.insert(
                id.clone(),
                FootprintEntry {
                    verifier_id: id,
                    trigger_seeds: vec!["m.js".to_string()],
                    traced_files: vec!["m.js".to_string()],
                    updated_at_ms: 50_000 + i as i64,
                },
            );
        }
        assert_eq!(store.entries.len(), MAX_FOOTPRINT_VERIFIERS);

        assert!(store.record_passing_trace(
            &dummy_verifier("script:incoming.mjs"),
            vec!["incoming.mjs".to_string()],
            &graph
        ));
        assert_eq!(store.entries.len(), MAX_FOOTPRINT_VERIFIERS);
        assert!(
            store.entries.contains_key("aaa-newest"),
            "`aaa-newest` must survive eviction"
        );
        assert!(
            !store.entries.contains_key("zzz-oldest"),
            "`zzz-oldest` must be evicted"
        );
    }

    #[test]
    fn concurrent_dynamic_footprint_saves_never_clobber_tmp_or_delete_target() {
        let dir = Arc::new(tempfile::TempDir::new().unwrap());
        let mut handles = Vec::new();
        for t in 0..8 {
            let d = Arc::clone(&dir);
            handles.push(thread::spawn(move || {
                for iter in 0..25 {
                    let mut store = DynamicFootprintStore::default();
                    let id = format!("v-{t}-{iter}");
                    store.entries.insert(
                        id.clone(),
                        FootprintEntry {
                            verifier_id: id,
                            trigger_seeds: vec!["a.ts".to_string()],
                            traced_files: vec!["a.ts".to_string()],
                            updated_at_ms: 1_000 + iter,
                        },
                    );
                    store.save(d.path());
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        let target = DynamicFootprintStore::path(dir.path());
        assert!(
            target.is_file(),
            "dynamic-footprints.json must remain intact"
        );
        let loaded = DynamicFootprintStore::load(dir.path());
        assert_eq!(loaded.entries.len(), 1);
        let leftovers: Vec<_> = fs::read_dir(target.parent().unwrap())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
            .collect();
        assert!(leftovers.is_empty(), "no leaked .tmp files: {leftovers:?}");
    }
}
