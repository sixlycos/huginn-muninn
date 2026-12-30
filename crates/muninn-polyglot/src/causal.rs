#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::{SystemTime, UNIX_EPOCH};

use muninn_protocol::PolyglotScanReport;
use regex::Regex;
use serde::{Deserialize, Serialize};
use tree_sitter::Node;

mod related;
pub use related::RelatedLocation;

use crate::autosense::scan_workspace_topology;
use crate::graph::{extract_raw_caller_imports, resolve_raw_caller_imports, RawCallerImport};
use crate::languages::{
    is_ignored_workspace_dir, parse_tree_and_mask, parse_with_cached_parser, BuiltinLang,
};
use crate::resolver::{
    load_tsconfig_aliases, normalize_lexically, resolve_import_target_with_fs, TsPathAliases,
    WorkspaceFsIndex,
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
    // Postcard is positional. Omitting None corrupts every following field.
    #[serde(default)]
    pub owner_type: Option<String>,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StandaloneTestKind {
    Node,
    Python { uses_pytest: bool },
}

fn default_syntax_ok() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) enum RawTsBindingKind {
    Named(Vec<(String, String)>),
    Namespace(String),
    Default(String),
    SideEffect,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct RawTsImportSpec {
    pub spec: String,
    pub lead_default: Option<String>,
    pub kind: RawTsBindingKind,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct RawPyFromSpec {
    pub spec: String,
    pub items: Vec<(String, String)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct RawRsUseSpec {
    pub module_segs: Vec<String>,
    pub exported_sym: String,
    pub local_sym: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct RawCausalRebind {
    pub lang_tag: u8,
    pub has_caller_targets: bool,
    pub has_dynamic_dir_load: bool,
    pub rs_has_cargo_bin_exe: bool,
    pub ts_imports: Vec<RawTsImportSpec>,
    pub ts_cjs_specs: Vec<String>,
    pub ts_api_paths: Vec<String>,
    pub py_froms: Vec<RawPyFromSpec>,
    pub py_plains: Vec<(String, String)>,
    pub go_imports: Vec<(String, String)>,
    pub rs_mods: Vec<String>,
    pub rs_uses: Vec<RawRsUseSpec>,
    pub rs_colon_idents: Vec<String>,
    pub raw_asset_lits: Vec<String>,
    pub raw_caller_imports: Vec<RawCallerImport>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CausalFileNode {
    pub rel_path: String,
    pub mtime_nanos: u64,
    #[serde(default)]
    pub ctime_nanos: u64,
    #[serde(default)]
    pub ino: u64,
    pub size: u64,
    pub blake3_hex: String,
    #[serde(default = "default_syntax_ok")]
    pub syntax_ok: bool,
    pub is_test_file: bool,
    pub uses_e2e_browser_runner: bool,
    pub standalone_test: Option<StandaloneTestKind>,
    pub symbols: Vec<CausalSymbol>,
    pub imports: Vec<ResolvedImportEdge>,
    pub embedded_assets: Vec<String>,
    pub call_sites: Vec<CausalCallSite>,
    /// None requires the full caller parser (e.g. SFC dialect selection).
    pub(crate) caller_targets: Option<BTreeSet<String>>,
    #[serde(default)]
    pub(crate) raw_rebind: Option<RawCausalRebind>,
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
    NodeTestFiles,
    GoPackages,
    ZoneCommand,
    StandaloneScript,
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

impl AffectedVerifier {
    pub fn is_grouped_node_test(&self) -> bool {
        self.id.starts_with("node.groups:")
    }

    /// Honest individual target count represented by this verifier invocation
    /// (e.g. a batched `NodeTestFiles` or `PytestFiles` command running 6 test modules counts as 6 targets).
    pub fn target_unit_count(&self) -> usize {
        if matches!(
            self.kind,
            VerifierKind::NodeTestFiles | VerifierKind::PytestFiles | VerifierKind::GoPackages
        ) {
            if let Some(csv) = self.id.splitn(3, ':').nth(2) {
                let items: Vec<&str> = csv
                    .split(',')
                    .filter(|s| !s.is_empty() && *s != "./...")
                    .collect();
                if !items.is_empty() {
                    return items.len();
                }
            }
            if self.args.len() >= 3
                && self.args[0] == "-c"
                && self.args[1] == PY_UNIVERSAL_TEST_RUNNER
            {
                return self.args[2..].len().max(1);
            }
        }
        1
    }

    pub fn display_target_labels(&self) -> Vec<String> {
        if matches!(
            self.kind,
            VerifierKind::NodeTestFiles | VerifierKind::PytestFiles
        ) {
            if let Some(csv) = self.id.splitn(3, ':').nth(2) {
                let items: Vec<String> = csv
                    .split(',')
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect();
                if !items.is_empty() {
                    return items;
                }
            }
        }
        vec![self.id.clone()]
    }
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub also_in_file: Vec<String>,
    pub boundary_types: Vec<BoundaryTypeSnippet>,
    pub call_sites: Vec<CallerSiteSnippet>,
    #[serde(default)]
    pub total_call_sites: usize,
    #[serde(default)]
    pub prod_call_sites: usize,
    #[serde(default)]
    pub test_call_sites: usize,
    #[serde(default)]
    pub total_caller_files: usize,
    #[serde(default)]
    pub prod_caller_files: usize,
    #[serde(default)]
    pub test_caller_files: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub symbol_caller_counts: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unshown_prod_caller_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub related: Vec<RelatedLocation>,
    pub coupled_twins: Vec<ExternalTwinNote>,
    pub verifiers: Vec<VerifierHint>,
    pub antibodies: Vec<ExternalAntibodyNote>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CausalWorkspaceGraph {
    pub report: PolyglotScanReport,
    pub ts_aliases: HashMap<String, TsPathAliases>,
    pub rust_packages: Vec<RustPackageMeta>,
    pub manifest_fingerprint: String,
    pub files: BTreeMap<String, CausalFileNode>,
    /// target_file (or `dir:<go_pkg>`) -> set of importer rel_paths
    pub reverse_importers: BTreeMap<String, BTreeSet<String>>,
    /// embedded asset rel_path -> set of embedding source rel_paths
    pub asset_embedders: BTreeMap<String, BTreeSet<String>>,
    #[serde(default)]
    pub(crate) manifest_stats: Vec<(String, u64, u64, u64, u64)>,
    #[serde(default)]
    pub(crate) all_files_fingerprint: u64,
    #[serde(skip)]
    pub(crate) fs_index: Option<Arc<WorkspaceFsIndex>>,
}

pub const PY_UNIVERSAL_TEST_RUNNER: &str = concat!(
    "import asyncio,importlib.util,inspect,os,runpy,sys,unittest\n",
    "cwd=os.getcwd()\n",
    "for rel in sys.argv[1:]:\n",
    "  absp=os.path.abspath(rel);d=os.path.dirname(absp)\n",
    "  if cwd not in sys.path: sys.path.insert(0,cwd)\n",
    "  if d in sys.path: sys.path.remove(d)\n",
    "  sys.path.insert(0,d)\n",
    "  sp=importlib.util.spec_from_file_location('_mt_'+str(abs(hash(absp))),absp)\n",
    "  m=importlib.util.module_from_spec(sp);sys.modules[sp.name]=m;sp.loader.exec_module(m)\n",
    "  st=unittest.defaultTestLoader.loadTestsFromModule(m);ran=st.countTestCases()\n",
    "  if ran>0 and not unittest.TextTestRunner(verbosity=1).run(st).wasSuccessful(): sys.exit(1)\n",
    "  for k in sorted(dir(m)):\n",
    "    fn=getattr(m,k)\n",
    "    if k.startswith('test_') and inspect.isfunction(fn) and getattr(fn,'__module__',None)==m.__name__:\n",
    "      ran+=1;r=fn()\n",
    "      if inspect.iscoroutine(r): asyncio.run(r)\n",
    "  if ran==0:\n",
    "    saved_argv=sys.argv[:];sys.argv=[absp]\n",
    "    try:\n",
    "      runpy.run_path(absp,run_name='__main__')\n",
    "    except SystemExit as e:\n",
    "      if e.code not in (None,0): sys.exit(1)\n",
    "    finally:\n",
    "      sys.argv=saved_argv\n",
);

pub fn format_verifier_command_display(v: &AffectedVerifier) -> String {
    if v.is_grouped_node_test() {
        return "configured Node test groups".to_string();
    }
    if v.args.is_empty() {
        return v.program.clone();
    }
    if v.args.len() >= 3 && v.args[0] == "-c" && v.args[1] == PY_UNIVERSAL_TEST_RUNNER {
        return format!("{} {}", v.program, v.args[2..].join(" "));
    }
    if v.program == "node" && v.args.len() == 2 && v.args[0] == "--" && !v.args[1].starts_with('-')
    {
        return format!("node {}", v.args[1]);
    }
    format!("{} {}", v.program, v.args.join(" "))
}

pub fn estimate_tokens(text: &str) -> usize {
    // Standard ~4 UTF-8 bytes per BPE token heuristic on source code (never zero for non-empty).
    if text.is_empty() {
        0
    } else {
        text.len().div_ceil(4)
    }
}

pub fn current_epoch_nanos() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
}

pub fn file_stat_tuple(meta: &fs::Metadata) -> (u64, u64, u64, u64) {
    let mtime_nanos = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let size = meta.len();
    #[cfg(unix)]
    let (ctime_nanos, ino) = {
        use std::os::unix::fs::MetadataExt;
        let secs = meta.ctime();
        let nsecs = meta.ctime_nsec();
        let ctime = if secs >= 0 && nsecs >= 0 {
            (secs as u64)
                .saturating_mul(1_000_000_000)
                .saturating_add(nsecs as u64)
        } else {
            0
        };
        (ctime, meta.ino())
    };
    #[cfg(not(unix))]
    let (ctime_nanos, ino) = (0u64, 0u64);
    (mtime_nanos, ctime_nanos, ino, size)
}

/// Racy-clean-safe POSIX 5-tuple proof that a file's bytes on disk have not changed.
#[inline]
#[allow(clippy::too_many_arguments)]
pub fn stat_tuple_proves_unchanged(
    prev_mtime_ns: u64,
    prev_ctime_ns: u64,
    prev_ino: u64,
    prev_size: u64,
    cur_mtime_ns: u64,
    cur_ctime_ns: u64,
    cur_ino: u64,
    cur_size: u64,
    now_ns: u64,
) -> bool {
    prev_size == cur_size
        && prev_mtime_ns == cur_mtime_ns
        && prev_ctime_ns == cur_ctime_ns
        && prev_ino == cur_ino
        && cur_ctime_ns > 0
        && (!cur_mtime_ns.is_multiple_of(1_000_000_000)
            || !cur_ctime_ns.is_multiple_of(1_000_000_000)
            || now_ns.saturating_sub(cur_ctime_ns.max(cur_mtime_ns)) > 2_000_000_000)
}

fn short_ast_hash(text: &str) -> String {
    let compact: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let hex = blake3::hash(compact.as_bytes()).to_hex();
    hex.as_str()[..16].to_string()
}

pub fn is_test_rel_path(rel: &str) -> bool {
    let lower = rel.to_ascii_lowercase();
    let base = lower.rsplit('/').next().unwrap_or(&lower);
    let stem = base.rsplit_once('.').map_or(base, |(s, _)| s);
    lower.starts_with("tests/")
        || lower.contains("/tests/")
        || lower.starts_with("test/")
        || lower.contains("/test/")
        || lower.starts_with("__tests__/")
        || lower.contains("/__tests__/")
        || base.starts_with("test_")
        || base.starts_with("test-")
        || stem.ends_with("_test")
        || stem.ends_with("-test")
        || base.contains(".test.")
        || base.contains(".spec.")
}

fn is_static_asset_path(rel: &str) -> bool {
    let (dirs, _) = rel.rsplit_once('/').unwrap_or(("", rel));
    dirs.split('/').any(|d| {
        ["public", "static", "assets"]
            .iter()
            .any(|name| d.eq_ignore_ascii_case(name))
    })
}

fn is_e2e_browser_path(rel: &str) -> bool {
    let lower = rel.to_ascii_lowercase();
    lower
        .split('/')
        .any(|part| matches!(part, "browser" | "e2e"))
        || lower.contains("playwright")
        || lower.contains("cypress")
}

fn is_named_test_file(rel: &str) -> bool {
    let base = rel.rsplit('/').next().unwrap_or(rel).to_ascii_lowercase();
    let stem = base
        .rsplit_once('.')
        .map_or(base.as_str(), |(stem, _)| stem);
    is_test_rel_path(&base) || matches!(stem, "test" | "spec")
}

fn test_syntax_signals(
    rel: &str,
    lang: BuiltinLang,
    root: Node<'_>,
    code: &str,
) -> (bool, Option<StandaloneTestKind>) {
    let browser_path = is_e2e_browser_path(rel);
    let named_test = is_named_test_file(rel);
    let test_path = is_test_rel_path(rel);
    let can_run_standalone = named_test && !is_static_asset_path(rel) && !root.has_error();
    let mut browser_test = browser_path;
    let mut standalone_test = None;
    let mut local_runner_signal = false;
    match lang {
        BuiltinLang::JavaScript | BuiltinLang::TypeScript | BuiltinLang::Tsx
            if test_path || named_test =>
        {
            let mut builtin_runner = false;
            let mut external_runner = false;
            let mut calls = BTreeSet::new();
            let mut local_bindings = BTreeSet::new();
            let mut queue = vec![root];
            while let Some(node) = queue.pop() {
                let text = |n: Node<'_>| &code[n.byte_range()];
                let module = match node.kind() {
                    "import_statement" | "export_statement" => node
                        .child_by_field_name("source")
                        .and_then(|n| js_string_literal(n, code)),
                    "call_expression" => {
                        let callee = node.child_by_field_name("function").map(text).unwrap_or("");
                        if let Some(dsl) = callee
                            .split('.')
                            .next()
                            .filter(|name| matches!(*name, "it" | "describe" | "test" | "cy"))
                        {
                            calls.insert(dsl);
                        }
                        local_runner_signal |= matches!(callee, "assert" | "console.assert")
                            || callee.starts_with("assert.");
                        if matches!(callee, "require" | "import") {
                            node.child_by_field_name("arguments")
                                .filter(|args| args.named_child_count() == 1)
                                .and_then(|args| args.named_child(0))
                                .and_then(|arg| js_string_literal(arg, code))
                        } else {
                            None
                        }
                    }
                    "function_declaration" | "variable_declarator" => {
                        if let Some(name) = node
                            .child_by_field_name("name")
                            .filter(|n| n.kind() == "identifier")
                        {
                            local_bindings.insert(text(name));
                        }
                        None
                    }
                    "member_expression" => {
                        local_runner_signal |=
                            matches!(text(node), "process.exit" | "process.exitCode");
                        None
                    }
                    _ => None,
                };
                if let Some(module) = module {
                    let mut parts = module.split('/');
                    let first = parts.next().unwrap_or("");
                    let browser_framework = matches!(
                        first,
                        "@playwright" | "playwright" | "cypress" | "puppeteer" | "puppeteer-core"
                    ) || first.starts_with("playwright-")
                        || matches!(module, "@vitest/browser" | "vitest/browser");
                    browser_test |= browser_framework;
                    external_runner |= browser_framework
                        || matches!(
                            first,
                            "vitest" | "@vitest" | "jest" | "@jest" | "mocha" | "ava" | "tape"
                        );
                    builtin_runner |= module == "node:test";
                    local_runner_signal |= matches!(
                        module,
                        "node:assert" | "node:assert/strict" | "assert" | "assert/strict"
                    );
                }
                queue.extend(node.named_children(&mut node.walk()));
            }
            let unbound_runner = calls.iter().any(|name| !local_bindings.contains(name));
            if can_run_standalone
                && lang == BuiltinLang::JavaScript
                && !browser_test
                && !external_runner
                && (builtin_runner || (!unbound_runner && local_runner_signal))
            {
                standalone_test = Some(StandaloneTestKind::Node);
            }
        }
        BuiltinLang::Python if can_run_standalone => {
            let mut uses_pytest = false;
            let mut queue = vec![root];
            while let Some(node) = queue.pop() {
                let text = |n: Node<'_>| &code[n.byte_range()];
                match node.kind() {
                    "function_definition" => {
                        local_runner_signal |= node
                            .child_by_field_name("name")
                            .is_some_and(|n| text(n).starts_with("test_"));
                    }
                    "import_statement" | "import_from_statement" => {
                        let mut cursor = node.walk();
                        for module in node.named_children(&mut cursor).filter_map(|child| {
                            match child.kind() {
                                "dotted_name"
                                    if node.kind() == "import_statement"
                                        || Some(child)
                                            == node.child_by_field_name("module_name") =>
                                {
                                    Some(child)
                                }
                                "aliased_import" if node.kind() == "import_statement" => {
                                    child.child_by_field_name("name")
                                }
                                _ => None,
                            }
                        }) {
                            let first = text(module).split('.').next().unwrap_or("");
                            uses_pytest |= first == "pytest";
                            local_runner_signal |= matches!(first, "pytest" | "unittest");
                        }
                    }
                    "class_definition" => {
                        if let Some(bases) = node.child_by_field_name("superclasses") {
                            for base in bases.named_children(&mut bases.walk()) {
                                local_runner_signal |=
                                    matches!(text(base), "TestCase" | "unittest.TestCase");
                            }
                        }
                    }
                    "comparison_operator" => {
                        local_runner_signal |= node.child_count() == 3
                            && node
                                .child(0)
                                .is_some_and(|n| n.kind() == "identifier" && text(n) == "__name__")
                            && node.child(1).is_some_and(|n| n.kind() == "==")
                            && node.child(2).is_some_and(|n| {
                                n.kind() == "string"
                                    && matches!(text(n), "'__main__'" | "\"__main__\"")
                            });
                    }
                    _ => {}
                }
                queue.extend(node.named_children(&mut node.walk()));
            }
            if local_runner_signal {
                standalone_test = Some(StandaloneTestKind::Python { uses_pytest });
            }
        }
        _ => {}
    }
    (browser_test, standalone_test)
}

/// Node's TAP file fallback counts modules with no registered tests as a pass.
/// Only reject an inert module. A standalone script is allowed to perform its
/// own checks without registering a test or printing a summary.
pub fn inert_node_test_module(path: &Path, code: &str) -> bool {
    let Some(lang) = BuiltinLang::from_path(path) else {
        return false;
    };
    let Some(tree) = parse_with_cached_parser(lang, code.as_bytes()) else {
        return false;
    };
    let root = tree.root_node();
    if root.has_error() {
        return false;
    }
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        match node.kind() {
            "call_expression"
                if node
                    .child_by_field_name("function")
                    .is_some_and(|n| matches!(&code[n.byte_range()], "require" | "import")) => {}
            "call_expression"
            | "throw_statement"
            | "new_expression"
            | "assignment_expression"
            | "augmented_assignment_expression"
            | "await_expression" => return false,
            "function_declaration"
            | "function_expression"
            | "arrow_function"
            | "method_definition" => continue,
            _ => {}
        }
        stack.extend(node.named_children(&mut node.walk()));
    }
    true
}

fn js_string_literal<'a>(node: Node<'_>, source: &'a str) -> Option<&'a str> {
    if node.kind() != "string" || node.has_error() {
        return None;
    }
    let text = &source[node.byte_range()];
    let delimiter = text.as_bytes().first().copied()? as char;
    text.strip_prefix(delimiter)?.strip_suffix(delimiter)
}

fn is_js_ts_rel_path(rel: &str) -> bool {
    matches!(
        rel.rsplit_once('.').map(|(_, ext)| ext),
        Some(
            "ts" | "tsx"
                | "mts"
                | "cts"
                | "js"
                | "jsx"
                | "mjs"
                | "cjs"
                | "vue"
                | "svelte"
                | "astro"
        )
    )
}

fn is_node_manifest_rel_path(rel: &str) -> bool {
    let base = rel.rsplit('/').next().unwrap_or(rel);
    matches!(
        base,
        "package.json"
            | "tsconfig.json"
            | "jsconfig.json"
            | "pnpm-lock.yaml"
            | "package-lock.json"
            | "yarn.lock"
            | "bun.lock"
            | "bun.lockb"
    ) || base.starts_with("vitest.config.")
        || base.starts_with("jest.config.")
        || base.starts_with("next.config.")
        || base.starts_with("wrangler.")
        || base.starts_with("cloudflare.config.")
}

#[derive(Debug)]
struct NodeSuite {
    name: String,
    program: String,
    args: Vec<String>,
    selectors: Vec<NodeSelector>,
    input_files: Vec<String>,
}

#[derive(Debug)]
enum NodeSelector {
    Literal(String),
    Glob(Regex),
}

impl NodeSelector {
    fn is_match(&self, rel: &str) -> bool {
        match self {
            Self::Literal(path) => path == rel,
            Self::Glob(pattern) => {
                !rel.split('/').any(|part| part.starts_with('.')) && pattern.is_match(rel)
            }
        }
    }
}

impl NodeSuite {
    fn includes(&self, rel: &str) -> bool {
        if !self.selectors.is_empty() {
            return self.selectors.iter().any(|pattern| pattern.is_match(rel));
        }
        let (dir, file) = rel.rsplit_once('/').unwrap_or(("", rel));
        let (stem, ext) = file.rsplit_once('.').unwrap_or((file, ""));
        matches!(ext, "js" | "mjs" | "cjs")
            && !file.starts_with('.')
            && !dir.split('/').any(|part| part.starts_with('.'))
            && (dir.split('/').any(|part| part == "test")
                || stem == "test"
                || stem.starts_with("test-")
                || [".test", "-test", "_test"]
                    .iter()
                    .any(|suffix| stem.ends_with(suffix)))
    }
}

#[derive(Default)]
struct NodeProjectTests {
    suites: Vec<NodeSuite>,
    isolated: Vec<NodeSuite>,
    opaque_entry: bool,
    standalone_entry: Option<String>,
}

/// Group checks, empty-suite detection and mutation replays consume TAP.
/// Node 24 may otherwise select the human-readable spec reporter for pipes.
pub const NODE_TEST_REPORTER: &str = "--test-reporter=tap";

const NODE_TEST_CHAIN: &str = r#"
const { spawn } = require('node:child_process');
const runs = JSON.parse(process.argv[1]);

async function run(program, args) {
  const child = spawn(program, args, { stdio: ['ignore', 'pipe', 'inherit'] });
  let tail = '';
  child.stdout.on('data', chunk => {
    tail = (tail + chunk.toString()).slice(-16384);
    process.stdout.write(chunk);
  });
  return new Promise(resolve => {
    child.on('error', error => {
      console.error(error);
      resolve(1);
    });
    child.on('close', code => {
      if (code === 0 && !/^# pass [1-9][0-9]*\r?$/m.test(tail)) {
        console.error('Node test group did not report any passing tests');
        resolve(1);
      } else {
        resolve(code ?? 1);
      }
    });
  });
}

(async () => {
  for (const [index, [program, args]] of runs.entries()) {
    const group = `[muninn-node-group ${index + 1}/${runs.length}]`;
    console.log(`${group} started`);
    const status = await run(program, args);
    console.log(`${group} ${status === 0 ? 'passed' : 'failed'}`);
    if (status !== 0) {
      process.exitCode = status;
      return;
    }
  }
})();
"#;

fn requires_explicit_node_suite(name: &str) -> bool {
    name.split([':', '-', '_']).any(|part| {
        matches!(
            part,
            "db" | "database"
                | "integration"
                | "e2e"
                | "browser"
                | "playwright"
                | "cypress"
                | "load"
                | "k6"
        )
    })
}

fn node_selector(token: &str) -> Option<NodeSelector> {
    let quoted = token.starts_with('\'');
    let token = if quoted {
        token.strip_prefix('\'')?.strip_suffix('\'')?
    } else {
        token
    };
    let rel = token.trim_start_matches("./");
    if rel.is_empty()
        || rel.starts_with(['/', '-'])
        || rel.split('/').any(|part| part == ".." || part.is_empty())
    {
        return None;
    }
    if rel
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"/_-.".contains(&b))
    {
        return Some(NodeSelector::Literal(rel.to_string()));
    }
    let mut pattern = String::from("^");
    let mut rest = rel;
    while let Some(c) = rest.chars().next() {
        if rest.starts_with("[[]") || rest.starts_with("[]]") {
            pattern.push_str(if rest.starts_with("[[]") {
                "\\["
            } else {
                "\\]"
            });
            rest = &rest[3..];
            continue;
        }
        match c {
            '*' if !quoted && !rest.starts_with("**") => pattern.push_str("[^/]*"),
            '[' | ']' if quoted => pattern.push_str(&regex::escape(&c.to_string())),
            c if c.is_ascii_alphanumeric() || "/_-.".contains(c) => {
                pattern.push_str(&regex::escape(&c.to_string()));
            }
            _ => return None,
        }
        rest = &rest[c.len_utf8()..];
    }
    pattern.push('$');
    Regex::new(&pattern).ok().map(NodeSelector::Glob)
}

fn parse_node_suite(zone_dir: &Path, name: &str, script: &str) -> Option<NodeSuite> {
    if script.contains(['\n', '\r']) {
        return None;
    }
    let words: Vec<&str> = script.split_ascii_whitespace().collect();
    let (program, words) = words.split_first()?;
    if !matches!(*program, "node" | "tsx") {
        return None;
    }
    let mut args = Vec::new();
    let mut input_files = Vec::new();
    let mut test = false;
    let mut rest = words;
    while let Some((arg, tail)) = rest.split_first() {
        let word = *arg;
        if word == "--test" && !test {
            test = true;
        } else if matches!(
            word,
            "--import" | "--require" | "-r" | "--loader" | "--experimental-loader"
        ) || word == "--test-concurrency"
        {
            let (value, after) = tail.split_first()?;
            if word == "--test-concurrency" {
                value.parse::<u16>().ok().filter(|n| *n > 0)?;
            } else if matches!(
                *value,
                "tsx" | "tsx/esm" | "tsx/cjs" | "ts-node/register" | "ts-node/esm"
            ) {
                // Preserve the configured package loader.
            } else {
                let rel = value.strip_prefix("./")?;
                if rel.contains(['*', '[', ']']) || !zone_dir.join(rel).is_file() {
                    return None;
                }
                node_selector(rel)?;
                input_files.push(rel.to_string());
            }
            args.push(word.to_string());
            args.push(value.to_string());
            rest = after;
            continue;
        } else if let Some(value) = word.strip_prefix("--test-concurrency=") {
            value.parse::<u16>().ok().filter(|n| *n > 0)?;
        } else {
            break;
        }
        args.push(word.to_string());
        rest = tail;
    }
    if !test {
        return None;
    }
    let rest = rest.strip_prefix(&["--"]).unwrap_or(rest);
    let selectors = rest
        .iter()
        .map(|token| node_selector(token))
        .collect::<Option<Vec<_>>>()?;
    Some(NodeSuite {
        name: name.to_string(),
        program: program.to_string(),
        args,
        selectors,
        input_files,
    })
}

fn node_project_tests(zone_dir: &Path) -> NodeProjectTests {
    let scripts = fs::read_to_string(zone_dir.join("package.json"))
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .and_then(|doc| doc.get("scripts")?.as_object().cloned())
        .unwrap_or_default();
    let mut plan = NodeProjectTests::default();
    for (name, body) in &scripts {
        if name.starts_with("test:") && requires_explicit_node_suite(name) {
            if let Some(suite) = body
                .as_str()
                .and_then(|script| parse_node_suite(zone_dir, name, script))
            {
                plan.isolated.push(suite);
            }
        }
    }

    let Some(entry) = scripts.get("test").and_then(serde_json::Value::as_str) else {
        return plan;
    };
    if entry.trim().is_empty() || entry.contains("no test specified") {
        return plan;
    }
    let has_lifecycle = |name| {
        scripts.contains_key(&format!("pre{name}")) || scripts.contains_key(&format!("post{name}"))
    };
    if let ["node", rel] = entry
        .split_ascii_whitespace()
        .collect::<Vec<_>>()
        .as_slice()
    {
        let rel = rel.trim_start_matches("./");
        if !has_lifecycle("test")
            && !is_static_asset_path(rel)
            && !is_e2e_browser_path(rel)
            && is_named_test_file(rel)
            && node_selector(rel).is_some()
            && !rel.contains(['*', '[', ']'])
            && zone_dir.join(rel).is_file()
        {
            plan.standalone_entry = Some(rel.to_string());
            return plan;
        }
    }
    let direct = parse_node_suite(zone_dir, "test", entry).map(|suite| vec![suite]);
    let groups = || {
        if entry.contains(['\n', '\r']) {
            return None;
        }
        entry
            .split("&&")
            .map(|part| {
                let words: Vec<_> = part.split_ascii_whitespace().collect();
                let name = match words.as_slice() {
                    ["pnpm" | "yarn" | "npm" | "bun", "run", name] | ["pnpm" | "yarn", name]
                        if name.starts_with("test:") =>
                    {
                        *name
                    }
                    _ => return None,
                };
                if has_lifecycle(name) || requires_explicit_node_suite(name) {
                    return None;
                }
                parse_node_suite(zone_dir, name, scripts.get(name)?.as_str()?)
            })
            .collect::<Option<Vec<_>>>()
    };
    if !has_lifecycle("test") {
        if let Some(suites) = direct.or_else(groups) {
            plan.suites = suites;
            return plan;
        }
    }
    plan.opaque_entry = true;
    plan
}

fn node_isolated_suite<'a>(plan: &'a NodeProjectTests, rel: &str) -> Option<&'a str> {
    plan.isolated
        .iter()
        .find(|suite| suite.includes(rel))
        .map(|suite| suite.name.as_str())
}

fn node_separate_test_file(rel: &str) -> bool {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    let lower = name.to_ascii_lowercase();
    lower.contains(".integration.test.")
        || lower.contains(".integration.spec.")
        || lower.contains(".db.test.")
        || lower.contains(".db.spec.")
}

fn is_watched_manifest_name(file_name: &str) -> bool {
    matches!(
        file_name,
        "Cargo.toml"
            | "Cargo.lock"
            | "config.toml"
            | "rust-toolchain.toml"
            | "package.json"
            | "pnpm-workspace.yaml"
            | "tsconfig.json"
            | "jsconfig.json"
            | "pyproject.toml"
            | "setup.py"
            | "setup.cfg"
            | "pytest.ini"
            | "uv.lock"
            | "requirements.txt"
            | "go.mod"
            | "go.work"
            | "contracts.toml"
            | "rules.toml"
    ) || (file_name.starts_with("tsconfig.") && file_name.ends_with(".json"))
        || file_name.starts_with("vitest.config.")
        || file_name.starts_with("jest.config.")
}

fn hash_manifests(ws_root: &Path, manifests: &[(String, u64, u64, u64, u64)]) -> String {
    let mut hasher = blake3::Hasher::new();
    for (rel, mtime, _ctime, _ino, size) in manifests {
        hasher.update(rel.as_bytes());
        hasher.update(&[0]);
        hasher.update(&mtime.to_le_bytes());
        hasher.update(&size.to_le_bytes());
        if let Ok(content) = fs::read(ws_root.join(rel)) {
            hasher.update(blake3::hash(&content).as_bytes());
        }
    }
    hasher.finalize().to_hex().as_str()[..16].to_string()
}

fn fingerprint_all_files(sorted_files: &[String]) -> u64 {
    let mut hasher = blake3::Hasher::new();
    hasher.update(&(sorted_files.len() as u64).to_le_bytes());
    for rel in sorted_files {
        hasher.update(rel.as_bytes());
        hasher.update(&[0]);
    }
    let b = hasher.finalize();
    let bytes = b.as_bytes();
    u64::from_le_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ])
}

