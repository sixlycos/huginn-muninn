#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::LazyLock;

use aho_corasick::AhoCorasick;
use muninn_protocol::{CallerBreak, PolyglotScanReport};
use regex::Regex;
use tree_sitter::Node;

use crate::autosense::scan_workspace_topology;
use crate::languages::{is_ignored_workspace_dir, parse_tree_and_mask, BuiltinLang};
use crate::resolver::{
    load_tsconfig_aliases, resolve_import_target_with_fs, TsPathAliases, WorkspaceFsIndex,
};

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ExportSig {
    pub name: String,
    pub min_arity: usize,
    pub max_arity: Option<usize>, // None = variadic / unbounded (`...args`, `*args`)
    pub line: usize,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ImportBinding {
    pub target_path: String, // exact ws-relative file path (or `dir:<rel>` for Go package)
    pub exported_name: String, // `*` for namespace import (`import * as ns` / Go pkg)
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct CallSite {
    pub qualifier: Option<String>,
    pub callee: String,
    pub arg_count: usize,
    pub has_spread: bool,
    pub line: usize,
    pub col: usize,
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct FileIndex {
    pub exports: HashMap<String, ExportSig>,
    pub imports: HashMap<String, ImportBinding>, // key = local identifier in caller file
    pub calls: Vec<CallSite>,
}

/// Fast single-file Tree-sitter export signature comparison (0 directory walks!).
/// Returns `true` when `old_source` and `new_source` expose the exact same exported symbol
/// names and `(min_arity, max_arity)` bounds, so this edit cannot break downstream callers.
pub fn exports_signatures_unchanged(file_path: &Path, old_source: &str, new_source: &str) -> bool {
    let Some(lang) = BuiltinLang::from_path(file_path) else {
        return true;
    };
    let old_exports = parse_exports_only(file_path, lang, old_source);
    let new_exports = parse_exports_only(file_path, lang, new_source);
    if old_exports.len() != new_exports.len() {
        return false;
    }
    old_exports.iter().all(|(name, old_sig)| {
        new_exports.get(name).is_some_and(|new_sig| {
            old_sig.min_arity == new_sig.min_arity && old_sig.max_arity == new_sig.max_arity
        })
    })
}

pub fn imports_lines_unchanged(old_source: &str, new_source: &str) -> bool {
    fn extract_import_skeleton(s: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut multi_paren_depth = 0usize;
        let mut multi_brace_depth = 0usize;
        for raw_line in s.lines() {
            let l = raw_line.trim();
            if l.is_empty() || l.starts_with("//") || l.starts_with('#') {
                continue;
            }
            let in_block = multi_paren_depth > 0 || multi_brace_depth > 0;
            let starts_imp = l.starts_with("import ")
                || l.starts_with("import(")
                || l.starts_with("import{")
                || l.starts_with("from ")
                || l.starts_with("use ")
                || l.starts_with("pub use ")
                || (l.starts_with("pub(") && l.contains(") use "))
                || l.starts_with("mod ")
                || l.starts_with("pub mod ")
                || (l.starts_with("pub(") && l.contains(") mod "))
                || l.starts_with("export ")
                || l.contains("require(")
                || l.contains("import(");
            if in_block || starts_imp {
                out.push(l.to_string());
                for ch in l.chars() {
                    match ch {
                        '(' => multi_paren_depth += 1,
                        ')' => multi_paren_depth = multi_paren_depth.saturating_sub(1),
                        '{' => multi_brace_depth += 1,
                        '}' => multi_brace_depth = multi_brace_depth.saturating_sub(1),
                        _ => {}
                    }
                }
                if l.ends_with(';') && multi_paren_depth == 0 {
                    multi_brace_depth = 0;
                }
            }
        }
        out
    }
    extract_import_skeleton(old_source) == extract_import_skeleton(new_source)
}

fn parse_exports_only(
    file_path: &Path,
    lang: BuiltinLang,
    raw_source: &str,
) -> HashMap<String, ExportSig> {
    let (parsed, Some(tree)) = parse_tree_and_mask(file_path, raw_source) else {
        return HashMap::new();
    };
    let code = &parsed.effective_code;
    let mut exports = HashMap::new();
    let mut local_fns = HashMap::new();
    let mut calls = Vec::new();
    extract_ast_exports_and_calls(
        tree.root_node(),
        code.as_bytes(),
        lang,
        false,
        false,
        &mut exports,
        &mut local_fns,
        &mut calls,
    );
    exports
}

fn package_tag(rel: &str) -> String {
    format!("dir:{}", rel.rsplit_once('/').map_or("", |(dir, _)| dir))
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) enum RawCallerImport {
    Ts {
        local: String,
        exported: String,
        spec: String,
    },
    Py {
        spec: String,
        items: Vec<(String, String)>,
    },
    Rs {
        local: String,
        exported: String,
        primary: String,
        fallback: String,
    },
    Go {
        alias: String,
        spec: String,
    },
}

struct CallerPrefilter {
    disabled: bool,
    bypass_exact: HashSet<String>,
    bypass_same_dirs: HashSet<String>,
    bypass_dir_prefixes: Vec<String>,
    automaton: Option<AhoCorasick>,
}

impl CallerPrefilter {
    fn build(
        ws_root: &Path,
        raw_edited: &[String],
        report: &PolyglotScanReport,
        ts_aliases: &HashMap<String, TsPathAliases>,
        fs_idx: &WorkspaceFsIndex,
    ) -> Self {
        if raw_edited.is_empty() {
            return Self {
                disabled: false,
                bypass_exact: HashSet::new(),
                bypass_same_dirs: HashSet::new(),
                bypass_dir_prefixes: Vec::new(),
                automaton: None,
            };
        }

        let mut disabled = false;
        let mut bypass_exact = HashSet::with_capacity(raw_edited.len());
        let mut bypass_same_dirs = HashSet::new();
        let mut bypass_dir_prefixes = Vec::new();
        let mut patterns = std::collections::BTreeSet::new();

        for t in raw_edited {
            bypass_exact.insert(t.clone());
            let (t_dir, t_file) = t.rsplit_once('/').unwrap_or(("", t.as_str()));
            let (t_stem, t_ext) = t_file.rsplit_once('.').unwrap_or((t_file, ""));
            if t_stem.is_empty() {
                disabled = true;
                break;
            }
            patterns.insert(t_stem.to_string());

            let is_barrel = matches!(t_stem, "index" | "__init__" | "mod" | "lib" | "main");
            if is_barrel {
                if t_dir.is_empty() {
                    disabled = true;
                    break;
                }
                bypass_dir_prefixes.push(format!("{t_dir}/"));
                let parent_seg = t_dir.rsplit('/').next().unwrap_or(t_dir);
                if !parent_seg.is_empty() {
                    patterns.insert(parent_seg.to_string());
                }
            }

            if t_ext.eq_ignore_ascii_case("rs") {
                let t_no_ext = t.strip_suffix(".rs").unwrap_or(t);
                bypass_dir_prefixes.push(format!("{t_no_ext}/"));
                if t_stem == "lib" {
                    let crate_dir_rel = t_dir.strip_suffix("/src").unwrap_or(t_dir);
                    if !crate_dir_rel.is_empty() {
                        let cseg = crate_dir_rel.rsplit('/').next().unwrap_or(crate_dir_rel);
                        if !cseg.is_empty() {
                            patterns.insert(cseg.to_string());
                            patterns.insert(cseg.replace('-', "_"));
                        }
                    }
                    let manifest_path = if crate_dir_rel.is_empty() {
                        ws_root.join("Cargo.toml")
                    } else {
                        ws_root.join(crate_dir_rel).join("Cargo.toml")
                    };
                    if let Ok(raw_toml) = fs::read_to_string(&manifest_path) {
                        if let Ok(val) = toml::from_str::<toml::Value>(&raw_toml) {
                            if let Some(pkg_name) = val
                                .get("package")
                                .and_then(|p| p.get("name"))
                                .and_then(|n| n.as_str())
                            {
                                patterns.insert(pkg_name.to_string());
                                patterns.insert(pkg_name.replace('-', "_"));
                            }
                        }
                    }
                }
            }

            if t_ext.eq_ignore_ascii_case("go") {
                bypass_same_dirs.insert(t_dir.to_string());
                if t_dir.is_empty() {
                    let mut found_mod = false;
                    for gz in report
                        .zones
                        .iter()
                        .filter(|z| z.ecosystem == "go" && z.rel_root.is_empty())
                    {
                        if let Some(gm) = gz.go_module.as_deref().filter(|s| !s.is_empty()) {
                            patterns.insert(gm.to_string());
                            found_mod = true;
                        }
                    }
                    if !found_mod {
                        disabled = true;
                        break;
                    }
                } else {
                    let pseg = t_dir.rsplit('/').next().unwrap_or(t_dir);
                    if !pseg.is_empty() {
                        patterns.insert(pseg.to_string());
                    }
                    for gz in report
                        .zones
                        .iter()
                        .filter(|z| z.ecosystem == "go" && z.rel_root == t_dir)
                    {
                        if let Some(gm) = gz.go_module.as_deref().filter(|s| !s.is_empty()) {
                            patterns.insert(gm.to_string());
                        }
                    }
                }
            }

            let t_no_ext = t.rsplit_once('.').map_or(t.as_str(), |(s, _)| s);
            let t_barrel_dir = is_barrel.then_some(t_dir);
            for aliases in ts_aliases.values() {
                for (pref, target_base) in &aliases.mappings {
                    if pref.is_empty() {
                        continue;
                    }
                    if let Some(tb_rel) = fs_idx.path_to_rel_str(target_base) {
                        let overlaps_without_stem = tb_rel == *t
                            || tb_rel == t_no_ext
                            || t_barrel_dir.is_some_and(|d| tb_rel == d)
                            || tb_rel.starts_with(t_no_ext)
                            || (!tb_rel.is_empty()
                                && t_no_ext.starts_with(&tb_rel)
                                && !t_no_ext[tb_rel.len()..].contains('/'));
                        if overlaps_without_stem {
                            patterns.insert(pref.clone());
                        }
                    }
                }
            }
        }

        let automaton = if disabled || patterns.is_empty() {
            None
        } else {
            let pat_vec: Vec<String> = patterns.into_iter().collect();
            match AhoCorasick::builder()
                .ascii_case_insensitive(true)
                .build(&pat_vec)
            {
                Ok(ac) => Some(ac),
                Err(_) => {
                    disabled = true;
                    None
                }
            }
        };

        Self {
            disabled,
            bypass_exact,
            bypass_same_dirs,
            bypass_dir_prefixes,
            automaton,
        }
    }

    #[inline]
    fn bypasses_content_scan(&self, rel: &str) -> bool {
        if self.disabled || self.bypass_exact.contains(rel) {
            return true;
        }
        if !self.bypass_same_dirs.is_empty() && rel.ends_with(".go") {
            let dir = rel.rsplit_once('/').map_or("", |(d, _)| d);
            if self.bypass_same_dirs.contains(dir) {
                return true;
            }
        }
        self.bypass_dir_prefixes
            .iter()
            .any(|pref| rel.starts_with(pref.as_str()))
    }

    #[inline]
    fn matches_source(&self, rel: &str, raw_source: &str) -> bool {
        if self.bypasses_content_scan(rel) {
            return true;
        }
        match &self.automaton {
            Some(ac) => ac.is_match(raw_source.as_bytes()),
            None => false,
        }
    }
}

fn collect_edit_scan_sources_and_fs(
    ws_root: &Path,
    mut budget: usize,
) -> (Vec<(String, std::path::PathBuf)>, WorkspaceFsIndex) {
    let mut sources = Vec::new();
    let mut all_files = Vec::new();
    let mut dirs_set = HashSet::new();
    dirs_set.insert(String::new());
    let mut has_symlinks = false;

    fn walk(
        base: &Path,
        cur: &Path,
        budget: &mut usize,
        sources: &mut Vec<(String, std::path::PathBuf)>,
        all_files: &mut Vec<String>,
        dirs_set: &mut HashSet<String>,
        has_symlinks: &mut bool,
    ) {
        if !cur.exists() {
            return;
        }
        let Ok(rd) = fs::read_dir(cur) else {
            return;
        };
        for entry in rd.flatten() {
            let ns = entry.file_name().to_string_lossy().to_string();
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
                walk(base, &p, budget, sources, all_files, dirs_set, has_symlinks);
            } else if ft.is_file() {
                let rel = p
                    .strip_prefix(base)
                    .unwrap_or(&p)
                    .to_string_lossy()
                    .replace('\\', "/");
                all_files.push(rel.clone());
                if *budget > 0 && BuiltinLang::from_path(&p).is_some() {
                    if let Ok(meta) = entry.metadata() {
                        if meta.len() <= 2 * 1024 * 1024 {
                            *budget = budget.saturating_sub(1);
                            sources.push((rel, p));
                        }
                    }
                }
            }
        }
    }

    walk(
        ws_root,
        ws_root,
        &mut budget,
        &mut sources,
        &mut all_files,
        &mut dirs_set,
        &mut has_symlinks,
    );
    let fs_idx = WorkspaceFsIndex::from_parts(ws_root, all_files, dirs_set, has_symlinks);
    (sources, fs_idx)
}

/// Transient caller scan for one edit batch. Never use its partial graph for a workspace index.
pub struct EditCallerGraph(PolyglotGraph);

impl EditCallerGraph {
    pub fn new<'a>(root: &Path, edited: impl IntoIterator<Item = &'a str>) -> Self {
        let mut raw_edited = Vec::new();
        let mut targets = HashSet::new();
        for rel in edited {
            let path = rel.replace('\\', "/");
            targets.insert(package_tag(&path));
            targets.insert(path.clone());
            raw_edited.push(path);
        }
        let mut graph = PolyglotGraph::new(root);
        let (sources, fs_idx) = collect_edit_scan_sources_and_fs(root, 25_000);
        let prefilter =
            CallerPrefilter::build(root, &raw_edited, &graph.report, &graph.ts_aliases, &fs_idx);

        let inspect_one = |(rel, p): &(String, std::path::PathBuf)| -> Option<(String, FileIndex)> {
            let src = fs::read_to_string(p).ok()?;
            if !prefilter.matches_source(rel, &src) {
                return None;
            }
            let idx = graph.index_matching_file_with_fs(
                root,
                rel,
                p,
                &src,
                Some(&targets),
                Some(&fs_idx),
            )?;
            Some((rel.clone(), idx))
        };

        let workers = std::thread::available_parallelism()
            .map_or(1, usize::from)
            .min(12)
            .min(sources.len().div_ceil(64));
        let matched: Vec<(String, FileIndex)> = if workers < 2 {
            sources.iter().filter_map(inspect_one).collect()
        } else {
            let cursor = std::sync::atomic::AtomicUsize::new(0);
            std::thread::scope(|scope| {
                let pool: Vec<_> = (0..workers)
                    .map(|_| {
                        scope.spawn(|| {
                            let mut local = Vec::new();
                            while let Some(item) = sources
                                .get(cursor.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
                            {
                                if let Some(pair) = inspect_one(item) {
                                    local.push(pair);
                                }
                            }
                            local
                        })
                    })
                    .collect();
                pool.into_iter()
                    .flat_map(|w| w.join().expect("caller scan worker"))
                    .collect()
            })
        };
        for (rel, idx) in matched {
            graph.files.insert(rel, idx);
        }
        graph.indexed = true;
        Self(graph)
    }

    /// Reuse the exact import resolver's candidate list from the refreshed
    /// snapshot. Reparse every candidate with the normal caller checker.
    pub fn from_snapshot<'a>(
        root: &Path,
        snapshot: &crate::causal::CausalWorkspaceGraph,
        edited: impl IntoIterator<Item = &'a str>,
    ) -> Self {
        let mut targets = HashSet::new();
        for path in edited {
            let norm = path.replace('\\', "/");
            targets.insert(package_tag(&norm));
            targets.insert(norm);
        }
        let fs_idx = snapshot.fs_index.as_deref();
        let mut graph = PolyglotGraph {
            report: snapshot.report.clone(),
            ts_aliases: snapshot.ts_aliases.clone(),
            files: HashMap::new(),
            indexed: true,
        };
        for (rel, node) in &snapshot.files {
            if !targets.contains(rel)
                && node
                    .caller_targets
                    .as_ref()
                    .is_some_and(|imports| !imports.iter().any(|file| targets.contains(file)))
            {
                continue;
            }
            let Some((_, file)) =
                crate::causal::resolve_confined_workspace_file_with_fs(root, rel, fs_idx)
            else {
                continue;
            };
            if let Ok(raw) = fs::read_to_string(&file) {
                if let Some(index) = graph.index_matching_file_with_fs(
                    root,
                    rel,
                    &file,
                    &raw,
                    Some(&targets),
                    fs_idx,
                ) {
                    graph.files.insert(rel.clone(), index);
                }
            }
        }
        Self(graph)
    }

    /// Check a member of the batch supplied to `new`.
    pub fn check(
        &mut self,
        root: &Path,
        rel: &str,
        current: &str,
        old: Option<&str>,
    ) -> Vec<CallerBreak> {
        self.0
            .update_file_and_check_callers(root, rel, current, old)
    }
}

pub struct PolyglotGraph {
    pub report: PolyglotScanReport,
    pub ts_aliases: HashMap<String, TsPathAliases>,
    pub files: HashMap<String, FileIndex>,
    pub indexed: bool,
}

impl PolyglotGraph {
    pub fn new(ws_root: &Path) -> Self {
        let report = scan_workspace_topology(ws_root);
        let ts_aliases = load_tsconfig_aliases(ws_root, &report);
        Self {
            report,
            ts_aliases,
            files: HashMap::new(),
            indexed: false,
        }
    }

    pub fn ensure_indexed(&mut self, ws_root: &Path) {
        if self.indexed {
            return;
        }
        self.scan_files(ws_root, None);
    }

    fn scan_files(&mut self, ws_root: &Path, targets: Option<&HashSet<String>>) {
        let (sources, fs_idx) = collect_edit_scan_sources_and_fs(ws_root, 25_000);
        let workers = std::thread::available_parallelism()
            .map_or(1, usize::from)
            .min(12)
            .min(sources.len().div_ceil(64));
        if workers < 2 {
            for (rel, p) in sources {
                if let Ok(src) = fs::read_to_string(&p) {
                    if let Some(idx) = self.index_matching_file_with_fs(
                        ws_root,
                        &rel,
                        &p,
                        &src,
                        targets,
                        Some(&fs_idx),
                    ) {
                        self.files.insert(rel, idx);
                    }
                }
            }
        } else {
            let cursor = std::sync::atomic::AtomicUsize::new(0);
            let g_ref = &*self;
            let fs_ref = &fs_idx;
            let sources_ref = &sources;
            let cursor_ref = &cursor;
            let parsed: Vec<(String, FileIndex)> = std::thread::scope(|scope| {
                let pool: Vec<_> = (0..workers)
                    .map(|_| {
                        scope.spawn(move || {
                            let mut local = Vec::new();
                            while let Some((rel, p)) = sources_ref
                                .get(cursor_ref.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
                            {
                                if let Ok(src) = fs::read_to_string(p) {
                                    if let Some(idx) = g_ref.index_matching_file_with_fs(
                                        ws_root,
                                        rel,
                                        p,
                                        &src,
                                        targets,
                                        Some(fs_ref),
                                    ) {
                                        local.push((rel.clone(), idx));
                                    }
                                }
                            }
                            local
                        })
                    })
                    .collect();
                pool.into_iter()
                    .flat_map(|w| w.join().expect("polyglot graph worker"))
                    .collect()
            });
            for (rel, idx) in parsed {
                self.files.insert(rel, idx);
            }
        }
        self.indexed = true;
    }

    pub fn index_single_file(
        &self,
        ws_root: &Path,
        rel_path: &str,
        file_path: &Path,
        raw_source: &str,
    ) -> FileIndex {
        self.index_matching_file_with_fs(ws_root, rel_path, file_path, raw_source, None, None)
            .unwrap_or_default()
    }

    pub fn index_single_file_with_fs(
        &self,
        ws_root: &Path,
        rel_path: &str,
        file_path: &Path,
        raw_source: &str,
        fs_idx: Option<&WorkspaceFsIndex>,
    ) -> FileIndex {
        self.index_matching_file_with_fs(ws_root, rel_path, file_path, raw_source, None, fs_idx)
            .unwrap_or_default()
    }

    fn index_matching_file_with_fs(
        &self,
        ws_root: &Path,
        rel_path: &str,
        file_path: &Path,
        raw_source: &str,
        targets: Option<&HashSet<String>>,
        fs_idx: Option<&WorkspaceFsIndex>,
    ) -> Option<FileIndex> {
        let lang = BuiltinLang::from_path(file_path)?;
        let (parsed, tree_opt) = parse_tree_and_mask(file_path, raw_source);

        let imports = extract_resolved_imports_with_fs(
            ws_root,
            rel_path,
            lang,
            &parsed.comment_masked_code,
            &self.report,
            &self.ts_aliases,
            fs_idx,
        );
        // check_single_caller requires a resolved file or Go package binding.
        if targets.is_some_and(|paths| {
            !paths.contains(rel_path) && !imports.values().any(|b| paths.contains(&b.target_path))
        }) {
            return None;
        }
        let tree = tree_opt?;

        let mut exports = HashMap::new();
        let mut local_fns = HashMap::new();
        let mut calls = Vec::new();
        extract_ast_exports_and_calls(
            tree.root_node(),
            parsed.effective_code.as_bytes(),
            lang,
            false,
            false,
            &mut exports,
            &mut local_fns,
            &mut calls,
        );

        Some(FileIndex {
            exports,
            imports,
            calls,
        })
    }

    pub fn check_single_caller(
        norm_rel: &str,
        pkg_dir_tag: &str,
        old_exports: &HashMap<String, ExportSig>,
        new_exports: &HashMap<String, ExportSig>,
        caller_file: &str,
        caller_idx: &FileIndex,
        breaks: &mut Vec<CallerBreak>,
    ) {
        if caller_file == norm_rel {
            return;
        }
        let relevant_bindings: Vec<(&String, &ImportBinding)> = caller_idx
            .imports
            .iter()
            .filter(|(_, b)| b.target_path == norm_rel || b.target_path == pkg_dir_tag)
            .collect();
        if relevant_bindings.is_empty() {
            return;
        }

        // 1a. Check explicitly named imported symbols that were deleted/renamed in `norm_rel`
        let mut reported_removed: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        for (local_ident, binding) in &relevant_bindings {
            if binding.exported_name != "*"
                && old_exports.contains_key(&binding.exported_name)
                && !new_exports.contains_key(&binding.exported_name)
                && reported_removed.insert(binding.exported_name.clone())
            {
                let line = caller_idx
                    .calls
                    .iter()
                    .find(|c| c.qualifier.is_none() && &c.callee == *local_ident)
                    .map(|c| c.line)
                    .unwrap_or(1);
                breaks.push(CallerBreak {
                    exported_symbol: binding.exported_name.clone(),
                    target_file: norm_rel.to_string(),
                    caller_file: caller_file.to_string(),
                    caller_line: line,
                    caller_col: 1,
                    reason: format!(
                        "imported export `{}` was removed/renamed in `{}`",
                        binding.exported_name, norm_rel
                    ),
                });
            }
        }

        // 1b. Check namespace-qualified calls (Go `pkg.Foo()` / TS `import * as ns; ns.foo()`)
        for call in &caller_idx.calls {
            let Some(qual) = &call.qualifier else {
                continue;
            };
            let is_ns_binding = caller_idx.imports.get(qual).is_some_and(|b| {
                (b.target_path == norm_rel || b.target_path == pkg_dir_tag)
                    && b.exported_name == "*"
            });
            if is_ns_binding
                && old_exports.contains_key(&call.callee)
                && !new_exports.contains_key(&call.callee)
                && reported_removed.insert(call.callee.clone())
            {
                breaks.push(CallerBreak {
                    exported_symbol: call.callee.clone(),
                    target_file: norm_rel.to_string(),
                    caller_file: caller_file.to_string(),
                    caller_line: call.line,
                    caller_col: call.col,
                    reason: format!(
                        "imported export `{}` was removed/renamed in `{}`",
                        call.callee, norm_rel
                    ),
                });
            }
        }

        // 2. Check call-site argument count against new `(min_arity..=max_arity)` bounds!
        for call in &caller_idx.calls {
            if call.has_spread {
                continue;
            }
            let resolved_export_name = match &call.qualifier {
                None => caller_idx
                    .imports
                    .get(&call.callee)
                    .filter(|b| b.target_path == norm_rel && b.exported_name != "*")
                    .map(|b| b.exported_name.as_str()),
                Some(qual) => caller_idx
                    .imports
                    .get(qual)
                    .filter(|b| {
                        (b.target_path == norm_rel || b.target_path == pkg_dir_tag)
                            && b.exported_name == "*"
                    })
                    .map(|_| call.callee.as_str()),
            };

            let Some(exp_name) = resolved_export_name else {
                continue;
            };
            let Some(sig) = new_exports.get(exp_name) else {
                continue;
            };

            let too_few = call.arg_count < sig.min_arity;
            let too_many = sig.max_arity.is_some_and(|max| call.arg_count > max);
            if too_few || too_many {
                let expected = match sig.max_arity {
                    Some(max) if max == sig.min_arity => format!("{}", sig.min_arity),
                    Some(max) => format!("{}..={max}", sig.min_arity),
                    None => format!("{}+", sig.min_arity),
                };
                breaks.push(CallerBreak {
                    exported_symbol: exp_name.to_string(),
                    target_file: norm_rel.to_string(),
                    caller_file: caller_file.to_string(),
                    caller_line: call.line,
                    caller_col: call.col,
                    reason: format!(
                        "`{exp_name}` expects {expected} args, but caller passes {}",
                        call.arg_count
                    ),
                });
            }
        }
    }

    /// Update one edited file and return **strictly import-proven** downstream caller signature breaks (0% false positives!).
    /// Pass `old_source` when the file on disk has already been overwritten (e.g., PostToolUse hook)
    /// so deleted/renamed exports can be compared against the pre-edit source.
    pub fn update_file_and_check_callers(
        &mut self,
        ws_root: &Path,
        rel_path: &str,
        new_source: &str,
        old_source: Option<&str>,
    ) -> Vec<CallerBreak> {
        self.ensure_indexed(ws_root);
        let norm_rel = rel_path.replace('\\', "/");
        let full_p = ws_root.join(&norm_rel);
        let old_exports = match old_source {
            Some(prev) => {
                self.index_single_file(ws_root, &norm_rel, &full_p, prev)
                    .exports
            }
            None => self
                .files
                .get(&norm_rel)
                .map(|f| f.exports.clone())
                .unwrap_or_default(),
        };

        let new_idx = self.index_single_file(ws_root, &norm_rel, &full_p, new_source);
        let new_exports = new_idx.exports.clone();
        self.files.insert(norm_rel.clone(), new_idx);

        let pkg_dir_tag = package_tag(&norm_rel);

        let mut breaks = Vec::new();
        for (caller_file, caller_idx) in &self.files {
            Self::check_single_caller(
                &norm_rel,
                &pkg_dir_tag,
                &old_exports,
                &new_exports,
                caller_file,
                caller_idx,
                &mut breaks,
            );
        }

        breaks.sort_by(|a, b| {
            a.caller_file
                .cmp(&b.caller_file)
                .then(a.caller_line.cmp(&b.caller_line))
        });
        breaks
    }

    /// Return strictly proven callers importing `rel_path` (for `cm brief`).
    pub fn proven_importers_of(&self, rel_path: &str) -> Vec<String> {
        let norm = rel_path.replace('\\', "/");
        let mut out: Vec<String> = self
            .files
            .iter()
            .filter(|(f, idx)| *f != &norm && idx.imports.values().any(|b| b.target_path == norm))
            .map(|(f, _)| f.clone())
            .collect();
        out.sort();
        out
    }
}

fn compute_arity_bounds(
    params_node: Node<'_>,
    src: &[u8],
    lang: BuiltinLang,
) -> (usize, Option<usize>) {
    let mut min_a = 0usize;
    let mut max_a = 0usize;
    let mut unbounded = false;

    let mut cursor = params_node.walk();
    for child in params_node.named_children(&mut cursor) {
        let k = child.kind();
        if k.contains("comment")
            || k == "self_parameter"
            || k == "receiver"
            || k == "positional_separator"
            || k == "keyword_separator"
        {
            continue;
        }
        let txt = child.utf8_text(src).unwrap_or("").trim();
        if txt.is_empty() || txt == "/" || txt == "*" {
            continue;
        }
        if txt == "self"
            || txt == "&self"
            || txt == "&mut self"
            || txt == "cls"
            || (lang == BuiltinLang::Python
                && (txt.starts_with("self:")
                    || txt.starts_with("self :")
                    || txt.starts_with("cls:")
                    || txt.starts_with("cls :")))
            || (matches!(
                lang,
                BuiltinLang::TypeScript | BuiltinLang::Tsx | BuiltinLang::WebSfc
            ) && (txt == "this" || txt.starts_with("this:") || txt.starts_with("this :")))
        {
            continue;
        }

        if lang == BuiltinLang::Go {
            if k == "variadic_parameter_declaration" {
                unbounded = true;
                continue;
            }
            if k == "parameter_declaration" {
                let mut id_count = 0usize;
                let mut pc = child.walk();
                for sub in child.named_children(&mut pc) {
                    if sub.kind() == "identifier" {
                        id_count += 1;
                    }
                }
                let count = id_count.max(1);
                min_a += count;
                max_a += count;
                continue;
            }
        }

        if k.contains("rest")
            || k.contains("splat")
            || k.contains("variadic")
            || txt.starts_with("...")
            || (lang == BuiltinLang::Python && txt.starts_with('*'))
        {
            unbounded = true;
            continue;
        }

        // Strict AST-based optional/default detection (never `txt.contains('=') || txt.contains('?')`,
        // which misclassified required TS callbacks `cb: (x: number) => void` and object types `opts: { a?: number }`!)
        let is_optional = k.contains("optional")
            || k.contains("default")
            || k == "assignment_pattern"
            || child.child_by_field_name("value").is_some()
            || child.child_by_field_name("default").is_some()
            || (0..child.child_count())
                .filter_map(|i| child.child(i))
                .any(|c| c.kind() == "?" || c.kind() == "=");
        if !is_optional {
            min_a += 1;
        }
        max_a += 1;
    }

    (min_a, if unbounded { None } else { Some(max_a) })
}

#[allow(clippy::too_many_arguments)]
fn extract_ast_exports_and_calls(
    node: Node<'_>,
    src: &[u8],
    lang: BuiltinLang,
    parent_exported: bool,
    in_container: bool,
    exports: &mut HashMap<String, ExportSig>,
    local_fns: &mut HashMap<String, ExportSig>,
    calls: &mut Vec<CallSite>,
) {
    let kind = node.kind();
    if kind.contains("comment") {
        return;
    }

    let is_ts_export = kind == "export_statement";
    let is_rust_pub = lang == BuiltinLang::Rust
        && !in_container
        && (0..node.child_count())
            .filter_map(|i| node.child(i))
            .any(|c| c.kind() == "visibility_modifier");
    let is_py_top = lang == BuiltinLang::Python
        && !in_container
        && node.parent().is_some_and(|p| {
            p.kind() == "module"
                || (p.kind() == "decorated_definition"
                    && p.parent().is_some_and(|gp| gp.kind() == "module"))
        });
    let is_go_top = lang == BuiltinLang::Go && !in_container && kind == "function_declaration";

    let exported =
        !in_container && (parent_exported || is_ts_export || is_rust_pub || is_py_top || is_go_top);

    if !in_container
        && matches!(
            kind,
            "function_declaration" | "function_definition" | "function_item"
        )
    {
        if let Some(name_node) = node
            .child_by_field_name("name")
            .or_else(|| node.child_by_field_name("declarator"))
        {
            if let Ok(raw_name) = name_node.utf8_text(src) {
                let clean_name = raw_name
                    .split('(')
                    .next()
                    .unwrap_or(raw_name)
                    .trim()
                    .trim_start_matches('*');
                let go_exported = lang != BuiltinLang::Go
                    || clean_name
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_ascii_uppercase());
                if !clean_name.is_empty() && !clean_name.starts_with('_') && go_exported {
                    if let Some(pnode) = node.child_by_field_name("parameters") {
                        let (min_arity, max_arity) = compute_arity_bounds(pnode, src, lang);
                        let sig = ExportSig {
                            name: clean_name.to_string(),
                            min_arity,
                            max_arity,
                            line: name_node.start_position().row + 1,
                        };
                        local_fns.insert(clean_name.to_string(), sig.clone());
                        if exported {
                            exports.insert(clean_name.to_string(), sig);
                        }
                    }
                }
            }
        }
    }

    // TS/JS arrow functions & function expressions: `export const fetchUser = async (id: string) => ...`
    if !in_container
        && matches!(
            lang,
            BuiltinLang::TypeScript
                | BuiltinLang::Tsx
                | BuiltinLang::JavaScript
                | BuiltinLang::WebSfc
        )
        && kind == "variable_declarator"
    {
        if let (Some(name_node), Some(val_node)) = (
            node.child_by_field_name("name"),
            node.child_by_field_name("value"),
        ) {
            if matches!(val_node.kind(), "arrow_function" | "function_expression") {
                if let Ok(raw_name) = name_node.utf8_text(src) {
                    let clean_name = raw_name.trim();
                    if !clean_name.is_empty()
                        && clean_name
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
                    {
                        let (min_arity, max_arity) =
                            if let Some(pnode) = val_node.child_by_field_name("parameters") {
                                compute_arity_bounds(pnode, src, lang)
                            } else if val_node.child_by_field_name("parameter").is_some() {
                                (1, Some(1))
                            } else {
                                (0, Some(0))
                            };
                        let sig = ExportSig {
                            name: clean_name.to_string(),
                            min_arity,
                            max_arity,
                            line: name_node.start_position().row + 1,
                        };
                        local_fns.insert(clean_name.to_string(), sig.clone());
                        if parent_exported {
                            exports.insert(clean_name.to_string(), sig);
                        }
                    }
                }
            }
        }
    }

    // TS/JS trailing `export { foo, bar as baz }` promoting pre-declared top-level functions!
    if kind == "export_specifier" {
        let has_source = node
            .parent()
            .and_then(|p| p.parent())
            .and_then(|gp| gp.child_by_field_name("source"))
            .is_some();
        if !has_source {
            if let Some(orig_node) = node.child_by_field_name("name") {
                if let Ok(orig_txt) = orig_node.utf8_text(src) {
                    let orig = orig_txt.trim();
                    let alias = node
                        .child_by_field_name("alias")
                        .and_then(|a| a.utf8_text(src).ok())
                        .map(str::trim)
                        .unwrap_or(orig);
                    if let Some(mut sig) = local_fns.get(orig).cloned() {
                        sig.name = alias.to_string();
                        exports.insert(alias.to_string(), sig);
                    }
                }
            }
        }
    }

    // Record call expressions with optional namespace qualifier (`ns.fn(a, b)` or `fn(a, b)`)
    if matches!(kind, "call_expression" | "call" | "method_invocation") {
        let fn_node = node
            .child_by_field_name("function")
            .or_else(|| node.child_by_field_name("name"));
        let args_node = node.child_by_field_name("arguments");
        if let (Some(fnn), Some(argn)) = (fn_node, args_node) {
            if let Ok(fn_txt) = fnn.utf8_text(src) {
                let mut arg_count = 0usize;
                let mut has_spread = false;
                let mut ac = argn.walk();
                for a in argn.named_children(&mut ac) {
                    if a.kind().contains("comment") {
                        continue;
                    }
                    let at = a.utf8_text(src).unwrap_or("").trim();
                    if a.kind().contains("spread")
                        || a.kind().contains("splat")
                        || at.starts_with("...")
                        || (lang == BuiltinLang::Python && at.starts_with('*'))
                    {
                        has_spread = true;
                    }
                    arg_count += 1;
                }

                // Strip Rust turbofish `foo::<T>` or TS generic `foo<T>` before extracting callee
                let no_generics = fn_txt
                    .trim()
                    .split("::<")
                    .next()
                    .unwrap_or(fn_txt.trim())
                    .split('<')
                    .next()
                    .unwrap_or(fn_txt.trim())
                    .trim();
                let (qualifier, callee) = if let Some((q, c)) = no_generics.split_once('.') {
                    (Some(q.trim().to_string()), c.trim().to_string())
                } else if let Some((q, c)) = no_generics.rsplit_once("::") {
                    (Some(q.trim().to_string()), c.trim().to_string())
                } else {
                    (None, no_generics.to_string())
                };

                if !callee.is_empty()
                    && callee
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
                {
                    let pos = fnn.start_position();
                    calls.push(CallSite {
                        qualifier,
                        callee,
                        arg_count,
                        has_spread,
                        line: pos.row + 1,
                        col: pos.column + 1,
                    });
                }
            }
        }
    }

    let child_in_container = in_container
        || matches!(
            kind,
            "impl_item"
                | "trait_item"
                | "class_declaration"
                | "class_body"
                | "class_definition"
                | "function_declaration"
                | "function_definition"
                | "function_item"
                | "arrow_function"
        );
    let propagate_export = is_ts_export
        || (parent_exported
            && matches!(
                kind,
                "lexical_declaration" | "variable_declaration" | "export_clause"
            ));

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        extract_ast_exports_and_calls(
            child,
            src,
            lang,
            propagate_export,
            child_in_container,
            exports,
            local_fns,
            calls,
        );
    }
}

