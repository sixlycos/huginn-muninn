#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::UNIX_EPOCH;

use muninn_protocol::PolyglotScanReport;
use regex::Regex;
use serde::{Deserialize, Serialize};
use tree_sitter::{Node, Parser};

use crate::autosense::scan_workspace_topology;
use crate::languages::{extract_sfc_script_preserving_lines, BuiltinLang};
use crate::resolver::{
    load_tsconfig_aliases, normalize_lexically, resolve_import_target, TsPathAliases,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CausalSymbolKind {
    Function,
    Method,
    Struct,
    Enum,
    Trait,
    Interface,
    Type,
    Class,
    Const,
    Test,
}

impl CausalSymbolKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Function => "fn",
            Self::Method => "method",
            Self::Struct => "struct",
            Self::Enum => "enum",
            Self::Trait => "trait",
            Self::Interface => "interface",
            Self::Type => "type",
            Self::Class => "class",
            Self::Const => "const",
            Self::Test => "test",
        }
    }

    pub fn is_type_like(&self) -> bool {
        matches!(
            self,
            Self::Struct | Self::Enum | Self::Trait | Self::Interface | Self::Type | Self::Class
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CausalSymbol {
    pub name: String,
    pub kind: CausalSymbolKind,
    pub exported: bool,
    pub is_test: bool,
    pub start_line: usize,
    pub end_line: usize,
    pub signature: String,
    /// 16-hex-char BLAKE3 digest of whitespace-normalized AST text for antibody lifecycle anchoring.
    pub ast_hash: String,
    pub type_refs: Vec<String>,
    pub callees: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ResolvedImportEdge {
    pub local_name: String,
    pub exported_name: String,
    pub target_file: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CausalCallSite {
    pub line: usize,
    pub caller_symbol: Option<String>,
    pub qualifier: Option<String>,
    pub callee: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CausalFileNode {
    pub rel_path: String,
    pub mtime_nanos: u64,
    pub size: u64,
    pub blake3_hex: String,
    pub is_test_file: bool,
    pub symbols: Vec<CausalSymbol>,
    pub imports: Vec<ResolvedImportEdge>,
    pub embedded_assets: Vec<String>,
    pub call_sites: Vec<CausalCallSite>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RustPackageMeta {
    pub name: String,
    pub norm_name: String,
    pub rel_dir: String,
    pub lib_entry: Option<String>,
    pub integration_tests: BTreeMap<String, String>, // test_name -> rel_path
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerifierKind {
    CargoLibUnit,
    CargoIntegrationTest,
    CargoCheckPackage,
    PytestFiles,
    GoPackages,
    ZoneCommand,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct AffectedVerifier {
    pub id: String,
    pub kind: VerifierKind,
    pub cwd_rel: String,
    pub program: String,
    pub args: Vec<String>,
    pub reason: String,
    pub cone_files: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExternalTwinNote {
    pub partner: String,
    pub source: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExternalAntibodyNote {
    pub id: String,
    pub category: String,
    pub anchor: String,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FocalSnippet {
    pub file: String,
    pub symbol: String,
    pub kind: String,
    pub start_line: usize,
    pub end_line: usize,
    pub ast_hash: String,
    pub code: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BoundaryTypeSnippet {
    pub file: String,
    pub symbol: String,
    pub kind: String,
    pub line: usize,
    pub definition: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CallerSiteSnippet {
    pub file: String,
    pub line: usize,
    pub caller_symbol: Option<String>,
    pub callee: String,
    pub excerpt: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifierHint {
    pub id: String,
    pub file: Option<String>,
    pub symbol: Option<String>,
    pub line: Option<usize>,
    pub command: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CausalSliceReport {
    pub query: String,
    pub token_budget: usize,
    pub slice_tokens_est: usize,
    pub naive_files_involved: usize,
    pub naive_full_read_bytes: usize,
    pub naive_full_read_tokens_est: usize,
    pub compression_ratio: f64,
    pub focal: Vec<FocalSnippet>,
    pub boundary_types: Vec<BoundaryTypeSnippet>,
    pub call_sites: Vec<CallerSiteSnippet>,
    pub coupled_twins: Vec<ExternalTwinNote>,
    pub verifiers: Vec<VerifierHint>,
    pub antibodies: Vec<ExternalAntibodyNote>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CausalWorkspaceGraph {
    pub report: PolyglotScanReport,
    pub ts_aliases: HashMap<String, TsPathAliases>,
    pub rust_packages: Vec<RustPackageMeta>,
    pub files: BTreeMap<String, CausalFileNode>,
    /// target_file (or `dir:<go_pkg>`) -> set of importer rel_paths
    pub reverse_importers: BTreeMap<String, BTreeSet<String>>,
    /// embedded asset rel_path -> set of embedding source rel_paths
    pub asset_embedders: BTreeMap<String, BTreeSet<String>>,
}

const IGNORED_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    "dist",
    "build",
    ".next",
    ".nuxt",
    ".svelte-kit",
    ".turbo",
    ".venv",
    "venv",
    "vendor",
    "__pycache__",
    ".cm",
    ".muninn",
    ".raven",
];

pub fn estimate_tokens(text: &str) -> usize {
    // Standard ~4 UTF-8 bytes per BPE token heuristic on source code (never zero for non-empty).
    if text.is_empty() {
        0
    } else {
        text.len().div_ceil(4)
    }
}

fn file_mtime_and_size(meta: &fs::Metadata) -> (u64, u64) {
    let mtime_nanos = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    (mtime_nanos, meta.len())
}

fn short_ast_hash(text: &str) -> String {
    let compact: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let hex = blake3::hash(compact.as_bytes()).to_hex();
    hex.as_str()[..16].to_string()
}

fn is_test_rel_path(rel: &str) -> bool {
    let lower = rel.to_ascii_lowercase();
    let base = lower.rsplit('/').next().unwrap_or(&lower);
    lower.starts_with("tests/")
        || lower.contains("/tests/")
        || lower.contains("/__tests__/")
        || base.starts_with("test_")
        || base.ends_with("_test.go")
        || base.ends_with("_test.py")
        || base.ends_with("_test.rs")
        || base.contains(".test.")
        || base.contains(".spec.")
}

impl CausalWorkspaceGraph {
    pub fn load_or_refresh(ws_root: &Path, git_dir: Option<&Path>) -> Self {
        if let Some(gd) = git_dir {
            let cache_path = gd.join("muninn").join("causal.bin");
            if let Ok(bytes) = fs::read(&cache_path) {
                if bytes.starts_with(b"MUNCSL01") {
                    if let Ok(mut cached) = postcard::from_bytes::<Self>(&bytes[8..]) {
                        let changed = cached.refresh_incremental(ws_root);
                        if changed > 0 {
                            cached.save_cache(gd);
                        }
                        return cached;
                    }
                }
            }
            let fresh = Self::build(ws_root);
            fresh.save_cache(gd);
            fresh
        } else {
            Self::build(ws_root)
        }
    }

    pub fn save_cache(&self, git_dir: &Path) {
        let dir = git_dir.join("muninn");
        if fs::create_dir_all(&dir).is_ok() {
            if let Ok(body) = postcard::to_stdvec(self) {
                let mut out = Vec::with_capacity(8 + body.len());
                out.extend_from_slice(b"MUNCSL01");
                out.extend_from_slice(&body);
                let p = dir.join("causal.bin");
                let tmp = dir.join(format!("causal.bin.tmp.{}", std::process::id()));
                if fs::write(&tmp, out).is_ok() && fs::rename(&tmp, &p).is_err() {
                    let _ = fs::remove_file(&p);
                    let _ = fs::rename(&tmp, &p);
                }
            }
        }
    }

    pub fn build(ws_root: &Path) -> Self {
        let report = scan_workspace_topology(ws_root);
        let ts_aliases = load_tsconfig_aliases(ws_root, &report);
        let rust_packages = discover_rust_packages(ws_root);
        let mut graph = Self {
            report,
            ts_aliases,
            rust_packages,
            files: BTreeMap::new(),
            reverse_importers: BTreeMap::new(),
            asset_embedders: BTreeMap::new(),
        };
        let _ = graph.refresh_incremental(ws_root);
        graph
    }

    /// Incrementally refresh only added, modified, or deleted source files on disk.
    /// Returns the number of re-parsed files.
    pub fn refresh_incremental(&mut self, ws_root: &Path) -> usize {
        let mut disk = Vec::new();
        walk_workspace_sources(ws_root, ws_root, &mut disk);

        let mut seen = BTreeSet::new();
        let mut reparsed = 0usize;
        let mut topology_changed = false;

        for (rel, full_path, mtime, size) in disk {
            if rel.ends_with("Cargo.toml")
                || rel.ends_with("package.json")
                || rel.ends_with("tsconfig.json")
                || rel.ends_with("go.mod")
            {
                continue;
            }
            seen.insert(rel.clone());
            let unchanged = self
                .files
                .get(&rel)
                .is_some_and(|n| n.mtime_nanos == mtime && n.size == size);
            if unchanged {
                continue;
            }
            let Ok(raw_src) = fs::read_to_string(&full_path) else {
                continue;
            };
            if !self.files.contains_key(&rel) {
                topology_changed = true;
            }
            let node = parse_causal_file(
                ws_root,
                &rel,
                &full_path,
                &raw_src,
                mtime,
                size,
                &self.report,
                &self.ts_aliases,
                &self.rust_packages,
            );
            self.files.insert(rel, node);
            reparsed += 1;
        }

        let removed: Vec<String> = self
            .files
            .keys()
            .filter(|k| !seen.contains(*k))
            .cloned()
            .collect();
        if !removed.is_empty() {
            topology_changed = true;
            for k in removed {
                self.files.remove(&k);
            }
        }

        if topology_changed {
            self.rust_packages = discover_rust_packages(ws_root);
        }
        if reparsed > 0 || topology_changed {
            self.rebuild_reverse_edges();
        }
        reparsed
    }

    fn rebuild_reverse_edges(&mut self) {
        self.reverse_importers.clear();
        self.asset_embedders.clear();
        for (rel, node) in &self.files {
            for imp in &node.imports {
                if imp.target_file != *rel {
                    self.reverse_importers
                        .entry(imp.target_file.clone())
                        .or_default()
                        .insert(rel.clone());
                }
            }
            for asset in &node.embedded_assets {
                self.asset_embedders
                    .entry(asset.clone())
                    .or_default()
                    .insert(rel.clone());
            }
        }
    }

    pub fn symbol_count(&self) -> usize {
        self.files.values().map(|f| f.symbols.len()).sum()
    }

    /// Compute the transitive set of files affected by changes to `seed_files`.
    pub fn transitive_affected_files(&self, seed_files: &[String]) -> BTreeSet<String> {
        let mut visited = BTreeSet::new();
        let mut queue = VecDeque::new();

        for raw in seed_files {
            let norm = raw.replace('\\', "/");
            if visited.insert(norm.clone()) {
                queue.push_back(norm.clone());
            }
            if let Some(embedders) = self.asset_embedders.get(&norm) {
                for emb in embedders {
                    if visited.insert(emb.clone()) {
                        queue.push_back(emb.clone());
                    }
                }
            }
        }

        while let Some(cur) = queue.pop_front() {
            if let Some(importers) = self.reverse_importers.get(&cur) {
                for imp in importers {
                    if visited.insert(imp.clone()) {
                        queue.push_back(imp.clone());
                    }
                }
            }
            // Go directory-level package importers
            let pkg_tag = format!("dir:{}", cur.rsplit_once('/').map_or("", |(d, _)| d));
            if let Some(importers) = self.reverse_importers.get(&pkg_tag) {
                for imp in importers {
                    if visited.insert(imp.clone()) {
                        queue.push_back(imp.clone());
                    }
                }
            }
            // Rust parent module re-export chain (e.g. `src/foo/bar.rs` -> `src/foo.rs` or `src/lib.rs`)
            if cur.ends_with(".rs") {
                for parent_cand in rust_parent_module_candidates(&cur) {
                    if self.files.contains_key(&parent_cand) && visited.insert(parent_cand.clone())
                    {
                        queue.push_back(parent_cand);
                    }
                }
            }
        }

        visited
    }

    /// Select the minimal sound set of verifier targets covering `changed_files`.
    pub fn affected_verifiers(
        &self,
        ws_root: &Path,
        changed_files: &[String],
    ) -> Vec<AffectedVerifier> {
        if changed_files.is_empty() {
            return Vec::new();
        }
        let cone = self.transitive_affected_files(changed_files);
        let mut verifiers = BTreeMap::<String, AffectedVerifier>::new();

        // Check if root Cargo.toml or Cargo.lock changed -> full workspace check/test fallback
        let global_rust_manifest_changed = cone
            .iter()
            .any(|f| f == "Cargo.toml" || f == "Cargo.lock" || f.ends_with("rust-toolchain.toml"));

        if !self.rust_packages.is_empty() {
            if global_rust_manifest_changed {
                let id = "rust.workspace:all".to_string();
                let mut all_inputs = Vec::new();
                collect_all_files_under(ws_root, ws_root, &mut all_inputs);
                all_inputs.sort();
                all_inputs.dedup();
                verifiers.insert(
                    id.clone(),
                    AffectedVerifier {
                        id,
                        kind: VerifierKind::CargoLibUnit,
                        cwd_rel: ".".to_string(),
                        program: "cargo".to_string(),
                        args: vec![
                            "test".into(),
                            "--workspace".into(),
                            "--offline".into(),
                            "--locked".into(),
                        ],
                        reason: "Root Cargo manifest/lockfile modified".to_string(),
                        cone_files: all_inputs,
                    },
                );
            } else {
                for pkg in &self.rust_packages {
                    let pkg_prefix = if pkg.rel_dir.is_empty() || pkg.rel_dir == "." {
                        String::new()
                    } else {
                        format!("{}/", pkg.rel_dir)
                    };

                    // Collect files in cone belonging to this Cargo package
                    let pkg_cone: Vec<String> = cone
                        .iter()
                        .filter(|f| {
                            if pkg_prefix.is_empty() {
                                !self.rust_packages.iter().any(|other| {
                                    !other.rel_dir.is_empty()
                                        && other.rel_dir != "."
                                        && f.starts_with(&format!("{}/", other.rel_dir))
                                })
                            } else {
                                f.starts_with(&pkg_prefix)
                            }
                        })
                        .cloned()
                        .collect();

                    if pkg_cone.is_empty() {
                        continue;
                    }

                    let lib_or_bin_touched = pkg_cone.iter().any(|f| {
                        let sub = f.strip_prefix(&pkg_prefix).unwrap_or(f);
                        sub.starts_with("src/") || sub == "Cargo.toml" || sub == "build.rs"
                    });

                    if lib_or_bin_touched {
                        let id = format!("rust.lib:{}", pkg.name);
                        // Include all files inside this package + upstream crate dependencies in cone hash
                        let full_pkg_inputs =
                            self.collect_package_cone_files(ws_root, &pkg.rel_dir);
                        verifiers.insert(
                            id.clone(),
                            AffectedVerifier {
                                id,
                                kind: VerifierKind::CargoLibUnit,
                                cwd_rel: ".".to_string(),
                                program: "cargo".to_string(),
                                args: vec![
                                    "test".into(),
                                    "-p".into(),
                                    pkg.name.clone(),
                                    "--lib".into(),
                                    "--bins".into(),
                                    "--offline".into(),
                                ],
                                reason: format!("Rust crate `{}` source in causal cone", pkg.name),
                                cone_files: full_pkg_inputs,
                            },
                        );
                    }

                    // Select ONLY affected integration tests (`tests/*.rs`) in this package!
                    for (test_name, test_rel) in &pkg.integration_tests {
                        let test_directly_in_cone = cone.contains(test_rel);
                        let test_imports_cone = self.files.get(test_rel).is_some_and(|tnode| {
                            tnode
                                .imports
                                .iter()
                                .any(|imp| cone.contains(&imp.target_file))
                        });
                        if test_directly_in_cone || test_imports_cone {
                            let id = format!("rust.test:{}:{test_name}", pkg.name);
                            let mut inputs = self.collect_package_cone_files(ws_root, &pkg.rel_dir);
                            let tests_dir = if pkg.rel_dir.is_empty() || pkg.rel_dir == "." {
                                ws_root.join("tests")
                            } else {
                                ws_root.join(&pkg.rel_dir).join("tests")
                            };
                            collect_all_files_under(ws_root, &tests_dir, &mut inputs);
                            if !inputs.contains(test_rel) {
                                inputs.push(test_rel.clone());
                            }
                            for asset in self
                                .files
                                .get(test_rel)
                                .map(|n| n.embedded_assets.clone())
                                .unwrap_or_default()
                            {
                                if !inputs.contains(&asset) {
                                    inputs.push(asset);
                                }
                            }
                            inputs.sort();
                            inputs.dedup();
                            verifiers.insert(
                                id.clone(),
                                AffectedVerifier {
                                    id,
                                    kind: VerifierKind::CargoIntegrationTest,
                                    cwd_rel: ".".to_string(),
                                    program: "cargo".to_string(),
                                    args: vec![
                                        "test".into(),
                                        "-p".into(),
                                        pkg.name.clone(),
                                        "--test".into(),
                                        test_name.clone(),
                                        "--offline".into(),
                                    ],
                                    reason: format!(
                                        "Integration test `{test_name}` depends on modified causal cone"
                                    ),
                                    cone_files: inputs,
                                },
                            );
                        }
                    }
                }
            }
        }

        // Python / Go / Node-TS zones
        for zone in &self.report.zones {
            if zone.ecosystem == "rust" {
                continue;
            }
            let z_prefix = if zone.rel_root.is_empty() || zone.rel_root == "." {
                String::new()
            } else {
                format!("{}/", zone.rel_root)
            };
            let zone_cone: Vec<String> = cone
                .iter()
                .filter(|f| z_prefix.is_empty() || f.starts_with(&z_prefix))
                .cloned()
                .collect();
            if zone_cone.is_empty() {
                continue;
            }

            let zone_dir = if zone.rel_root.is_empty() || zone.rel_root == "." {
                ws_root.to_path_buf()
            } else {
                ws_root.join(&zone.rel_root)
            };
            let mut full_zone_inputs = Vec::new();
            collect_all_files_under(ws_root, &zone_dir, &mut full_zone_inputs);
            full_zone_inputs.sort();
            full_zone_inputs.dedup();

            if zone.ecosystem == "python" {
                let py_tests: Vec<String> = zone_cone
                    .iter()
                    .filter(|f| {
                        f.ends_with(".py") && is_test_rel_path(f) && ws_root.join(f).is_file()
                    })
                    .map(|f| f.strip_prefix(&z_prefix).unwrap_or(f).to_string())
                    .collect();
                let cwd_rel = if zone.rel_root.is_empty() {
                    ".".to_string()
                } else {
                    zone.rel_root.clone()
                };
                let use_uv = ws_root.join(&cwd_rel).join("uv.lock").is_file();
                let venv_pytest_unix = ws_root.join(&cwd_rel).join(".venv/bin/pytest");
                let venv_pytest_win = ws_root.join(&cwd_rel).join(".venv/Scripts/pytest.exe");
                let (program, mut args, uses_unittest) = if use_uv {
                    (
                        "uv".to_string(),
                        vec!["run".into(), "pytest".into(), "-q".into()],
                        false,
                    )
                } else if venv_pytest_unix.is_file() {
                    (
                        venv_pytest_unix.to_string_lossy().into_owned(),
                        vec!["-q".into()],
                        false,
                    )
                } else if venv_pytest_win.is_file() {
                    (
                        venv_pytest_win.to_string_lossy().into_owned(),
                        vec!["-q".into()],
                        false,
                    )
                } else if executable_on_path("pytest") {
                    ("pytest".to_string(), vec!["-q".into()], false)
                } else {
                    (
                        if cfg!(windows) { "python" } else { "python3" }.to_string(),
                        vec!["-m".into(), "unittest".into()],
                        true,
                    )
                };
                if !py_tests.is_empty() {
                    args.extend(py_tests.clone());
                    let id = format!("python.pytest:{}:{}", cwd_rel, py_tests.join(","));
                    verifiers.insert(
                        id.clone(),
                        AffectedVerifier {
                            id,
                            kind: VerifierKind::PytestFiles,
                            cwd_rel,
                            program,
                            args,
                            reason: "Affected Python test modules in causal cone".to_string(),
                            cone_files: full_zone_inputs,
                        },
                    );
                } else {
                    if uses_unittest {
                        args.extend([
                            "discover".into(),
                            "-s".into(),
                            ".".into(),
                            "-p".into(),
                            "test*.py".into(),
                        ]);
                    }
                    let id = format!("python.pytest_all:{cwd_rel}");
                    verifiers.insert(
                        id.clone(),
                        AffectedVerifier {
                            id,
                            kind: VerifierKind::PytestFiles,
                            cwd_rel,
                            program,
                            args,
                            reason: "Python zone modified (fail-closed suite run)".to_string(),
                            cone_files: full_zone_inputs,
                        },
                    );
                }
            } else if zone.ecosystem == "go" {
                let mut pkgs = BTreeSet::new();
                for f in &zone_cone {
                    if f.ends_with(".go") {
                        let sub = f.strip_prefix(&z_prefix).unwrap_or(f);
                        let dir = sub.rsplit_once('/').map_or(".", |(d, _)| d);
                        if dir == "." {
                            pkgs.insert(".".to_string());
                        } else if zone_dir.join(dir).is_dir() {
                            pkgs.insert(format!("./{dir}"));
                        }
                    }
                }
                let cwd_rel = if zone.rel_root.is_empty() {
                    ".".to_string()
                } else {
                    zone.rel_root.clone()
                };
                let mut args = vec!["test".to_string()];
                if pkgs.is_empty() {
                    args.push("./...".to_string());
                } else {
                    args.extend(pkgs.iter().cloned());
                }
                let id = format!("go.test:{cwd_rel}:{}", args[1..].join(","));
                verifiers.insert(
                    id.clone(),
                    AffectedVerifier {
                        id,
                        kind: VerifierKind::GoPackages,
                        cwd_rel,
                        program: "go".to_string(),
                        args,
                        reason: "Affected Go packages in causal cone".to_string(),
                        cone_files: full_zone_inputs,
                    },
                );
            } else {
                let cwd_rel = if zone.rel_root.is_empty() {
                    ".".to_string()
                } else {
                    zone.rel_root.clone()
                };
                let mut zone_cmds: Vec<(&str, &str)> = Vec::new();
                if let Some(c) = zone.check_cmd.as_deref() {
                    zone_cmds.push(("check", c));
                }
                if let Some(t) = zone.test_cmd.as_deref() {
                    if zone.check_cmd.as_deref() != Some(t) {
                        zone_cmds.push(("test", t));
                    }
                }
                for (slot, cmd_str) in zone_cmds {
                    let parts: Vec<String> =
                        cmd_str.split_whitespace().map(str::to_string).collect();
                    if let Some((prog, rest)) = parts.split_first() {
                        let id = format!("zone.{}.{slot}:{cwd_rel}", zone.ecosystem);
                        verifiers.insert(
                            id.clone(),
                            AffectedVerifier {
                                id,
                                kind: VerifierKind::ZoneCommand,
                                cwd_rel: cwd_rel.clone(),
                                program: prog.clone(),
                                args: rest.to_vec(),
                                reason: format!("Affected {} sub-project ({slot})", zone.ecosystem),
                                cone_files: full_zone_inputs.clone(),
                            },
                        );
                    }
                }
            }
        }

        verifiers.into_values().collect()
    }

    fn collect_package_cone_files(&self, ws_root: &Path, pkg_rel_dir: &str) -> Vec<String> {
        let prefix = if pkg_rel_dir.is_empty() || pkg_rel_dir == "." {
            String::new()
        } else {
            format!("{pkg_rel_dir}/")
        };
        let mut out = BTreeSet::new();
        out.insert("Cargo.toml".to_string());
        out.insert("Cargo.lock".to_string());

        let mut visited_pkg_dirs = BTreeSet::new();
        let mut pkg_queue = VecDeque::new();
        pkg_queue.push_back(pkg_rel_dir.to_string());

        let mut file_queue = VecDeque::new();
        for rel in self.files.keys() {
            let in_pkg = if prefix.is_empty() {
                rel.starts_with("src/")
            } else {
                rel.starts_with(&format!("{prefix}src/"))
            };
            if in_pkg && out.insert(rel.clone()) {
                file_queue.push_back(rel.clone());
            }
        }
        // Traverse upstream cross-crate files and discover all transitive upstream Cargo packages!
        while let Some(cur) = file_queue.pop_front() {
            if let Some(node) = self.files.get(&cur) {
                for imp in &node.imports {
                    if self.files.contains_key(&imp.target_file)
                        && out.insert(imp.target_file.clone())
                    {
                        file_queue.push_back(imp.target_file.clone());
                    }
                    if let Some(up_pkg) = self.rust_packages.iter().find(|p| {
                        !p.rel_dir.is_empty()
                            && p.rel_dir != "."
                            && imp.target_file.starts_with(&format!("{}/", p.rel_dir))
                    }) {
                        pkg_queue.push_back(up_pkg.rel_dir.clone());
                    }
                }
                for asset in &node.embedded_assets {
                    out.insert(asset.clone());
                }
            }
        }

        while let Some(pdir) = pkg_queue.pop_front() {
            if !visited_pkg_dirs.insert(pdir.clone()) {
                continue;
            }
            let pkg_fs_dir = if pdir.is_empty() || pdir == "." {
                if ws_root.join("build.rs").is_file() {
                    out.insert("build.rs".to_string());
                }
                ws_root.to_path_buf()
            } else {
                out.insert(format!("{pdir}/Cargo.toml"));
                if ws_root.join(&pdir).join("build.rs").is_file() {
                    out.insert(format!("{pdir}/build.rs"));
                }
                ws_root.join(&pdir)
            };
            let mut src_files = Vec::new();
            collect_all_files_under(ws_root, &pkg_fs_dir.join("src"), &mut src_files);
            for sf in src_files {
                out.insert(sf);
            }
        }

        out.into_iter().collect()
    }

    /// Build a 5-layer token-budgeted Causal Slice around `query_target` (or `dirty_files` when empty).
    pub fn build_slice(
        &self,
        ws_root: &Path,
        query_target: Option<&str>,
        dirty_files: &[String],
        token_budget: usize,
        twins: &[ExternalTwinNote],
        antibodies: &[ExternalAntibodyNote],
    ) -> CausalSliceReport {
        let budget = token_budget.clamp(120, 8192);
        let char_budget = budget * 4;
        let query_label = query_target
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| {
                if dirty_files.is_empty() {
                    "workspace".to_string()
                } else {
                    format!("dirty({})", dirty_files.join(", "))
                }
            });

        let matched_targets = self.resolve_query_targets(query_target, dirty_files);

        let mut naive_files = BTreeSet::<String>::new();
        let mut focal = Vec::new();
        let mut focal_chars = 0usize;
        let focal_cap = (char_budget * 46) / 100;

        let mut needed_types = BTreeSet::<String>::new();
        let mut target_files = BTreeSet::<String>::new();
        let mut target_symbol_names = BTreeSet::<String>::new();

        for (rel, sym_idx) in &matched_targets {
            naive_files.insert(rel.clone());
            target_files.insert(rel.clone());
            let Some(fnode) = self.files.get(rel) else {
                continue;
            };
            let Some(sym) = fnode.symbols.get(*sym_idx) else {
                continue;
            };
            target_symbol_names.insert(sym.name.clone());
            for tr in &sym.type_refs {
                needed_types.insert(tr.clone());
            }

            if focal_chars >= focal_cap && !focal.is_empty() {
                continue;
            }
            let raw_src = fs::read_to_string(ws_root.join(rel)).unwrap_or_default();
            let remaining = focal_cap.saturating_sub(focal_chars).max(240);
            let snippet = extract_numbered_lines(&raw_src, sym.start_line, sym.end_line, remaining);
            focal_chars += snippet.len();
            focal.push(FocalSnippet {
                file: rel.clone(),
                symbol: sym.name.clone(),
                kind: sym.kind.as_str().to_string(),
                start_line: sym.start_line,
                end_line: sym.end_line,
                ast_hash: sym.ast_hash.clone(),
                code: snippet,
            });
        }

        // Fallback when target matched a confined regular workspace file with no parsed AST symbols
        if focal.is_empty() {
            if let Some(q) = query_target {
                let raw_part = q.split([':', '#']).next().unwrap_or(q);
                if let Some((clean_file, candidate)) =
                    resolve_confined_workspace_file(ws_root, raw_part)
                {
                    naive_files.insert(clean_file.clone());
                    target_files.insert(clean_file.clone());
                    let raw = fs::read_to_string(&candidate).unwrap_or_default();
                    let total_lines = raw.lines().count().max(1);
                    let snippet = extract_numbered_lines(&raw, 1, total_lines.min(60), focal_cap);
                    focal.push(FocalSnippet {
                        file: clean_file,
                        symbol: "<file>".to_string(),
                        kind: "file".to_string(),
                        start_line: 1,
                        end_line: total_lines.min(60),
                        ast_hash: short_ast_hash(&raw),
                        code: snippet,
                    });
                }
            }
        }

        // Layer 2: Cross-file Boundary Types (~18% budget)
        let type_cap = (char_budget * 18) / 100;
        let mut type_chars = 0usize;
        let mut boundary_types = Vec::new();
        let mut seen_types = BTreeSet::new();

        // Check resolved imports of focal files first for 0-false-positive type lookup
        let mut candidate_type_files = Vec::new();
        for tf in &target_files {
            if let Some(fnode) = self.files.get(tf) {
                for imp in &fnode.imports {
                    candidate_type_files.push((imp.exported_name.clone(), imp.target_file.clone()));
                }
            }
        }
        for tname in &needed_types {
            if target_symbol_names.contains(tname) || !seen_types.insert(tname.clone()) {
                continue;
            }
            if type_chars >= type_cap {
                break;
            }
            let hit = candidate_type_files
                .iter()
                .find_map(|(ename, tfile)| {
                    if ename == tname || ename == "*" {
                        self.files.get(tfile).and_then(|fn_node| {
                            fn_node
                                .symbols
                                .iter()
                                .find(|s| &s.name == tname && s.kind.is_type_like())
                                .map(|s| (tfile.clone(), s))
                        })
                    } else {
                        None
                    }
                })
                .or_else(|| {
                    self.files.iter().find_map(|(rel, fn_node)| {
                        fn_node
                            .symbols
                            .iter()
                            .find(|s| &s.name == tname && s.kind.is_type_like() && s.exported)
                            .map(|s| (rel.clone(), s))
                    })
                });

            if let Some((tfile, sym)) = hit {
                naive_files.insert(tfile.clone());
                let raw = fs::read_to_string(ws_root.join(&tfile)).unwrap_or_default();
                let def = extract_numbered_lines(
                    &raw,
                    sym.start_line,
                    sym.end_line.min(sym.start_line + 12),
                    280,
                );
                type_chars += def.len();
                boundary_types.push(BoundaryTypeSnippet {
                    file: tfile,
                    symbol: sym.name.clone(),
                    kind: sym.kind.as_str().to_string(),
                    line: sym.start_line,
                    definition: def,
                });
            }
        }

        // Layer 3: Proven Call Sites (~22% budget)
        let caller_cap = (char_budget * 22) / 100;
        let mut caller_chars = 0usize;
        let mut call_sites = Vec::new();

        let mut importer_candidates = BTreeSet::new();
        for tf in &target_files {
            if let Some(imps) = self.reverse_importers.get(tf) {
                importer_candidates.extend(imps.iter().cloned());
            }
            let pkg_tag = format!("dir:{}", tf.rsplit_once('/').map_or("", |(d, _)| d));
            if let Some(imps) = self.reverse_importers.get(&pkg_tag) {
                importer_candidates.extend(imps.iter().cloned());
            }
            // Same-file internal callers too!
            importer_candidates.insert(tf.clone());
        }

        for caller_rel in &importer_candidates {
            let Some(cnode) = self.files.get(caller_rel) else {
                continue;
            };
            let mut file_matched_any = false;
            let mut cached_raw: Option<String> = None;

            for cs in &cnode.call_sites {
                if !target_symbol_names.is_empty() && !target_symbol_names.contains(&cs.callee) {
                    continue;
                }
                // Skip self-recursive header line if same symbol
                if caller_rel == focal.first().map(|f| f.file.as_str()).unwrap_or("")
                    && cs.caller_symbol.as_deref() == focal.first().map(|f| f.symbol.as_str())
                {
                    continue;
                }
                file_matched_any = true;
                if caller_chars >= caller_cap || call_sites.len() >= 6 {
                    continue;
                }
                let raw = cached_raw.get_or_insert_with(|| {
                    fs::read_to_string(ws_root.join(caller_rel)).unwrap_or_default()
                });
                let start = cs.line.saturating_sub(1).max(1);
                let end = cs.line + 2;
                let excerpt = extract_numbered_lines(raw, start, end, 200);
                caller_chars += excerpt.len();
                call_sites.push(CallerSiteSnippet {
                    file: caller_rel.clone(),
                    line: cs.line,
                    caller_symbol: cs.caller_symbol.clone(),
                    callee: cs.callee.clone(),
                    excerpt,
                });
            }
            if file_matched_any
                || (target_symbol_names.is_empty() && !target_files.contains(caller_rel))
            {
                naive_files.insert(caller_rel.clone());
            }
        }

        // Layer 5: Guardian Verifiers (unit tests + integration tests + affected verifier commands)
        let seed_vec: Vec<String> = target_files.iter().cloned().collect();
        let affected = self.affected_verifiers(ws_root, &seed_vec);
        let mut verifiers = Vec::new();

        // Also surface specific test functions inside target files or importer test files
        for rel in target_files.iter().chain(importer_candidates.iter()) {
            if verifiers.len() >= 4 {
                break;
            }
            let Some(fnode) = self.files.get(rel) else {
                continue;
            };
            for sym in &fnode.symbols {
                if !sym.is_test {
                    continue;
                }
                let calls_target = target_symbol_names.is_empty()
                    || sym.callees.iter().any(|c| target_symbol_names.contains(c))
                    || fnode.is_test_file;
                if calls_target {
                    naive_files.insert(rel.clone());
                    let cmd = self.suggest_single_test_command(rel, &sym.name);
                    if !verifiers.iter().any(|v: &VerifierHint| v.command == cmd) {
                        verifiers.push(VerifierHint {
                            id: format!("test:{rel}::{}", sym.name),
                            file: Some(rel.clone()),
                            symbol: Some(sym.name.clone()),
                            line: Some(sym.start_line),
                            command: cmd,
                        });
                    }
                    if verifiers.len() >= 4 {
                        break;
                    }
                }
            }
        }
        for av in affected.iter().take(3) {
            let cmd = if av.args.is_empty() {
                av.program.clone()
            } else {
                format!("{} {}", av.program, av.args.join(" "))
            };
            if !verifiers.iter().any(|v| v.command == cmd) {
                verifiers.push(VerifierHint {
                    id: av.id.clone(),
                    file: None,
                    symbol: None,
                    line: None,
                    command: cmd,
                });
            }
        }

        // Calculate transparent, auditable naive full-file read cost across `naive_files`
        let mut naive_bytes = 0usize;
        for nf in &naive_files {
            if let Some(fnode) = self.files.get(nf) {
                naive_bytes += fnode.size as usize;
            } else if let Ok(meta) = fs::metadata(ws_root.join(nf)) {
                naive_bytes += meta.len() as usize;
            }
        }
        let naive_tokens = naive_bytes.div_ceil(4);

        let mut report = CausalSliceReport {
            query: query_label,
            token_budget: budget,
            slice_tokens_est: 0,
            naive_files_involved: naive_files.len(),
            naive_full_read_bytes: naive_bytes,
            naive_full_read_tokens_est: naive_tokens,
            compression_ratio: 1.0,
            focal,
            boundary_types,
            call_sites,
            coupled_twins: twins.iter().take(5).cloned().collect(),
            verifiers,
            antibodies: antibodies.iter().take(5).cloned().collect(),
        };
        let rendered = format_causal_slice_human(&report);
        report.slice_tokens_est = estimate_tokens(&rendered);
        if report.slice_tokens_est > 0 && naive_tokens > 0 {
            report.compression_ratio =
                (naive_tokens as f64 / report.slice_tokens_est as f64 * 10.0).round() / 10.0;
        }
        report
    }

    fn suggest_single_test_command(&self, rel: &str, test_fn: &str) -> String {
        for pkg in &self.rust_packages {
            for (tname, trel) in &pkg.integration_tests {
                if trel == rel {
                    return format!("cargo test -p {} --test {tname} {test_fn}", pkg.name);
                }
            }
            let prefix = if pkg.rel_dir.is_empty() || pkg.rel_dir == "." {
                String::new()
            } else {
                format!("{}/", pkg.rel_dir)
            };
            if prefix.is_empty() || rel.starts_with(&prefix) {
                return format!("cargo test -p {} {test_fn}", pkg.name);
            }
        }
        if rel.ends_with(".py") {
            return format!("pytest -q {rel} -k {test_fn}");
        }
        if rel.ends_with(".go") {
            let dir = rel.rsplit_once('/').map_or(".", |(d, _)| d);
            return format!("go test ./{dir} -run ^{test_fn}$");
        }
        format!("muninn verify {rel}")
    }

    fn resolve_query_targets(
        &self,
        query: Option<&str>,
        dirty_files: &[String],
    ) -> Vec<(String, usize)> {
        let Some(raw_q) = query.map(str::trim).filter(|s| !s.is_empty()) else {
            // Default to modified/top exported symbols in dirty files
            let mut hits = Vec::new();
            for df in dirty_files.iter().take(3) {
                let norm = df.replace('\\', "/");
                if let Some(fnode) = self.files.get(&norm) {
                    for (idx, sym) in fnode.symbols.iter().enumerate() {
                        if !sym.is_test {
                            hits.push((norm.clone(), idx));
                            if hits.len() >= 3 {
                                return hits;
                            }
                        }
                    }
                }
            }
            return hits;
        };

        // 1. Check `path::symbol` or `path:line` or exact `path`
        let norm_q = raw_q.replace('\\', "/");
        if let Some((path_part, sym_part)) = norm_q.split_once("::") {
            if let Some(rel) = self.match_file_suffix(path_part) {
                if let Some(fnode) = self.files.get(&rel) {
                    if let Some((idx, _)) = fnode
                        .symbols
                        .iter()
                        .enumerate()
                        .find(|(_, s)| s.name == sym_part)
                    {
                        return vec![(rel, idx)];
                    }
                }
            }
        }
        if let Some((path_part, line_part)) = norm_q.rsplit_once(':') {
            if let Ok(line_no) = line_part.parse::<usize>() {
                if let Some(rel) = self.match_file_suffix(path_part) {
                    if let Some(fnode) = self.files.get(&rel) {
                        if let Some((idx, _)) = fnode
                            .symbols
                            .iter()
                            .enumerate()
                            .find(|(_, s)| line_no >= s.start_line && line_no <= s.end_line)
                        {
                            return vec![(rel, idx)];
                        }
                    }
                }
            }
        }
        if let Some(rel) = self.match_file_suffix(&norm_q) {
            if let Some(fnode) = self.files.get(&rel) {
                let mut out: Vec<(String, usize)> = fnode
                    .symbols
                    .iter()
                    .enumerate()
                    .filter(|(_, s)| s.exported && !s.is_test)
                    .take(3)
                    .map(|(i, _)| (rel.clone(), i))
                    .collect();
                if out.is_empty() && !fnode.symbols.is_empty() {
                    out.push((rel, 0));
                }
                return out;
            }
        }

        // 2. Symbol / keyword scoring across workspace
        let terms: Vec<String> = raw_q
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .filter(|t| !t.is_empty())
            .map(|t| t.to_ascii_lowercase())
            .collect();
        let raw_lower = raw_q.to_ascii_lowercase();

        let mut scored: Vec<(i64, String, usize)> = Vec::new();
        for (rel, fnode) in &self.files {
            let importer_bonus = self
                .reverse_importers
                .get(rel)
                .map(|s| s.len() as i64 * 3)
                .unwrap_or(0);
            for (idx, sym) in fnode.symbols.iter().enumerate() {
                let name_lower = sym.name.to_ascii_lowercase();
                let mut score = 0i64;
                if sym.name == raw_q {
                    score += 1000;
                } else if name_lower == raw_lower {
                    score += 850;
                } else if name_lower.contains(&raw_lower) {
                    score += 400;
                }
                for term in &terms {
                    if name_lower == *term {
                        score += 220;
                    } else if name_lower.contains(term) {
                        score += 95;
                    } else if rel.to_ascii_lowercase().contains(term) {
                        score += 40;
                    }
                }
                if score > 0 {
                    if sym.exported {
                        score += 35;
                    }
                    if sym.is_test {
                        score -= 60;
                    }
                    score += importer_bonus.min(60);
                    scored.push((score, rel.clone(), idx));
                }
            }
        }
        scored.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.2.cmp(&b.2))
        });

        // If top hit is an exact symbol match, take top 1-2; otherwise top 3
        if scored.first().is_some_and(|s| s.0 >= 850) {
            let top_score = scored[0].0;
            scored
                .into_iter()
                .filter(|(sc, _, _)| *sc >= top_score - 50)
                .take(2)
                .map(|(_, r, i)| (r, i))
                .collect()
        } else {
            scored.into_iter().take(3).map(|(_, r, i)| (r, i)).collect()
        }
    }

    fn match_file_suffix(&self, query_path: &str) -> Option<String> {
        let trimmed = query_path.trim_start_matches("./");
        if self.files.contains_key(trimmed) {
            return Some(trimmed.to_string());
        }
        let suffix = format!("/{trimmed}");
        self.files.keys().find(|k| k.ends_with(&suffix)).cloned()
    }
}

pub fn format_causal_slice_human(rep: &CausalSliceReport) -> String {
    let mut out = Vec::new();
    out.push(format!(
        "[Causal Slice · `{}`] ~{} tokens (replaces reading {} files / ~{} tokens · {:.1}x leaner)",
        rep.query,
        rep.slice_tokens_est.max(1),
        rep.naive_files_involved,
        rep.naive_full_read_tokens_est,
        rep.compression_ratio
    ));

    if !rep.antibodies.is_empty() {
        out.push("\n[1/5 Immune Warnings & Invariants]".to_string());
        for ab in &rep.antibodies {
            out.push(format!(
                "  ! [{} · {}] {}",
                ab.category, ab.anchor, ab.summary
            ));
        }
    }

    out.push("\n[2/5 Focal Implementation]".to_string());
    if rep.focal.is_empty() {
        out.push("  (no matching symbol found)".to_string());
    } else {
        for f in &rep.focal {
            out.push(format!(
                "  {} `{}` ({}:{}-{} #{})",
                f.kind, f.symbol, f.file, f.start_line, f.end_line, f.ast_hash
            ));
            out.push(f.code.clone());
        }
    }

    if !rep.boundary_types.is_empty() {
        out.push("\n[3/5 Boundary Types]".to_string());
        for bt in &rep.boundary_types {
            out.push(format!(
                "  {} `{}` ({}:{})",
                bt.kind, bt.symbol, bt.file, bt.line
            ));
            out.push(bt.definition.clone());
        }
    }

    if !rep.call_sites.is_empty() {
        out.push("\n[4/5 Proven Call Sites]".to_string());
        for cs in &rep.call_sites {
            let caller = cs.caller_symbol.as_deref().unwrap_or("<top>");
            out.push(format!(
                "  {}:{} in `{caller}` -> calls `{}`:",
                cs.file, cs.line, cs.callee
            ));
            out.push(cs.excerpt.clone());
        }
    }

    if !rep.coupled_twins.is_empty() || !rep.verifiers.is_empty() {
        out.push("\n[5/5 Coupled Twins & Minimal Verifiers]".to_string());
        for tw in &rep.coupled_twins {
            out.push(format!(
                "  <-> twin `{}` [{}] {}",
                tw.partner, tw.source, tw.reason
            ));
        }
        for v in &rep.verifiers {
            out.push(format!("  ✓ run: `{}`", v.command));
        }
    }

    out.join("\n")
}

fn extract_numbered_lines(
    src: &str,
    start_line: usize,
    end_line: usize,
    max_chars: usize,
) -> String {
    let lines: Vec<&str> = src.lines().collect();
    if lines.is_empty() || start_line == 0 {
        return String::new();
    }
    let s = start_line
        .saturating_sub(1)
        .min(lines.len().saturating_sub(1));
    let e = end_line.min(lines.len()).max(s + 1);
    let mut buf = String::new();
    for (idx, line) in lines[s..e].iter().enumerate() {
        let formatted = format!("    {:>4} | {}\n", s + idx + 1, line);
        if buf.len() + formatted.len() > max_chars && !buf.is_empty() {
            if e > s + idx + 1 {
                let tail_line = format!(
                    "    {:>4} | ... ({} lines elided) ...\n    {:>4} | {}",
                    s + idx + 1,
                    e - (s + idx + 1),
                    e,
                    lines[e - 1]
                );
                buf.push_str(&tail_line);
            }
            break;
        }
        buf.push_str(&formatted);
    }
    if buf.ends_with('\n') {
        buf.pop();
    }
    buf
}

fn rust_parent_module_candidates(rel: &str) -> Vec<String> {
    let mut out = Vec::new();
    let Some((dir, file)) = rel.rsplit_once('/') else {
        return out;
    };
    if file == "lib.rs" || file == "main.rs" {
        return out;
    }
    if file == "mod.rs" {
        if let Some((parent_dir, _)) = dir.rsplit_once('/') {
            out.push(format!("{parent_dir}/lib.rs"));
            out.push(format!("{parent_dir}/main.rs"));
            out.push(format!("{parent_dir}/mod.rs"));
        }
    } else {
        out.push(format!("{dir}.rs"));
        out.push(format!("{dir}/mod.rs"));
        out.push(format!("{dir}/lib.rs"));
        out.push(format!("{dir}/main.rs"));
    }
    out
}

fn discover_rust_packages(ws_root: &Path) -> Vec<RustPackageMeta> {
    let mut manifests = Vec::new();
    collect_cargo_manifests(ws_root, 0, &mut manifests);
    let mut pkgs = Vec::new();

    for mf in manifests {
        let Ok(raw) = fs::read_to_string(&mf) else {
            continue;
        };
        let Ok(val) = toml::from_str::<toml::Value>(&raw) else {
            continue;
        };
        let Some(name) = val
            .get("package")
            .and_then(|p| p.get("name"))
            .and_then(|n| n.as_str())
        else {
            continue;
        };
        let pkg_dir = mf.parent().unwrap_or(ws_root);
        let rel_dir = pkg_dir
            .strip_prefix(ws_root)
            .ok()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        let lib_entry = ["src/lib.rs", "src/main.rs"].into_iter().find_map(|cand| {
            let p = pkg_dir.join(cand);
            p.is_file().then(|| {
                if rel_dir.is_empty() {
                    cand.to_string()
                } else {
                    format!("{rel_dir}/{cand}")
                }
            })
        });
        let mut integration_tests = BTreeMap::new();
        let tests_dir = pkg_dir.join("tests");
        if let Ok(rd) = fs::read_dir(&tests_dir) {
            for e in rd.flatten() {
                let p = e.path();
                if p.is_file() && p.extension().is_some_and(|x| x == "rs") {
                    if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                        let trel = p
                            .strip_prefix(ws_root)
                            .unwrap_or(&p)
                            .to_string_lossy()
                            .replace('\\', "/");
                        integration_tests.insert(stem.to_string(), trel);
                    }
                }
            }
        }
        pkgs.push(RustPackageMeta {
            name: name.to_string(),
            norm_name: name.replace('-', "_"),
            rel_dir,
            lib_entry,
            integration_tests,
        });
    }
    pkgs.sort_by(|a, b| a.rel_dir.cmp(&b.rel_dir));
    pkgs
}

fn collect_cargo_manifests(cur: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > 4 || !cur.exists() {
        return;
    }
    let mf = cur.join("Cargo.toml");
    if mf.is_file() {
        out.push(mf);
    }
    let Ok(rd) = fs::read_dir(cur) else {
        return;
    };
    for e in rd.flatten() {
        let ns = e.file_name().to_string_lossy().to_string();
        if IGNORED_DIRS.contains(&ns.as_str()) || ns == "tests" || ns == "src" {
            continue;
        }
        if e.file_type().is_ok_and(|ft| ft.is_dir()) {
            collect_cargo_manifests(&e.path(), depth + 1, out);
        }
    }
}

pub fn resolve_confined_workspace_file(
    ws_root: &Path,
    candidate: &str,
) -> Option<(String, PathBuf)> {
    let trimmed = candidate.trim().trim_start_matches("./").replace('\\', "/");
    if trimmed.is_empty()
        || trimmed.starts_with('/')
        || trimmed.contains("..")
        || trimmed.contains(':')
    {
        return None;
    }
    let canon_root = fs::canonicalize(ws_root).ok()?;
    let joined = ws_root.join(&trimmed);
    let meta = fs::symlink_metadata(&joined).ok()?;
    if !meta.is_file() || meta.file_type().is_symlink() {
        return None;
    }
    let canon_file = fs::canonicalize(&joined).ok()?;
    if !canon_file.starts_with(&canon_root) {
        return None;
    }
    let rel = canon_file
        .strip_prefix(&canon_root)
        .ok()?
        .to_string_lossy()
        .replace('\\', "/");
    Some((rel, canon_file))
}

fn executable_on_path(bin_name: &str) -> bool {
    let Some(path_os) = std::env::var_os("PATH") else {
        return false;
    };
    for dir in std::env::split_paths(&path_os) {
        if dir.join(bin_name).is_file() {
            return true;
        }
        if cfg!(windows) && dir.join(format!("{bin_name}.exe")).is_file() {
            return true;
        }
    }
    false
}

fn collect_all_files_under(ws_root: &Path, cur: &Path, out: &mut Vec<String>) {
    let Ok(rd) = fs::read_dir(cur) else {
        return;
    };
    for entry in rd.flatten() {
        let name = entry.file_name();
        let ns = name.to_string_lossy();
        if IGNORED_DIRS.contains(&ns.as_ref()) {
            continue;
        }
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        let p = entry.path();
        if ft.is_dir() {
            collect_all_files_under(ws_root, &p, out);
        } else if ft.is_file() {
            if let Ok(rel) = p.strip_prefix(ws_root) {
                out.push(rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }
}

fn walk_workspace_sources(base: &Path, cur: &Path, out: &mut Vec<(String, PathBuf, u64, u64)>) {
    let Ok(rd) = fs::read_dir(cur) else {
        return;
    };
    for entry in rd.flatten() {
        let name = entry.file_name();
        let ns = name.to_string_lossy();
        if IGNORED_DIRS.contains(&ns.as_ref()) {
            continue;
        }
        let p = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            walk_workspace_sources(base, &p, out);
        } else if ft.is_file() && BuiltinLang::from_path(&p).is_some() {
            if let Ok(meta) = entry.metadata() {
                let (mtime, size) = file_mtime_and_size(&meta);
                if size <= 350 * 1024 {
                    let rel = p
                        .strip_prefix(base)
                        .unwrap_or(&p)
                        .to_string_lossy()
                        .replace('\\', "/");
                    out.push((rel, p, mtime, size));
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn parse_causal_file(
    ws_root: &Path,
    rel_path: &str,
    full_path: &Path,
    raw_source: &str,
    mtime_nanos: u64,
    size: u64,
    report: &PolyglotScanReport,
    ts_aliases: &HashMap<String, TsPathAliases>,
    rust_packages: &[RustPackageMeta],
) -> CausalFileNode {
    let blake3_hex = blake3::hash(raw_source.as_bytes()).to_hex().to_string();
    let is_test_file = is_test_rel_path(rel_path);
    let Some(lang) = BuiltinLang::from_path(full_path) else {
        return CausalFileNode {
            rel_path: rel_path.to_string(),
            mtime_nanos,
            size,
            blake3_hex,
            is_test_file,
            symbols: Vec::new(),
            imports: Vec::new(),
            embedded_assets: Vec::new(),
            call_sites: Vec::new(),
        };
    };

    let code = if lang == BuiltinLang::WebSfc {
        extract_sfc_script_preserving_lines(raw_source)
    } else {
        raw_source.to_string()
    };

    let imports = resolve_all_file_imports(
        ws_root,
        rel_path,
        lang,
        &code,
        report,
        ts_aliases,
        rust_packages,
    );
    let embedded_assets = extract_embedded_assets(ws_root, rel_path, lang, &code);

    let mut symbols = Vec::new();
    let mut call_sites = Vec::new();

    let mut parser = Parser::new();
    if parser.set_language(&lang.ts_language()).is_ok() {
        if let Some(tree) = parser.parse(&code, None) {
            collect_symbols_and_calls(
                tree.root_node(),
                code.as_bytes(),
                lang,
                false,
                false,
                None,
                &mut symbols,
                &mut call_sites,
            );
        }
    }

    CausalFileNode {
        rel_path: rel_path.to_string(),
        mtime_nanos,
        size,
        blake3_hex,
        is_test_file,
        symbols,
        imports,
        embedded_assets,
        call_sites,
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_symbols_and_calls(
    node: Node<'_>,
    src: &[u8],
    lang: BuiltinLang,
    parent_exported: bool,
    prev_sibling_test_attr: bool,
    enclosing_symbol: Option<&str>,
    symbols: &mut Vec<CausalSymbol>,
    call_sites: &mut Vec<CausalCallSite>,
) {
    let kind = node.kind();
    if kind.contains("comment") {
        return;
    }

    let is_ts_export = kind == "export_statement";
    let is_rust_pub = lang == BuiltinLang::Rust
        && (0..node.child_count())
            .filter_map(|i| node.child(i))
            .any(|c| c.kind() == "visibility_modifier");
    let is_py_top =
        lang == BuiltinLang::Python && node.parent().is_some_and(|p| p.kind() == "module");
    let is_go_top = lang == BuiltinLang::Go
        && matches!(
            kind,
            "function_declaration" | "method_declaration" | "type_declaration"
        );
    let exported = parent_exported || is_ts_export || is_rust_pub || is_py_top || is_go_top;

    let sym_kind_opt = classify_symbol_node(kind, lang);
    let mut next_enclosing = enclosing_symbol.map(str::to_string);

    if let Some(mut sym_kind) = sym_kind_opt {
        if let Some(sym_name) = extract_symbol_name(node, src, lang) {
            let is_test = prev_sibling_test_attr
                || (lang == BuiltinLang::Python && sym_name.starts_with("test_"))
                || (lang == BuiltinLang::Go && sym_name.starts_with("Test"));
            if is_test {
                sym_kind = CausalSymbolKind::Test;
            }
            let go_exported = lang != BuiltinLang::Go
                || sym_name
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_uppercase());
            let effective_exported = exported && go_exported && !is_test;

            let start_line = node.start_position().row + 1;
            let end_line = node.end_position().row + 1;
            let raw_node_txt = node.utf8_text(src).unwrap_or("");
            let signature = extract_signature_header(raw_node_txt);
            let type_refs = extract_capitalized_types(&signature, &sym_name);
            let mut inner_callees = BTreeSet::new();
            collect_inner_callees(node, src, &mut inner_callees);

            symbols.push(CausalSymbol {
                name: sym_name.clone(),
                kind: sym_kind,
                exported: effective_exported,
                is_test,
                start_line,
                end_line,
                signature,
                ast_hash: short_ast_hash(raw_node_txt),
                type_refs,
                callees: inner_callees.into_iter().collect(),
            });
            next_enclosing = Some(sym_name);
        }
    }

    if matches!(kind, "call_expression" | "call" | "method_invocation") {
        let fn_node = node
            .child_by_field_name("function")
            .or_else(|| node.child_by_field_name("name"));
        if let Some(fnn) = fn_node {
            if let Ok(fn_txt) = fnn.utf8_text(src) {
                let trimmed = fn_txt.trim();
                let (qualifier, callee) = if let Some((q, c)) = trimmed.rsplit_once("::") {
                    (Some(q.trim().to_string()), c.trim().to_string())
                } else if let Some((q, c)) = trimmed.rsplit_once('.') {
                    (Some(q.trim().to_string()), c.trim().to_string())
                } else {
                    (None, trimmed.to_string())
                };
                if !callee.is_empty()
                    && callee
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
                {
                    call_sites.push(CausalCallSite {
                        line: fnn.start_position().row + 1,
                        caller_symbol: next_enclosing.clone(),
                        qualifier,
                        callee,
                    });
                }
            }
        }
    }

    let mut pending_test_attr = false;
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        let ck = child.kind();
        if lang == BuiltinLang::Rust && ck == "attribute_item" {
            let attr_txt = child.utf8_text(src).unwrap_or("");
            if attr_txt.contains("test") {
                pending_test_attr = true;
            }
            continue;
        }
        collect_symbols_and_calls(
            child,
            src,
            lang,
            is_ts_export,
            pending_test_attr,
            next_enclosing.as_deref(),
            symbols,
            call_sites,
        );
        if !ck.contains("comment") && ck != "attribute_item" {
            pending_test_attr = false;
        }
    }
}

fn classify_symbol_node(kind: &str, _lang: BuiltinLang) -> Option<CausalSymbolKind> {
    match kind {
        "function_declaration" | "function_definition" | "function_item" => {
            Some(CausalSymbolKind::Function)
        }
        "method_declaration" | "method_definition" => Some(CausalSymbolKind::Method),
        "struct_item" => Some(CausalSymbolKind::Struct),
        "enum_item" | "enum_declaration" => Some(CausalSymbolKind::Enum),
        "trait_item" => Some(CausalSymbolKind::Trait),
        "interface_declaration" => Some(CausalSymbolKind::Interface),
        "type_item" | "type_alias_declaration" | "type_spec" => Some(CausalSymbolKind::Type),
        "class_declaration" | "class_definition" => Some(CausalSymbolKind::Class),
        "const_item" | "static_item" => Some(CausalSymbolKind::Const),
        _ => None,
    }
}

fn extract_symbol_name(node: Node<'_>, src: &[u8], _lang: BuiltinLang) -> Option<String> {
    let name_node = node
        .child_by_field_name("name")
        .or_else(|| node.child_by_field_name("declarator"))?;
    let raw = name_node.utf8_text(src).ok()?.trim();
    let clean = raw
        .split(['(', '<', ':', '='])
        .next()
        .unwrap_or(raw)
        .trim()
        .trim_start_matches('*');
    (!clean.is_empty()
        && clean
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$'))
    .then(|| clean.to_string())
}

fn extract_signature_header(raw_node_txt: &str) -> String {
    let head = raw_node_txt
        .split('{')
        .next()
        .unwrap_or(raw_node_txt)
        .lines()
        .take(12)
        .collect::<Vec<_>>()
        .join(" ");
    let collapsed = head.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() > 240 {
        collapsed.chars().take(240).collect()
    } else {
        collapsed
    }
}

fn extract_capitalized_types(signature: &str, self_name: &str) -> Vec<String> {
    static TYPE_IDENT_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\b([A-Z][A-Za-z0-9_]{2,})\b").unwrap());
    const STD_SKIP: &[&str] = &[
        "String", "Vec", "Option", "Result", "Box", "Arc", "Rc", "HashMap", "HashSet", "BTreeMap",
        "BTreeSet", "Path", "PathBuf", "Cow", "Self", "Promise", "Array", "Record", "Map", "Set",
        "Error", "Any", "Dict", "List", "Tuple", "Optional",
    ];
    let mut out = BTreeSet::new();
    for cap in TYPE_IDENT_RE.captures_iter(signature) {
        let t = &cap[1];
        if t != self_name && !STD_SKIP.contains(&t) {
            out.insert(t.to_string());
        }
    }
    out.into_iter().collect()
}

fn collect_inner_callees(node: Node<'_>, src: &[u8], out: &mut BTreeSet<String>) {
    let kind = node.kind();
    if matches!(kind, "call_expression" | "call" | "method_invocation") {
        if let Some(fnn) = node
            .child_by_field_name("function")
            .or_else(|| node.child_by_field_name("name"))
        {
            if let Ok(txt) = fnn.utf8_text(src) {
                let callee = txt.trim().rsplit([':', '.']).next().unwrap_or("").trim();
                if !callee.is_empty()
                    && callee
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
                {
                    out.insert(callee.to_string());
                }
            }
        }
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if !child.kind().contains("comment") {
            collect_inner_callees(child, src, out);
        }
    }
}

fn extract_embedded_assets(
    ws_root: &Path,
    caller_rel: &str,
    lang: BuiltinLang,
    code: &str,
) -> Vec<String> {
    if lang != BuiltinLang::Rust {
        return Vec::new();
    }
    static INCLUDE_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"include_(?:str|bytes)!\s*\(\s*"([^"]+)"\s*\)"#).unwrap());
    let caller_dir = ws_root
        .join(caller_rel)
        .parent()
        .unwrap_or(ws_root)
        .to_path_buf();
    let norm_ws = normalize_lexically(ws_root);
    let mut assets = BTreeSet::new();
    for cap in INCLUDE_RE.captures_iter(code) {
        let cand = normalize_lexically(&caller_dir.join(&cap[1]));
        if cand.is_file() {
            if let Ok(rel) = cand.strip_prefix(&norm_ws) {
                assets.insert(rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    assets.into_iter().collect()
}

fn resolve_all_file_imports(
    ws_root: &Path,
    caller_rel: &str,
    lang: BuiltinLang,
    code: &str,
    report: &PolyglotScanReport,
    ts_aliases: &HashMap<String, TsPathAliases>,
    rust_packages: &[RustPackageMeta],
) -> Vec<ResolvedImportEdge> {
    let mut edges = BTreeSet::new();

    match lang {
        BuiltinLang::Rust => {
            resolve_rust_imports_and_mods(ws_root, caller_rel, code, rust_packages, &mut edges);
        }
        BuiltinLang::TypeScript
        | BuiltinLang::Tsx
        | BuiltinLang::JavaScript
        | BuiltinLang::WebSfc => {
            static TS_IMPORT_RE: LazyLock<Regex> = LazyLock::new(|| {
                Regex::new(
                    r#"(?m)(?:import|export)\s+(?:type\s+)?(?:(?:\{([^}]+)\}|\*\s+as\s+([A-Za-z0-9_$]+)|([A-Za-z0-9_$]+))\s+from\s+)?['"]([^'"]+)['"]"#,
                )
                .unwrap()
            });
            for cap in TS_IMPORT_RE.captures_iter(code) {
                let spec = &cap[4];
                let Some(target_file) =
                    resolve_import_target(ws_root, caller_rel, lang, spec, report, ts_aliases)
                else {
                    continue;
                };
                if let Some(named) = cap.get(1) {
                    for part in named.as_str().split(',') {
                        let clean = part.trim().trim_start_matches("type ").trim();
                        if clean.is_empty() {
                            continue;
                        }
                        let (orig, local) = clean
                            .split_once(" as ")
                            .map_or((clean, clean), |(o, l)| (o.trim(), l.trim()));
                        edges.insert(ResolvedImportEdge {
                            local_name: local.to_string(),
                            exported_name: orig.to_string(),
                            target_file: target_file.clone(),
                        });
                    }
                } else if let Some(ns) = cap.get(2) {
                    edges.insert(ResolvedImportEdge {
                        local_name: ns.as_str().to_string(),
                        exported_name: "*".to_string(),
                        target_file,
                    });
                } else if let Some(def) = cap.get(3) {
                    edges.insert(ResolvedImportEdge {
                        local_name: def.as_str().to_string(),
                        exported_name: "default".to_string(),
                        target_file,
                    });
                } else {
                    edges.insert(ResolvedImportEdge {
                        local_name: "*".to_string(),
                        exported_name: "*".to_string(),
                        target_file,
                    });
                }
            }
            // Also extract CommonJS `require('...')` and dynamic `import('...')` string literals!
            static TS_CJS_DYN_RE: LazyLock<Regex> = LazyLock::new(|| {
                Regex::new(r#"\b(?:require|import)\s*\(\s*['"]([^'"]+)['"]\s*\)"#).unwrap()
            });
            for cap in TS_CJS_DYN_RE.captures_iter(code) {
                if let Some(target_file) =
                    resolve_import_target(ws_root, caller_rel, lang, &cap[1], report, ts_aliases)
                {
                    edges.insert(ResolvedImportEdge {
                        local_name: "*".to_string(),
                        exported_name: "*".to_string(),
                        target_file,
                    });
                }
            }
        }
        BuiltinLang::Python => {
            static PY_FROM_RE: LazyLock<Regex> = LazyLock::new(|| {
                Regex::new(r"(?m)^[ \t]*from[ \t]+([A-Za-z0-9_.]+)[ \t]+import[ \t]+([^\r\n#]+)")
                    .unwrap()
            });
            for cap in PY_FROM_RE.captures_iter(code) {
                let spec = &cap[1];
                let pkg_target =
                    resolve_import_target(ws_root, caller_rel, lang, spec, report, ts_aliases);
                for part in cap[2].trim().trim_matches(['(', ')']).split(',') {
                    let clean = part.trim();
                    if clean.is_empty() {
                        continue;
                    }
                    let (orig, local) = clean
                        .split_once(" as ")
                        .map_or((clean, clean), |(o, l)| (o.trim(), l.trim()));
                    // Check `from pkg import submodule` -> `pkg/submodule.py` first!
                    let sub_spec = if spec.ends_with('.') {
                        format!("{spec}{orig}")
                    } else {
                        format!("{spec}.{orig}")
                    };
                    if let Some(sub_file) = resolve_import_target(
                        ws_root, caller_rel, lang, &sub_spec, report, ts_aliases,
                    ) {
                        edges.insert(ResolvedImportEdge {
                            local_name: local.to_string(),
                            exported_name: "*".to_string(),
                            target_file: sub_file,
                        });
                    }
                    if let Some(target_file) = &pkg_target {
                        edges.insert(ResolvedImportEdge {
                            local_name: local.to_string(),
                            exported_name: orig.to_string(),
                            target_file: target_file.clone(),
                        });
                    }
                }
            }
            // Also resolve plain `import foo` / `import pkg.sub as s` (including inside lazy branches)!
            static PY_PLAIN_IMPORT_RE: LazyLock<Regex> = LazyLock::new(|| {
                Regex::new(r"(?m)^[ \t]*import[ \t]+([A-Za-z0-9_., \t]+)").unwrap()
            });
            for cap in PY_PLAIN_IMPORT_RE.captures_iter(code) {
                for part in cap[1].split(',') {
                    let clean = part.trim();
                    if clean.is_empty() {
                        continue;
                    }
                    let (mod_spec, local) = clean
                        .split_once(" as ")
                        .map_or((clean, clean), |(m, l)| (m.trim(), l.trim()));
                    if let Some(target_file) = resolve_import_target(
                        ws_root, caller_rel, lang, mod_spec, report, ts_aliases,
                    ) {
                        edges.insert(ResolvedImportEdge {
                            local_name: local.to_string(),
                            exported_name: "*".to_string(),
                            target_file,
                        });
                    }
                }
            }
        }
        BuiltinLang::Go => {
            static GO_IMP_RE: LazyLock<Regex> = LazyLock::new(|| {
                Regex::new(r#"(?m)^[ \t]*(?:import[ \t]+)?(?:([A-Za-z0-9_]+)[ \t]+)?"([^"]+)""#)
                    .unwrap()
            });
            for cap in GO_IMP_RE.captures_iter(code) {
                let spec = &cap[2];
                let alias = cap
                    .get(1)
                    .map(|m| m.as_str().to_string())
                    .unwrap_or_else(|| spec.rsplit('/').next().unwrap_or(spec).to_string());
                if let Some(target_dir) =
                    resolve_import_target(ws_root, caller_rel, lang, spec, report, ts_aliases)
                {
                    edges.insert(ResolvedImportEdge {
                        local_name: alias,
                        exported_name: "*".to_string(),
                        target_file: target_dir,
                    });
                }
            }
        }
    }

    edges.into_iter().collect()
}

fn resolve_rust_imports_and_mods(
    ws_root: &Path,
    caller_rel: &str,
    code: &str,
    rust_packages: &[RustPackageMeta],
    edges: &mut BTreeSet<ResolvedImportEdge>,
) {
    let norm_ws = normalize_lexically(ws_root);
    let caller_full = ws_root.join(caller_rel);
    let caller_dir = caller_full.parent().unwrap_or(ws_root);
    let caller_stem = caller_full
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("");

    // Determine owning package for `crate::`
    let owning_pkg = rust_packages
        .iter()
        .filter(|p| {
            p.rel_dir.is_empty()
                || p.rel_dir == "."
                || caller_rel.starts_with(&format!("{}/", p.rel_dir))
        })
        .max_by_key(|p| p.rel_dir.len());

    let own_src_dir = owning_pkg
        .map(|p| {
            if p.rel_dir.is_empty() || p.rel_dir == "." {
                ws_root.join("src")
            } else {
                ws_root.join(&p.rel_dir).join("src")
            }
        })
        .unwrap_or_else(|| caller_dir.to_path_buf());

    // 1. Submodule declarations: `(pub )?mod foo;`
    static MOD_DECL_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?m)^\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+([A-Za-z0-9_]+)\s*;").unwrap()
    });
    let mod_base_dir = if matches!(caller_stem, "lib" | "main" | "mod") {
        caller_dir.to_path_buf()
    } else {
        caller_dir.join(caller_stem)
    };
    for cap in MOD_DECL_RE.captures_iter(code) {
        let mname = &cap[1];
        for cand in [
            mod_base_dir.join(format!("{mname}.rs")),
            mod_base_dir.join(mname).join("mod.rs"),
        ] {
            if cand.is_file() {
                if let Ok(rel) = normalize_lexically(&cand).strip_prefix(&norm_ws) {
                    edges.insert(ResolvedImportEdge {
                        local_name: mname.to_string(),
                        exported_name: "*".to_string(),
                        target_file: rel.to_string_lossy().replace('\\', "/"),
                    });
                    break;
                }
            }
        }
    }

    // 2. `use ...;` statements (including multi-line and braced `{a, b as c}`)
    static USE_STMT_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?ms)^\s*(?:pub(?:\([^)]*\))?\s+)?use\s+([^;]+);").unwrap());
    for cap in USE_STMT_RE.captures_iter(code) {
        for expanded in expand_rust_use_tree(cap[1].trim()) {
            let parts: Vec<&str> = expanded
                .split("::")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect();
            if parts.len() < 2 {
                continue;
            }
            let (last_raw, module_segs) = parts.split_last().unwrap();
            let (exported_sym, local_sym) = last_raw
                .split_once(" as ")
                .map_or((*last_raw, *last_raw), |(o, l)| (o.trim(), l.trim()));

            if let Some(target_file) = resolve_rust_module_segments(
                &norm_ws,
                caller_dir,
                caller_stem,
                &own_src_dir,
                rust_packages,
                module_segs,
                exported_sym,
            ) {
                edges.insert(ResolvedImportEdge {
                    local_name: local_sym.to_string(),
                    exported_name: exported_sym.to_string(),
                    target_file,
                });
            }
        }
    }

    // 3. Detect inline qualified crate references (`other_crate::foo()` without `use`) + integration test binary refs
    for pkg in rust_packages {
        if owning_pkg.is_some_and(|own| own.name == pkg.name) {
            continue;
        }
        if code.contains(&format!("{}::", pkg.norm_name)) {
            if let Some(lib_rel) = &pkg.lib_entry {
                edges.insert(ResolvedImportEdge {
                    local_name: pkg.norm_name.clone(),
                    exported_name: "*".to_string(),
                    target_file: lib_rel.clone(),
                });
            }
        }
    }
    if (caller_rel.contains("/tests/") || caller_rel.starts_with("tests/"))
        && owning_pkg.is_some_and(|pkg| {
            code.contains(&format!("{}::", pkg.norm_name)) || code.contains("CARGO_BIN_EXE_")
        })
    {
        if let Some(pkg) = owning_pkg {
            if let Some(lib_rel) = &pkg.lib_entry {
                edges.insert(ResolvedImportEdge {
                    local_name: pkg.norm_name.clone(),
                    exported_name: "*".to_string(),
                    target_file: lib_rel.clone(),
                });
            }
        }
    }
}

fn expand_rust_use_tree(tree: &str) -> Vec<String> {
    let compact: String = tree.lines().map(str::trim).collect::<Vec<_>>().join(" ");
    let Some(open_idx) = compact.find('{') else {
        return vec![compact];
    };
    let Some(close_idx) = compact.rfind('}') else {
        return vec![compact];
    };
    if close_idx <= open_idx {
        return vec![compact];
    }
    let prefix = compact[..open_idx].trim().trim_end_matches("::");
    let inner = &compact[open_idx + 1..close_idx];

    // Split top-level comma items inside braces
    let mut items = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (i, ch) in inner.char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                items.push(inner[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    let tail = inner[start..].trim();
    if !tail.is_empty() {
        items.push(tail);
    }

    let mut out = Vec::new();
    for item in items {
        if item.is_empty() {
            continue;
        }
        if item == "self" {
            out.push(format!("{prefix}::*"));
        } else {
            let combined = if prefix.is_empty() {
                item.to_string()
            } else {
                format!("{prefix}::{item}")
            };
            out.extend(expand_rust_use_tree(&combined));
        }
    }
    out
}

fn resolve_rust_module_segments(
    norm_ws: &Path,
    caller_dir: &Path,
    caller_stem: &str,
    own_src_dir: &Path,
    rust_packages: &[RustPackageMeta],
    module_segs: &[&str],
    exported_sym: &str,
) -> Option<String> {
    let first = *module_segs.first()?;
    let (base_dir, rem_segs, pkg_entry_fallback): (PathBuf, &[&str], Option<PathBuf>) = match first
    {
        "crate" => (
            own_src_dir.to_path_buf(),
            &module_segs[1..],
            Some(own_src_dir.join("lib.rs")),
        ),
        "self" => {
            let b = if matches!(caller_stem, "lib" | "main" | "mod") {
                caller_dir.to_path_buf()
            } else {
                caller_dir.join(caller_stem)
            };
            (b, &module_segs[1..], None)
        }
        "super" => {
            // In Rust 2018, `src/memory/repair.rs` has parent module `src/memory.rs` whose sibling modules live in `src/memory/` (`caller_dir`)!
            // Whereas `src/memory/sub/mod.rs` has `super` in `caller_dir.parent()`.
            let b = if caller_stem == "mod" {
                caller_dir.parent().unwrap_or(caller_dir).to_path_buf()
            } else {
                caller_dir.to_path_buf()
            };
            (b, &module_segs[1..], None)
        }
        other => {
            let pkg = rust_packages.iter().find(|p| p.norm_name == other)?;
            let src_dir = if pkg.rel_dir.is_empty() || pkg.rel_dir == "." {
                norm_ws.join("src")
            } else {
                norm_ws.join(&pkg.rel_dir).join("src")
            };
            let entry = pkg
                .lib_entry
                .as_ref()
                .map(|e| norm_ws.join(e))
                .unwrap_or_else(|| src_dir.join("lib.rs"));
            (src_dir, &module_segs[1..], Some(entry))
        }
    };

    let to_rel = |cand: &Path| -> Option<String> {
        if cand.is_file() {
            normalize_lexically(cand)
                .strip_prefix(norm_ws)
                .ok()
                .map(|p| p.to_string_lossy().replace('\\', "/"))
        } else {
            None
        }
    };

    // Also handle `use super::Foo;` where `rem_segs` is empty (`super` file itself is `caller_dir.rs` or `caller_dir/mod.rs`)
    if rem_segs.is_empty() {
        if first == "super" {
            for cand in [
                base_dir.with_extension("rs"),
                base_dir.join("mod.rs"),
                base_dir.parent().unwrap_or(&base_dir).join("lib.rs"),
            ] {
                if let Some(rel) = to_rel(&cand) {
                    return Some(rel);
                }
            }
        }
        // Maybe `exported_sym` is itself a submodule (`use muninn_polyglot::graph;`)
        for cand in [
            base_dir.join(format!("{exported_sym}.rs")),
            base_dir.join(exported_sym).join("mod.rs"),
        ] {
            if let Some(rel) = to_rel(&cand) {
                return Some(rel);
            }
        }
        if let Some(fb) = pkg_entry_fallback {
            if let Some(rel) = to_rel(&fb) {
                return Some(rel);
            }
        }
        return None;
    }

    // Walk `rem_segs`
    let mut joined = base_dir.clone();
    for s in rem_segs {
        joined = joined.join(s);
    }
    for cand in [
        joined.join(format!("{exported_sym}.rs")),
        joined.with_extension("rs"),
        joined.join("mod.rs"),
    ] {
        if let Some(rel) = to_rel(&cand) {
            return Some(rel);
        }
    }

    // Fallback for `super::` from top-level `src/foo.rs` where `super` is `src/lib.rs`
    if first == "super" {
        if let Some(parent) = base_dir.parent() {
            let mut alt = parent.to_path_buf();
            for s in rem_segs {
                alt = alt.join(s);
            }
            for cand in [alt.with_extension("rs"), alt.join("mod.rs")] {
                if let Some(rel) = to_rel(&cand) {
                    return Some(rel);
                }
            }
        }
    }

    if let Some(fb) = pkg_entry_fallback {
        if let Some(rel) = to_rel(&fb) {
            return Some(rel);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn causal_graph_resolves_multi_crate_rust_types_callsites_and_affected_tests() {
        let ws = TempDir::new().unwrap();
        let root = ws.path();

        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/core\", \"crates/app\"]\n",
        )
        .unwrap();

        fs::create_dir_all(root.join("crates/core/src")).unwrap();
        fs::write(
            root.join("crates/core/Cargo.toml"),
            "[package]\nname = \"demo-core\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        fs::write(
            root.join("crates/core/src/lib.rs"),
            "pub mod pricing;\npub struct Money { pub cents: i64 }\n",
        )
        .unwrap();
        fs::write(
            root.join("crates/core/src/pricing.rs"),
            "use crate::Money;\npub fn apply_discount(price: Money, pct: i64) -> Money {\n    Money { cents: price.cents * (100 - pct) / 100 }\n}\n#[cfg(test)]\nmod tests {\n    use super::*;\n    #[test]\n    fn discount_rounds_down() {\n        let out = apply_discount(Money { cents: 199 }, 10);\n        assert_eq!(out.cents, 179);\n    }\n}\n",
        )
        .unwrap();

        fs::create_dir_all(root.join("crates/app/src")).unwrap();
        fs::create_dir_all(root.join("crates/app/tests")).unwrap();
        fs::write(
            root.join("crates/app/Cargo.toml"),
            "[package]\nname = \"demo-app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        fs::write(
            root.join("crates/app/src/lib.rs"),
            "use demo_core::{Money, pricing::apply_discount};\npub fn checkout(total: i64) -> i64 {\n    apply_discount(Money { cents: total }, 15).cents\n}\n",
        )
        .unwrap();
        fs::write(
            root.join("crates/app/tests/checkout_flow.rs"),
            "use demo_app::checkout;\n#[test]\nfn e2e_checkout() { assert_eq!(checkout(1000), 850); }\n",
        )
        .unwrap();
        fs::write(
            root.join("crates/app/tests/unrelated.rs"),
            "#[test]\nfn ping() { assert_eq!(1 + 1, 2); }\n",
        )
        .unwrap();

        let graph = CausalWorkspaceGraph::build(root);
        let slice = graph.build_slice(root, Some("apply_discount"), &[], 600, &[], &[]);

        assert_eq!(slice.focal.len(), 1);
        assert_eq!(slice.focal[0].symbol, "apply_discount");
        assert!(
            slice.boundary_types.iter().any(|t| t.symbol == "Money"),
            "boundary types should pull Money across files: {:?}",
            slice.boundary_types
        );
        assert!(
            slice
                .call_sites
                .iter()
                .any(|c| c.file == "crates/app/src/lib.rs"),
            "call sites should resolve cross-crate caller: {:?}",
            slice.call_sites
        );

        let verifiers = graph.affected_verifiers(root, &["crates/core/src/pricing.rs".to_string()]);
        let ids: Vec<&str> = verifiers.iter().map(|v| v.id.as_str()).collect();
        assert!(ids.contains(&"rust.lib:demo-core"), "{ids:?}");
        assert!(ids.contains(&"rust.lib:demo-app"), "{ids:?}");
        assert!(ids.contains(&"rust.test:demo-app:checkout_flow"), "{ids:?}");
        assert!(
            !ids.contains(&"rust.test:demo-app:unrelated"),
            "unrelated integration test must NOT be woken up: {ids:?}"
        );
    }
}