pub const CAUSAL_RULES_VERSION: &str = "MUNCSL10";

impl CausalWorkspaceGraph {
    /// Load without pruning. Verification needs the old reverse edges for
    /// deleted/renamed inputs before it reconciles this snapshot with disk.
    pub fn load_snapshot(ws_root: &Path, git_dir: Option<&Path>) -> Self {
        let read = || {
            let bytes = fs::read(git_dir?.join("muninn/causal.bin")).ok()?;
            let body = bytes.strip_prefix(CAUSAL_RULES_VERSION.as_bytes())?;
            let (graph, rest) = postcard::take_from_bytes::<Self>(body).ok()?;
            (rest.is_empty() && graph.report.workspace_root == muninn_protocol::canon_path(ws_root))
                .then_some(graph)
        };
        read().unwrap_or_else(|| Self::empty(ws_root))
    }

    pub fn load_or_refresh(ws_root: &Path, git_dir: Option<&Path>) -> Self {
        let mut graph = Self::load_snapshot(ws_root, git_dir);
        if graph.refresh_incremental(ws_root) > 0 {
            if let Some(dir) = git_dir {
                graph.save_cache(dir);
            }
        }
        graph
    }

    pub fn save_cache(&self, git_dir: &Path) {
        let dir = git_dir.join("muninn");
        if fs::create_dir_all(&dir).is_ok() {
            if let Ok(body) = postcard::to_stdvec(self) {
                let mut out = Vec::with_capacity(8 + body.len());
                out.extend_from_slice(CAUSAL_RULES_VERSION.as_bytes());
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

    fn empty(ws_root: &Path) -> Self {
        let report = scan_workspace_topology(ws_root);
        let ts_aliases = load_tsconfig_aliases(ws_root, &report);
        let rust_packages = discover_rust_packages_with_fs(ws_root, None);
        Self {
            report,
            ts_aliases,
            rust_packages,
            manifest_fingerprint: String::new(),
            files: BTreeMap::new(),
            reverse_importers: BTreeMap::new(),
            asset_embedders: BTreeMap::new(),
            manifest_stats: Vec::new(),
            all_files_fingerprint: 0,
            fs_index: None,
        }
    }

    pub fn build(ws_root: &Path) -> Self {
        let mut graph = Self::empty(ws_root);
        graph.refresh_incremental(ws_root);
        graph
    }

    fn get_or_build_fs_index(&self, ws_root: &Path) -> Arc<WorkspaceFsIndex> {
        if let Some(idx) = &self.fs_index {
            if idx.norm_ws == normalize_lexically(ws_root) {
                return Arc::clone(idx);
            }
        }
        Arc::new(WorkspaceFsIndex::build(ws_root))
    }

    /// Incrementally refresh only added, modified, or deleted source files (and workspace manifests) on disk.
    /// Returns the number of re-parsed files (+1 if workspace manifests changed).
    pub fn refresh_incremental(&mut self, ws_root: &Path) -> usize {
        let mut disk = Vec::new();
        let mut manifests = Vec::new();
        let mut all_files = Vec::new();
        let mut dirs_set = HashSet::new();
        dirs_set.insert(String::new());
        let mut has_symlinks = false;
        walk_workspace_sources(
            ws_root,
            ws_root,
            &mut disk,
            &mut manifests,
            &mut all_files,
            &mut dirs_set,
            &mut has_symlinks,
        );
        manifests.sort_by(|a, b| a.0.cmp(&b.0));
        all_files.sort();
        all_files.dedup();
        let all_files_fp = fingerprint_all_files(&all_files);

        let initial = self.manifest_fingerprint.is_empty();
        let now_ns = current_epoch_nanos();

        let manifests_stat_identical = !initial
            && manifests.len() == self.manifest_stats.len()
            && manifests
                .iter()
                .zip(&self.manifest_stats)
                .all(|(cur, prev)| {
                    cur.0 == prev.0
                        && stat_tuple_proves_unchanged(
                            prev.1, prev.2, prev.3, prev.4, cur.1, cur.2, cur.3, cur.4, now_ns,
                        )
                });
        let manifest_changed = if manifests_stat_identical {
            false
        } else {
            let fingerprint = hash_manifests(ws_root, &manifests);
            let changed = !initial && self.manifest_fingerprint != fingerprint;
            self.manifest_fingerprint = fingerprint;
            self.manifest_stats = manifests;
            changed
        };

        // 0-Change Ultra-Fast Path (`B9a`): 0 file reads, 0 BLAKE3, 0 Tree-sitter, 0 reverse-edge rebuild!
        if !initial
            && !manifest_changed
            && disk.len() == self.files.len()
            && all_files_fp == self.all_files_fingerprint
            && disk.iter().all(|(rel, _, mtime, ctime, ino, size)| {
                self.files.get(rel).is_some_and(|n| {
                    stat_tuple_proves_unchanged(
                        n.mtime_nanos,
                        n.ctime_nanos,
                        n.ino,
                        n.size,
                        *mtime,
                        *ctime,
                        *ino,
                        *size,
                        now_ns,
                    )
                })
            })
        {
            if self.fs_index.is_none() {
                self.fs_index = Some(Arc::new(WorkspaceFsIndex::from_parts(
                    ws_root,
                    all_files,
                    dirs_set,
                    has_symlinks,
                )));
            }
            return 0;
        }

        let fs_idx = Arc::new(WorkspaceFsIndex::from_parts(
            ws_root,
            all_files,
            dirs_set,
            has_symlinks,
        ));

        let seen: BTreeSet<&str> = disk.iter().map(|(rel, ..)| rel.as_str()).collect();
        let previous = self.files.len();
        self.files.retain(|rel, _| seen.contains(rel.as_str()));
        let removed = previous - self.files.len();
        // A new file can shadow an existing resolution (including aliases,
        // index files and Go packages). Re-resolve all edges on topology changes.
        let topology_changed = removed > 0 || self.files.len() != disk.len();
        let assets_topology_changed =
            topology_changed || (!initial && all_files_fp != self.all_files_fingerprint);
        self.all_files_fingerprint = all_files_fp;

        if !initial && (manifest_changed || topology_changed) {
            self.report = scan_workspace_topology(ws_root);
            self.ts_aliases = load_tsconfig_aliases(ws_root, &self.report);
            self.rust_packages = discover_rust_packages_with_fs(ws_root, Some(&fs_idx));
        }

        // Only read & Tree-sitter-parse files that are NEW or whose 5-tuple metadata changed
        // (or legacy snapshots lacking `raw_rebind` when topology/manifests changed).
        let need_rebind_all = !initial && (manifest_changed || assets_topology_changed);
        let to_inspect: Vec<&(String, PathBuf, u64, u64, u64, u64)> = disk
            .iter()
            .filter(|(rel, _, mtime, ctime, ino, size)| {
                if initial {
                    return true;
                }
                let Some(node) = self.files.get(rel) else {
                    return true;
                };
                if need_rebind_all && node.raw_rebind.is_none() {
                    return true;
                }
                !stat_tuple_proves_unchanged(
                    node.mtime_nanos,
                    node.ctime_nanos,
                    node.ino,
                    node.size,
                    *mtime,
                    *ctime,
                    *ino,
                    *size,
                    now_ns,
                )
            })
            .collect();

        enum FileInspectOutcome {
            Parsed(String, Box<CausalFileNode>),
            StatOnly(String, u64, u64, u64),
            Unreadable(String),
        }

        let fs_ref: &WorkspaceFsIndex = &fs_idx;
        let parse_one =
            |entry: &&(String, PathBuf, u64, u64, u64, u64)| -> Option<FileInspectOutcome> {
                let (rel, path, mtime, ctime, ino, size) = *entry;
                let Ok(raw) = fs::read_to_string(path) else {
                    return Some(FileInspectOutcome::Unreadable(rel.clone()));
                };
                if !initial {
                    if let Some(existing) = self.files.get(rel) {
                        if (!need_rebind_all || existing.raw_rebind.is_some())
                            && existing.size == *size
                            && existing.blake3_hex == blake3::hash(raw.as_bytes()).to_hex().as_str()
                        {
                            if existing.mtime_nanos == *mtime
                                && existing.ctime_nanos == *ctime
                                && existing.ino == *ino
                            {
                                return None;
                            }
                            return Some(FileInspectOutcome::StatOnly(
                                rel.clone(),
                                *mtime,
                                *ctime,
                                *ino,
                            ));
                        }
                    }
                }
                let mut node = parse_causal_file_with_fs(
                    ws_root,
                    rel,
                    path,
                    &raw,
                    *mtime,
                    *ctime,
                    *ino,
                    *size,
                    &self.report,
                    &self.ts_aliases,
                    &self.rust_packages,
                    Some(fs_ref),
                );
                let has_dyn = node
                    .raw_rebind
                    .as_ref()
                    .is_some_and(|r| r.has_dynamic_dir_load);
                expand_directory_loads_with_flag(has_dyn, &seen, &mut node.embedded_assets);
                Some(FileInspectOutcome::Parsed(rel.clone(), Box::new(node)))
            };

        let workers = std::thread::available_parallelism()
            .map_or(1, usize::from)
            .min(12)
            .min(to_inspect.len().div_ceil(32));
        let outcomes: Vec<FileInspectOutcome> = if workers < 2 {
            to_inspect.iter().filter_map(parse_one).collect()
        } else {
            let cursor = std::sync::atomic::AtomicUsize::new(0);
            std::thread::scope(|scope| {
                let pool: Vec<_> = (0..workers)
                    .map(|_| {
                        scope.spawn(|| {
                            let mut local = Vec::new();
                            while let Some(item) = to_inspect
                                .get(cursor.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
                            {
                                if let Some(out) = parse_one(item) {
                                    local.push(out);
                                }
                            }
                            local
                        })
                    })
                    .collect();
                pool.into_iter()
                    .flat_map(|worker| worker.join().expect("causal parser worker"))
                    .collect()
            })
        };

        let mut freshly_parsed = HashSet::new();
        let mut parsed_or_removed_changes = 0usize;
        for outcome in outcomes {
            match outcome {
                FileInspectOutcome::Parsed(rel, node) => {
                    freshly_parsed.insert(rel.clone());
                    self.files.insert(rel, *node);
                    parsed_or_removed_changes += 1;
                }
                FileInspectOutcome::StatOnly(rel, mtime, ctime, ino) => {
                    if let Some(node) = self.files.get_mut(&rel) {
                        node.mtime_nanos = mtime;
                        node.ctime_nanos = ctime;
                        node.ino = ino;
                    }
                }
                FileInspectOutcome::Unreadable(rel) => {
                    self.files.remove(&rel);
                    parsed_or_removed_changes += 1;
                }
            }
        }

        // +1/-1 Topology / Manifest Rebind Fast Path (`B9b`): re-resolve edges for all unchanged
        // files purely in memory against `WorkspaceFsIndex` (0 file reads, 0 Tree-sitter)!
        if need_rebind_all {
            for (rel, node) in &mut self.files {
                if freshly_parsed.contains(rel) {
                    continue;
                }
                rebind_causal_node_in_memory(
                    ws_root,
                    node,
                    fs_ref,
                    &seen,
                    &self.report,
                    &self.ts_aliases,
                    &self.rust_packages,
                );
            }
        }

        self.fs_index = Some(fs_idx);
        let count = parsed_or_removed_changes + removed + usize::from(manifest_changed);
        if count > 0 || assets_topology_changed {
            self.rebuild_reverse_edges();
        }
        count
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
        self.extend_affected_files(seed_files, BTreeSet::new())
    }

    /// Keep dependencies from the previous snapshot (including deleted inputs)
    /// without treating every importer as a physical change in its directory.
    pub fn extend_affected_files(
        &self,
        seed_files: &[String],
        mut visited: BTreeSet<String>,
    ) -> BTreeSet<String> {
        for raw in seed_files {
            let tmp = raw.trim().replace('\\', "/");
            let norm = tmp.strip_prefix("./").unwrap_or(&tmp).to_string();
            if norm.is_empty() {
                continue;
            }
            // Only a changed path can add or remove a directory entry.
            let mut anc = norm.as_str();
            while let Some((parent, _)) = anc.rsplit_once('/') {
                if parent.is_empty() {
                    break;
                }
                let dir_key = format!("dir:{parent}");
                if let Some(embedders) = self.asset_embedders.get(&dir_key) {
                    visited.extend(embedders.iter().cloned());
                }
                anc = parent;
            }
            visited.insert(norm);
        }

        // Exact file references can occur at any depth, including after
        // imports. Follow them on the first scan just as on a cached scan.
        let mut queue: VecDeque<_> = visited.iter().cloned().collect();
        while let Some(cur) = queue.pop_front() {
            if let Some(embedders) = self.asset_embedders.get(&cur) {
                for emb in embedders {
                    if visited.insert(emb.clone()) {
                        queue.push_back(emb.clone());
                    }
                }
            }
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
        self.verifiers_for_cone(ws_root, &self.transitive_affected_files(changed_files))
    }

    pub fn verifiers_for_cone(
        &self,
        ws_root: &Path,
        cone: &BTreeSet<String>,
    ) -> Vec<AffectedVerifier> {
        if cone.is_empty() {
            return Vec::new();
        }
        let fs_idx = self.get_or_build_fs_index(ws_root);
        let mut verifiers = BTreeMap::<String, AffectedVerifier>::new();

        // Check if root Cargo.toml or Cargo.lock changed -> full workspace check/test fallback
        let global_rust_manifest_changed = cone
            .iter()
            .any(|f| f == "Cargo.toml" || f == "Cargo.lock" || f.ends_with("rust-toolchain.toml"));

        if !self.rust_packages.is_empty() {
            if global_rust_manifest_changed {
                let id = "rust.workspace:all".to_string();
                let all_inputs = fs_idx.sorted_files.clone();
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
                let mut pkg_cone_cache: HashMap<&str, Vec<String>> = HashMap::new();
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

                    let rust_ws_cfg_touched = cone.iter().any(|f| {
                        f == ".cargo/config.toml"
                            || f == ".cargo/config"
                            || f == "rust-toolchain.toml"
                    });
                    let lib_or_bin_touched = rust_ws_cfg_touched
                        || pkg_cone.iter().any(|f| {
                            let sub = f.strip_prefix(&pkg_prefix).unwrap_or(f);
                            sub.starts_with("src/")
                                || sub == "Cargo.toml"
                                || sub == "build.rs"
                                || sub.starts_with("templates/")
                                || sub.starts_with("migrations/")
                                || sub.ends_with(".proto")
                                || sub.ends_with(".sql")
                        });

                    if lib_or_bin_touched {
                        let id = format!("rust.lib:{}", pkg.name);
                        let full_pkg_inputs = pkg_cone_cache
                            .entry(pkg.rel_dir.as_str())
                            .or_insert_with(|| {
                                self.collect_package_cone_files_with_fs(
                                    ws_root,
                                    &pkg.rel_dir,
                                    &fs_idx,
                                )
                            })
                            .clone();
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
                    let tests_dir_rel = if pkg.rel_dir.is_empty() || pkg.rel_dir == "." {
                        "tests".to_string()
                    } else {
                        format!("{}/tests", pkg.rel_dir)
                    };
                    let tests_dir_files = fs_idx.files_under_prefix(&tests_dir_rel);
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
                            let mut inputs = pkg_cone_cache
                                .entry(pkg.rel_dir.as_str())
                                .or_insert_with(|| {
                                    self.collect_package_cone_files_with_fs(
                                        ws_root,
                                        &pkg.rel_dir,
                                        &fs_idx,
                                    )
                                })
                                .clone();
                            inputs.extend_from_slice(tests_dir_files);
                            inputs.push(test_rel.clone());
                            if let Some(tnode) = self.files.get(test_rel) {
                                inputs.extend(tnode.embedded_assets.iter().cloned());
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
            let full_zone_inputs = fs_idx.files_under_prefix(&zone.rel_root).to_vec();

            if zone.ecosystem == "python" {
                let has_py_or_data = zone_cone.iter().any(|f| {
                    let sub = f.strip_prefix(&z_prefix).unwrap_or(f);
                    f.ends_with(".py")
                        || f.ends_with(".pyi")
                        || is_watched_manifest_name(sub.rsplit('/').next().unwrap_or(sub))
                        || matches!(
                            f.rsplit_once('.').map(|(_, e)| e),
                            Some("json" | "yaml" | "yml" | "toml" | "sql" | "csv")
                        )
                });
                if !has_py_or_data {
                    continue;
                }
                let py_tests_ws_rel: Vec<String> = zone_cone
                    .iter()
                    .filter(|f| {
                        f.ends_with(".py") && is_test_rel_path(f) && ws_root.join(f).is_file()
                    })
                    .cloned()
                    .collect();
                let cwd_rel = if zone.rel_root.is_empty() {
                    ".".to_string()
                } else {
                    zone.rel_root.clone()
                };
                let use_uv = ws_root.join(&cwd_rel).join("uv.lock").is_file();
                let venv_pytest_unix = ws_root.join(&cwd_rel).join(".venv/bin/pytest");
                let venv_pytest_win = ws_root.join(&cwd_rel).join(".venv/Scripts/pytest.exe");
                let (program, mut args, uses_universal_py) = if use_uv {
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
                        Vec::new(),
                        true,
                    )
                };
                if !py_tests_ws_rel.is_empty() {
                    if uses_universal_py {
                        args.extend(["-c".into(), PY_UNIVERSAL_TEST_RUNNER.into()]);
                    } else {
                        args.push("--".into());
                    }
                    args.extend(
                        py_tests_ws_rel
                            .iter()
                            .map(|f| f.strip_prefix(&z_prefix).unwrap_or(f).to_string()),
                    );
                    let id = format!("python.pytest:{}:{}", cwd_rel, py_tests_ws_rel.join(","));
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
                    let all_zone_py_tests_ws_rel: Vec<String> = self
                        .files
                        .keys()
                        .filter(|f| {
                            (z_prefix.is_empty() || f.starts_with(&z_prefix))
                                && f.ends_with(".py")
                                && is_test_rel_path(f)
                                && ws_root.join(f).is_file()
                        })
                        .cloned()
                        .collect();
                    let id = if !all_zone_py_tests_ws_rel.is_empty() {
                        format!(
                            "python.pytest_all:{cwd_rel}:{}",
                            all_zone_py_tests_ws_rel.join(",")
                        )
                    } else {
                        format!("python.pytest_all:{cwd_rel}")
                    };
                    if uses_universal_py {
                        if !all_zone_py_tests_ws_rel.is_empty() {
                            args.extend(["-c".into(), PY_UNIVERSAL_TEST_RUNNER.into()]);
                            args.extend(
                                all_zone_py_tests_ws_rel
                                    .iter()
                                    .map(|f| f.strip_prefix(&z_prefix).unwrap_or(f).to_string()),
                            );
                        } else {
                            args.extend([
                                "-m".into(),
                                "unittest".into(),
                                "discover".into(),
                                "-s".into(),
                                ".".into(),
                                "-p".into(),
                                "test*.py".into(),
                            ]);
                        }
                    }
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
                let has_go_or_data = zone_cone.iter().any(|f| {
                    let sub = f.strip_prefix(&z_prefix).unwrap_or(f);
                    f.ends_with(".go")
                        || sub == "go.mod"
                        || sub == "go.sum"
                        || sub == "go.work"
                        || matches!(
                            f.rsplit_once('.').map(|(_, e)| e),
                            Some("json" | "yaml" | "yml" | "toml" | "sql" | "proto")
                        )
                });
                if !has_go_or_data {
                    continue;
                }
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
                let is_node_ts_zone = matches!(zone.ecosystem.as_str(), "node/ts" | "typescript");
                let node_manifest_changed = zone_cone.iter().any(|f| {
                    let sub = f.strip_prefix(&z_prefix).unwrap_or(f);
                    is_node_manifest_rel_path(sub)
                });
                let has_js_ts_in_cone = zone_cone.iter().any(|f| is_js_ts_rel_path(f));
                let has_node_fixture_in_cone = zone_cone.iter().any(|f| {
                    matches!(
                        f.rsplit_once('.').map(|(_, e)| e),
                        Some("json" | "wasm" | "graphql")
                    )
                });
                if is_node_ts_zone
                    && !node_manifest_changed
                    && !has_js_ts_in_cone
                    && !has_node_fixture_in_cone
                {
                    continue;
                }

                let plan = is_node_ts_zone.then(|| node_project_tests(&zone_dir));
                if let Some(plan) = &plan {
                    if let Some(verifier) = self.node_project_verifier(
                        ws_root,
                        &z_prefix,
                        &cwd_rel,
                        &zone_cone,
                        node_manifest_changed,
                        plan,
                    ) {
                        verifiers.insert(verifier.id.clone(), verifier);
                    }
                }
                let test_entry_allowed = plan.as_ref().is_none_or(|p| {
                    p.standalone_entry.as_ref().is_some_and(|entry| {
                        let rel = format!("{z_prefix}{entry}");
                        (node_manifest_changed
                            || has_node_fixture_in_cone
                            || zone_cone.contains(&rel))
                            && !node_separate_test_file(entry)
                            && self.files.get(&rel).is_some_and(|node| {
                                node.standalone_test == Some(StandaloneTestKind::Node)
                            })
                    })
                });
                let mut zone_cmds: Vec<(&str, &str)> = Vec::new();
                if let Some(c) = zone.check_cmd.as_deref() {
                    if test_entry_allowed || zone.test_cmd.as_deref() != Some(c) {
                        zone_cmds.push(("check", c));
                    }
                }
                if test_entry_allowed {
                    if let Some(t) = zone.test_cmd.as_deref() {
                        if zone.check_cmd.as_deref() != Some(t) {
                            zone_cmds.push(("test", t));
                        }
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

        // Zero-config standalone self-test scripts (e.g. `node tools/worker-test.mjs` or
        // `python3 tools/radar/test_radar.py` in repos without a configured test runner!)
        let has_node = executable_on_path("node");
        let py_bin = if cfg!(windows) { "python" } else { "python3" };
        let has_pytest = executable_on_path("pytest");
        let has_py = has_pytest || executable_on_path(py_bin);

        for (rel, fnode) in &self.files {
            let Some(st_kind) = fnode.standalone_test else {
                continue;
            };
            if !cone.contains(rel) || !fs_idx.contains_file(ws_root, rel) {
                continue;
            }
            match st_kind {
                StandaloneTestKind::Node => {
                    if !has_node
                        || node_separate_test_file(rel)
                        || self.is_covered_by_configured_node_test_zone(rel)
                    {
                        continue;
                    }
                    let id = format!("node.script:{rel}");
                    let cone_files = self.collect_multi_script_closure_files_with_fs(
                        ws_root,
                        std::slice::from_ref(rel),
                        Some(&fs_idx),
                    );
                    verifiers.insert(
                        id.clone(),
                        AffectedVerifier {
                            id,
                            kind: VerifierKind::StandaloneScript,
                            cwd_rel: ".".to_string(),
                            program: "node".to_string(),
                            args: vec!["--".into(), rel.clone()],
                            reason: format!(
                                "Standalone Node self-test `{rel}` depends on modified causal cone"
                            ),
                            cone_files,
                        },
                    );
                }
                StandaloneTestKind::Python { uses_pytest } => {
                    if !has_py || self.is_covered_by_python_zone(rel) {
                        continue;
                    }
                    let id = format!("python.script:{rel}");
                    let (program, args) = if has_pytest && uses_pytest {
                        (
                            "pytest".to_string(),
                            vec!["-q".into(), "--".into(), rel.clone()],
                        )
                    } else if executable_on_path(py_bin) {
                        (
                            py_bin.to_string(),
                            vec!["-c".into(), PY_UNIVERSAL_TEST_RUNNER.into(), rel.clone()],
                        )
                    } else {
                        (
                            "pytest".to_string(),
                            vec!["-q".into(), "--".into(), rel.clone()],
                        )
                    };
                    let cone_files = self.collect_multi_script_closure_files_with_fs(
                        ws_root,
                        std::slice::from_ref(rel),
                        Some(&fs_idx),
                    );
                    verifiers.insert(
                        id.clone(),
                        AffectedVerifier {
                            id,
                            kind: VerifierKind::StandaloneScript,
                            cwd_rel: ".".to_string(),
                            program,
                            args,
                            reason: format!(
                                "Standalone Python test `{rel}` depends on modified causal cone"
                            ),
                            cone_files,
                        },
                    );
                }
            }
        }

        verifiers.into_values().collect()
    }

    #[allow(clippy::too_many_arguments)]
    fn node_project_verifier(
        &self,
        ws_root: &Path,
        prefix: &str,
        cwd_rel: &str,
        cone: &[String],
        manifest_changed: bool,
        plan: &NodeProjectTests,
    ) -> Option<AffectedVerifier> {
        let fs_idx = self.get_or_build_fs_index(ws_root);
        let zone_dir = ws_root.join(cwd_rel);
        let cone: BTreeSet<&str> = cone.iter().map(String::as_str).collect();
        let mut runs = Vec::new();
        let mut files = Vec::new();
        let mut closure_seeds = Vec::new();
        for suite in &plan.suites {
            if suite.input_files.iter().any(|rel| {
                resolve_confined_workspace_file_with_fs(
                    ws_root,
                    &format!("{prefix}{rel}"),
                    Some(&fs_idx),
                )
                .is_none()
            }) {
                continue;
            }
            let full_suite = manifest_changed
                || suite.input_files.iter().any(|rel| {
                    let full_rel = format!("{prefix}{rel}");
                    cone.contains(full_rel.as_str())
                });
            let mut selected = self
                .files
                .iter()
                .filter_map(|(rel, node)| {
                    let sub = rel.strip_prefix(prefix)?;
                    if (full_suite || cone.contains(rel.as_str()))
                        && is_js_ts_rel_path(sub)
                        && !node.uses_e2e_browser_runner
                        && !is_static_asset_path(sub)
                        && !node_separate_test_file(sub)
                        && node_isolated_suite(plan, sub).is_none()
                        && suite.includes(sub)
                        && resolve_confined_workspace_file_with_fs(ws_root, rel, Some(&fs_idx))
                            .is_some()
                    {
                        Some((rel, sub))
                    } else {
                        None
                    }
                })
                .collect::<Vec<_>>();
            selected.sort_by_cached_key(|(_, sub)| {
                suite
                    .selectors
                    .iter()
                    .position(|pattern| pattern.is_match(sub))
                    .unwrap_or_default()
            });
            if selected.is_empty() {
                continue;
            }
            let program = if suite.program == "node" && executable_on_path("node") {
                "node".to_string()
            } else if suite.program == "tsx"
                && zone_dir.join("node_modules/.bin/tsx").is_file()
                && !cfg!(windows)
            {
                "./node_modules/.bin/tsx".to_string()
            } else {
                continue;
            };
            let mut args = suite.args.clone();
            if program == "node" {
                args.push(NODE_TEST_REPORTER.to_string());
            }
            for setup in &suite.input_files {
                closure_seeds.push(format!("{prefix}{setup}"));
            }
            for (rel, sub) in selected {
                closure_seeds.push(rel.clone());
                files.push(rel.clone());
                args.push(if sub.starts_with('-') {
                    format!("./{sub}")
                } else {
                    sub.to_string()
                });
            }
            runs.push((program, args));
        }
        let count = runs.len();
        let tags_use_tsx = runs.iter().any(|(program, args)| {
            program.ends_with("/tsx") || args.iter().any(|arg| arg == "tsx")
        });
        let (tag, program, args) = match count {
            0 => return None,
            1 => {
                let (program, args) = runs.pop()?;
                (
                    if tags_use_tsx { "tsx" } else { "node_test" },
                    program,
                    args,
                )
            }
            _ => (
                "groups",
                "node".to_string(),
                vec![
                    "-e".to_string(),
                    NODE_TEST_CHAIN.to_string(),
                    serde_json::to_string(&runs).ok()?,
                ],
            ),
        };
        let max_arg_bytes = if cfg!(windows) { 24_000 } else { 122_880 };
        if args.iter().map(|arg| arg.len() + 1).sum::<usize>() > max_arg_bytes {
            return None;
        }
        let cone_files =
            self.collect_multi_script_closure_files_with_fs(ws_root, &closure_seeds, Some(&fs_idx));
        Some(AffectedVerifier {
            id: format!("node.{tag}:{cwd_rel}:{}", files.join(",")),
            kind: VerifierKind::NodeTestFiles,
            cwd_rel: cwd_rel.to_string(),
            program,
            args,
            reason: format!(
                "{} affected test file(s) in {} configured Node test group(s)",
                files.len(),
                count
            ),
            cone_files,
        })
    }

    pub fn node_test_selection_gaps(
        &self,
        ws_root: &Path,
        changed_files: &[String],
    ) -> Vec<String> {
        self.node_gaps_for_cone(ws_root, &self.transitive_affected_files(changed_files))
    }

    pub fn node_gaps_for_cone(&self, ws_root: &Path, cone: &BTreeSet<String>) -> Vec<String> {
        let mut gaps = BTreeSet::new();
        for zone in &self.report.zones {
            if !matches!(zone.ecosystem.as_str(), "node/ts" | "typescript") {
                continue;
            }
            let cwd = if zone.rel_root.is_empty() {
                "."
            } else {
                zone.rel_root.as_str()
            };
            let prefix = if cwd == "." {
                String::new()
            } else {
                format!("{cwd}/")
            };
            let zone_cone: Vec<_> = cone
                .iter()
                .filter(|f| {
                    f.starts_with(&prefix) && (is_js_ts_rel_path(f) || is_node_manifest_rel_path(f))
                })
                .cloned()
                .collect();
            if zone_cone.is_empty() {
                continue;
            }
            let plan = node_project_tests(&ws_root.join(cwd));
            let manifest_changed = zone_cone.iter().any(|f| is_node_manifest_rel_path(f));
            let selected = self
                .node_project_verifier(ws_root, &prefix, cwd, &zone_cone, manifest_changed, &plan)
                .map(|verifier| {
                    verifier
                        .display_target_labels()
                        .into_iter()
                        .collect::<BTreeSet<String>>()
                })
                .unwrap_or_default();
            if plan.opaque_entry
                || plan.standalone_entry.as_ref().is_some_and(|entry| {
                    self.files
                        .get(&format!("{prefix}{entry}"))
                        .is_none_or(|node| {
                            node.standalone_test != Some(StandaloneTestKind::Node)
                                || node_separate_test_file(entry)
                        })
                })
            {
                let entry = zone.test_cmd.as_deref().unwrap_or("test");
                gaps.insert(format!("{cwd}: project entry `{entry}` requires its original setup and authorization for a full run"));
            }
            for rel in zone_cone {
                let sub = rel.strip_prefix(&prefix).unwrap_or(&rel);
                if let Some(name) = node_isolated_suite(&plan, sub) {
                    gaps.insert(format!("{rel}: requires the separate project entry `{name}` and its verified test environment"));
                } else if node_separate_test_file(sub) {
                    gaps.insert(format!(
                        "{rel}: requires a verified integration-test environment"
                    ));
                } else if plan.standalone_entry.is_none()
                    && !plan.opaque_entry
                    && !selected.contains(&rel)
                    && is_js_ts_rel_path(sub)
                    && is_named_test_file(sub)
                    && !is_static_asset_path(sub)
                    && self
                        .files
                        .get(&rel)
                        .is_some_and(|node| !node.uses_e2e_browser_runner)
                    && zone.test_cmd.is_some()
                {
                    gaps.insert(format!("{rel}: no equivalent file execution could be established from the project test entry"));
                }
            }
        }
        gaps.into_iter().collect()
    }

    pub fn all_workspace_verifiers(&self, ws_root: &Path) -> Vec<AffectedVerifier> {
        let mut seeds: Vec<String> = self.files.keys().cloned().collect();
        for z in &self.report.zones {
            if !z.manifest.is_empty() && !seeds.contains(&z.manifest) {
                seeds.push(z.manifest.clone());
            }
        }
        self.affected_verifiers(ws_root, &seeds)
    }

    /// Resolve a declarative `[[verifiers]]` contract `target` identifier (e.g. `rust.test:muninn-cli:entry_points`,
    /// `zone.node/ts.check:.`, or a workspace test file path `tests/auth.test.ts`) strictly against allowlisted
    /// auto-sensed verifiers (never executing arbitrary shell strings!).
    pub fn resolve_declared_verifier_target(
        &self,
        ws_root: &Path,
        target_id: &str,
        contract_reason: &str,
    ) -> Vec<AffectedVerifier> {
        let trimmed = target_id.trim().trim_start_matches("./");
        if trimmed.is_empty() {
            return Vec::new();
        }
        let fs_idx = self.get_or_build_fs_index(ws_root);
        let reason = format!("Contract verifier `{trimmed}` — {contract_reason}");
        // 1. Direct workspace test/manifest path
        if let Some((clean_rel, _)) =
            resolve_confined_workspace_file_with_fs(ws_root, trimmed, Some(&fs_idx))
        {
            let mut matched = self.affected_verifiers(ws_root, std::slice::from_ref(&clean_rel));
            for v in &mut matched {
                v.reason = reason.clone();
            }
            if !matched.is_empty() {
                return matched;
            }
        }
        // 1b. Direct prefix resolution for structured verifier IDs without building a full-repo cone!
        let mut narrow_cone = BTreeSet::new();
        if let Some(pkg_name) = trimmed.strip_prefix("rust.lib:") {
            if let Some(pkg) = self.rust_packages.iter().find(|p| p.name == pkg_name) {
                let mf = if pkg.rel_dir.is_empty() || pkg.rel_dir == "." {
                    pkg.lib_entry
                        .clone()
                        .unwrap_or_else(|| "src/lib.rs".to_string())
                } else {
                    format!("{}/Cargo.toml", pkg.rel_dir)
                };
                narrow_cone.insert(mf);
            }
        } else if let Some(rest) = trimmed.strip_prefix("rust.test:") {
            if let Some((pkg_name, test_name)) = rest.split_once(':') {
                if let Some(pkg) = self.rust_packages.iter().find(|p| p.name == pkg_name) {
                    if let Some(test_rel) = pkg.integration_tests.get(test_name) {
                        narrow_cone.insert(test_rel.clone());
                    }
                }
            }
        } else if trimmed.starts_with("zone.") {
            if let Some((_, cwd_rel)) = trimmed.rsplit_once(':') {
                let target_rel = if cwd_rel == "." { "" } else { cwd_rel };
                for z in &self.report.zones {
                    if z.rel_root == target_rel && !z.manifest.is_empty() {
                        narrow_cone.insert(z.manifest.clone());
                    }
                }
            }
        } else if let Some(rel) = trimmed
            .strip_prefix("node.script:")
            .or_else(|| trimmed.strip_prefix("python.script:"))
        {
            narrow_cone.insert(rel.to_string());
        }
        if !narrow_cone.is_empty() {
            let mut out = Vec::new();
            for mut v in self.verifiers_for_cone(ws_root, &narrow_cone) {
                if v.id == trimmed || v.display_target_labels().iter().any(|l| l == trimmed) {
                    v.reason = reason.clone();
                    out.push(v);
                }
            }
            if !out.is_empty() {
                return out;
            }
        }
        // 2. Allowlisted verifier ID match across discovered workspace verifiers
        let mut out = Vec::new();
        for mut v in self.all_workspace_verifiers(ws_root) {
            if v.id == trimmed || v.display_target_labels().iter().any(|l| l == trimmed) {
                v.reason = reason.clone();
                out.push(v);
            }
        }
        out
    }

    pub fn total_verifier_targets_count(&self, ws_root: &Path) -> usize {
        let mut count = 0usize;
        for pkg in &self.rust_packages {
            count += 1 + pkg.integration_tests.len();
        }
        for zone in &self.report.zones {
            if zone.ecosystem == "rust" {
                continue;
            }
            let z_prefix = if zone.rel_root.is_empty() || zone.rel_root == "." {
                String::new()
            } else {
                format!("{}/", zone.rel_root)
            };
            if zone.ecosystem == "python" {
                let py_unit_count = self
                    .files
                    .keys()
                    .filter(|f| {
                        (z_prefix.is_empty() || f.starts_with(&z_prefix))
                            && f.ends_with(".py")
                            && is_test_rel_path(f)
                    })
                    .count();
                count += py_unit_count.max(1);
            } else if zone.ecosystem == "go" {
                let mut go_test_dirs = BTreeSet::new();
                for f in self.files.keys() {
                    if (z_prefix.is_empty() || f.starts_with(&z_prefix)) && f.ends_with("_test.go")
                    {
                        let sub = f.strip_prefix(&z_prefix).unwrap_or(f);
                        let dir = sub.rsplit_once('/').map_or(".", |(d, _)| d);
                        go_test_dirs.insert(dir.to_string());
                    }
                }
                count += go_test_dirs.len().max(1);
            } else {
                let zone_dir = if zone.rel_root.is_empty() || zone.rel_root == "." {
                    ws_root.to_path_buf()
                } else {
                    ws_root.join(&zone.rel_root)
                };
                let is_node_ts = matches!(zone.ecosystem.as_str(), "node/ts" | "typescript");
                let node_plan = is_node_ts.then(|| node_project_tests(&zone_dir));
                if let Some(plan) = node_plan.as_ref().filter(|plan| !plan.suites.is_empty()) {
                    let unit_count = self
                        .files
                        .iter()
                        .filter(|(f, n)| {
                            (z_prefix.is_empty() || f.starts_with(&z_prefix))
                                && is_js_ts_rel_path(f)
                                && !n.uses_e2e_browser_runner
                                && !is_static_asset_path(f)
                                && !node_separate_test_file(f)
                                && f.strip_prefix(&z_prefix).is_some_and(|sub| {
                                    node_isolated_suite(plan, sub).is_none()
                                        && plan.suites.iter().any(|suite| suite.includes(sub))
                                })
                        })
                        .count();
                    count += unit_count.max(1);
                    if zone.check_cmd.is_some() && zone.check_cmd != zone.test_cmd {
                        count += 1;
                    }
                } else {
                    if zone.check_cmd.is_some() {
                        count += 1;
                    }
                    if zone.test_cmd.is_some() && zone.test_cmd != zone.check_cmd {
                        count += 1;
                    }
                }
            }
        }
        for (rel, fnode) in &self.files {
            match fnode.standalone_test {
                Some(StandaloneTestKind::Node)
                    if !node_separate_test_file(rel)
                        && !self.is_covered_by_configured_node_test_zone(rel) =>
                {
                    count += 1;
                }
                Some(StandaloneTestKind::Python { .. }) if !self.is_covered_by_python_zone(rel) => {
                    count += 1;
                }
                _ => {}
            }
        }
        count.max(1)
    }

    fn is_covered_by_configured_node_test_zone(&self, rel: &str) -> bool {
        self.report.zones.iter().any(|z| {
            matches!(z.ecosystem.as_str(), "node/ts" | "typescript")
                && z.test_cmd.is_some()
                && (z.rel_root.is_empty()
                    || z.rel_root == "."
                    || rel.starts_with(&format!("{}/", z.rel_root)))
        })
    }

    fn is_covered_by_python_zone(&self, rel: &str) -> bool {
        self.report.zones.iter().any(|z| {
            z.ecosystem == "python"
                && (z.rel_root.is_empty()
                    || z.rel_root == "."
                    || rel.starts_with(&format!("{}/", z.rel_root)))
        })
    }

    fn collect_multi_script_closure_files_with_fs(
        &self,
        ws_root: &Path,
        entries: &[String],
        fs_idx: Option<&WorkspaceFsIndex>,
    ) -> Vec<String> {
        let mut out = BTreeSet::new();
        let mut queue = VecDeque::new();
        for entry_rel in entries {
            if out.insert(entry_rel.clone()) {
                queue.push_back(entry_rel.clone());
            }
        }
        while let Some(cur) = queue.pop_front() {
            if let Some(node) = self.files.get(&cur) {
                for imp in &node.imports {
                    if out.insert(imp.target_file.clone()) {
                        queue.push_back(imp.target_file.clone());
                    }
                }
                for asset in &node.embedded_assets {
                    if out.insert(asset.clone()) && self.files.contains_key(asset) {
                        queue.push_back(asset.clone());
                    }
                }
            }
        }
        for mf in [
            "package.json",
            "tsconfig.json",
            "jsconfig.json",
            "pyproject.toml",
        ] {
            let exists = match fs_idx {
                Some(idx) => idx.contains_file(ws_root, mf),
                None => ws_root.join(mf).is_file(),
            };
            if exists {
                out.insert(mf.to_string());
            }
        }
        out.into_iter().collect()
    }

    fn collect_package_cone_files_with_fs(
        &self,
        ws_root: &Path,
        pkg_rel_dir: &str,
        fs_idx: &WorkspaceFsIndex,
    ) -> Vec<String> {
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

        let src_prefix = if prefix.is_empty() {
            "src".to_string()
        } else {
            format!("{prefix}src")
        };
        let mut file_queue = VecDeque::new();
        for rel in fs_idx.files_under_prefix(&src_prefix) {
            if self.files.contains_key(rel) && out.insert(rel.clone()) {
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
            let src_dir_rel = if pdir.is_empty() || pdir == "." {
                if fs_idx.contains_file(ws_root, "build.rs") {
                    out.insert("build.rs".to_string());
                }
                "src".to_string()
            } else {
                out.insert(format!("{pdir}/Cargo.toml"));
                let build_rel = format!("{pdir}/build.rs");
                if fs_idx.contains_file(ws_root, &build_rel) {
                    out.insert(build_rel);
                }
                format!("{pdir}/src")
            };
            for sf in fs_idx.files_under_prefix(&src_dir_rel) {
                out.insert(sf.clone());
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
        self.build_slice_with_context(ws_root, query_target, dirty_files, token_budget, |_| {
            (twins.to_vec(), antibodies.to_vec())
        })
    }

    /// Build a 5-layer Causal Slice in a single pass, resolving coupled twins and antibodies
    /// lazily once Layer 1 focal snippets have been selected.
    pub fn build_slice_with_context(
        &self,
        ws_root: &Path,
        query_target: Option<&str>,
        dirty_files: &[String],
        token_budget: usize,
        resolve_context: impl FnOnce(
            &[FocalSnippet],
        ) -> (Vec<ExternalTwinNote>, Vec<ExternalAntibodyNote>),
    ) -> CausalSliceReport {
        let budget = token_budget.clamp(120, 16384);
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

        let resolved_q = self.resolve_query_targets_rich(ws_root, query_target, dirty_files);

        let mut naive_files = BTreeSet::<String>::new();
        let mut focal = Vec::new();
        let mut also_in_file = Vec::new();
        let mut focal_chars = 0usize;
        let focal_cap = if resolved_q.direct_file.is_some() || resolved_q.explicit_window.is_some()
        {
            (char_budget * 58) / 100
        } else {
            (char_budget * 52) / 100
        };

        let mut needed_types = BTreeSet::<String>::new();
        let mut target_files = BTreeSet::<String>::new();
        let mut target_symbol_names = BTreeSet::<String>::new();
        let mut target_owner_types = BTreeSet::<String>::new();
        let mut shown_same_file_spans = BTreeSet::<(String, usize, usize)>::new();

        // Mode A: Explicit line-range window (`muninn slice path/file.ts:120-160` or `path#L120-L160`)
        if let Some((ref wfile, wstart, wend)) = resolved_q.explicit_window {
            naive_files.insert(wfile.clone());
            target_files.insert(wfile.clone());
            let raw_src = fs::read_to_string(ws_root.join(wfile)).unwrap_or_default();
            let total_lines = raw_src.lines().count().max(1);
            let s = wstart.clamp(1, total_lines);
            let e = wend.clamp(s, total_lines);
            let snippet = extract_numbered_lines(&raw_src, s, e, focal_cap.max(400));
            shown_same_file_spans.insert((wfile.clone(), s, e));
            let mut label_syms = Vec::new();
            if let Some(fnode) = self.files.get(wfile) {
                for (_, sym_idx) in &resolved_q.targets {
                    if let Some(sym) = fnode.symbols.get(*sym_idx) {
                        target_symbol_names.insert(sym.name.clone());
                        if let Some(ot) = &sym.owner_type {
                            target_owner_types.insert(ot.clone());
                        }
                        for tr in &sym.type_refs {
                            needed_types.insert(tr.clone());
                        }
                        if !label_syms.contains(&sym.name) {
                            label_syms.push(sym.name.clone());
                        }
                    }
                }
            }
            let sym_title = if label_syms.is_empty() {
                format!("L{s}-L{e}")
            } else {
                label_syms.join(", ")
            };
            focal.push(FocalSnippet {
                file: wfile.clone(),
                symbol: sym_title,
                kind: "lines".to_string(),
                start_line: s,
                end_line: e,
                ast_hash: short_ast_hash(&snippet),
                code: snippet,
            });
        } else if let Some(ref df) = resolved_q.direct_file {
            // Mode B: Direct file query (`muninn slice src/shared/lib/sign-in-return.ts`)
            naive_files.insert(df.clone());
            target_files.insert(df.clone());
            let raw_src = fs::read_to_string(ws_root.join(df)).unwrap_or_default();
            let total_lines = raw_src.lines().count().max(1);
            if let Some(fnode) = self.files.get(df) {
                for s in &fnode.symbols {
                    if !s.is_test {
                        if s.exported {
                            target_symbol_names.insert(s.name.clone());
                        }
                        for tr in &s.type_refs {
                            needed_types.insert(tr.clone());
                        }
                    }
                }
                if target_symbol_names.is_empty() {
                    for s in &fnode.symbols {
                        if !s.is_test {
                            target_symbol_names.insert(s.name.clone());
                        }
                    }
                }

                if raw_src.len() <= focal_cap && total_lines <= 150 {
                    // Complete module fits cleanly within focal budget -> emit 100% contiguous file (zero missing imports/helpers/consts!)
                    let full_code =
                        extract_numbered_lines(&raw_src, 1, total_lines, focal_cap + 640);
                    shown_same_file_spans.insert((df.clone(), 1, total_lines));
                    let exported_names: Vec<&str> = fnode
                        .symbols
                        .iter()
                        .filter(|s| s.exported && !s.is_test)
                        .map(|s| s.name.as_str())
                        .take(5)
                        .collect();
                    let label = if exported_names.is_empty() {
                        "<module>".to_string()
                    } else if exported_names.len() == 1 {
                        exported_names[0].to_string()
                    } else {
                        exported_names.join(", ")
                    };
                    focal.push(FocalSnippet {
                        file: df.clone(),
                        symbol: label,
                        kind: "module".to_string(),
                        start_line: 1,
                        end_line: total_lines,
                        ast_hash: short_ast_hash(&raw_src),
                        code: full_code,
                    });
                } else {
                    // Large file: deduplicate identical `(start_line, end_line)` spans (e.g. destructured exports),
                    // include top imports header, prioritize substantive functions/types/multi-line tables over 1-line scalar flags,
                    // sort selected blocks top-to-bottom, and list remaining symbols in `also_in_file`!
                    if let Some((imp_end, imp_hdr)) = extract_top_import_block(&raw_src, 14, 440) {
                        focal_chars += imp_hdr.len();
                        shown_same_file_spans.insert((df.clone(), 1, imp_end));
                        focal.push(FocalSnippet {
                            file: df.clone(),
                            symbol: "<imports>".to_string(),
                            kind: "imports".to_string(),
                            start_line: 1,
                            end_line: imp_end,
                            ast_hash: short_ast_hash(&imp_hdr),
                            code: imp_hdr,
                        });
                    }

                    let grouped = group_file_symbols_for_slice(&fnode.symbols);
                    let mut chosen = Vec::new();
                    let mut skipped = Vec::new();
                    for grp in grouped {
                        let est_len =
                            estimate_line_range_chars(&raw_src, grp.start_line, grp.end_line);
                        if chosen.is_empty() || focal_chars + est_len <= focal_cap {
                            let rem = focal_cap.saturating_sub(focal_chars).max(480);
                            let snippet =
                                extract_numbered_lines(&raw_src, grp.start_line, grp.end_line, rem);
                            focal_chars += snippet.len();
                            shown_same_file_spans.insert((
                                df.clone(),
                                grp.start_line,
                                grp.end_line,
                            ));
                            chosen.push(FocalSnippet {
                                file: df.clone(),
                                symbol: grp.names.join(", "),
                                kind: grp.kind.as_str().to_string(),
                                start_line: grp.start_line,
                                end_line: grp.end_line,
                                ast_hash: grp.ast_hash,
                                code: snippet,
                            });
                        } else {
                            skipped.push(format!(
                                "{} {} [L{}-L{}]",
                                grp.kind.as_str(),
                                grp.names.join(", "),
                                grp.start_line,
                                grp.end_line
                            ));
                        }
                    }
                    chosen.sort_by_key(|f| f.start_line);
                    focal.extend(chosen);
                    also_in_file = skipped;
                }
            }
        } else {
            // Mode C: Symbol / dirty-tree query (`muninn slice signInReturnCookie`, `muninn slice DEFAULT_RETRY_BUDGET`)
            let mut seen_spans = BTreeSet::<(String, usize, usize)>::new();
            for (rel, sym_idx) in &resolved_q.targets {
                naive_files.insert(rel.clone());
                target_files.insert(rel.clone());
                let Some(fnode) = self.files.get(rel) else {
                    continue;
                };
                let Some(sym) = fnode.symbols.get(*sym_idx) else {
                    continue;
                };
                target_symbol_names.insert(sym.name.clone());
                if let Some(ot) = &sym.owner_type {
                    target_owner_types.insert(ot.clone());
                }
                for tr in &sym.type_refs {
                    needed_types.insert(tr.clone());
                }
                if !seen_spans.insert((rel.clone(), sym.start_line, sym.end_line)) {
                    continue;
                }
                if focal_chars >= focal_cap && !focal.is_empty() {
                    continue;
                }
                let raw_src = fs::read_to_string(ws_root.join(rel)).unwrap_or_default();
                let remaining = focal_cap.saturating_sub(focal_chars).max(360);
                let snippet =
                    extract_numbered_lines(&raw_src, sym.start_line, sym.end_line, remaining);
                focal_chars += snippet.len();
                shown_same_file_spans.insert((rel.clone(), sym.start_line, sym.end_line));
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

            // Enrich single-file symbol queries with directly coupled same-file helper constants/functions
            // so `muninn slice signInReturnCookie` or `muninn slice DEFAULT_RETRY_BUDGET` includes local siblings in 1 turn!
            if target_files.len() == 1 && !focal.is_empty() {
                let primary_rel = focal[0].file.clone();
                if let Some(fnode) = self.files.get(&primary_rel) {
                    let raw_src =
                        fs::read_to_string(ws_root.join(&primary_rel)).unwrap_or_default();
                    let primary_blob: String = focal
                        .iter()
                        .map(|f| f.code.as_str())
                        .collect::<Vec<_>>()
                        .join("\n");
                    let grouped = group_file_symbols_for_slice(&fnode.symbols);
                    for grp in grouped {
                        if seen_spans.contains(&(primary_rel.clone(), grp.start_line, grp.end_line))
                            || shown_same_file_spans
                                .iter()
                                .any(|(_, s, e)| grp.start_line >= *s && grp.end_line <= *e)
                        {
                            continue;
                        }
                        if grp.kind.is_type_like()
                            && grp.names.iter().any(|n| needed_types.contains(n))
                        {
                            // Let Layer 3 (`[3/5 Boundary Types]`) render referenced types cleanly
                            continue;
                        }
                        let grp_txt = slice_raw_lines(&raw_src, grp.start_line, grp.end_line);
                        let is_coupled_sibling = grp
                            .names
                            .iter()
                            .any(|n| contains_word_ident(&primary_blob, n))
                            || target_symbol_names
                                .iter()
                                .any(|tn| contains_word_ident(&grp_txt, tn));
                        let est_len =
                            estimate_line_range_chars(&raw_src, grp.start_line, grp.end_line);
                        if is_coupled_sibling && focal_chars + est_len <= focal_cap {
                            seen_spans.insert((primary_rel.clone(), grp.start_line, grp.end_line));
                            shown_same_file_spans.insert((
                                primary_rel.clone(),
                                grp.start_line,
                                grp.end_line,
                            ));
                            let snippet = extract_numbered_lines(
                                &raw_src,
                                grp.start_line,
                                grp.end_line,
                                focal_cap.saturating_sub(focal_chars).max(280),
                            );
                            focal_chars += snippet.len();
                            for tr in fnode
                                .symbols
                                .iter()
                                .filter(|s| s.start_line == grp.start_line)
                                .flat_map(|s| s.type_refs.iter())
                            {
                                needed_types.insert(tr.clone());
                            }
                            focal.push(FocalSnippet {
                                file: primary_rel.clone(),
                                symbol: grp.names.join(", "),
                                kind: grp.kind.as_str().to_string(),
                                start_line: grp.start_line,
                                end_line: grp.end_line,
                                ast_hash: grp.ast_hash,
                                code: snippet,
                            });
                        } else {
                            also_in_file.push(format!(
                                "{} {} [L{}-L{}]",
                                grp.kind.as_str(),
                                grp.names.join(", "),
                                grp.start_line,
                                grp.end_line
                            ));
                        }
                    }
                }
            }
        }

        // Fallback when target matched a confined regular workspace file with no parsed AST symbols (e.g. `.toml`, `.sql`, `.json`)
        if focal.is_empty() && !resolved_q.rejected_missing_path {
            if let Some(q) = query_target {
                let raw_part = q.split([':', '#']).next().unwrap_or(q);
                if let Some((clean_file, candidate)) =
                    resolve_confined_workspace_file(ws_root, raw_part)
                {
                    naive_files.insert(clean_file.clone());
                    target_files.insert(clean_file.clone());
                    let raw = fs::read_to_string(&candidate).unwrap_or_default();
                    let total_lines = raw.lines().count().max(1);
                    let snippet = extract_numbered_lines(&raw, 1, total_lines.min(90), focal_cap);
                    focal.push(FocalSnippet {
                        file: clean_file,
                        symbol: "<file>".to_string(),
                        kind: "file".to_string(),
                        start_line: 1,
                        end_line: total_lines.min(90),
                        ast_hash: short_ast_hash(&raw),
                        code: snippet,
                    });
                }
            }
        }

        // Layer 3: Boundary Types (~18% budget, up to 900 chars per struct/interface/type!)
        let type_cap = ((char_budget * 18) / 100).max(520);
        let mut type_chars = 0usize;
        let mut boundary_types = Vec::new();
        let mut seen_types = BTreeSet::new();

        for tname in &needed_types {
            if !seen_types.insert(tname.clone()) {
                continue;
            }
            if type_chars >= type_cap {
                break;
            }
            if let Some((tfile, sym)) = self.lookup_boundary_type(&target_files, tname) {
                // Skip if this exact type span was already rendered inside `[2/5 Focal Implementation]`
                if shown_same_file_spans
                    .iter()
                    .any(|(f, s, e)| f == &tfile && sym.start_line >= *s && sym.end_line <= *e)
                {
                    continue;
                }
                naive_files.insert(tfile.clone());
                let raw = fs::read_to_string(ws_root.join(&tfile)).unwrap_or_default();
                let def = extract_numbered_lines(
                    &raw,
                    sym.start_line,
                    sym.end_line.min(sym.start_line + 28),
                    900,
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

        // Layer 4: Proven Call Sites (~26% base budget + rollover from unused focal/type budget!)
        let used_focal_chars: usize = focal.iter().map(|f| f.code.len()).sum();
        let unspent_rollover =
            (focal_cap.saturating_sub(used_focal_chars) + type_cap.saturating_sub(type_chars)) / 2;
        let caller_cap = (((char_budget * 26) / 100) + unspent_rollover)
            .clamp(720, ((char_budget * 58) / 100).max(900));
        let importer_bindings = self.collect_importers_with_reexports(
            &target_files,
            &target_symbol_names,
            &target_owner_types,
            resolved_q.direct_file.as_deref(),
        );

        let mut prod_candidates: Vec<CallerSiteSnippet> = Vec::new();
        let mut test_candidates: Vec<CallerSiteSnippet> = Vec::new();
        let mut barrel_reexports: Vec<CallerSiteSnippet> = Vec::new();

        for (caller_rel, bound_names) in &importer_bindings {
            let Some(cnode) = self.files.get(caller_rel) else {
                continue;
            };
            let mut cached_raw: Option<String> = None;
            let mut recorded_lines = BTreeSet::<usize>::new();

            for cs in &cnode.call_sites {
                let q_head_opt = cs
                    .qualifier
                    .as_deref()
                    .map(|q| q.split(['.', ':']).next().unwrap_or(q).trim());
                let matched_via_owner_or_ns = q_head_opt.is_some_and(|qh| {
                    bound_names.contains(&format!("owner:{qh}"))
                        && (target_symbol_names.is_empty()
                            || target_symbol_names.contains(&cs.callee))
                });
                let matched_direct = bound_names.contains(&cs.callee)
                    || (bound_names.contains("*")
                        && (target_symbol_names.is_empty()
                            || target_symbol_names.contains(&cs.callee)));
                if !matched_direct && !matched_via_owner_or_ns {
                    continue;
                }
                // Skip self-span lines already inside primary focal blocks
                if shown_same_file_spans
                    .iter()
                    .any(|(f, s, e)| f == caller_rel && cs.line >= *s && cs.line <= *e)
                {
                    continue;
                }
                // Strict qualifier / owner-type verification: prevent `VerifyProofCache::load` matching `SharedContractManifest::load`!
                if let Some(q_head) = q_head_opt {
                    if !target_owner_types.is_empty()
                        && q_head
                            .chars()
                            .next()
                            .is_some_and(|c| c.is_ascii_uppercase())
                        && !target_owner_types.contains(q_head)
                        && !bound_names.contains(&format!("owner:{q_head}"))
                        && !bound_names.contains(q_head)
                    {
                        continue;
                    }
                    if !target_files.contains(caller_rel)
                        && cnode.imports.iter().any(|imp| {
                            imp.local_name == q_head
                                && !importer_bindings.contains_key(&imp.target_file)
                                && !target_files.contains(&imp.target_file)
                        })
                    {
                        continue;
                    }
                }

                let raw = cached_raw.get_or_insert_with(|| {
                    fs::read_to_string(ws_root.join(caller_rel)).unwrap_or_default()
                });
                recorded_lines.insert(cs.line);
                let excerpt = extract_call_site_excerpt(raw, cs.line, 360);
                let caller_is_test = cnode.is_test_file
                    || cs
                        .caller_symbol
                        .as_deref()
                        .is_some_and(|sn| cnode.symbols.iter().any(|s| s.name == sn && s.is_test));
                let snip = CallerSiteSnippet {
                    file: caller_rel.clone(),
                    line: cs.line,
                    caller_symbol: cs.caller_symbol.clone(),
                    callee: cs.callee.clone(),
                    excerpt,
                };
                if caller_is_test {
                    test_candidates.push(snip);
                } else {
                    prod_candidates.push(snip);
                }
            }

            // Also capture pass-by-value / iterable / JSX / API-fetch usages & barrel re-exports not in `cnode.call_sites`!
            if !target_files.contains(caller_rel) {
                let raw = cached_raw.get_or_insert_with(|| {
                    fs::read_to_string(ws_root.join(caller_rel)).unwrap_or_default()
                });
                let search_names: Vec<&str> = if bound_names.contains("fetch") {
                    vec!["/api/"]
                } else if bound_names.contains("*") {
                    target_symbol_names.iter().map(String::as_str).collect()
                } else {
                    bound_names
                        .iter()
                        .filter(|s| s.as_str() != "*" && !s.starts_with("owner:"))
                        .map(String::as_str)
                        .collect()
                };

                let mut found_value_use = false;
                for needle in search_names {
                    for use_line in find_symbol_value_usage_lines(raw, needle, 2) {
                        if recorded_lines.insert(use_line) {
                            found_value_use = true;
                            let excerpt = extract_call_site_excerpt(raw, use_line, 360);
                            let snip = CallerSiteSnippet {
                                file: caller_rel.clone(),
                                line: use_line,
                                caller_symbol: enclosing_symbol_at_line(&cnode.symbols, use_line),
                                callee: needle.to_string(),
                                excerpt,
                            };
                            if cnode.is_test_file {
                                test_candidates.push(snip);
                            } else {
                                prod_candidates.push(snip);
                            }
                        }
                    }
                }

                // Genuine barrel re-export (`export * from './env'` or `export { foo } from './bar'` or `pub use ...`)
                if !found_value_use && recorded_lines.is_empty() {
                    if let Some(reexp_line) = find_reexport_line(raw) {
                        let excerpt = extract_call_site_excerpt(raw, reexp_line, 260);
                        barrel_reexports.push(CallerSiteSnippet {
                            file: caller_rel.clone(),
                            line: reexp_line,
                            caller_symbol: Some("<re-export>".to_string()),
                            callee: "re-export".to_string(),
                            excerpt,
                        });
                    }
                }
            }
        }

        let prod_call_sites = prod_candidates.len() + barrel_reexports.len();
        let test_call_sites = test_candidates.len();
        let total_call_sites = prod_call_sites + test_call_sites;

        let prod_file_set: BTreeSet<String> = prod_candidates
            .iter()
            .chain(barrel_reexports.iter())
            .map(|c| c.file.clone())
            .collect();
        let test_file_set: BTreeSet<String> =
            test_candidates.iter().map(|c| c.file.clone()).collect();
        let mut all_caller_file_set = prod_file_set.clone();
        all_caller_file_set.extend(test_file_set.iter().cloned());
        let prod_caller_files = prod_file_set.len();
        let test_caller_files = test_file_set.len();
        let total_caller_files = all_caller_file_set.len();

        // Build per-symbol `(X prod, Y test)` breakdown when multiple target symbols are sliced (e.g. file-level slice)
        let mut per_sym_counts: BTreeMap<String, (usize, usize)> = BTreeMap::new();
        for cs in &prod_candidates {
            per_sym_counts.entry(cs.callee.clone()).or_default().0 += 1;
        }
        for cs in &test_candidates {
            per_sym_counts.entry(cs.callee.clone()).or_default().1 += 1;
        }
        let symbol_caller_counts: Vec<String> = if per_sym_counts.len() > 1 {
            let mut entries: Vec<(String, usize, usize)> = per_sym_counts
                .into_iter()
                .map(|(k, (p, t))| (k, p, t))
                .collect();
            entries.sort_by(|a, b| {
                b.1.cmp(&a.1)
                    .then_with(|| b.2.cmp(&a.2))
                    .then_with(|| a.0.cmp(&b.0))
            });
            entries
                .into_iter()
                .map(|(k, p, t)| format!("{k} ({p} prod, {t} test)"))
                .collect()
        } else {
            Vec::new()
        };

        // Identify function/method names in `target_files` so Pass 0 prioritizes function callers ahead of scalar constant reads!
        let fn_like_targets: BTreeSet<String> = target_files
            .iter()
            .filter_map(|tf| self.files.get(tf))
            .flat_map(|n| n.symbols.iter())
            .filter(|s| {
                matches!(
                    s.kind,
                    CausalSymbolKind::Function | CausalSymbolKind::Method
                )
            })
            .map(|s| s.name.clone())
            .collect();

        related::rank_tests(ws_root, &mut test_candidates, &target_symbol_names);
        let (twins, antibodies) = resolve_context(&focal);
        let related = if let Some(first) = focal.first().filter(|_| target_files.len() == 1) {
            related::find(self, ws_root, first, &prod_file_set, &twins, budget)
        } else {
            Vec::new()
        };
        for loc in &related {
            naive_files.insert(loc.file.clone());
        }
        let call_sites = select_ranked_call_sites(
            prod_candidates,
            barrel_reexports,
            test_candidates,
            &fn_like_targets,
            caller_cap,
            10,
        );
        for cs in &call_sites {
            naive_files.insert(cs.file.clone());
        }
        let shown_files: BTreeSet<&str> = call_sites.iter().map(|c| c.file.as_str()).collect();
        let unshown_prod_caller_files: Vec<String> = prod_file_set
            .into_iter()
            .filter(|f| !shown_files.contains(f.as_str()))
            .collect();

        // Layer 5: Concise Actionable Verifiers (<80 tokens; never a 240-file 3,500-token wall!)
        let seed_vec: Vec<String> = target_files.iter().cloned().collect();
        let affected = self.affected_verifiers(ws_root, &seed_vec);
        let mut verifiers = Vec::new();

        if let Some(primary_seed) = target_files.iter().next() {
            let total_aff_units: usize = affected.iter().map(|v| v.target_unit_count()).sum();
            let cmd = if target_files.len() == 1 {
                format!("muninn verify {primary_seed}")
            } else {
                "muninn verify".to_string()
            };
            if total_aff_units > 0 {
                verifiers.push(VerifierHint {
                    id: format!("muninn.verify:{total_aff_units}_targets"),
                    file: Some(primary_seed.clone()),
                    symbol: None,
                    line: None,
                    command: cmd,
                });
            }
        }

        // Surface up to 2 direct test functions/files (prioritizing direct test importers of `target_files`!)
        let mut direct_test_rels: Vec<String> = target_files
            .iter()
            .chain(importer_bindings.keys())
            .filter(|rel| {
                self.files
                    .get(*rel)
                    .is_some_and(|n| n.is_test_file || n.symbols.iter().any(|s| s.is_test))
            })
            .cloned()
            .collect();
        direct_test_rels.dedup();

        for rel in &direct_test_rels {
            if verifiers.len() >= 4 {
                break;
            }
            let Some(fnode) = self.files.get(rel) else {
                continue;
            };
            if fnode.is_test_file && is_js_ts_rel_path(rel) {
                naive_files.insert(rel.clone());
                let cmd = format!("muninn verify {rel}");
                if !verifiers.iter().any(|v: &VerifierHint| v.command == cmd) {
                    verifiers.push(VerifierHint {
                        id: format!("test:{rel}"),
                        file: Some(rel.clone()),
                        symbol: None,
                        line: Some(1),
                        command: cmd,
                    });
                }
                continue;
            }
            let mut test_symbols = fnode
                .symbols
                .iter()
                .filter(|s| s.is_test)
                .collect::<Vec<_>>();
            test_symbols
                .sort_by_key(|sym| !sym.callees.iter().any(|c| target_symbol_names.contains(c)));
            for sym in test_symbols {
                if !sym.is_test {
                    continue;
                }
                let calls_target = target_symbol_names.is_empty()
                    || sym.callees.iter().any(|c| target_symbol_names.contains(c))
                    || (fnode.is_test_file
                        && !call_sites.iter().any(|site| {
                            site.file == *rel && target_symbol_names.contains(&site.callee)
                        }));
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

        for av in &affected {
            if verifiers.len() >= 5 {
                break;
            }
            if let Some(cmd) = format_concise_verifier_hint(av, &direct_test_rels) {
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
        }

        // Calculate transparent, auditable naive full-file read cost ONLY across `naive_files` actually represented in this slice!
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
            also_in_file,
            boundary_types,
            call_sites,
            total_call_sites,
            prod_call_sites,
            test_call_sites,
            total_caller_files,
            prod_caller_files,
            test_caller_files,
            symbol_caller_counts,
            unshown_prod_caller_files,
            related,
            coupled_twins: twins.into_iter().take(5).collect(),
            verifiers,
            antibodies: antibodies.into_iter().take(5).collect(),
        };
        if !report.related.is_empty() && format_causal_slice_human(&report).len() > char_budget {
            report.also_in_file.clear();
            report.verifiers.truncate(2);
            if format_causal_slice_human(&report).len() > char_budget {
                for loc in &mut report.related {
                    loc.excerpt.clear();
                }
            }
        }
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

    fn resolve_query_targets_rich(
        &self,
        ws_root: &Path,
        query: Option<&str>,
        dirty_files: &[String],
    ) -> ResolvedSliceQuery {
        let Some(raw_q) = query.map(str::trim).filter(|s| !s.is_empty()) else {
            // Dirty working tree: inspect `git diff -U0 HEAD` hunks to select the ACTUAL modified symbols!
            let diff_ranges = read_git_diff_modified_ranges(ws_root, dirty_files);
            let mut hits = Vec::new();
            for df in dirty_files.iter().take(5) {
                let norm = df.replace('\\', "/");
                let clean = norm.strip_prefix("./").unwrap_or(&norm);
                let Some(fnode) = self.files.get(clean) else {
                    continue;
                };
                if let Some(ranges) = diff_ranges.get(clean) {
                    for &(rs, re) in ranges {
                        for idx in find_innermost_overlapping_symbols(&fnode.symbols, rs, re) {
                            let pair = (clean.to_string(), idx);
                            if !hits.contains(&pair) {
                                hits.push(pair);
                                if hits.len() >= 5 {
                                    return ResolvedSliceQuery {
                                        targets: hits,
                                        direct_file: None,
                                        explicit_window: None,
                                        rejected_missing_path: false,
                                    };
                                }
                            }
                        }
                    }
                }
                if !hits.iter().any(|(f, _)| f == clean) {
                    for (idx, sym) in fnode.symbols.iter().enumerate() {
                        if !sym.is_test
                            && (sym.kind != CausalSymbolKind::Const
                                || sym.end_line > sym.start_line)
                        {
                            hits.push((clean.to_string(), idx));
                            if hits.len() >= 4 {
                                break;
                            }
                        }
                    }
                    if !hits.iter().any(|(f, _)| f == clean) {
                        for (idx, sym) in fnode.symbols.iter().enumerate() {
                            if !sym.is_test {
                                hits.push((clean.to_string(), idx));
                                break;
                            }
                        }
                    }
                }
            }
            return ResolvedSliceQuery {
                targets: hits,
                direct_file: None,
                explicit_window: None,
                rejected_missing_path: false,
            };
        };

        let norm_q = raw_q.replace('\\', "/");

        // 1. Check `path::symbol` or `path::Owner::method` or `Owner::method`
        if let Some((left_part, right_part)) = norm_q.split_once("::") {
            if let Some(rel) = self.match_file_suffix(left_part) {
                if let Some(fnode) = self.files.get(&rel) {
                    let (owner_opt, sym_name) = right_part
                        .split_once("::")
                        .or_else(|| right_part.split_once('.'))
                        .map_or((None, right_part), |(o, m)| (Some(o), m));
                    if let Some((idx, _)) = fnode
                        .symbols
                        .iter()
                        .enumerate()
                        .find(|(_, s)| {
                            s.name == sym_name
                                && owner_opt.is_none_or(|o| s.owner_type.as_deref() == Some(o))
                        })
                        .or_else(|| {
                            fnode
                                .symbols
                                .iter()
                                .enumerate()
                                .find(|(_, s)| s.name == sym_name)
                        })
                    {
                        return ResolvedSliceQuery {
                            targets: vec![(rel, idx)],
                            direct_file: None,
                            explicit_window: None,
                            rejected_missing_path: false,
                        };
                    }
                }
                return ResolvedSliceQuery {
                    targets: Vec::new(),
                    direct_file: None,
                    explicit_window: None,
                    rejected_missing_path: true,
                };
            } else if looks_like_file_path_query(left_part) {
                return ResolvedSliceQuery {
                    targets: Vec::new(),
                    direct_file: None,
                    explicit_window: None,
                    rejected_missing_path: true,
                };
            }
        }

        // 2. Check `path:start-end`, `path:line:col`, `path:line`, `path#Lstart-Lend`, `path#Lline`
        if let Some((path_part, start_ln, end_ln_opt)) = parse_file_line_spec(&norm_q) {
            if let Some(rel) = self.match_file_suffix(path_part) {
                if let Some(fnode) = self.files.get(&rel) {
                    if let Some(end_ln) = end_ln_opt {
                        let idxs =
                            find_innermost_overlapping_symbols(&fnode.symbols, start_ln, end_ln);
                        let targets = idxs.into_iter().map(|i| (rel.clone(), i)).collect();
                        return ResolvedSliceQuery {
                            targets,
                            direct_file: None,
                            explicit_window: Some((rel, start_ln, end_ln)),
                            rejected_missing_path: false,
                        };
                    } else if let Some(idx) =
                        find_innermost_symbol_at_line(&fnode.symbols, start_ln)
                    {
                        return ResolvedSliceQuery {
                            targets: vec![(rel, idx)],
                            direct_file: None,
                            explicit_window: None,
                            rejected_missing_path: false,
                        };
                    } else {
                        return ResolvedSliceQuery {
                            targets: Vec::new(),
                            direct_file: None,
                            explicit_window: Some((
                                rel,
                                start_ln.saturating_sub(6).max(1),
                                start_ln + 14,
                            )),
                            rejected_missing_path: false,
                        };
                    }
                }
            } else if let Some((clean_file, _)) =
                resolve_confined_workspace_file(ws_root, path_part)
            {
                let end_ln = end_ln_opt.unwrap_or(start_ln + 20);
                return ResolvedSliceQuery {
                    targets: Vec::new(),
                    direct_file: None,
                    explicit_window: Some((
                        clean_file,
                        start_ln
                            .saturating_sub(if end_ln_opt.is_some() { 0 } else { 4 })
                            .max(1),
                        end_ln,
                    )),
                    rejected_missing_path: false,
                };
            } else if looks_like_file_path_query(path_part) {
                return ResolvedSliceQuery {
                    targets: Vec::new(),
                    direct_file: None,
                    explicit_window: None,
                    rejected_missing_path: true,
                };
            }
        }

        // 3. Direct file query (`muninn slice src/shared/lib/sign-in-return.ts`)
        if let Some(rel) = self.match_file_suffix(&norm_q) {
            let targets: Vec<(String, usize)> = self
                .files
                .get(&rel)
                .map(|fnode| {
                    fnode
                        .symbols
                        .iter()
                        .enumerate()
                        .filter(|(_, s)| !s.is_test)
                        .map(|(i, _)| (rel.clone(), i))
                        .collect()
                })
                .unwrap_or_default();
            return ResolvedSliceQuery {
                targets,
                direct_file: Some(rel),
                explicit_window: None,
                rejected_missing_path: false,
            };
        }

        // 4. Hallucination guard: if query clearly looks like a file path (`src/missing.ts`, `../secret.txt`),
        // NEVER fall through to random workspace keyword matching!
        if looks_like_file_path_query(&norm_q) {
            let exists_non_ast = resolve_confined_workspace_file(ws_root, &norm_q).is_some();
            return ResolvedSliceQuery {
                targets: Vec::new(),
                direct_file: None,
                explicit_window: None,
                rejected_missing_path: !exists_non_ast,
            };
        }

        // 5. Symbol / `Owner::method` / `Owner.method` / keyword scoring across workspace
        let owner_method_pair = norm_q
            .split_once("::")
            .or_else(|| norm_q.split_once('.'))
            .filter(|(o, m)| !o.is_empty() && !m.is_empty() && !o.contains('/'));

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
                if let Some((oq, mq)) = owner_method_pair {
                    if sym.name == mq && sym.owner_type.as_deref() == Some(oq) {
                        score += 1800;
                    } else if sym.name.eq_ignore_ascii_case(mq)
                        && sym
                            .owner_type
                            .as_deref()
                            .is_some_and(|ot| ot.eq_ignore_ascii_case(oq))
                    {
                        score += 1500;
                    }
                }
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

        let targets = if scored.first().is_some_and(|s| s.0 >= 850) {
            let top_score = scored[0].0;
            scored
                .into_iter()
                .filter(|(sc, _, _)| *sc >= top_score - 50)
                .take(2)
                .map(|(_, r, i)| (r, i))
                .collect()
        } else {
            scored.into_iter().take(3).map(|(_, r, i)| (r, i)).collect()
        };
        ResolvedSliceQuery {
            targets,
            direct_file: None,
            explicit_window: None,
            rejected_missing_path: false,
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

    fn lookup_boundary_type(
        &self,
        target_files: &BTreeSet<String>,
        tname: &str,
    ) -> Option<(String, &CausalSymbol)> {
        // 1. Same-file non-exported or exported helper types (`interface Props`, `type Tier`)
        for tf in target_files {
            if let Some(fnode) = self.files.get(tf) {
                if let Some(sym) = fnode
                    .symbols
                    .iter()
                    .find(|s| s.name == tname && s.kind.is_type_like())
                {
                    return Some((tf.clone(), sym));
                }
            }
        }
        // 2. Imported types (including aliased `import type { Foo as MyFoo }`, barrel re-exports, and Go `"dir:pkg"`)
        for tf in target_files {
            let Some(fnode) = self.files.get(tf) else {
                continue;
            };
            for imp in &fnode.imports {
                let lookup_name = if imp.local_name == tname {
                    if imp.exported_name == "*" || imp.exported_name == "default" {
                        tname
                    } else {
                        imp.exported_name.as_str()
                    }
                } else if imp.exported_name == tname || imp.exported_name == "*" {
                    tname
                } else {
                    continue;
                };
                if let Some(hit) =
                    self.find_type_in_target_or_barrel(&imp.target_file, lookup_name, 0)
                {
                    return Some(hit);
                }
            }
        }
        // 3. Workspace-wide exported type fallback
        self.files.iter().find_map(|(rel, fn_node)| {
            fn_node
                .symbols
                .iter()
                .find(|s| s.name == tname && s.kind.is_type_like() && s.exported)
                .map(|s| (rel.clone(), s))
        })
    }

    fn find_type_in_target_or_barrel<'a>(
        &'a self,
        target_file: &str,
        lookup_name: &str,
        depth: usize,
    ) -> Option<(String, &'a CausalSymbol)> {
        if depth > 2 {
            return None;
        }
        if let Some(go_dir) = target_file.strip_prefix("dir:") {
            let prefix = if go_dir.is_empty() {
                String::new()
            } else {
                format!("{go_dir}/")
            };
            for (rel, fn_node) in &self.files {
                let in_pkg = if prefix.is_empty() {
                    !rel.contains('/')
                } else {
                    rel.starts_with(&prefix) && !rel[prefix.len()..].contains('/')
                };
                if in_pkg && rel.ends_with(".go") {
                    if let Some(sym) = fn_node
                        .symbols
                        .iter()
                        .find(|s| s.name == lookup_name && s.kind.is_type_like())
                    {
                        return Some((rel.clone(), sym));
                    }
                }
            }
            return None;
        }
        let fn_node = self.files.get(target_file)?;
        // Prefer real struct/interface/enum/class/type definition over a 1-line `export type { Foo }` re-export!
        if let Some(real_sym) = fn_node.symbols.iter().find(|s| {
            s.name == lookup_name
                && s.kind.is_type_like()
                && !s.signature.starts_with("type ")
                && !s.signature.contains(" as ")
                || (s.name == lookup_name
                    && s.kind.is_type_like()
                    && !fn_node
                        .imports
                        .iter()
                        .any(|i| i.local_name == lookup_name || i.exported_name == lookup_name))
        }) {
            return Some((target_file.to_string(), real_sym));
        }
        // Follow 1-2 barrel re-export hops (`export type { Foo } from './types'` or `export * from './types'`)
        for imp in &fn_node.imports {
            if imp.local_name == lookup_name
                || imp.exported_name == lookup_name
                || imp.exported_name == "*"
            {
                let next_name = if imp.local_name == lookup_name
                    && imp.exported_name != "*"
                    && imp.exported_name != "default"
                {
                    imp.exported_name.as_str()
                } else {
                    lookup_name
                };
                if let Some(hit) =
                    self.find_type_in_target_or_barrel(&imp.target_file, next_name, depth + 1)
                {
                    return Some(hit);
                }
            }
        }
        fn_node
            .symbols
            .iter()
            .find(|s| s.name == lookup_name && s.kind.is_type_like())
            .map(|s| (target_file.to_string(), s))
    }

    /// Collect direct importers AND 1-2 hop barrel re-export importers, mapping each `caller_rel`
    /// to the set of local bound identifier names referring to `target_symbols` (or `"owner:<alias>"` for owner/namespace qualifiers).
    fn collect_importers_with_reexports(
        &self,
        target_files: &BTreeSet<String>,
        target_symbols: &BTreeSet<String>,
        target_owners: &BTreeSet<String>,
        direct_file_query: Option<&str>,
    ) -> BTreeMap<String, BTreeSet<String>> {
        let mut bindings: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        // Queue items: `(provider_file, exported_symbols_available, hop_depth)`
        let mut queue: VecDeque<(String, BTreeSet<String>, usize)> = VecDeque::new();

        for tf in target_files {
            let mut same_set = target_symbols.clone();
            for ot in target_owners {
                same_set.insert(format!("owner:{ot}"));
            }
            if same_set.is_empty() {
                same_set.insert("*".to_string());
            }
            bindings
                .entry(tf.clone())
                .or_default()
                .extend(same_set.iter().cloned());
            queue.push_back((tf.clone(), target_symbols.clone(), 0));
        }

        let mut visited_barrels = BTreeSet::<String>::new();
        while let Some((provider, avail_syms, depth)) = queue.pop_front() {
            let mut imps_for_provider = BTreeSet::new();
            if let Some(imps) = self.reverse_importers.get(&provider) {
                imps_for_provider.extend(imps.iter().cloned());
            }
            let pkg_tag = format!("dir:{}", provider.rsplit_once('/').map_or("", |(d, _)| d));
            if let Some(imps) = self.reverse_importers.get(&pkg_tag) {
                imps_for_provider.extend(imps.iter().cloned());
            }

            for caller_rel in imps_for_provider {
                let Some(cnode) = self.files.get(&caller_rel) else {
                    continue;
                };
                let mut local_bound = BTreeSet::new();
                let mut reexported_syms = BTreeSet::new();
                let mut has_star_from_provider = false;

                for imp in &cnode.imports {
                    if imp.target_file != provider && imp.target_file != pkg_tag {
                        continue;
                    }
                    if imp.local_name == "fetch" {
                        local_bound.insert("fetch".to_string());
                        continue;
                    }
                    if target_owners.contains(&imp.exported_name) {
                        local_bound.insert(format!("owner:{}", imp.local_name));
                        if cnode
                            .symbols
                            .iter()
                            .any(|s| s.exported && s.name == imp.local_name)
                        {
                            reexported_syms.insert(imp.local_name.clone());
                        }
                        continue;
                    }
                    let matches_sym = avail_syms.is_empty()
                        || imp.exported_name == "*"
                        || imp.exported_name == "default"
                        || avail_syms.contains(&imp.exported_name)
                        || direct_file_query == Some(provider.as_str());
                    if !matches_sym {
                        continue;
                    }
                    if imp.local_name == "*" {
                        has_star_from_provider = true;
                        if avail_syms.is_empty() {
                            local_bound.insert("*".to_string());
                        } else {
                            local_bound.extend(avail_syms.iter().cloned());
                            reexported_syms.extend(avail_syms.iter().cloned());
                        }
                    } else if imp.exported_name == "*" {
                        // Namespace / module import (`import * as ns`, Python `import pricing`, Go `import "pkg"`)
                        local_bound.insert(format!("owner:{}", imp.local_name));
                        local_bound.insert(imp.local_name.clone());
                    } else {
                        local_bound.insert(imp.local_name.clone());
                        if cnode
                            .symbols
                            .iter()
                            .any(|s| s.exported && s.name == imp.local_name)
                        {
                            reexported_syms.insert(imp.local_name.clone());
                        }
                    }
                }

                if !local_bound.is_empty() {
                    bindings
                        .entry(caller_rel.clone())
                        .or_default()
                        .extend(local_bound);
                }

                // Follow up to 2 barrel re-export hops (`index.ts`, `mod.rs`, `lib.rs`, `__init__.py`, or explicit re-exports)
                if depth < 2
                    && (has_star_from_provider || !reexported_syms.is_empty())
                    && visited_barrels.insert(caller_rel.clone())
                {
                    let next_syms = if !reexported_syms.is_empty() {
                        reexported_syms
                    } else {
                        avail_syms.clone()
                    };
                    queue.push_back((caller_rel, next_syms, depth + 1));
                }
            }
        }

        bindings
    }
}

struct ResolvedSliceQuery {
    targets: Vec<(String, usize)>,
    direct_file: Option<String>,
    explicit_window: Option<(String, usize, usize)>,
    rejected_missing_path: bool,
}

struct GroupedSymbolSpan {
    names: Vec<String>,
    kind: CausalSymbolKind,
    exported: bool,
    start_line: usize,
    end_line: usize,
    ast_hash: String,
}

fn group_file_symbols_for_slice(symbols: &[CausalSymbol]) -> Vec<GroupedSymbolSpan> {
    let mut groups: Vec<GroupedSymbolSpan> = Vec::new();
    for s in symbols {
        if s.is_test {
            continue;
        }
        // Merge symbols sharing identical `(start_line, end_line)` (e.g. destructured `export const { a, b, c } = nav`)!
        if let Some(existing) = groups
            .iter_mut()
            .find(|g| g.start_line == s.start_line && g.end_line == s.end_line)
        {
            if !existing.names.contains(&s.name) {
                existing.names.push(s.name.clone());
            }
            existing.exported |= s.exported;
            continue;
        }
        groups.push(GroupedSymbolSpan {
            names: vec![s.name.clone()],
            kind: s.kind,
            exported: s.exported,
            start_line: s.start_line,
            end_line: s.end_line,
            ast_hash: s.ast_hash.clone(),
        });
    }
    // Order substantive exported implementations & multi-line config tables ahead of 1-line scalar constants
    groups.sort_by(|a, b| {
        let rank = |g: &GroupedSymbolSpan| -> u8 {
            let is_substantive = g.kind != CausalSymbolKind::Const || g.end_line > g.start_line;
            match (g.exported, is_substantive) {
                (true, true) => 0,
                (true, false) => 1,
                (false, true) => 2,
                (false, false) => 3,
            }
        };
        rank(a)
            .cmp(&rank(b))
            .then_with(|| a.start_line.cmp(&b.start_line))
    });
    groups
}

fn extract_top_import_block(
    raw_src: &str,
    max_lines: usize,
    max_chars: usize,
) -> Option<(usize, String)> {
    let mut last_imp_line = 0usize;
    let mut in_multiline_imp = false;
    for (idx, line) in raw_src.lines().take(40).enumerate() {
        let t = line.trim();
        if t.is_empty()
            || t.starts_with("//")
            || t.starts_with('#')
            || t.starts_with("/*")
            || t.starts_with('*')
        {
            continue;
        }
        if in_multiline_imp {
            last_imp_line = idx + 1;
            if t.contains("from ") || t.ends_with(';') || t.ends_with(')') || t.ends_with('}') {
                in_multiline_imp = false;
            }
            continue;
        }
        if t.starts_with("import ")
            || t.starts_with("from ")
            || t.starts_with("use ")
            || t.starts_with("pub use ")
            || t.starts_with("'use ")
            || t.starts_with("\"use ")
        {
            last_imp_line = idx + 1;
            if (t.contains('{') && !t.contains('}')) || (t.contains('(') && !t.contains(')')) {
                in_multiline_imp = true;
            }
        } else if last_imp_line > 0 {
            break;
        }
    }
    if last_imp_line == 0 {
        return None;
    }
    let capped_end = last_imp_line.min(max_lines);
    let block = extract_numbered_lines(raw_src, 1, capped_end, max_chars);
    (!block.is_empty()).then_some((capped_end, block))
}

fn estimate_line_range_chars(raw_src: &str, start_line: usize, end_line: usize) -> usize {
    let lines: Vec<&str> = raw_src.lines().collect();
    if lines.is_empty() || start_line == 0 {
        return 0;
    }
    let s = start_line
        .saturating_sub(1)
        .min(lines.len().saturating_sub(1));
    let e = end_line.min(lines.len()).max(s + 1);
    lines[s..e].iter().map(|l| l.len() + 12).sum()
}

fn slice_raw_lines(raw_src: &str, start_line: usize, end_line: usize) -> String {
    let lines: Vec<&str> = raw_src.lines().collect();
    if lines.is_empty() || start_line == 0 {
        return String::new();
    }
    let s = start_line
        .saturating_sub(1)
        .min(lines.len().saturating_sub(1));
    let e = end_line.min(lines.len()).max(s + 1);
    lines[s..e].join("\n")
}

fn contains_word_ident(haystack: &str, ident: &str) -> bool {
    if ident.is_empty() {
        return false;
    }
    let bytes = haystack.as_bytes();
    let needle = ident.as_bytes();
    if needle.len() > bytes.len() {
        return false;
    }
    let is_ident_byte = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'$';
    let mut pos = 0usize;
    while let Some(rel_idx) = haystack[pos..].find(ident) {
        let abs_idx = pos + rel_idx;
        let before_ok = abs_idx == 0 || !is_ident_byte(bytes[abs_idx - 1]);
        let after_idx = abs_idx + needle.len();
        let after_ok = after_idx >= bytes.len() || !is_ident_byte(bytes[after_idx]);
        if before_ok && after_ok {
            return true;
        }
        pos = abs_idx + needle.len();
    }
    false
}

fn parse_file_line_spec(norm_q: &str) -> Option<(&str, usize, Option<usize>)> {
    // 1. GitHub-style `path#L120-L160` or `path#L120`
    if let Some((path_part, frag)) = norm_q.rsplit_once('#') {
        let clean = frag.trim_start_matches('L').trim_start_matches('l');
        if let Some((s_str, e_str)) = clean.split_once('-') {
            let e_clean = e_str.trim_start_matches('L').trim_start_matches('l');
            if let (Ok(s), Ok(e)) = (s_str.parse::<usize>(), e_clean.parse::<usize>()) {
                if s > 0 {
                    return Some((path_part, s, Some(e.max(s))));
                }
            }
        } else if let Ok(s) = clean.parse::<usize>() {
            if s > 0 {
                return Some((path_part, s, None));
            }
        }
    }
    // 2. `path:start-end`, `path:line:col`, or `path:line`
    let mut parts = norm_q.rsplitn(3, ':');
    let last = parts.next()?;
    let mid = parts.next()?;
    if let Some(first_path) = parts.next() {
        // `path:line:col` (provided `first_path` is not empty / single Windows drive letter handled)
        if !first_path.is_empty() {
            if let (Ok(line_no), Ok(_col_no)) = (mid.parse::<usize>(), last.parse::<usize>()) {
                if line_no > 0 {
                    return Some((first_path, line_no, None));
                }
            }
        }
    }
    // Re-split once from right for `path:start-end` or `path:line`
    let (path_part, spec) = norm_q.rsplit_once(':')?;
    if path_part.is_empty() || path_part.ends_with(':') {
        return None;
    }
    if let Some((s_str, e_str)) = spec.split_once('-') {
        if let (Ok(s), Ok(e)) = (s_str.trim().parse::<usize>(), e_str.trim().parse::<usize>()) {
            if s > 0 {
                return Some((path_part, s, Some(e.max(s))));
            }
        }
    } else if let Ok(s) = spec.trim().parse::<usize>() {
        if s > 0 {
            return Some((path_part, s, None));
        }
    }
    None
}

pub fn looks_like_file_path_query(q: &str) -> bool {
    let base = q.split([':', '#']).next().unwrap_or(q).trim();
    if base.contains('/') || base.contains('\\') || base.starts_with("..") || base.starts_with("./")
    {
        return true;
    }
    if let Some((_, ext)) = base.rsplit_once('.') {
        return matches!(
            ext.to_ascii_lowercase().as_str(),
            "rs" | "ts"
                | "tsx"
                | "mts"
                | "cts"
                | "js"
                | "jsx"
                | "mjs"
                | "cjs"
                | "py"
                | "go"
                | "vue"
                | "svelte"
                | "astro"
                | "toml"
                | "json"
                | "yaml"
                | "yml"
                | "md"
                | "txt"
                | "sql"
                | "css"
                | "html"
        );
    }
    false
}

fn find_innermost_symbol_at_line(symbols: &[CausalSymbol], line_no: usize) -> Option<usize> {
    symbols
        .iter()
        .enumerate()
        .filter(|(_, s)| line_no >= s.start_line && line_no <= s.end_line)
        .min_by_key(|(_, s)| s.end_line.saturating_sub(s.start_line))
        .map(|(idx, _)| idx)
}

fn find_innermost_overlapping_symbols(
    symbols: &[CausalSymbol],
    range_start: usize,
    range_end: usize,
) -> Vec<usize> {
    let overlapping: Vec<(usize, &CausalSymbol)> = symbols
        .iter()
        .enumerate()
        .filter(|(_, s)| !s.is_test && s.end_line >= range_start && s.start_line <= range_end)
        .collect();
    let mut out = Vec::new();
    for &(idx, s) in &overlapping {
        let has_smaller_child = overlapping.iter().any(|&(other_idx, other)| {
            other_idx != idx
                && other.start_line >= s.start_line
                && other.end_line <= s.end_line
                && (other.end_line - other.start_line) < (s.end_line - s.start_line)
        });
        if !has_smaller_child {
            out.push(idx);
        }
    }
    out
}

fn enclosing_symbol_at_line(symbols: &[CausalSymbol], line_no: usize) -> Option<String> {
    find_innermost_symbol_at_line(symbols, line_no).map(|idx| symbols[idx].name.clone())
}

fn read_git_diff_modified_ranges(
    ws_root: &Path,
    dirty_files: &[String],
) -> HashMap<String, Vec<(usize, usize)>> {
    let mut map: HashMap<String, Vec<(usize, usize)>> = HashMap::new();
    if dirty_files.is_empty() {
        return map;
    }
    let mut cmd = std::process::Command::new("git");
    cmd.current_dir(ws_root)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(["diff", "--no-ext-diff", "-U0", "HEAD", "--"]);
    for df in dirty_files.iter().take(8) {
        cmd.arg(df);
    }
    let Ok(out) = cmd.output() else {
        return map;
    };
    let text = String::from_utf8_lossy(&out.stdout);
    static HUNK_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^@@ -\d+(?:,\d+)? \+(\d+)(?:,(\d+))? @@").unwrap());
    let mut cur_file: Option<String> = None;
    for line in text.lines() {
        if let Some(plus_path) = line.strip_prefix("+++ b/") {
            cur_file = Some(plus_path.trim().to_string());
        } else if line.starts_with("@@ ") {
            if let (Some(ref cf), Some(cap)) = (&cur_file, HUNK_RE.captures(line)) {
                if let Ok(start) = cap[1].parse::<usize>() {
                    let count = cap
                        .get(2)
                        .and_then(|m| m.as_str().parse::<usize>().ok())
                        .unwrap_or(1);
                    let s = start.max(1);
                    let e = s + count.saturating_sub(1);
                    map.entry(cf.clone()).or_default().push((s, e));
                }
            }
        }
    }
    map
}

fn select_ranked_call_sites(
    mut prod: Vec<CallerSiteSnippet>,
    barrels: Vec<CallerSiteSnippet>,
    tests: Vec<CallerSiteSnippet>,
    fn_like_targets: &BTreeSet<String>,
    caller_cap: usize,
    max_items: usize,
) -> Vec<CallerSiteSnippet> {
    let mut out = Vec::new();
    let mut used_chars = 0usize;
    let mut seen_file_line = BTreeSet::<(String, usize)>::new();
    let mut seen_prod_files = BTreeSet::<String>::new();
    let mut seen_callees = BTreeSet::<String>::new();

    // Order `prod` so function/method exports precede scalar constant reads during per-symbol Pass 0!
    prod.sort_by_key(|cs| {
        if fn_like_targets.contains(&cs.callee) {
            0u8
        } else {
            1u8
        }
    });

    // Pass 0: Guarantee at least 1 production call site for EACH distinct exported symbol (`cs.callee`)!
    let mut after_pass0 = Vec::new();
    for cs in prod {
        if seen_callees.insert(cs.callee.clone()) {
            if out.len() < max_items
                && (used_chars + cs.excerpt.len() <= caller_cap || out.is_empty())
                && seen_file_line.insert((cs.file.clone(), cs.line))
            {
                seen_prod_files.insert(cs.file.clone());
                used_chars += cs.excerpt.len();
                out.push(cs);
            }
        } else {
            after_pass0.push(cs);
        }
    }

    // Pass 1: 1st production call site from each remaining distinct production file (cross-file breadth!)
    let mut deferred_prod = Vec::new();
    for cs in after_pass0 {
        if seen_prod_files.insert(cs.file.clone()) {
            if out.len() < max_items
                && (used_chars + cs.excerpt.len() <= caller_cap || out.is_empty())
                && seen_file_line.insert((cs.file.clone(), cs.line))
            {
                used_chars += cs.excerpt.len();
                out.push(cs);
            }
        } else {
            deferred_prod.push(cs);
        }
    }
    // Pass 2: Remaining production call sites
    for cs in deferred_prod {
        if out.len() >= max_items || used_chars + cs.excerpt.len() > caller_cap {
            break;
        }
        if seen_file_line.insert((cs.file.clone(), cs.line)) {
            used_chars += cs.excerpt.len();
            out.push(cs);
        }
    }
    // Pass 3: Representative test call sites (at most 2 if prod callers exist, otherwise up to max_items; 1 per test file first!)
    let test_cap_items = if out.is_empty() {
        max_items
    } else {
        (out.len() + 2).min(max_items)
    };
    let mut seen_test_files = BTreeSet::<String>::new();
    for cs in tests {
        if out.len() >= test_cap_items || used_chars + cs.excerpt.len() > caller_cap {
            break;
        }
        if seen_test_files.insert(cs.file.clone())
            && seen_file_line.insert((cs.file.clone(), cs.line))
        {
            used_chars += cs.excerpt.len();
            out.push(cs);
        }
    }
    // Pass 4: Barrel re-exports (`export * from './env'`)
    for cs in barrels {
        if out.len() >= max_items || used_chars + cs.excerpt.len() > caller_cap {
            break;
        }
        if seen_file_line.insert((cs.file.clone(), cs.line)) {
            used_chars += cs.excerpt.len();
            out.push(cs);
        }
    }
    out
}

fn format_concise_verifier_hint(
    av: &AffectedVerifier,
    direct_test_rels: &[String],
) -> Option<String> {
    if av.is_grouped_node_test() {
        return None;
    }
    if matches!(
        av.kind,
        VerifierKind::NodeTestFiles | VerifierKind::PytestFiles | VerifierKind::GoPackages
    ) {
        let targets = av.display_target_labels();
        if targets.len() > 3 {
            // Do NOT dump a 240-file `node --import tsx --test ...` command wall!
            // If we have 1-2 direct test files for this module, emit a surgical single-file runner command;
            // `muninn verify <file>` is already listed first to run all transitive affected targets!
            let matching_direct: Vec<&String> = direct_test_rels
                .iter()
                .filter(|d| targets.iter().any(|t| t == *d))
                .take(2)
                .collect();
            if matching_direct.is_empty() {
                return None;
            }
            if av.kind == VerifierKind::NodeTestFiles {
                let prefix_flags: Vec<&str> = av
                    .args
                    .iter()
                    .take(av.args.len().saturating_sub(targets.len()))
                    .map(String::as_str)
                    .collect();
                let files_str = matching_direct
                    .iter()
                    .map(|s| s.as_str())
                    .collect::<Vec<_>>()
                    .join(" ");
                return Some(format!(
                    "{} {} {}",
                    av.program,
                    prefix_flags.join(" "),
                    files_str
                ));
            }
            return None;
        }
    }
    let full = format_verifier_command_display(av);
    if full.len() > 180 {
        None
    } else {
        Some(full)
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
        if !rep.also_in_file.is_empty() {
            let preview: Vec<&str> = rep
                .also_in_file
                .iter()
                .map(String::as_str)
                .take(8)
                .collect();
            let extra = if rep.also_in_file.len() > 8 {
                format!(" (+{} more)", rep.also_in_file.len() - 8)
            } else {
                String::new()
            };
            out.push(format!("  • Also in file: {}{extra}", preview.join(", ")));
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
        let count_hdr = if rep.total_call_sites > 0 {
            format!(
                "\n[4/5 Proven Call Sites · {} sites across {} files ({} prod in {} files, {} test in {} files) — showing {}]",
                rep.total_call_sites,
                rep.total_caller_files,
                rep.prod_call_sites,
                rep.prod_caller_files,
                rep.test_call_sites,
                rep.test_caller_files,
                rep.call_sites.len()
            )
        } else {
            "\n[4/5 Proven Call Sites]".to_string()
        };
        out.push(count_hdr);
        if !rep.symbol_caller_counts.is_empty() {
            out.push(format!(
                "  • By export: {}",
                rep.symbol_caller_counts.join(", ")
            ));
        }
        for cs in &rep.call_sites {
            let caller = cs.caller_symbol.as_deref().unwrap_or("<top>");
            let verb = if cs.callee == "re-export" {
                "re-exports module".to_string()
            } else {
                format!("uses `{}`", cs.callee)
            };
            out.push(format!(
                "  {}:{} in `{caller}` -> {verb}:",
                cs.file, cs.line
            ));
            out.push(cs.excerpt.clone());
        }
        if !rep.unshown_prod_caller_files.is_empty() {
            let preview: Vec<&str> = rep
                .unshown_prod_caller_files
                .iter()
                .map(String::as_str)
                .take(8)
                .collect();
            let more = if rep.unshown_prod_caller_files.len() > 8 {
                format!(" (+{} more)", rep.unshown_prod_caller_files.len() - 8)
            } else {
                String::new()
            };
            out.push(format!(
                "  • +{} more prod caller file(s): {}{more}",
                rep.unshown_prod_caller_files.len(),
                preview.join(", ")
            ));
        }
    }

    if !rep.related.is_empty() {
        out.push("\n[Review suggestions · inferred, not dependencies]".to_string());
        for loc in &rep.related {
            out.push(format!("  ? {}:{} — {}", loc.file, loc.line, loc.reason));
            if !loc.excerpt.is_empty() {
                out.push(format!("    {}", loc.excerpt));
            }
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
        let remaining_lines = e - (s + idx);
        // Never elide 1-3 trailing lines when the elision banner itself costs ~60 chars and breaks `edit_file`!
        if buf.len() + formatted.len() > max_chars && !buf.is_empty() && remaining_lines > 3 {
            let tail_line = format!(
                "    {:>4} | ... ({} lines elided) ...\n    {:>4} | {}",
                s + idx + 1,
                e - (s + idx + 1),
                e,
                lines[e - 1]
            );
            buf.push_str(&tail_line);
            break;
        }
        buf.push_str(&formatted);
    }
    if buf.ends_with('\n') {
        buf.pop();
    }
    buf
}

/// Center excerpt strictly around `call_line`, NEVER eliding `call_line` itself!
fn extract_call_site_excerpt(src: &str, call_line: usize, max_chars: usize) -> String {
    let lines: Vec<&str> = src.lines().collect();
    if lines.is_empty() || call_line == 0 {
        return String::new();
    }
    let target_idx = call_line.saturating_sub(1).min(lines.len() - 1);
    let fmt_line = |i: usize| -> String {
        let raw = lines[i];
        let capped = if raw.len() > 220 {
            let mut cut = 220;
            while cut > 0 && !raw.is_char_boundary(cut) {
                cut -= 1;
            }
            format!("{}...", &raw[..cut])
        } else {
            raw.to_string()
        };
        format!("    {:>4} | {}", i + 1, capped)
    };

    let mut chosen = Vec::new();
    // 1 line above if short enough
    if target_idx > 0 {
        let prev = fmt_line(target_idx - 1);
        if prev.len() <= max_chars / 3 {
            chosen.push(prev);
        }
    }
    // Always include `call_line` itself!
    chosen.push(fmt_line(target_idx));
    let mut used: usize = chosen.iter().map(|s| s.len() + 1).sum();

    // Include up to 3 lines below so multi-line arguments / JSX props / return values are completely visible!
    for offset in 1..=3 {
        let next_idx = target_idx + offset;
        if next_idx >= lines.len() {
            break;
        }
        let nxt = fmt_line(next_idx);
        if used + nxt.len() > max_chars {
            break;
        }
        used += nxt.len() + 1;
        chosen.push(nxt);
    }
    chosen.join("\n")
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

fn discover_rust_packages_with_fs(
    ws_root: &Path,
    fs_idx: Option<&WorkspaceFsIndex>,
) -> Vec<RustPackageMeta> {
    let manifests: Vec<PathBuf> = if let Some(idx) = fs_idx {
        idx.sorted_files
            .iter()
            .filter(|rel| {
                let is_cargo = *rel == "Cargo.toml" || rel.ends_with("/Cargo.toml");
                if !is_cargo {
                    return false;
                }
                let dir_part = rel.strip_suffix("/Cargo.toml").unwrap_or("");
                let depth = if dir_part.is_empty() {
                    0
                } else {
                    dir_part.split('/').count()
                };
                depth <= 4
                    && !dir_part
                        .split('/')
                        .any(|seg| seg == "tests" || seg == "src")
            })
            .map(|rel| ws_root.join(rel))
            .collect()
    } else {
        let mut m = Vec::new();
        collect_cargo_manifests(ws_root, 0, &mut m);
        m
    };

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
            let full_rel = if rel_dir.is_empty() {
                cand.to_string()
            } else {
                format!("{rel_dir}/{cand}")
            };
            let exists = match fs_idx {
                Some(idx) => idx.contains_file(ws_root, &full_rel),
                None => pkg_dir.join(cand).is_file(),
            };
            exists.then_some(full_rel)
        });
        let mut integration_tests = BTreeMap::new();
        if let Some(idx) = fs_idx {
            let tests_prefix = if rel_dir.is_empty() {
                "tests".to_string()
            } else {
                format!("{rel_dir}/tests")
            };
            for trel in idx.files_under_prefix(&tests_prefix) {
                let sub = &trel[tests_prefix.len() + 1..];
                if !sub.contains('/') {
                    if let Some(stem) = sub.strip_suffix(".rs") {
                        if !stem.is_empty() {
                            integration_tests.insert(stem.to_string(), trel.clone());
                        }
                    }
                }
            }
        } else {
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
        if is_ignored_workspace_dir(&ns) || ns == "tests" || ns == "src" {
            continue;
        }
        if e.file_type().is_ok_and(|ft| ft.is_dir()) {
            collect_cargo_manifests(&e.path(), depth + 1, out);
        }
    }
}

pub fn resolve_confined_workspace_dir(
    ws_root: &Path,
    candidate: &str,
) -> Option<(String, PathBuf)> {
    let trimmed = candidate.trim().trim_start_matches("./").replace('\\', "/");
    if trimmed == "." || trimmed.is_empty() {
        let canon_root = fs::canonicalize(ws_root).ok()?;
        return Some((String::new(), canon_root));
    }
    if trimmed.starts_with('/') || trimmed.contains("..") || trimmed.contains(':') {
        return None;
    }
    let canon_root = fs::canonicalize(ws_root).ok()?;
    let joined = ws_root.join(&trimmed);
    let meta = fs::symlink_metadata(&joined).ok()?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return None;
    }
    let canon_dir = fs::canonicalize(&joined).ok()?;
    if !canon_dir.starts_with(&canon_root) {
        return None;
    }
    let rel = canon_dir
        .strip_prefix(&canon_root)
        .ok()?
        .to_string_lossy()
        .replace('\\', "/");
    Some((rel, canon_dir))
}

pub fn resolve_confined_workspace_file_with_fs(
    ws_root: &Path,
    candidate: &str,
    fs_idx: Option<&WorkspaceFsIndex>,
) -> Option<(String, PathBuf)> {
    if let Some(idx) = fs_idx {
        let trimmed = candidate.trim().trim_start_matches("./").replace('\\', "/");
        if trimmed.is_empty()
            || trimmed.starts_with('/')
            || trimmed.contains("..")
            || trimmed.contains(':')
        {
            return None;
        }
        if idx.files_set.contains(&trimmed) {
            if let Some(canon_ws) = &idx.canon_ws {
                return Some((trimmed.clone(), canon_ws.join(&trimmed)));
            }
        } else if !idx.has_symlinks && !trimmed.split('/').any(is_ignored_workspace_dir) {
            return None;
        }
    }
    resolve_confined_workspace_file(ws_root, candidate)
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

#[allow(clippy::too_many_arguments)]
fn walk_workspace_sources(
    base: &Path,
    cur: &Path,
    out: &mut Vec<(String, PathBuf, u64, u64, u64, u64)>,
    manifests: &mut Vec<(String, u64, u64, u64, u64)>,
    all_files: &mut Vec<String>,
    dirs_set: &mut HashSet<String>,
    has_symlinks: &mut bool,
) {
    let Ok(rd) = fs::read_dir(cur) else {
        return;
    };
    for entry in rd.flatten() {
        let name = entry.file_name();
        let ns = name.to_string_lossy();
        if is_ignored_workspace_dir(&ns) {
            continue;
        }
        let p = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            *has_symlinks = true;
            continue;
        }
        if ft.is_dir() {
            if let Ok(rel) = p.strip_prefix(base) {
                dirs_set.insert(rel.to_string_lossy().replace('\\', "/"));
            }
            walk_workspace_sources(base, &p, out, manifests, all_files, dirs_set, has_symlinks);
        } else if ft.is_file() {
            let rel = p
                .strip_prefix(base)
                .unwrap_or(&p)
                .to_string_lossy()
                .replace('\\', "/");
            all_files.push(rel.clone());
            let is_manifest = is_watched_manifest_name(&ns);
            let is_source = BuiltinLang::from_path(&p).is_some();
            if is_manifest || is_source {
                if let Ok(meta) = entry.metadata() {
                    let (mtime, ctime, ino, size) = file_stat_tuple(&meta);
                    if is_manifest {
                        manifests.push((rel.clone(), mtime, ctime, ino, size));
                    }
                    if is_source && size <= 2 * 1024 * 1024 {
                        out.push((rel, p, mtime, ctime, ino, size));
                    }
                }
            }
        }
    }
}

fn find_symbol_value_usage_lines(raw: &str, symbol: &str, max_hits: usize) -> Vec<usize> {
    if symbol.is_empty() || symbol == "*" {
        return Vec::new();
    }
    let mut hits = Vec::new();
    let mut in_import_stmt = false;
    for (idx, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with("//") || trimmed.starts_with('#') || trimmed.starts_with('*') {
            continue;
        }
        if in_import_stmt {
            if trimmed.contains("from ") || trimmed.ends_with(';') || trimmed.ends_with(')') {
                in_import_stmt = false;
            }
            continue;
        }
        if trimmed.starts_with("import ")
            || trimmed.starts_with("from ")
            || (trimmed.starts_with("export ") && trimmed.contains(" from "))
            || trimmed.starts_with("use ")
            || trimmed.starts_with("pub use ")
        {
            if (trimmed.contains('{') && !trimmed.contains('}'))
                || (trimmed.contains('(') && !trimmed.contains(')'))
            {
                in_import_stmt = true;
            }
            continue;
        }
        let matched = if symbol.starts_with('/') {
            line.contains(symbol)
        } else {
            contains_word_ident(line, symbol)
        };
        if matched {
            hits.push(idx + 1);
            if hits.len() >= max_hits {
                break;
            }
        }
    }
    hits
}

fn find_reexport_line(raw: &str) -> Option<usize> {
    for (idx, line) in raw.lines().enumerate() {
        let t = line.trim();
        if (t.starts_with("export ") && (t.contains(" from ") || t.starts_with("export *")))
            || t.starts_with("pub use ")
        {
            return Some(idx + 1);
        }
    }
    None
}

fn resolve_implicit_api_route_file_with_fs(
    ws_root: &Path,
    api_path: &str,
    fs_idx: Option<&WorkspaceFsIndex>,
) -> Option<String> {
    let clean = api_path.trim_matches('/');
    if clean.is_empty() || clean.contains("..") {
        return None;
    }
    const ROUTE_CANDIDATES: &[(&str, &str)] = &[
        ("src/app", "/route.ts"),
        ("src/app", "/route.tsx"),
        ("src/app", "/route.js"),
        ("app", "/route.ts"),
        ("app", "/route.tsx"),
        ("app", "/route.js"),
        ("src/pages", ".ts"),
        ("src/pages", ".tsx"),
        ("src/pages", ".js"),
        ("pages", ".ts"),
        ("pages", ".tsx"),
        ("pages", ".js"),
        ("functions", ".ts"),
        ("functions", ".js"),
    ];
    for &(prefix, suffix) in ROUTE_CANDIDATES {
        let rel = format!("{prefix}/{clean}{suffix}");
        if resolve_confined_workspace_file_with_fs(ws_root, &rel, fs_idx).is_some() {
            return Some(rel);
        }
    }
    None
}

fn builtin_lang_to_tag(lang: BuiltinLang) -> u8 {
    match lang {
        BuiltinLang::TypeScript => 1,
        BuiltinLang::Tsx => 2,
        BuiltinLang::JavaScript => 3,
        BuiltinLang::WebSfc => 4,
        BuiltinLang::Python => 5,
        BuiltinLang::Rust => 6,
        BuiltinLang::Go => 7,
    }
}

fn builtin_lang_from_tag(tag: u8) -> Option<BuiltinLang> {
    match tag {
        1 => Some(BuiltinLang::TypeScript),
        2 => Some(BuiltinLang::Tsx),
        3 => Some(BuiltinLang::JavaScript),
        4 => Some(BuiltinLang::WebSfc),
        5 => Some(BuiltinLang::Python),
        6 => Some(BuiltinLang::Rust),
        7 => Some(BuiltinLang::Go),
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
fn parse_causal_file_with_fs(
    ws_root: &Path,
    rel_path: &str,
    full_path: &Path,
    raw_source: &str,
    mtime_nanos: u64,
    ctime_nanos: u64,
    ino: u64,
    size: u64,
    report: &PolyglotScanReport,
    ts_aliases: &HashMap<String, TsPathAliases>,
    rust_packages: &[RustPackageMeta],
    fs_idx: Option<&WorkspaceFsIndex>,
) -> CausalFileNode {
    let blake3_hex = blake3::hash(raw_source.as_bytes()).to_hex().to_string();
    let is_test_file = is_test_rel_path(rel_path);
    let mut uses_e2e_browser_runner = is_e2e_browser_path(rel_path);
    let mut standalone_test = None;
    let Some(lang) = BuiltinLang::from_path(full_path) else {
        return CausalFileNode {
            rel_path: rel_path.to_string(),
            mtime_nanos,
            ctime_nanos,
            ino,
            size,
            blake3_hex,
            syntax_ok: true,
            is_test_file,
            uses_e2e_browser_runner,
            standalone_test,
            symbols: Vec::new(),
            imports: Vec::new(),
            embedded_assets: Vec::new(),
            call_sites: Vec::new(),
            caller_targets: None,
            raw_rebind: None,
        };
    };

    let (parsed, tree_opt) = parse_tree_and_mask(full_path, raw_source);
    let code = &parsed.effective_code;

    let mut rebind = extract_raw_rebind_data(
        lang,
        &parsed.comment_masked_code,
        code,
        raw_source,
        tree_opt.is_some(),
    );
    let imports = resolve_raw_file_imports(
        ws_root,
        rel_path,
        lang,
        &rebind,
        report,
        ts_aliases,
        rust_packages,
        fs_idx,
    );
    let embedded_assets =
        resolve_raw_embedded_assets(ws_root, rel_path, lang, &rebind.raw_asset_lits, fs_idx);

    let mut symbols = Vec::new();
    let mut call_sites = Vec::new();

    let mut caller_targets = None;
    if let Some(tree) = tree_opt {
        // The slice graph also follows implicit edges. The caller guard
        // needs the exact comment-masked bindings used by EditCallerGraph.
        if lang != BuiltinLang::WebSfc {
            rebind.has_caller_targets = true;
            caller_targets = Some(
                resolve_raw_caller_imports(
                    ws_root,
                    rel_path,
                    lang,
                    &rebind.raw_caller_imports,
                    report,
                    ts_aliases,
                    fs_idx,
                )
                .into_values()
                .map(|b| b.target_path)
                .collect(),
            );
        }
        (uses_e2e_browser_runner, standalone_test) =
            test_syntax_signals(rel_path, lang, tree.root_node(), code);
        collect_symbols_and_calls(
            tree.root_node(),
            code.as_bytes(),
            lang,
            false,
            false,
            None,
            None,
            &mut symbols,
            &mut call_sites,
        );
    }

    CausalFileNode {
        rel_path: rel_path.to_string(),
        mtime_nanos,
        ctime_nanos,
        ino,
        size,
        blake3_hex,
        syntax_ok: parsed.syntax_ok,
        is_test_file,
        uses_e2e_browser_runner,
        standalone_test,
        symbols,
        imports,
        embedded_assets,
        call_sites,
        caller_targets,
        raw_rebind: Some(rebind),
    }
}

fn rebind_causal_node_in_memory(
    ws_root: &Path,
    node: &mut CausalFileNode,
    fs_idx: &WorkspaceFsIndex,
    sources: &BTreeSet<&str>,
    report: &PolyglotScanReport,
    ts_aliases: &HashMap<String, TsPathAliases>,
    rust_packages: &[RustPackageMeta],
) {
    let Some(rebind) = &node.raw_rebind else {
        return;
    };
    let Some(lang) = builtin_lang_from_tag(rebind.lang_tag) else {
        return;
    };
    node.imports = resolve_raw_file_imports(
        ws_root,
        &node.rel_path,
        lang,
        rebind,
        report,
        ts_aliases,
        rust_packages,
        Some(fs_idx),
    );
    let mut embedded = resolve_raw_embedded_assets(
        ws_root,
        &node.rel_path,
        lang,
        &rebind.raw_asset_lits,
        Some(fs_idx),
    );
    expand_directory_loads_with_flag(rebind.has_dynamic_dir_load, sources, &mut embedded);
    node.embedded_assets = embedded;
    if rebind.has_caller_targets {
        node.caller_targets = Some(
            resolve_raw_caller_imports(
                ws_root,
                &node.rel_path,
                lang,
                &rebind.raw_caller_imports,
                report,
                ts_aliases,
                Some(fs_idx),
            )
            .into_values()
            .map(|b| b.target_path)
            .collect(),
        );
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
    enclosing_owner: Option<&str>,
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
    let is_py_top = lang == BuiltinLang::Python
        && node.parent().is_some_and(|p| {
            p.kind() == "module"
                || (p.kind() == "decorated_definition"
                    && p.parent().is_some_and(|gp| gp.kind() == "module"))
        });
    let is_go_top = lang == BuiltinLang::Go
        && matches!(
            kind,
            "function_declaration" | "method_declaration" | "type_declaration"
        );
    let exported = parent_exported || is_ts_export || is_rust_pub || is_py_top || is_go_top;
    // Propagate export through TS `lexical_declaration` / `variable_declaration`, Go `type_declaration -> type_spec`, and Python `decorated_definition`!
    let propagate_export_to_children = is_ts_export
        || (parent_exported
            && matches!(
                kind,
                "lexical_declaration"
                    | "variable_declaration"
                    | "type_declaration"
                    | "decorated_definition"
            ))
        || (lang == BuiltinLang::Go && kind == "type_declaration");

    let mut next_owner = enclosing_owner.map(str::to_string);
    if kind == "impl_item" && lang == BuiltinLang::Rust {
        if let Some(ty_node) = node.child_by_field_name("type") {
            if let Ok(ty_txt) = ty_node.utf8_text(src) {
                let base_ty = ty_txt
                    .split(['<', ' '])
                    .next()
                    .unwrap_or(ty_txt)
                    .rsplit("::")
                    .next()
                    .unwrap_or(ty_txt)
                    .trim();
                if !base_ty.is_empty() {
                    next_owner = Some(base_ty.to_string());
                }
            }
        }
    }

    let sym_kind_opt = classify_symbol_node_with_context(node, kind, lang, exported);
    let mut next_enclosing = enclosing_symbol.map(str::to_string);

    if let Some(mut sym_kind) = sym_kind_opt {
        if let Some(sym_name) = extract_symbol_name(node, src, lang) {
            if lang == BuiltinLang::Rust
                && sym_kind == CausalSymbolKind::Function
                && enclosing_owner.is_some()
            {
                sym_kind = CausalSymbolKind::Method;
            }
            let sym_owner = if lang == BuiltinLang::Go && kind == "method_declaration" {
                extract_go_receiver_type(node, src).or_else(|| enclosing_owner.map(str::to_string))
            } else if matches!(sym_kind, CausalSymbolKind::Method) {
                enclosing_owner.map(str::to_string)
            } else {
                None
            };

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

            // Include immediately preceding `@decorator` lines for Python `decorated_definition`
            let span_node = if lang == BuiltinLang::Python {
                node.parent()
                    .filter(|p| p.kind() == "decorated_definition")
                    .unwrap_or(node)
            } else {
                node
            };
            let start_line = span_node.start_position().row + 1;
            let end_line = span_node.end_position().row + 1;
            let raw_node_txt = span_node.utf8_text(src).unwrap_or("");
            let signature = extract_signature_header(raw_node_txt);
            let mut ast_types = BTreeSet::new();
            collect_ast_type_refs(node, src, &sym_name, &mut ast_types);
            for sig_ty in extract_capitalized_types(&signature, &sym_name) {
                ast_types.insert(sig_ty);
            }
            let mut inner_callees = BTreeSet::new();
            collect_inner_callees(node, src, &mut inner_callees);

            if matches!(
                sym_kind,
                CausalSymbolKind::Class | CausalSymbolKind::Trait | CausalSymbolKind::Interface
            ) {
                next_owner = Some(sym_name.clone());
            }

            symbols.push(CausalSymbol {
                name: sym_name.clone(),
                kind: sym_kind,
                exported: effective_exported,
                is_test,
                start_line,
                end_line,
                signature,
                ast_hash: short_ast_hash(raw_node_txt),
                owner_type: sym_owner,
                type_refs: ast_types.into_iter().collect(),
                callees: inner_callees.into_iter().collect(),
            });
            next_enclosing = Some(sym_name);
        }
    }

    // Top-level JS/TS destructured exports (`export const { Link, useRouter, redirect } = navigation;`)
    // and barrel re-exports (`export { Link, foo as bar } from './mod'` / `export type { Foo }`)!
    if matches!(
        lang,
        BuiltinLang::TypeScript | BuiltinLang::Tsx | BuiltinLang::JavaScript | BuiltinLang::WebSfc
    ) {
        if kind == "variable_declarator" && exported {
            let is_top_level = node
                .parent()
                .and_then(|decl| decl.parent())
                .is_some_and(|gp| matches!(gp.kind(), "program" | "export_statement"));
            if is_top_level {
                if let Some(name_n) = node.child_by_field_name("name") {
                    if matches!(name_n.kind(), "object_pattern" | "array_pattern") {
                        let start_line = node.start_position().row + 1;
                        let end_line = node.end_position().row + 1;
                        let raw_node_txt = node.utf8_text(src).unwrap_or("");
                        let signature = extract_signature_header(raw_node_txt);
                        let mut inner_callees = BTreeSet::new();
                        collect_inner_callees(node, src, &mut inner_callees);
                        let callees_vec: Vec<String> = inner_callees.into_iter().collect();
                        let mut bound_idents = Vec::new();
                        collect_destructured_pattern_identifiers(name_n, src, &mut bound_idents);
                        for bname in bound_idents {
                            if !symbols.iter().any(|s| s.name == bname) {
                                symbols.push(CausalSymbol {
                                    name: bname.clone(),
                                    kind: CausalSymbolKind::Const,
                                    exported: true,
                                    is_test: false,
                                    start_line,
                                    end_line,
                                    signature: signature.clone(),
                                    ast_hash: short_ast_hash(raw_node_txt),
                                    owner_type: None,
                                    type_refs: extract_capitalized_types(&signature, &bname),
                                    callees: callees_vec.clone(),
                                });
                            }
                        }
                    }
                }
            }
        } else if kind == "export_specifier" {
            let raw_spec_txt = node.utf8_text(src).unwrap_or("").trim();
            let parent_is_type_export = node
                .parent()
                .and_then(|p| p.parent())
                .and_then(|gp| gp.utf8_text(src).ok())
                .is_some_and(|t| t.trim_start().starts_with("export type"));
            let is_type_reexport = parent_is_type_export || raw_spec_txt.starts_with("type ");
            let orig_clean = node
                .child_by_field_name("name")
                .and_then(|n| n.utf8_text(src).ok())
                .map(|s| s.trim().trim_start_matches("type ").trim().to_string());
            if let Some(exp_node) = node
                .child_by_field_name("alias")
                .or_else(|| node.child_by_field_name("name"))
            {
                if let Ok(raw_exp) = exp_node.utf8_text(src) {
                    let clean = raw_exp.trim().trim_start_matches("type ").trim();
                    if is_valid_js_ident(clean) {
                        if let Some(orig) = orig_clean.as_deref() {
                            if let Some(existing_orig) = symbols.iter_mut().find(|s| s.name == orig)
                            {
                                existing_orig.exported = true;
                            }
                        }
                        if let Some(existing) = symbols.iter_mut().find(|s| s.name == clean) {
                            existing.exported = true;
                        } else {
                            let line = node.start_position().row + 1;
                            let raw_txt = node.utf8_text(src).unwrap_or(clean);
                            symbols.push(CausalSymbol {
                                name: clean.to_string(),
                                kind: if is_type_reexport {
                                    CausalSymbolKind::Type
                                } else {
                                    CausalSymbolKind::Const
                                },
                                exported: true,
                                is_test: false,
                                start_line: line,
                                end_line: node.end_position().row + 1,
                                signature: extract_signature_header(raw_txt),
                                ast_hash: short_ast_hash(raw_txt),
                                owner_type: None,
                                type_refs: Vec::new(),
                                callees: Vec::new(),
                            });
                        }
                    }
                }
            }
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
                if is_valid_js_ident(&callee) {
                    push_call_site_dedup(
                        call_sites,
                        fnn.start_position().row + 1,
                        next_enclosing.clone(),
                        qualifier,
                        callee,
                    );
                }
            }
        }
    } else if matches!(kind, "jsx_opening_element" | "jsx_self_closing_element") {
        // React/JSX component invocations (`<Link href="...">` or `<Nav.Item />`)!
        if let Some(name_n) = node.child_by_field_name("name") {
            if let Ok(tag_txt) = name_n.utf8_text(src) {
                let trimmed = tag_txt.trim();
                let line = name_n.start_position().row + 1;
                if let Some((obj, sub)) = trimmed.split_once('.') {
                    let obj = obj.trim();
                    let sub = sub.rsplit('.').next().unwrap_or(sub).trim();
                    if is_valid_js_ident(obj) {
                        push_call_site_dedup(
                            call_sites,
                            line,
                            next_enclosing.clone(),
                            None,
                            obj.to_string(),
                        );
                    }
                    if is_valid_js_ident(sub) {
                        push_call_site_dedup(
                            call_sites,
                            line,
                            next_enclosing.clone(),
                            Some(obj.to_string()),
                            sub.to_string(),
                        );
                    }
                } else if trimmed
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_uppercase())
                    && is_valid_js_ident(trimmed)
                {
                    push_call_site_dedup(
                        call_sites,
                        line,
                        next_enclosing.clone(),
                        None,
                        trimmed.to_string(),
                    );
                }
            }
        }
    } else if matches!(
        kind,
        "member_expression" | "subscript_expression" | "attribute"
    ) {
        // Property reads on imported config/constant objects (`envConfigs.app_url`, `radar.SEEN_CAP`)!
        let is_call_fn = node.parent().is_some_and(|p| {
            matches!(p.kind(), "call_expression" | "call")
                && p.child_by_field_name("function")
                    .is_some_and(|f| f.id() == node.id())
        });
        if !is_call_fn {
            if let Some(obj_n) = node.child_by_field_name("object") {
                if obj_n.kind() == "identifier" {
                    if let Ok(obj_txt) = obj_n.utf8_text(src) {
                        let obj_clean = obj_txt.trim();
                        if is_valid_js_ident(obj_clean) && !is_builtin_receiver_ident(obj_clean) {
                            push_call_site_dedup(
                                call_sites,
                                obj_n.start_position().row + 1,
                                next_enclosing.clone(),
                                None,
                                obj_clean.to_string(),
                            );
                        }
                    }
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
            if is_rust_test_attribute(attr_txt) {
                pending_test_attr = true;
            }
            continue;
        }
        collect_symbols_and_calls(
            child,
            src,
            lang,
            propagate_export_to_children,
            pending_test_attr,
            next_enclosing.as_deref(),
            next_owner.as_deref(),
            symbols,
            call_sites,
        );
        if !ck.contains("comment") && ck != "attribute_item" {
            pending_test_attr = false;
        }
    }
}

fn is_rust_test_attribute(attr_txt: &str) -> bool {
    let compact: String = attr_txt.chars().filter(|c| !c.is_whitespace()).collect();
    if compact.contains("cfg(not(test") || compact.starts_with("#[cfg(") {
        return false;
    }
    compact == "#[test]"
        || compact.starts_with("#[test(")
        || compact.contains("::test]")
        || compact.contains("::test(")
        || compact.starts_with("#[rstest")
}

fn extract_go_receiver_type(node: Node<'_>, src: &[u8]) -> Option<String> {
    let recv = node.child_by_field_name("receiver")?;
    let txt = recv.utf8_text(src).ok()?;
    static GO_RECV_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\*?\b([A-Za-z_][A-Za-z0-9_]*)\s*(?:\[[^\]]*\])?\s*\)").unwrap()
    });
    GO_RECV_RE
        .captures(txt)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
}

fn is_valid_js_ident(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
}

fn is_builtin_receiver_ident(s: &str) -> bool {
    matches!(
        s,
        "this"
            | "self"
            | "cls"
            | "super"
            | "window"
            | "document"
            | "globalThis"
            | "navigator"
            | "location"
            | "console"
            | "process"
            | "Math"
            | "JSON"
            | "Object"
            | "Array"
            | "String"
            | "Number"
            | "Boolean"
            | "Promise"
            | "Date"
            | "RegExp"
            | "Error"
            | "Map"
            | "Set"
            | "Buffer"
            | "Intl"
            | "Reflect"
            | "os"
            | "sys"
            | "fs"
            | "path"
    )
}

fn push_call_site_dedup(
    call_sites: &mut Vec<CausalCallSite>,
    line: usize,
    caller_symbol: Option<String>,
    qualifier: Option<String>,
    callee: String,
) {
    if call_sites
        .last()
        .is_some_and(|last| last.line == line && last.callee == callee)
    {
        return;
    }
    call_sites.push(CausalCallSite {
        line,
        caller_symbol,
        qualifier,
        callee,
    });
}

fn collect_destructured_pattern_identifiers(pat_node: Node<'_>, src: &[u8], out: &mut Vec<String>) {
    let k = pat_node.kind();
    if matches!(
        k,
        "shorthand_property_identifier_pattern" | "shorthand_property_identifier" | "identifier"
    ) {
        if let Ok(txt) = pat_node.utf8_text(src) {
            let clean = txt.trim();
            if is_valid_js_ident(clean) {
                out.push(clean.to_string());
            }
        }
        return;
    }
    if k == "pair_pattern" {
        if let Some(val) = pat_node.child_by_field_name("value") {
            collect_destructured_pattern_identifiers(val, src, out);
        }
        return;
    }
    if matches!(k, "assignment_pattern" | "object_assignment_pattern") {
        if let Some(left) = pat_node.child_by_field_name("left") {
            collect_destructured_pattern_identifiers(left, src, out);
        }
        return;
    }
    if k.contains("type") {
        return;
    }
    let mut cursor = pat_node.walk();
    for child in pat_node.children(&mut cursor) {
        collect_destructured_pattern_identifiers(child, src, out);
    }
}

fn classify_symbol_node_with_context(
    node: Node<'_>,
    kind: &str,
    lang: BuiltinLang,
    exported: bool,
) -> Option<CausalSymbolKind> {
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
        "variable_declarator"
            if matches!(
                lang,
                BuiltinLang::TypeScript
                    | BuiltinLang::Tsx
                    | BuiltinLang::JavaScript
                    | BuiltinLang::WebSfc
            ) =>
        {
            // Only index module-level declarations (`program` -> `lexical_declaration` / `export_statement` -> `lexical_declaration`)
            let is_top_level = node
                .parent()
                .and_then(|decl| decl.parent())
                .is_some_and(|gp| matches!(gp.kind(), "program" | "export_statement"));
            if !is_top_level {
                return None;
            }
            let name_is_ident = node
                .child_by_field_name("name")
                .is_some_and(|n| n.kind() == "identifier");
            if !name_is_ident {
                return None;
            }
            if let Some(val) = node.child_by_field_name("value") {
                if matches!(
                    val.kind(),
                    "arrow_function" | "function_expression" | "function" | "generator_function"
                ) {
                    return Some(CausalSymbolKind::Function);
                }
            }
            exported.then_some(CausalSymbolKind::Const)
        }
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
    // Only split at `{` when outside `(...)` and `<...>` so TS destructured parameters
    // (`function Page({ params }: PageProps): Promise<PageOut> {`) keep their parameter & return types!
    let mut end_byte = raw_node_txt.len();
    let mut paren_depth = 0usize;
    for (idx, ch) in raw_node_txt.char_indices() {
        match ch {
            '(' => paren_depth += 1,
            ')' => paren_depth = paren_depth.saturating_sub(1),
            '{' if paren_depth == 0 => {
                end_byte = idx;
                break;
            }
            _ => {}
        }
    }
    let head = raw_node_txt[..end_byte]
        .lines()
        .take(14)
        .collect::<Vec<_>>()
        .join(" ");
    let collapsed = head.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() > 260 {
        collapsed.chars().take(260).collect()
    } else {
        collapsed
    }
}

const BUILTIN_STD_TYPES_SKIP: &[&str] = &[
    "String",
    "Vec",
    "Option",
    "Result",
    "Box",
    "Arc",
    "Rc",
    "Mutex",
    "RwLock",
    "HashMap",
    "HashSet",
    "BTreeMap",
    "BTreeSet",
    "VecDeque",
    "Path",
    "PathBuf",
    "Cow",
    "Self",
    "Pin",
    "Future",
    "Promise",
    "Array",
    "ReadonlyArray",
    "Record",
    "Readonly",
    "Partial",
    "Required",
    "Pick",
    "Omit",
    "Exclude",
    "Extract",
    "NonNullable",
    "ReturnType",
    "Parameters",
    "InstanceType",
    "Awaited",
    "Map",
    "Set",
    "WeakMap",
    "WeakSet",
    "Date",
    "RegExp",
    "Error",
    "TypeError",
    "SyntaxError",
    "Uint8Array",
    "Buffer",
    "Response",
    "Request",
    "Headers",
    "URL",
    "URLSearchParams",
    "AbortSignal",
    "React",
    "JSX",
    "ReactNode",
    "ReactElement",
    "HTMLElement",
    "HTMLInputElement",
    "Any",
    "Dict",
    "List",
    "Tuple",
    "Optional",
    "Union",
    "Callable",
    "Sequence",
    "Iterable",
    "Mapping",
    "Context",
    "Boolean",
    "Number",
    "Object",
    "Symbol",
    "BigInt",
];

fn is_candidate_custom_type_name(t: &str, self_name: &str) -> bool {
    if t == self_name || t.len() < 2 || BUILTIN_STD_TYPES_SKIP.contains(&t) {
        return false;
    }
    let mut chars = t.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_uppercase() {
        return false;
    }
    // Exclude screaming-snake constants (`SIGN_IN_COOKIE`, `MAX_RETRY`, `API`, `URL`) while allowing 2-letter types (`Db`, `Tx`, `Id`)!
    let has_lower = t.chars().any(|c| c.is_ascii_lowercase());
    has_lower
}

fn collect_ast_type_refs(node: Node<'_>, src: &[u8], self_name: &str, out: &mut BTreeSet<String>) {
    let k = node.kind();
    if matches!(
        k,
        "type_identifier"
            | "type_annotation"
            | "generic_type"
            | "scoped_type_identifier"
            | "nested_type_identifier"
            | "field_declaration"
            | "property_signature"
            | "typed_parameter"
            | "typed_default_parameter"
    ) {
        if let Ok(txt) = node.utf8_text(src) {
            for ty in extract_capitalized_types(txt, self_name) {
                out.insert(ty);
            }
        }
    }
    if node.child_by_field_name("return_type").is_some()
        || node.child_by_field_name("type").is_some()
    {
        for field in ["type", "return_type", "result"] {
            if let Some(tn) = node.child_by_field_name(field) {
                if let Ok(txt) = tn.utf8_text(src) {
                    for ty in extract_capitalized_types(txt, self_name) {
                        out.insert(ty);
                    }
                }
            }
        }
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if !child.kind().contains("comment") {
            collect_ast_type_refs(child, src, self_name, out);
        }
    }
}

fn extract_capitalized_types(signature: &str, self_name: &str) -> Vec<String> {
    static TYPE_IDENT_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\b([A-Z][A-Za-z0-9_]{1,})\b").unwrap());
    let mut out = BTreeSet::new();
    for cap in TYPE_IDENT_RE.captures_iter(signature) {
        let t = &cap[1];
        if is_candidate_custom_type_name(t, self_name) {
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

fn code_has_dynamic_dir_load(raw_source: &str) -> bool {
    static LOAD: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"\b(?:(?:import|require)\s*\(\s*(?:[^\s'"]|['"][^'"\n]*['"]\s*\+)|(?:import_module|__import__|spec_from_file_location|run_path)\s*\()"#).unwrap()
    });
    LOAD.is_match(raw_source)
}

// A directory consumer may execute discovered modules. Include those files
// in both reverse selection and forward proof inputs. A plain directory
// reference (e.g. mkdir in a test fixture) does not imply module execution.
fn expand_directory_loads_with_flag(
    has_dynamic_load: bool,
    sources: &BTreeSet<&str>,
    assets: &mut Vec<String>,
) {
    if !has_dynamic_load || !assets.iter().any(|a| a.starts_with("dir:")) {
        return;
    }
    // The sorted index already excludes symlinks, ignored directories and
    // oversized sources. A change in file membership rebuilds these edges.
    let dirs: Vec<_> = assets
        .iter()
        .filter_map(|a| a.strip_prefix("dir:").map(|d| format!("{d}/")))
        .collect();
    for prefix in dirs {
        assets.extend(
            sources
                .range(prefix.as_str()..)
                .take_while(|p| p.starts_with(&prefix))
                .map(|p| (*p).to_owned()),
        );
    }
    assets.sort();
    assets.dedup();
}

fn extract_raw_asset_literals(lang: BuiltinLang, code: &str) -> Vec<String> {
    if lang == BuiltinLang::Rust {
        static INCLUDE_RE: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r#"include_(?:str|bytes)!\s*\(\s*"([^"]+)"\s*\)"#).unwrap()
        });
        return INCLUDE_RE
            .captures_iter(code)
            .map(|cap| cap[1].to_string())
            .collect();
    }

    if matches!(
        lang,
        BuiltinLang::TypeScript
            | BuiltinLang::Tsx
            | BuiltinLang::JavaScript
            | BuiltinLang::WebSfc
            | BuiltinLang::Python
    ) {
        static PATH_LIT_RE: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r#"['"]([A-Za-z0-9_./-]{4,160})['"]"#).unwrap());
        let mut seen_lits = BTreeSet::new();
        let mut out = Vec::new();
        for cap in PATH_LIT_RE.captures_iter(code) {
            if seen_lits.len() >= 64 {
                break;
            }
            let lit = cap.get(1).map_or("", |m| m.as_str());
            if lit.starts_with('/')
                || lit.starts_with("http")
                || (!lit.contains('/') && !has_data_or_script_ext(lit))
                || !seen_lits.insert(lit)
            {
                continue;
            }
            out.push(lit.to_string());
        }
        return out;
    }

    Vec::new()
}

fn resolve_raw_embedded_assets(
    ws_root: &Path,
    caller_rel: &str,
    lang: BuiltinLang,
    raw_lits: &[String],
    fs_idx: Option<&WorkspaceFsIndex>,
) -> Vec<String> {
    if raw_lits.is_empty() {
        return Vec::new();
    }
    let canon_ws = match fs_idx.and_then(|i| i.canon_ws.clone()) {
        Some(c) => c,
        None => {
            let Ok(c) = fs::canonicalize(ws_root) else {
                return Vec::new();
            };
            c
        }
    };
    let caller_dir = ws_root
        .join(caller_rel)
        .parent()
        .unwrap_or(ws_root)
        .to_path_buf();
    let norm_ws = fs_idx
        .map(|i| i.norm_ws.clone())
        .unwrap_or_else(|| normalize_lexically(ws_root));
    let mut assets = BTreeSet::new();

    if lang == BuiltinLang::Rust {
        for lit in raw_lits {
            record_confined_asset_candidate_with_fs(
                &norm_ws,
                &canon_ws,
                &caller_dir.join(lit),
                fs_idx,
                &mut assets,
            );
        }
        return assets.into_iter().collect();
    }

    for lit in raw_lits {
        for base in [ws_root, caller_dir.as_path()] {
            if record_confined_asset_candidate_with_fs(
                &norm_ws,
                &canon_ws,
                &base.join(lit),
                fs_idx,
                &mut assets,
            ) {
                break;
            }
        }
    }

    assets.into_iter().collect()
}

fn has_data_or_script_ext(lit: &str) -> bool {
    matches!(
        lit.rsplit_once('.').map(|(_, e)| e),
        Some("json" | "sql" | "toml" | "yaml" | "yml" | "graphql" | "wasm" | "csv")
    )
}

fn record_confined_asset_candidate_with_fs(
    norm_ws: &Path,
    canon_ws: &Path,
    raw_cand: &Path,
    fs_idx: Option<&WorkspaceFsIndex>,
    assets: &mut BTreeSet<String>,
) -> bool {
    let cand = normalize_lexically(raw_cand);
    let Ok(rel_path) = cand.strip_prefix(norm_ws) else {
        return false;
    };
    let rel = rel_path.to_string_lossy().replace('\\', "/");
    if rel.is_empty() || rel.split('/').any(is_ignored_workspace_dir) {
        return false;
    }

    if let Some(idx) = fs_idx {
        if idx.files_set.contains(&rel) {
            assets.insert(rel);
            return true;
        }
        if !idx.has_symlinks {
            if idx.dirs_set.contains(&rel) && rel.contains('/') {
                let mut files = Vec::new();
                for sub_rel in idx.files_under_prefix(&rel) {
                    let rest = &sub_rel[rel.len() + 1..];
                    if !rest.contains('/') {
                        if files.len() > 24 {
                            return false;
                        }
                        files.push(sub_rel.clone());
                    }
                }
                if !files.is_empty() {
                    assets.insert(format!("dir:{rel}"));
                    assets.extend(files);
                    return true;
                }
            }
            return false;
        }
    }

    let Ok(meta) = fs::symlink_metadata(&cand) else {
        return false;
    };
    if meta.file_type().is_symlink() {
        return false;
    }
    // Enforce full `fs::canonicalize` boundary check so intermediate symlinked directories can NEVER escape `ws_root`!
    let Ok(canon_cand) = fs::canonicalize(&cand) else {
        return false;
    };
    if !canon_cand.starts_with(canon_ws) {
        return false;
    }
    if meta.is_file() {
        assets.insert(rel);
        return true;
    }
    // Small nested directories (e.g. `'worker/migrations'` containing SQL files), capped strictly at <=24 entries!
    if meta.is_dir() && rel.contains('/') {
        let Ok(rd) = fs::read_dir(&cand) else {
            return false;
        };
        let mut files = Vec::new();
        for entry in rd.flatten() {
            if files.len() > 24 {
                return false;
            }
            if let Ok(ft) = entry.file_type() {
                if ft.is_file() && !ft.is_symlink() {
                    let ep = entry.path();
                    if fs::canonicalize(&ep).is_ok_and(|c| c.starts_with(canon_ws)) {
                        if let Ok(sub_rel) = normalize_lexically(&ep).strip_prefix(norm_ws) {
                            files.push(sub_rel.to_string_lossy().replace('\\', "/"));
                        }
                    }
                }
            }
        }
        if !files.is_empty() {
            assets.insert(format!("dir:{rel}"));
            assets.extend(files);
            return true;
        }
    }
    false
}

fn extract_rs_idents_before_colon2(code: &str) -> Vec<String> {
    let bytes = code.as_bytes();
    let mut out = BTreeSet::new();
    let mut i = 1usize;
    while i + 1 < bytes.len() {
        if bytes[i] == b':' && bytes[i + 1] == b':' {
            let end = i;
            let mut start = end;
            while start > 0 {
                let b = bytes[start - 1];
                if b.is_ascii_alphanumeric() || b == b'_' {
                    start -= 1;
                } else {
                    break;
                }
            }
            if start < end {
                if let Ok(ident) = std::str::from_utf8(&bytes[start..end]) {
                    if !matches!(ident, "crate" | "super" | "self" | "Self" | "std" | "core") {
                        out.insert(ident.to_string());
                    }
                }
            }
            i += 2;
        } else {
            i += 1;
        }
    }
    out.into_iter().collect()
}

fn extract_raw_rebind_data(
    lang: BuiltinLang,
    comment_masked_code: &str,
    effective_code: &str,
    raw_source: &str,
    tree_present: bool,
) -> RawCausalRebind {
    let mut r = RawCausalRebind {
        lang_tag: builtin_lang_to_tag(lang),
        has_caller_targets: tree_present && lang != BuiltinLang::WebSfc,
        has_dynamic_dir_load: code_has_dynamic_dir_load(raw_source),
        raw_asset_lits: extract_raw_asset_literals(lang, effective_code),
        raw_caller_imports: if tree_present && lang != BuiltinLang::WebSfc {
            extract_raw_caller_imports(lang, comment_masked_code)
        } else {
            Vec::new()
        },
        ..Default::default()
    };

    match lang {
        BuiltinLang::Rust => {
            static MOD_DECL_RE: LazyLock<Regex> = LazyLock::new(|| {
                Regex::new(r"(?m)^\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+([A-Za-z0-9_]+)\s*;").unwrap()
            });
            for cap in MOD_DECL_RE.captures_iter(comment_masked_code) {
                r.rs_mods.push(cap[1].to_string());
            }
            static USE_STMT_RE: LazyLock<Regex> = LazyLock::new(|| {
                Regex::new(r"(?ms)^\s*(?:pub(?:\([^)]*\))?\s+)?use\s+([^;]+);").unwrap()
            });
            for cap in USE_STMT_RE.captures_iter(comment_masked_code) {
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
                    r.rs_uses.push(RawRsUseSpec {
                        module_segs: module_segs.iter().map(|s| (*s).to_string()).collect(),
                        exported_sym: exported_sym.to_string(),
                        local_sym: local_sym.to_string(),
                    });
                }
            }
            r.rs_colon_idents = extract_rs_idents_before_colon2(comment_masked_code);
            r.rs_has_cargo_bin_exe = comment_masked_code.contains("CARGO_BIN_EXE_");
        }
        BuiltinLang::TypeScript
        | BuiltinLang::Tsx
        | BuiltinLang::JavaScript
        | BuiltinLang::WebSfc => {
            static TS_IMPORT_RE: LazyLock<Regex> = LazyLock::new(|| {
                Regex::new(
                    r#"(?m)(?:import|export)\s+(?:type\s+)?(?:(?:([A-Za-z0-9_$]+)\s*,\s*)?(?:\{([^}]+)\}|\*(?:\s+as\s+([A-Za-z0-9_$]+))?|([A-Za-z0-9_$]+))\s+from\s+)?['"]([^'"]+)['"]"#,
                )
                .unwrap()
            });
            for cap in TS_IMPORT_RE.captures_iter(comment_masked_code) {
                let spec = cap[5].to_string();
                let lead_default = cap.get(1).map(|m| m.as_str().to_string());
                let kind = if let Some(named) = cap.get(2) {
                    let mut items = Vec::new();
                    for part in named.as_str().split(',') {
                        let clean = part.trim().trim_start_matches("type ").trim();
                        if clean.is_empty() {
                            continue;
                        }
                        let (orig, local) = clean
                            .split_once(" as ")
                            .map_or((clean, clean), |(o, l)| (o.trim(), l.trim()));
                        items.push((orig.to_string(), local.to_string()));
                    }
                    RawTsBindingKind::Named(items)
                } else if let Some(ns) = cap.get(3) {
                    RawTsBindingKind::Namespace(ns.as_str().to_string())
                } else if let Some(def) = cap.get(4) {
                    RawTsBindingKind::Default(def.as_str().to_string())
                } else {
                    RawTsBindingKind::SideEffect
                };
                r.ts_imports.push(RawTsImportSpec {
                    spec,
                    lead_default,
                    kind,
                });
            }
            static TS_CJS_DYN_RE: LazyLock<Regex> = LazyLock::new(|| {
                Regex::new(r#"\b(?:require|import)\s*\(\s*['"]([^'"]+)['"]\s*\)"#).unwrap()
            });
            for cap in TS_CJS_DYN_RE.captures_iter(comment_masked_code) {
                r.ts_cjs_specs.push(cap[1].to_string());
            }
            static API_FETCH_RE: LazyLock<Regex> = LazyLock::new(|| {
                Regex::new(r#"\b(?:fetch|axios(?:\.[a-z]+)?)\s*\(\s*[`'"](/api/[A-Za-z0-9_./-]+)"#)
                    .unwrap()
            });
            for cap in API_FETCH_RE.captures_iter(comment_masked_code) {
                r.ts_api_paths
                    .push(cap[1].trim_end_matches('/').to_string());
            }
        }
        BuiltinLang::Python => {
            static PY_FROM_RE: LazyLock<Regex> = LazyLock::new(|| {
                Regex::new(
                    r"(?ms)^[ \t]*from[ \t]+([A-Za-z0-9_.]+)[ \t]+import[ \t]+(?:\(([^)]*)\)|([^\r\n#]+))",
                )
                .unwrap()
            });
            for cap in PY_FROM_RE.captures_iter(comment_masked_code) {
                let spec = cap[1].to_string();
                let raw_list = cap
                    .get(2)
                    .or_else(|| cap.get(3))
                    .map(|m| m.as_str())
                    .unwrap_or("");
                let cleaned_list: String = raw_list
                    .lines()
                    .map(|l| l.split('#').next().unwrap_or(""))
                    .collect::<Vec<_>>()
                    .join(" ");
                let mut items = Vec::new();
                for part in cleaned_list.split(',') {
                    let clean = part.trim().trim_matches(['(', ')', '\\']);
                    if clean.is_empty() {
                        continue;
                    }
                    let (orig, local) = clean
                        .split_once(" as ")
                        .map_or((clean, clean), |(o, l)| (o.trim(), l.trim()));
                    items.push((orig.to_string(), local.to_string()));
                }
                r.py_froms.push(RawPyFromSpec { spec, items });
            }
            static PY_PLAIN_IMPORT_RE: LazyLock<Regex> = LazyLock::new(|| {
                Regex::new(r"(?m)^[ \t]*import[ \t]+([A-Za-z0-9_., \t]+)").unwrap()
            });
            for cap in PY_PLAIN_IMPORT_RE.captures_iter(comment_masked_code) {
                for part in cap[1].split(',') {
                    let clean = part.trim();
                    if clean.is_empty() {
                        continue;
                    }
                    let (mod_spec, local) = clean
                        .split_once(" as ")
                        .map_or((clean, clean), |(m, l)| (m.trim(), l.trim()));
                    r.py_plains.push((mod_spec.to_string(), local.to_string()));
                }
            }
        }
        BuiltinLang::Go => {
            static GO_IMP_RE: LazyLock<Regex> = LazyLock::new(|| {
                Regex::new(r#"(?m)^[ \t]*(?:import[ \t]+)?(?:([A-Za-z0-9_]+)[ \t]+)?"([^"]+)""#)
                    .unwrap()
            });
            for cap in GO_IMP_RE.captures_iter(comment_masked_code) {
                let spec = &cap[2];
                let alias = cap
                    .get(1)
                    .map(|m| m.as_str().to_string())
                    .unwrap_or_else(|| spec.rsplit('/').next().unwrap_or(spec).to_string());
                r.go_imports.push((spec.to_string(), alias));
            }
        }
    }
    r
}

#[allow(clippy::too_many_arguments)]
fn resolve_raw_file_imports(
    ws_root: &Path,
    caller_rel: &str,
    lang: BuiltinLang,
    rebind: &RawCausalRebind,
    report: &PolyglotScanReport,
    ts_aliases: &HashMap<String, TsPathAliases>,
    rust_packages: &[RustPackageMeta],
    fs_idx: Option<&WorkspaceFsIndex>,
) -> Vec<ResolvedImportEdge> {
    let mut edges = BTreeSet::new();

    match lang {
        BuiltinLang::Rust => {
            resolve_raw_rust_imports_and_mods(
                ws_root,
                caller_rel,
                rebind,
                rust_packages,
                fs_idx,
                &mut edges,
            );
        }
        BuiltinLang::TypeScript
        | BuiltinLang::Tsx
        | BuiltinLang::JavaScript
        | BuiltinLang::WebSfc => {
            for imp in &rebind.ts_imports {
                let Some(target_file) = resolve_import_target_with_fs(
                    ws_root, caller_rel, lang, &imp.spec, report, ts_aliases, fs_idx,
                ) else {
                    continue;
                };
                if let Some(lead_def) = &imp.lead_default {
                    edges.insert(ResolvedImportEdge {
                        local_name: lead_def.clone(),
                        exported_name: "default".to_string(),
                        target_file: target_file.clone(),
                    });
                }
                match &imp.kind {
                    RawTsBindingKind::Named(items) => {
                        for (orig, local) in items {
                            edges.insert(ResolvedImportEdge {
                                local_name: local.clone(),
                                exported_name: orig.clone(),
                                target_file: target_file.clone(),
                            });
                        }
                    }
                    RawTsBindingKind::Namespace(ns) => {
                        edges.insert(ResolvedImportEdge {
                            local_name: ns.clone(),
                            exported_name: "*".to_string(),
                            target_file,
                        });
                    }
                    RawTsBindingKind::Default(def) => {
                        edges.insert(ResolvedImportEdge {
                            local_name: def.clone(),
                            exported_name: "default".to_string(),
                            target_file,
                        });
                    }
                    RawTsBindingKind::SideEffect => {
                        edges.insert(ResolvedImportEdge {
                            local_name: "*".to_string(),
                            exported_name: "*".to_string(),
                            target_file,
                        });
                    }
                }
            }
            for cjs_spec in &rebind.ts_cjs_specs {
                if let Some(target_file) = resolve_import_target_with_fs(
                    ws_root, caller_rel, lang, cjs_spec, report, ts_aliases, fs_idx,
                ) {
                    edges.insert(ResolvedImportEdge {
                        local_name: "*".to_string(),
                        exported_name: "*".to_string(),
                        target_file,
                    });
                }
            }
            for api_path in &rebind.ts_api_paths {
                if let Some(route_rel) =
                    resolve_implicit_api_route_file_with_fs(ws_root, api_path, fs_idx)
                {
                    if route_rel != caller_rel {
                        edges.insert(ResolvedImportEdge {
                            local_name: "fetch".to_string(),
                            exported_name: "*".to_string(),
                            target_file: route_rel,
                        });
                    }
                }
            }
        }
        BuiltinLang::Python => {
            for pf in &rebind.py_froms {
                let pkg_target = resolve_import_target_with_fs(
                    ws_root, caller_rel, lang, &pf.spec, report, ts_aliases, fs_idx,
                );
                for (orig, local) in &pf.items {
                    let sub_spec = if pf.spec.ends_with('.') {
                        format!("{}{orig}", pf.spec)
                    } else {
                        format!("{}.{orig}", pf.spec)
                    };
                    if let Some(sub_file) = resolve_import_target_with_fs(
                        ws_root, caller_rel, lang, &sub_spec, report, ts_aliases, fs_idx,
                    ) {
                        edges.insert(ResolvedImportEdge {
                            local_name: local.clone(),
                            exported_name: "*".to_string(),
                            target_file: sub_file,
                        });
                    }
                    if let Some(target_file) = &pkg_target {
                        edges.insert(ResolvedImportEdge {
                            local_name: local.clone(),
                            exported_name: orig.clone(),
                            target_file: target_file.clone(),
                        });
                    }
                }
            }
            for (mod_spec, local) in &rebind.py_plains {
                if let Some(target_file) = resolve_import_target_with_fs(
                    ws_root, caller_rel, lang, mod_spec, report, ts_aliases, fs_idx,
                ) {
                    edges.insert(ResolvedImportEdge {
                        local_name: local.clone(),
                        exported_name: "*".to_string(),
                        target_file,
                    });
                }
            }
        }
        BuiltinLang::Go => {
            for (spec, alias) in &rebind.go_imports {
                if let Some(target_dir) = resolve_import_target_with_fs(
                    ws_root, caller_rel, lang, spec, report, ts_aliases, fs_idx,
                ) {
                    edges.insert(ResolvedImportEdge {
                        local_name: alias.clone(),
                        exported_name: "*".to_string(),
                        target_file: target_dir,
                    });
                }
            }
        }
    }

    edges.into_iter().collect()
}

fn resolve_raw_rust_imports_and_mods(
    ws_root: &Path,
    caller_rel: &str,
    rebind: &RawCausalRebind,
    rust_packages: &[RustPackageMeta],
    fs_idx: Option<&WorkspaceFsIndex>,
    edges: &mut BTreeSet<ResolvedImportEdge>,
) {
    let norm_ws = fs_idx
        .map(|i| i.norm_ws.clone())
        .unwrap_or_else(|| normalize_lexically(ws_root));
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
    let mod_base_dir = if matches!(caller_stem, "lib" | "main" | "mod") {
        caller_dir.to_path_buf()
    } else {
        caller_dir.join(caller_stem)
    };
    for mname in &rebind.rs_mods {
        for cand in [
            mod_base_dir.join(format!("{mname}.rs")),
            mod_base_dir.join(mname).join("mod.rs"),
        ] {
            let Ok(rel_p) = normalize_lexically(&cand)
                .strip_prefix(&norm_ws)
                .map(|p| p.to_string_lossy().replace('\\', "/"))
            else {
                continue;
            };
            let exists = match fs_idx {
                Some(idx) => idx.contains_file(ws_root, &rel_p),
                None => cand.is_file(),
            };
            if exists {
                edges.insert(ResolvedImportEdge {
                    local_name: mname.clone(),
                    exported_name: "*".to_string(),
                    target_file: rel_p,
                });
                break;
            }
        }
    }

    // 2. `use ...;` statements
    for u in &rebind.rs_uses {
        let seg_refs: Vec<&str> = u.module_segs.iter().map(String::as_str).collect();
        if let Some(target_file) = resolve_rust_module_segments(
            ws_root,
            &norm_ws,
            caller_dir,
            caller_stem,
            &own_src_dir,
            rust_packages,
            &seg_refs,
            &u.exported_sym,
            fs_idx,
        ) {
            edges.insert(ResolvedImportEdge {
                local_name: u.local_sym.clone(),
                exported_name: u.exported_sym.clone(),
                target_file,
            });
        }
    }

    // 3. Detect inline qualified crate references (`other_crate::foo()` without `use`) + integration test binary refs
    for pkg in rust_packages {
        if owning_pkg.is_some_and(|own| own.name == pkg.name) {
            continue;
        }
        if rebind
            .rs_colon_idents
            .iter()
            .any(|id| id.ends_with(&pkg.norm_name))
        {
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
            rebind.rs_has_cargo_bin_exe
                || rebind
                    .rs_colon_idents
                    .iter()
                    .any(|id| id.ends_with(&pkg.norm_name))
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

#[allow(clippy::too_many_arguments)]
fn resolve_rust_module_segments(
    ws_root: &Path,
    norm_ws: &Path,
    caller_dir: &Path,
    caller_stem: &str,
    own_src_dir: &Path,
    rust_packages: &[RustPackageMeta],
    module_segs: &[&str],
    exported_sym: &str,
    fs_idx: Option<&WorkspaceFsIndex>,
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
        let rel = normalize_lexically(cand)
            .strip_prefix(norm_ws)
            .ok()
            .map(|p| p.to_string_lossy().replace('\\', "/"))?;
        let exists = match fs_idx {
            Some(idx) => idx.contains_file(ws_root, &rel),
            None => cand.is_file(),
        };
        exists.then_some(rel)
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

    #[test]
    fn commented_out_imports_never_create_false_causal_edges_and_sfc_tsx_parses_cleanly() {
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path();

        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("package.json"), r#"{"name":"demo"}"#).unwrap();
        fs::write(
            root.join("src/dead_dep.ts"),
            "export function ghost() { return 1; }\n",
        )
        .unwrap();
        fs::write(
            root.join("src/real_dep.ts"),
            "export function activeHelper() { return 2; }\n",
        )
        .unwrap();
        fs::write(
            root.join("src/consumer.ts"),
            "// import { ghost } from './dead_dep';\n/* import './dead_dep'; */\nimport { activeHelper } from './real_dep';\nexport const v = activeHelper();\n",
        )
        .unwrap();
        fs::write(
            root.join("src/Badge.vue"),
            "<script lang=\"tsx\">\nimport { activeHelper } from './real_dep';\nexport function renderBadge() {\n  return <div class=\"badge\">{activeHelper()}</div>;\n}\n</script>\n",
        )
        .unwrap();
        fs::write(
            root.join("src/Hero.astro"),
            "---\nimport { activeHelper } from './real_dep';\nexport function heroView() {\n  return <section>{activeHelper()}</section>;\n}\n---\n<main />\n",
        )
        .unwrap();

        // Also test Rust doc-comment `/// use ...`
        fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"demo-rs\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        fs::write(root.join("src/unused.rs"), "pub fn old() {}\n").unwrap();
        fs::write(
            root.join("src/lib.rs"),
            "pub mod unused;\n/// Example:\n/// use crate::unused::old;\npub fn live() -> i32 { 42 }\n",
        )
        .unwrap();

        let graph = CausalWorkspaceGraph::build(root);

        let consumer = graph.files.get("src/consumer.ts").unwrap();
        assert!(
            !consumer
                .imports
                .iter()
                .any(|imp| imp.target_file == "src/dead_dep.ts"),
            "commented-out TS imports must not pollute causal edges: {:?}",
            consumer.imports
        );
        assert!(consumer
            .imports
            .iter()
            .any(|imp| imp.target_file == "src/real_dep.ts"));

        let rs_lib = graph.files.get("src/lib.rs").unwrap();
        assert!(
            !rs_lib
                .imports
                .iter()
                .any(|imp| imp.target_file == "src/unused.rs" && imp.exported_name == "old"),
            "Rust doc-comment `/// use ...` must not create fake symbol import edge: {:?}",
            rs_lib.imports
        );

        let vue_node = graph.files.get("src/Badge.vue").unwrap();
        assert!(
            vue_node.symbols.iter().any(|s| s.name == "renderBadge"),
            "Vue <script lang=\"tsx\"> must extract TSX function symbol: {:?}",
            vue_node.symbols
        );
        assert!(vue_node
            .call_sites
            .iter()
            .any(|c| c.callee == "activeHelper"));

        let astro_node = graph.files.get("src/Hero.astro").unwrap();
        assert!(
            astro_node.symbols.iter().any(|s| s.name == "heroView"),
            "Astro TSX frontmatter must extract function symbol: {:?}",
            astro_node.symbols
        );
    }

    #[test]
    fn incremental_refresh_zero_change_and_topology_rebind_match_fresh_build_identically() {
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path();

        fs::create_dir_all(root.join("src/feature")).unwrap();
        fs::create_dir_all(root.join("src/app/api/pay")).unwrap();
        fs::create_dir_all(root.join("worker/migrations")).unwrap();
        fs::write(root.join("package.json"), r#"{"name":"rebind-demo"}"#).unwrap();
        fs::write(
            root.join("tsconfig.json"),
            r#"{"compilerOptions":{"baseUrl":".","paths":{"@/*":["./src/*"]}}}"#,
        )
        .unwrap();
        fs::write(
            root.join("src/feature.ts"),
            "export function runFeature() { return 'file'; }\n",
        )
        .unwrap();
        fs::write(
            root.join("worker/migrations/001.sql"),
            "CREATE TABLE t(id INT);\n",
        )
        .unwrap();
        fs::write(
            root.join("src/consumer.ts"),
            "import { runFeature } from '@/feature';\nimport 'react';\nconst sqlDir = 'worker/migrations';\nexport async function go() { await fetch('/api/pay'); return runFeature(); }\n",
        )
        .unwrap();

        let mut inc = CausalWorkspaceGraph::build(root);
        // 1. 0-change fast path returns 0
        assert_eq!(inc.refresh_incremental(root), 0);

        // 2. +1 file: add Next.js implicit route `src/app/api/pay/route.ts` and new SQL asset `002.sql`
        // WITHOUT modifying `src/consumer.ts`!
        fs::write(
            root.join("src/app/api/pay/route.ts"),
            "export async function POST() { return new Response('ok'); }\n",
        )
        .unwrap();
        fs::write(
            root.join("worker/migrations/002.sql"),
            "ALTER TABLE t ADD COLUMN name TEXT;\n",
        )
        .unwrap();
        assert!(inc.refresh_incremental(root) > 0);
        let fresh_after_add = CausalWorkspaceGraph::build(root);
        assert_eq!(inc.reverse_importers, fresh_after_add.reverse_importers);
        assert_eq!(inc.asset_embedders, fresh_after_add.asset_embedders);
        for (k, node) in &fresh_after_add.files {
            let inc_node = &inc.files[k];
            assert_eq!(inc_node.imports, node.imports, "imports mismatch on {k}");
            assert_eq!(
                inc_node.caller_targets, node.caller_targets,
                "caller_targets mismatch on {k}"
            );
            assert_eq!(
                inc_node.embedded_assets, node.embedded_assets,
                "embedded_assets mismatch on {k}"
            );
        }

        // 3. Remove `src/feature.ts` and add `src/feature/index.ts` (barrel replacement!)
        // WITHOUT modifying `src/consumer.ts`!
        fs::remove_file(root.join("src/feature.ts")).unwrap();
        fs::write(
            root.join("src/feature/index.ts"),
            "export function runFeature() { return 'barrel'; }\n",
        )
        .unwrap();
        assert!(inc.refresh_incremental(root) > 0);
        let fresh_after_barrel = CausalWorkspaceGraph::build(root);
        assert_eq!(inc.reverse_importers, fresh_after_barrel.reverse_importers);
        assert_eq!(
            inc.files["src/consumer.ts"].imports,
            fresh_after_barrel.files["src/consumer.ts"].imports
        );
        assert_eq!(
            inc.files["src/consumer.ts"].caller_targets,
            fresh_after_barrel.files["src/consumer.ts"].caller_targets
        );

        // 4. Delete `src/app/api/pay/route.ts` (-1 file!) WITHOUT modifying `src/consumer.ts`
        fs::remove_file(root.join("src/app/api/pay/route.ts")).unwrap();
        assert!(inc.refresh_incremental(root) > 0);
        let fresh_after_del = CausalWorkspaceGraph::build(root);
        assert_eq!(inc.reverse_importers, fresh_after_del.reverse_importers);
        assert_eq!(
            inc.files["src/consumer.ts"].imports,
            fresh_after_del.files["src/consumer.ts"].imports
        );
    }
}
