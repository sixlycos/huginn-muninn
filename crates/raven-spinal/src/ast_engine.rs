#![forbid(unsafe_code)]

use std::ops::Range;
use std::path::Path;

use anyhow::{anyhow, Result};
use globset::Glob;
use raven_protocol::{SpinalHit, SpinalMatcherKind, SpinalRule};
use regex::Regex;
use tree_sitter::{Language, Node, Parser, Query, QueryCursor, StreamingIterator};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceLang {
    TypeScript,
    Tsx,
    Python,
    Rust,
    Other,
}

impl SourceLang {
    pub fn from_path(path: &Path) -> Self {
        match path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase()
            .as_str()
        {
            "ts" | "mts" | "cts" => Self::TypeScript,
            "tsx" | "jsx" | "js" | "mjs" | "cjs" => Self::Tsx,
            "py" => Self::Python,
            "rs" => Self::Rust,
            _ => Self::Other,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::TypeScript => "typescript",
            Self::Tsx => "tsx",
            Self::Python => "python",
            Self::Rust => "rust",
            Self::Other => "any",
        }
    }

    pub fn matches_rule_lang(&self, rule_lang: &str) -> bool {
        let rl = rule_lang.trim().to_ascii_lowercase();
        if rl.is_empty() || rl == "any" || rl == "*" {
            return true;
        }
        match self {
            Self::TypeScript => matches!(rl.as_str(), "typescript" | "ts" | "ts/tsx" | "js/ts"),
            Self::Tsx => matches!(rl.as_str(), "tsx" | "typescript" | "ts" | "ts/tsx" | "js" | "js/ts"),
            Self::Python => matches!(rl.as_str(), "python" | "py"),
            Self::Rust => matches!(rl.as_str(), "rust" | "rs"),
            Self::Other => false,
        }
    }