pub(crate) fn extract_raw_caller_imports(lang: BuiltinLang, code: &str) -> Vec<RawCallerImport> {
    let mut out = Vec::new();
    match lang {
        BuiltinLang::TypeScript
        | BuiltinLang::Tsx
        | BuiltinLang::JavaScript
        | BuiltinLang::WebSfc => {
            static NAMED_RE: LazyLock<Regex> = LazyLock::new(|| {
                Regex::new(
                    r#"(?ms)(?:import|export)\s+(?:type\s+)?(?:[A-Za-z0-9_$]+\s*,\s*)?\{([^}]+)\}\s+from\s+['"]([^'"]+)['"]"#,
                )
                .unwrap()
            });
            for cap in NAMED_RE.captures_iter(code) {
                let items = &cap[1];
                let spec = &cap[2];
                for part in items.split(',') {
                    let clean = part.trim().trim_start_matches("type ").trim();
                    if clean.is_empty() {
                        continue;
                    }
                    let (orig, local) = if let Some((o, l)) = clean.split_once(" as ") {
                        (o.trim(), l.trim())
                    } else {
                        (clean, clean)
                    };
                    out.push(RawCallerImport::Ts {
                        local: local.to_string(),
                        exported: orig.to_string(),
                        spec: spec.to_string(),
                    });
                }
            }
            static NS_RE: LazyLock<Regex> = LazyLock::new(|| {
                Regex::new(r#"(?m)import\s+\*\s+as\s+([A-Za-z0-9_$]+)\s+from\s+['"]([^'"]+)['"]"#)
                    .unwrap()
            });
            for cap in NS_RE.captures_iter(code) {
                out.push(RawCallerImport::Ts {
                    local: cap[1].to_string(),
                    exported: "*".to_string(),
                    spec: cap[2].to_string(),
                });
            }
        }
        BuiltinLang::Python => {
            static PY_PAREN_RE: LazyLock<Regex> = LazyLock::new(|| {
                Regex::new(r"(?ms)^\s*from\s+([A-Za-z0-9_.]+)\s+import\s*\(([^)]*)\)").unwrap()
            });
            static PY_LINE_RE: LazyLock<Regex> = LazyLock::new(|| {
                Regex::new(r"(?m)^\s*from\s+([A-Za-z0-9_.]+)\s+import\s+([^\n#(]+)").unwrap()
            });
            for (spec, items_raw) in PY_PAREN_RE
                .captures_iter(code)
                .map(|c| (c[1].to_string(), c[2].to_string()))
                .chain(
                    PY_LINE_RE
                        .captures_iter(code)
                        .map(|c| (c[1].to_string(), c[2].to_string())),
                )
            {
                let mut items = Vec::new();
                for part in items_raw.split(',') {
                    let clean = part.trim();
                    if clean.is_empty() || clean == "*" {
                        continue;
                    }
                    let (orig, local) = if let Some((o, l)) = clean.split_once(" as ") {
                        (o.trim(), l.trim())
                    } else {
                        (clean, clean)
                    };
                    items.push((orig.to_string(), local.to_string()));
                }
                if !items.is_empty() {
                    out.push(RawCallerImport::Py { spec, items });
                }
            }
        }
        BuiltinLang::Rust => {
            static RS_GROUP_RE: LazyLock<Regex> = LazyLock::new(|| {
                Regex::new(
                    r"(?ms)^\s*(?:pub(?:\([^)]*\))?\s+)?use\s+([A-Za-z0-9_:]+)::\{([^}]+)\}\s*;",
                )
                .unwrap()
            });
            for cap in RS_GROUP_RE.captures_iter(code) {
                let mod_path = cap[1].trim();
                let items = &cap[2];
                for part in items.split(',') {
                    let clean = part.trim();
                    if clean.is_empty() || clean == "self" {
                        continue;
                    }
                    let (orig, local) = if let Some((o, l)) = clean.split_once(" as ") {
                        (o.trim(), l.trim())
                    } else {
                        (clean, clean)
                    };
                    let sym = orig.rsplit("::").next().unwrap_or(orig);
                    let loc = local.rsplit("::").next().unwrap_or(local);
                    out.push(RawCallerImport::Rs {
                        local: loc.to_string(),
                        exported: sym.to_string(),
                        primary: format!("{mod_path}::{orig}"),
                        fallback: mod_path.to_string(),
                    });
                }
            }
            static RS_SINGLE_RE: LazyLock<Regex> = LazyLock::new(|| {
                Regex::new(
                    r"(?m)^\s*(?:pub(?:\([^)]*\))?\s+)?use\s+([A-Za-z0-9_]+(?:::[A-Za-z0-9_]+)+)(?:\s+as\s+([A-Za-z0-9_]+))?\s*;",
                )
                .unwrap()
            });
            for cap in RS_SINGLE_RE.captures_iter(code) {
                let full = &cap[1];
                if let Some((mod_path, sym)) = full.rsplit_once("::") {
                    let local = cap.get(2).map(|m| m.as_str()).unwrap_or(sym);
                    out.push(RawCallerImport::Rs {
                        local: local.to_string(),
                        exported: sym.to_string(),
                        primary: mod_path.to_string(),
                        fallback: full.to_string(),
                    });
                }
            }
        }
        BuiltinLang::Go => {
            static GO_IMP_RE: LazyLock<Regex> = LazyLock::new(|| {
                Regex::new(r#"(?m)^\s*(?:import\s+)?(?:([A-Za-z0-9_.]+)\s+)?"([^"]+)""#).unwrap()
            });
            for cap in GO_IMP_RE.captures_iter(code) {
                let spec = &cap[2];
                let alias = cap
                    .get(1)
                    .map(|m| m.as_str().to_string())
                    .unwrap_or_else(|| spec.rsplit('/').next().unwrap_or(spec).to_string());
                if alias != "_" {
                    out.push(RawCallerImport::Go {
                        alias,
                        spec: spec.to_string(),
                    });
                }
            }
        }
    }
    out
}

pub(crate) fn resolve_raw_caller_imports(
    ws_root: &Path,
    caller_rel_path: &str,
    lang: BuiltinLang,
    raw_imports: &[RawCallerImport],
    report: &PolyglotScanReport,
    ts_aliases: &HashMap<String, TsPathAliases>,
    fs_idx: Option<&WorkspaceFsIndex>,
) -> HashMap<String, ImportBinding> {
    let mut bindings = HashMap::new();
    let mut spec_cache: HashMap<&str, Option<String>> = HashMap::new();

    for item in raw_imports {
        match item {
            RawCallerImport::Ts {
                local,
                exported,
                spec,
            } => {
                let target_opt = if let Some(cached) = spec_cache.get(spec.as_str()) {
                    cached.clone()
                } else {
                    let r = resolve_import_target_with_fs(
                        ws_root,
                        caller_rel_path,
                        lang,
                        spec,
                        report,
                        ts_aliases,
                        fs_idx,
                    );
                    spec_cache.insert(spec.as_str(), r.clone());
                    r
                };
                if let Some(target_path) = target_opt {
                    bindings.insert(
                        local.clone(),
                        ImportBinding {
                            target_path,
                            exported_name: exported.clone(),
                        },
                    );
                }
            }
            RawCallerImport::Py { spec, items } => {
                let direct_target = resolve_import_target_with_fs(
                    ws_root,
                    caller_rel_path,
                    lang,
                    spec,
                    report,
                    ts_aliases,
                    fs_idx,
                );
                for (orig, local) in items {
                    let sub_spec = if spec.ends_with('.') {
                        format!("{spec}{orig}")
                    } else {
                        format!("{spec}.{orig}")
                    };
                    if let Some(sub_mod_path) = resolve_import_target_with_fs(
                        ws_root,
                        caller_rel_path,
                        lang,
                        &sub_spec,
                        report,
                        ts_aliases,
                        fs_idx,
                    ) {
                        bindings.insert(
                            local.clone(),
                            ImportBinding {
                                target_path: sub_mod_path,
                                exported_name: "*".to_string(),
                            },
                        );
                    } else if let Some(ref target_path) = direct_target {
                        bindings.insert(
                            local.clone(),
                            ImportBinding {
                                target_path: target_path.clone(),
                                exported_name: orig.clone(),
                            },
                        );
                    }
                }
            }
            RawCallerImport::Rs {
                local,
                exported,
                primary,
                fallback,
            } => {
                let resolved = resolve_import_target_with_fs(
                    ws_root,
                    caller_rel_path,
                    lang,
                    primary,
                    report,
                    ts_aliases,
                    fs_idx,
                )
                .or_else(|| {
                    resolve_import_target_with_fs(
                        ws_root,
                        caller_rel_path,
                        lang,
                        fallback,
                        report,
                        ts_aliases,
                        fs_idx,
                    )
                });
                if let Some(target_path) = resolved {
                    bindings.insert(
                        local.clone(),
                        ImportBinding {
                            target_path,
                            exported_name: exported.clone(),
                        },
                    );
                }
            }
            RawCallerImport::Go { alias, spec } => {
                if let Some(target_dir) = resolve_import_target_with_fs(
                    ws_root,
                    caller_rel_path,
                    lang,
                    spec,
                    report,
                    ts_aliases,
                    fs_idx,
                ) {
                    bindings.insert(
                        alias.clone(),
                        ImportBinding {
                            target_path: target_dir,
                            exported_name: "*".to_string(),
                        },
                    );
                }
            }
        }
    }
    bindings
}

pub(crate) fn extract_resolved_imports_with_fs(
    ws_root: &Path,
    caller_rel_path: &str,
    lang: BuiltinLang,
    code: &str,
    report: &PolyglotScanReport,
    ts_aliases: &HashMap<String, TsPathAliases>,
    fs_idx: Option<&WorkspaceFsIndex>,
) -> HashMap<String, ImportBinding> {
    let raw = extract_raw_caller_imports(lang, code);
    resolve_raw_caller_imports(
        ws_root,
        caller_rel_path,
        lang,
        &raw,
        report,
        ts_aliases,
        fs_idx,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edit_scan_keeps_only_targets_and_proven_callers_without_changing_breaks() {
        let ws = tempfile::tempdir().unwrap();
        let root = ws.path();
        fs::create_dir(root.join("pkg")).unwrap();
        for (name, src) in [
            ("go.mod", "module example.org/demo\n"),
            ("pkg/api.go", "package pkg\nfunc Add(a int) {}\n"),
            (
                "main.go",
                "package main\nimport \"example.org/demo/pkg\"\nfunc main() { pkg.Add() }\n",
            ),
            ("api.ts", "export function next() {}"),
            (
                "view.vue",
                "<script setup>\nimport { prev as alias } from './api';\nalias();\n</script>",
            ),
            ("other.ts", "export function prev() {}"),
            ("unrelated.ts", "import { prev } from './other';\nprev();"),
        ] {
            fs::write(root.join(name), src).unwrap();
        }
        let mut full = PolyglotGraph::new(root);
        full.ensure_indexed(root);
        let mut focused = EditCallerGraph::new(root, ["api.ts", "pkg\\api.go"]);
        for (rel, prev, caller) in [
            ("api.ts", Some("export function prev() {}"), "view.vue"),
            ("pkg/api.go", None, "main.go"),
        ] {
            let src = fs::read_to_string(root.join(rel)).unwrap();
            let expected = full.update_file_and_check_callers(root, rel, &src, prev);
            assert_eq!(expected.len(), 1, "{rel}");
            assert_eq!(expected[0].caller_file, caller);
            let actual = focused.check(root, rel, &src, prev);
            assert_eq!(
                serde_json::to_value(actual).unwrap(),
                serde_json::to_value(expected).unwrap()
            );
        }
        assert!(!focused.0.files.contains_key("unrelated.ts"));
        assert_eq!(focused.0.files.len(), 4);
    }

    #[test]
    fn edit_caller_graph_simd_prefilter_matches_full_graph_across_polyglot_imports() {
        let ws = tempfile::tempdir().unwrap();
        let root = ws.path();

        // 1. TS with exact alias, wildcard alias, barrel index.ts, relative `..`, and 50 noise files
        fs::create_dir_all(root.join("apps/web/src/lib/barrel/sub")).unwrap();
        fs::create_dir_all(root.join("apps/web/src/noise")).unwrap();
        fs::write(
            root.join("apps/web/package.json"),
            r#"{"name":"@acme/web"}"#,
        )
        .unwrap();
        fs::write(
            root.join("apps/web/tsconfig.json"),
            r#"{"compilerOptions":{"baseUrl":".","paths":{"@/*":["./src/*"],"@exact":["./src/lib/secret_core.ts"]}}}"#,
        )
        .unwrap();
        fs::write(
            root.join("apps/web/src/lib/secret_core.ts"),
            "export function runCore(a: number, b: number) { return a + b; }\n",
        )
        .unwrap();
        fs::write(
            root.join("apps/web/src/lib/barrel/index.ts"),
            "export function runBarrel(a: number, b: number) { return a + b; }\n",
        )
        .unwrap();
        // Caller via exact alias `@exact` (does NOT contain `secret_core` in its text!)
        fs::write(
            root.join("apps/web/src/caller_exact.ts"),
            "import { runCore } from '@exact';\nexport const x = runCore(1);\n",
        )
        .unwrap();
        // Caller via wildcard alias `@/lib/barrel` (names parent dir `barrel`, not `index`)
        fs::write(
            root.join("apps/web/src/caller_barrel_alias.ts"),
            "import { runBarrel } from '@/lib/barrel';\nexport const y = runBarrel(1);\n",
        )
        .unwrap();
        // Caller inside barrel subdir via `..` (names neither `barrel` nor `index` in text!)
        fs::write(
            root.join("apps/web/src/lib/barrel/sub/caller_dotdot.ts"),
            "import { runBarrel } from '..';\nexport const z = runBarrel(1);\n",
        )
        .unwrap();
        for i in 0..50 {
            fs::write(
                root.join(format!("apps/web/src/noise/n_{i}.ts")),
                "export function noop(x: number) { return x; }\n",
            )
            .unwrap();
        }

        // 2. Python relative import + Go package import + Rust cross-crate & `super::` import
        fs::create_dir_all(root.join("py/pkg")).unwrap();
        fs::write(root.join("py/pyproject.toml"), "[project]\nname='p'\n").unwrap();
        fs::write(
            root.join("py/pkg/math_op.py"),
            "def mul(a, b, c):\n    return a * b * c\n",
        )
        .unwrap();
        fs::write(
            root.join("py/pkg/use_op.py"),
            "from .math_op import mul\nv = mul(1, 2)\n",
        )
        .unwrap();

        fs::create_dir_all(root.join("go_svc/calc")).unwrap();
        fs::write(root.join("go_svc/go.mod"), "module example.com/gosvc\n").unwrap();
        fs::write(
            root.join("go_svc/calc/op.go"),
            "package calc\nfunc Div(a int, b int) int { return a / b }\n",
        )
        .unwrap();
        fs::write(
            root.join("go_svc/cmd.go"),
            "package main\nimport \"example.com/gosvc/calc\"\nfunc main() { calc.Div(1) }\n",
        )
        .unwrap();

        fs::create_dir_all(root.join("crates/core/src/engine")).unwrap();
        fs::write(
            root.join("crates/core/Cargo.toml"),
            "[package]\nname = \"core-lib\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        fs::write(
            root.join("crates/core/src/lib.rs"),
            "pub mod engine;\npub fn boot(a: i32, b: i32) -> i32 { a + b }\n",
        )
        .unwrap();
        fs::write(
            root.join("crates/core/src/engine.rs"),
            "pub mod child;\npub fn step(a: i32, b: i32) -> i32 { a + b }\n",
        )
        .unwrap();
        fs::write(
            root.join("crates/core/src/engine/child.rs"),
            "use super::step;\npub fn run() -> i32 { step(1) }\n",
        )
        .unwrap();

        let targets = [
            (
                "apps/web/src/lib/secret_core.ts",
                "export function runCore(a: number) { return a; }\n",
            ),
            (
                "apps/web/src/lib/barrel/index.ts",
                "export function runBarrel(a: number) { return a; }\n",
            ),
            ("py/pkg/math_op.py", "def mul(a, b):\n    return a * b\n"),
            (
                "go_svc/calc/op.go",
                "package calc\nfunc Div(a int) int { return a }\n",
            ),
            (
                "crates/core/src/engine.rs",
                "pub mod child;\npub fn step(a: i32) -> i32 { a }\n",
            ),
        ];

        let mut full = PolyglotGraph::new(root);
        full.ensure_indexed(root);

        for (rel, old_src) in targets {
            let cur_src = fs::read_to_string(root.join(rel)).unwrap();
            let expected = full.update_file_and_check_callers(root, rel, &cur_src, Some(old_src));
            assert!(!expected.is_empty(), "expected caller breaks for {rel}");
            let mut single_focused = EditCallerGraph::new(root, [rel]);
            let actual = single_focused.check(root, rel, &cur_src, Some(old_src));
            assert_eq!(
                serde_json::to_value(&actual).unwrap(),
                serde_json::to_value(&expected).unwrap(),
                "SIMD prefilter mismatch for {rel}"
            );
            assert!(
                !single_focused
                    .0
                    .files
                    .contains_key("apps/web/src/noise/n_0.ts"),
                "noise files must be filtered out for {rel}"
            );
        }
    }
}
