#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

use raven_protocol::CallerImpact;
use raven_spinal::ast_engine::SourceLang;
use tree_sitter::{Node, Parser};

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ExportedSymbol {
    pub name: String,
    pub kind: String,
    pub arity: Option<usize>,
    pub line: usize,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct SymbolRef {
    pub name: String,
    pub line: usize,
}

#[derive(Debug, Default)]
pub struct WorkspaceSymbolGraph {
    pub root: String,
    pub exports_by_file: HashMap<String, Vec<ExportedSymbol>>,
    pub refs_by_file: HashMap<String, Vec<SymbolRef>>,
    pub indexed: bool,
}

impl WorkspaceSymbolGraph {
    pub fn new(root: impl Into<String>) -> Self {
        Self {
            root: root.into(),
            exports_by_file: HashMap::new(),
            refs_by_file: HashMap::new(),
            indexed: false,
        }
    }

    pub fn ensure_indexed(&mut self, root_path: &Path) {
        if self.indexed {
            return;
        }
        let mut budget = 500usize;
        self.walk_and_index(root_path, root_path, &mut budget);
        self.indexed = true;
    }

    fn walk_and_index(&mut self, base: &Path, cur: &Path, budget: &mut usize) {
        if *budget == 0 || !cur.exists() {
            return;
        }
        let Ok(rd) = fs::read_dir(cur) else {
            return;
        };
        for entry in rd.flatten() {
            if *budget == 0 {
                break;
            }
            let name = entry.file_name();
            let ns = name.to_string_lossy();
            if matches!(
                ns.as_ref(),
                ".git"
                    | "node_modules"
                    | "target"
                    | ".next"
                    | "dist"
                    | "build"
                    | ".venv"
                    | "venv"
                    | "__pycache__"
                    | ".raven"
                    | ".turbo"
            ) {
                continue;
            }
            let p = entry.path();
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_dir() {
                self.walk_and_index(base, &p, budget);
            } else if ft.is_file() && SourceLang::from_path(&p) != SourceLang::Other {
                if let Ok(meta) = entry.metadata() {
                    if meta.len() > 256 * 1024 {
                        continue;
                    }
                }
                if let Ok(src) = fs::read_to_string(&p) {
                    let rel = p
                        .strip_prefix(base)
                        .unwrap_or(&p)
                        .to_string_lossy()
                        .replace('\\', "/");
                    let (exps, refs) = extract_exports_and_refs(&p, &src);
                    self.exports_by_file.insert(rel.clone(), exps);
                    self.refs_by_file.insert(rel, refs);
                    *budget = budget.saturating_sub(1);
                }
            }
        }
    }

    /// Incrementally re-parse one modified file and compute any downstream caller blast-radius breaks!
    pub fn on_file_edited(&mut self, rel_path: &str, new_source: &str) -> Vec<CallerImpact> {
        let norm_rel = rel_path.replace('\\', "/");
        let old_exports = self
            .exports_by_file
            .get(&norm_rel)
            .cloned()
            .unwrap_or_default();

        let (new_exports, new_refs) = extract_exports_and_refs(Path::new(&norm_rel), new_source);

        let mut broken: Vec<(String, String)> = Vec::new();
        for old_sym in &old_exports {
            match new_exports.iter().find(|n| n.name == old_sym.name) {
                None => {
                    broken.push((
                        old_sym.name.clone(),
                        format!("exported symbol `{}` was removed/renamed", old_sym.name),
                    ));
                }
                Some(new_sym) => {
                    if let (Some(oa), Some(na)) = (old_sym.arity, new_sym.arity) {
                        if oa != na {
                            broken.push((
                                old_sym.name.clone(),
                                format!(
                                    "signature arity of `{}` changed ({oa} -> {na} params)",
                                    old_sym.name
                                ),
                            ));
                        }
                    }
                }
            }
        }

        self.exports_by_file.insert(norm_rel.clone(), new_exports);
        self.refs_by_file.insert(norm_rel.clone(), new_refs);

        if broken.is_empty() {
            return Vec::new();
        }

        let mut impacts = Vec::new();
        for (sym_name, reason) in broken {
            for (other_file, refs) in &self.refs_by_file {
                if other_file == &norm_rel {
                    continue;
                }
                if let Some(hit_ref) = refs.iter().find(|r| r.name == sym_name) {
                    impacts.push(CallerImpact {
                        symbol: sym_name.clone(),
                        caller_file: other_file.clone(),
                        line: hit_ref.line,
                        reason: reason.clone(),
                    });
                }
            }
        }
        impacts.sort_by(|a, b| a.caller_file.cmp(&b.caller_file));
        impacts.truncate(8);
        impacts
    }

    pub fn callers_of_file(&self, rel_path: &str) -> Vec<CallerImpact> {
        let norm_rel = rel_path.replace('\\', "/");
        let Some(exps) = self.exports_by_file.get(&norm_rel) else {
            return Vec::new();
        };
        let exp_names: HashSet<&str> = exps.iter().map(|e| e.name.as_str()).collect();
        if exp_names.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        for (other, refs) in &self.refs_by_file {
            if other == &norm_rel {
                continue;
            }
            for r in refs {
                if exp_names.contains(r.name.as_str()) {
                    out.push(CallerImpact {
                        symbol: r.name.clone(),
                        caller_file: other.clone(),
                        line: r.line,
                        reason: "references export".to_string(),
                    });
                    break;
                }
            }
        }
        out.sort_by(|a, b| a.caller_file.cmp(&b.caller_file));
        out.truncate(10);
        out
    }
}

pub fn extract_exports_and_refs(path: &Path, source: &str) -> (Vec<ExportedSymbol>, Vec<SymbolRef>) {
    let lang = SourceLang::from_path(path);
    let Some(ts_lang) = lang.ts_language() else {
        return (Vec::new(), Vec::new());
    };
    let mut parser = Parser::new();
    if parser.set_language(&ts_lang).is_err() {
        return (Vec::new(), Vec::new());
    }
    let Some(tree) = parser.parse(source, None) else {
        return (Vec::new(), Vec::new());
    };

    let mut exports = Vec::new();
    let mut refs = Vec::new();
    let mut seen_refs = HashSet::new();
    walk_symbols(
        tree.root_node(),
        source.as_bytes(),
        lang,
        false,
        &mut exports,
        &mut refs,
        &mut seen_refs,
    );
    (exports, refs)
}

fn count_named_params(params_node: Node<'_>) -> usize {
    let mut cursor = params_node.walk();
    params_node
        .named_children(&mut cursor)
        .filter(|c| !c.kind().contains("comment") && c.kind() != "self_parameter")
        .count()
}

fn walk_symbols(
    node: Node<'_>,
    src: &[u8],
    lang: SourceLang,
    parent_exported: bool,
    exports: &mut Vec<ExportedSymbol>,
    refs: &mut Vec<SymbolRef>,
    seen_refs: &mut HashSet<(String, usize)>,
) {
    let kind = node.kind();
    if kind.contains("comment") {
        return;
    }

    let is_export_wrapper = kind == "export_statement";
    let is_rust_pub = lang == SourceLang::Rust
        && (0..node.child_count())
            .filter_map(|i| node.child(i))
            .any(|c| c.kind() == "visibility_modifier");
    let is_py_top = lang == SourceLang::Python
        && node
            .parent()
            .map(|p| p.kind() == "module")
            .unwrap_or(false);

    let exported_here = parent_exported || is_export_wrapper || is_rust_pub || is_py_top;

    if exported_here {
        match kind {
            "function_declaration" | "function_definition" | "function_item" => {
                if let Some(n) = node.child_by_field_name("name") {
                    if let Ok(name) = n.utf8_text(src) {
                        if !name.starts_with('_') {
                            let arity = node
                                .child_by_field_name("parameters")
                                .map(count_named_params);
                            exports.push(ExportedSymbol {
                                name: name.to_string(),
                                kind: "fn".to_string(),
                                arity,
                                line: n.start_position().row + 1,
                            });
                        }
                    }
                }
            }
            "class_declaration"
            | "interface_declaration"
            | "type_alias_declaration"
            | "class_definition"
            | "struct_item"
            | "enum_item"
            | "trait_item" => {
                if let Some(n) = node.child_by_field_name("name") {
                    if let Ok(name) = n.utf8_text(src) {
                        if !name.starts_with('_') {
                            exports.push(ExportedSymbol {
                                name: name.to_string(),
                                kind: "type".to_string(),
                                arity: None,
                                line: n.start_position().row + 1,
                            });
                        }
                    }
                }
            }
            "variable_declarator" => {
                if let Some(n) = node.child_by_field_name("name") {
                    if let Ok(name) = n.utf8_text(src) {
                        exports.push(ExportedSymbol {
                            name: name.to_string(),
                            kind: "const".to_string(),
                            arity: None,
                            line: n.start_position().row + 1,
                        });
                    }
                }
            }
            _ => {}
        }
    }

    // Collect symbol call/import references
    if matches!(kind, "call_expression" | "call" | "import_specifier") {
        let target = node
            .child_by_field_name("function")
            .or_else(|| node.child_by_field_name("name"));
        if let Some(tn) = target {
            if let Ok(raw) = tn.utf8_text(src) {
                let tail = raw.rsplit(['.', ':']).next().unwrap_or(raw).trim();
                if tail.len() >= 3 && tail.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                    let ln = tn.start_position().row + 1;
                    let key = (tail.to_string(), ln);
                    if seen_refs.insert(key) {
                        refs.push(SymbolRef {
                            name: tail.to_string(),
                            line: ln,
                        });
                    }
                }
            }
        }
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        walk_symbols(
            child,
            src,
            lang,
            is_export_wrapper,
            exports,
            refs,
            seen_refs,
        );
    }
}