    pub fn ts_language(&self) -> Option<Language> {
        match self {
            Self::TypeScript => Some(tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into()),
            Self::Tsx => Some(tree_sitter_typescript::LANGUAGE_TSX.into()),
            Self::Python => Some(tree_sitter_python::LANGUAGE.into()),
            Self::Rust => Some(tree_sitter_rust::LANGUAGE.into()),
            Self::Other => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ParsedFileAnalysis {
    pub lang: SourceLang,
    pub syntax_ok: bool,
    pub syntax_error_line: Option<usize>,
    /// Exact byte-length-preserving source with all AST comment nodes masked out as spaces.
    pub comment_masked_code: String,
    pub enclosing_symbols: Vec<(Range<usize>, String)>,
}

fn collect_ast_facts(
    node: Node<'_>,
    src: &[u8],
    comments: &mut Vec<Range<usize>>,
    symbols: &mut Vec<(Range<usize>, String)>,
    first_err_line: &mut Option<usize>,
) {
    if (node.is_error() || node.is_missing()) && first_err_line.is_none() {
        *first_err_line = Some(node.start_position().row + 1);
    }
    let kind = node.kind();
    if kind.contains("comment") {
        comments.push(node.byte_range());
        return;
    }
    if matches!(
        kind,
        "function_declaration"
            | "method_definition"
            | "class_declaration"
            | "interface_declaration"
            | "type_alias_declaration"
            | "function_definition"
            | "class_definition"
            | "function_item"
            | "struct_item"
            | "impl_item"
    ) {
        if let Some(name_node) = node.child_by_field_name("name") {
            if let Ok(name) = name_node.utf8_text(src) {
                symbols.push((node.byte_range(), name.to_string()));
            }
        }
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_ast_facts(child, src, comments, symbols, first_err_line);
    }
}

pub fn parse_and_mask(path: &Path, source: &str) -> ParsedFileAnalysis {
    let lang = SourceLang::from_path(path);
    let Some(ts_lang) = lang.ts_language() else {
        return ParsedFileAnalysis {
            lang,
            syntax_ok: true,
            syntax_error_line: None,
            comment_masked_code: source.to_string(),
            enclosing_symbols: Vec::new(),
        };
    };

    let mut parser = Parser::new();
    if parser.set_language(&ts_lang).is_err() {
        return ParsedFileAnalysis {
            lang,
            syntax_ok: true,
            syntax_error_line: None,
            comment_masked_code: source.to_string(),
            enclosing_symbols: Vec::new(),
        };
    }

    let Some(tree) = parser.parse(source, None) else {
        return ParsedFileAnalysis {
            lang,
            syntax_ok: true,
            syntax_error_line: None,
            comment_masked_code: source.to_string(),
            enclosing_symbols: Vec::new(),
        };
    };

    let root = tree.root_node();
    let mut comments = Vec::new();
    let mut symbols = Vec::new();
    let mut first_err_line = None;
    collect_ast_facts(root, source.as_bytes(), &mut comments, &mut symbols, &mut first_err_line);

    let mut masked = source.as_bytes().to_vec();
    for r in comments {
        let end = r.end.min(masked.len());
        for b in &mut masked[r.start..end] {
            if *b != b'\n' && *b != b'\r' {
                *b = b' ';
            }
        }
    }
    let comment_masked_code = String::from_utf8(masked).unwrap_or_else(|_| source.to_string());

    ParsedFileAnalysis {
        lang,
        syntax_ok: !root.has_error(),
        syntax_error_line: first_err_line,
        comment_masked_code,
        enclosing_symbols: symbols,
    }
}

pub fn symbol_at_offset(analysis: &ParsedFileAnalysis, byte_offset: usize) -> Option<String> {
    analysis
        .enclosing_symbols
        .iter()
        .rev()
        .find(|(range, _)| byte_offset >= range.start && byte_offset <= range.end)
        .map(|(_, name)| name.clone())
}

fn byte_offset_to_line(text: &str, offset: usize) -> (usize, String) {
    let clamped = offset.min(text.len());
    let line_num = text[..clamped].bytes().filter(|&b| b == b'\n').count() + 1;
    let line_str = text
        .lines()
        .nth(line_num.saturating_sub(1))
        .unwrap_or("")
        .trim()
        .chars()
        .take(100)
        .collect();
    (line_num, line_str)
}

fn glob_matches(glob_pat: &str, rel_path: &str) -> bool {
    let pat = glob_pat.trim();
    if pat.is_empty() || pat == "**" || pat == "*" {
        return true;
    }
    Glob::new(pat)
        .ok()
        .map(|g| g.compile_matcher().is_match(rel_path))
        .unwrap_or(true)
}

/// Evaluate active Spinal Rules against a single file in <0.5ms using AST comment-masking + Tree-sitter queries.
pub fn evaluate_spinal_rules(
    rel_path: &str,
    source: &str,
    analysis: &ParsedFileAnalysis,
    rules: &[SpinalRule],
    project_id: Option<&str>,
) -> Vec<SpinalHit> {
    let mut hits = Vec::new();
    let norm_rel = rel_path.replace('\\', "/");

    for rule in rules {
        if !rule.enabled {
            continue;
        }
        if rule.scope_project != "*" && !rule.scope_project.is_empty() {
            if project_id != Some(rule.scope_project.as_str()) {
                continue;
            }
        }
        if !analysis.lang.matches_rule_lang(&rule.language) {
            continue;
        }
        if !glob_matches(&rule.path_glob, &norm_rel) {
            continue;
        }

        // Check anti-pattern safety companion guard on non-comment code first
        if !rule.anti_pattern_guard.trim().is_empty() {
            if let Ok(guard_re) = Regex::new(&rule.anti_pattern_guard) {
                if guard_re.is_match(&analysis.comment_masked_code) {
                    continue;
                }
            }
        }

        match rule.matcher_kind {
            SpinalMatcherKind::CodeOnlyRegex | SpinalMatcherKind::CoOccurrence => {
                if let Ok(re) = Regex::new(&rule.matcher_expr) {
                    if let Some(m) = re.find(&analysis.comment_masked_code) {
                        let (line, snippet) = byte_offset_to_line(source, m.start());
                        hits.push(SpinalHit {
                            rule_id: rule.rule_id.clone(),
                            severity: rule.severity.clone(),
                            line,
                            snippet,
                            hint: rule.hint.clone(),
                        });
                    }
                }
            }
            SpinalMatcherKind::TreeSitterQuery => {
                if let Some(hit) = run_ts_query(analysis.lang, source, rule) {
                    hits.push(hit);
                }
            }
        }
    }

    hits
}

fn run_ts_query(lang: SourceLang, source: &str, rule: &SpinalRule) -> Option<SpinalHit> {
    let ts_lang = lang.ts_language()?;
    let mut parser = Parser::new();
    parser.set_language(&ts_lang).ok()?;
    let tree = parser.parse(source, None)?;
    let query = Query::new(&ts_lang, &rule.matcher_expr).ok()?;
    let mut cursor = QueryCursor::new();
    let mut matches = cursor.matches(&query, tree.root_node(), source.as_bytes());
    if let Some(m) = matches.next() {
        let node = m
            .captures
            .first()
            .map(|c| c.node)
            .unwrap_or_else(|| tree.root_node());
        let (line, snippet) = byte_offset_to_line(source, node.start_byte());
        return Some(SpinalHit {
            rule_id: rule.rule_id.clone(),
            severity: rule.severity.clone(),
            line,
            snippet,
            hint: rule.hint.clone(),
        });
    }
    None
}

pub fn validate_rule_separates_bad_from_good(
    rule: &SpinalRule,
    sample_path: &Path,
    bad_code: &str,
    good_code: &str,
) -> Result<()> {
    let bad_analysis = parse_and_mask(sample_path, bad_code);
    let good_analysis = parse_and_mask(sample_path, good_code);
    let rel = sample_path.to_string_lossy();
    let bad_hits = evaluate_spinal_rules(&rel, bad_code, &bad_analysis, std::slice::from_ref(rule), Some(&rule.scope_project));
    if bad_hits.is_empty() {
        return Err(anyhow!("Candidate rule did not match bad_pattern"));
    }
    let good_hits = evaluate_spinal_rules(&rel, good_code, &good_analysis, std::slice::from_ref(rule), Some(&rule.scope_project));
    if !good_hits.is_empty() {
        return Err(anyhow!("Candidate rule false-positived on good_pattern"));
    }
    Ok(())
}
