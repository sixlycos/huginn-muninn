#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::ops::Range;
use std::path::Path;

use tree_sitter::{Language, Node, Parser};

thread_local! {
    static CACHED_PARSERS: RefCell<[Option<Parser>; 5]> = const {
        RefCell::new([None, None, None, None, None])
    };
}

pub(crate) fn parse_with_cached_parser(
    lang: BuiltinLang,
    source: &[u8],
) -> Option<tree_sitter::Tree> {
    let slot = match lang {
        BuiltinLang::TypeScript | BuiltinLang::WebSfc => 0,
        BuiltinLang::Tsx | BuiltinLang::JavaScript => 1,
        BuiltinLang::Python => 2,
        BuiltinLang::Rust => 3,
        BuiltinLang::Go => 4,
    };
    CACHED_PARSERS.with(|cell| {
        let mut parsers = cell.borrow_mut();
        if parsers[slot].is_none() {
            let mut p = Parser::new();
            if p.set_language(&lang.ts_language()).is_err() {
                return None;
            }
            parsers[slot] = Some(p);
        }
        let parser = parsers[slot].as_mut()?;
        parser.reset();
        parser.parse(source, None)
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BuiltinLang {
    TypeScript,
    Tsx,
    JavaScript,
    WebSfc, // .vue, .svelte, .astro (<script> extracted with exact line preservation)
    Python,
    Rust,
    Go,
}

impl BuiltinLang {
    pub fn from_path(path: &Path) -> Option<Self> {
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        match ext.as_str() {
            "ts" | "mts" | "cts" => Some(Self::TypeScript),
            "tsx" | "jsx" => Some(Self::Tsx),
            "js" | "mjs" | "cjs" => Some(Self::JavaScript),
            "vue" | "svelte" | "astro" => Some(Self::WebSfc),
            "py" | "pyi" => Some(Self::Python),
            "rs" => Some(Self::Rust),
            "go" => Some(Self::Go),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::TypeScript => "typescript",
            Self::Tsx => "tsx",
            Self::JavaScript => "javascript",
            Self::WebSfc => "sfc",
            Self::Python => "python",
            Self::Rust => "rust",
            Self::Go => "go",
        }
    }

    pub fn matches_filter(&self, filter: &str) -> bool {
        let f = filter.trim().to_ascii_lowercase();
        if f.is_empty() || f == "*" || f == "any" {
            return true;
        }
        match self {
            Self::TypeScript => matches!(f.as_str(), "typescript" | "ts" | "ts/js" | "js/ts"),
            Self::Tsx => matches!(
                f.as_str(),
                "tsx" | "typescript" | "ts" | "javascript" | "js" | "ts/js" | "js/ts"
            ),
            Self::JavaScript => matches!(f.as_str(), "javascript" | "js" | "ts/js" | "js/ts"),
            Self::WebSfc => matches!(
                f.as_str(),
                "sfc"
                    | "vue"
                    | "svelte"
                    | "astro"
                    | "typescript"
                    | "ts"
                    | "javascript"
                    | "js"
                    | "ts/js"
            ),
            Self::Python => matches!(f.as_str(), "python" | "py"),
            Self::Rust => matches!(f.as_str(), "rust" | "rs"),
            Self::Go => matches!(f.as_str(), "go" | "golang"),
        }
    }

    pub fn ts_language(&self) -> Language {
        match self {
            Self::TypeScript | Self::WebSfc => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
            Self::Tsx | Self::JavaScript => tree_sitter_typescript::LANGUAGE_TSX.into(),
            Self::Python => tree_sitter_python::LANGUAGE.into(),
            Self::Rust => tree_sitter_rust::LANGUAGE.into(),
            Self::Go => tree_sitter_go::LANGUAGE.into(),
        }
    }
}

/// Authoritative list of build, cache, VCS, and harness directories skipped during workspace scans.
pub fn is_ignored_workspace_dir(name: &str) -> bool {
    matches!(
        name,
        ".git"
            | "node_modules"
            | "target"
            | "dist"
            | "build"
            | ".next"
            | ".nuxt"
            | ".svelte-kit"
            | ".turbo"
            | ".wrangler"
            | ".cloudflare"
            | ".vercel"
            | ".netlify"
            | ".output"
            | ".cache"
            | ".pytest_cache"
            | ".venv"
            | "venv"
            | "vendor"
            | "__pycache__"
            | ".cm"
            | ".muninn"
            | ".raven"
            | ".orca"
    )
}

/// Resolve the effective Tree-sitter dialect for a file, promoting `.astro` and
/// `<script lang="tsx"|"jsx">` Web SFC components from TypeScript to TSX.
pub fn detect_effective_parse_lang(
    path: &Path,
    lang: BuiltinLang,
    effective_code: &str,
) -> BuiltinLang {
    if lang != BuiltinLang::WebSfc {
        return lang;
    }
    let is_astro = path
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("astro"));
    if is_astro {
        return BuiltinLang::Tsx;
    }
    let lower = effective_code.to_ascii_lowercase();
    if lower.contains("lang=\"tsx\"")
        || lower.contains("lang='tsx'")
        || lower.contains("lang=\"jsx\"")
        || lower.contains("lang='jsx'")
    {
        BuiltinLang::Tsx
    } else {
        lang
    }
}

/// Detect extended languages (including C/C++/Java/C#, loadable via local grammar plugin dir).
pub fn detect_extended_language(path: &Path) -> Option<&'static str> {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "c" | "h" => Some("c"),
        "cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx" => Some("cpp"),
        "java" => Some("java"),
        "cs" => Some("csharp"),
        "kt" | "kts" => Some("kotlin"),
        "swift" => Some("swift"),
        "dart" => Some("dart"),
        "rb" => Some("ruby"),
        "php" => Some("php"),
        "zig" => Some("zig"),
        "sol" => Some("solidity"),
        "lua" => Some("lua"),
        "ex" | "exs" => Some("elixir"),
        "scala" | "sc" => Some("scala"),
        "hs" => Some("haskell"),
        "ml" | "mli" => Some("ocaml"),
        "gleam" => Some("gleam"),
        "nim" => Some("nim"),
        "clj" | "cljs" => Some("clojure"),
        "erl" | "hrl" => Some("erlang"),
        "r" => Some("r"),
        "jl" => Some("julia"),
        "pl" | "pm" => Some("perl"),
        "groovy" => Some("groovy"),
        "sh" | "bash" | "zsh" => Some("bash"),
        "ps1" | "psm1" => Some("powershell"),
        "sql" => Some("sql"),
        "proto" => Some("protobuf"),
        "graphql" | "gql" => Some("graphql"),
        "tf" | "hcl" => Some("hcl"),
        "nix" => Some("nix"),
        "wgsl" => Some("wgsl"),
        "objc" | "mm" => Some("objective-c"),
        "f90" | "f95" => Some("fortran"),
        _ => None,
    }
}

fn is_non_code_script_open_tag(open_tag_lower: &str) -> bool {
    // Skip SEO JSON-LD, import maps, speculation rules, and inert HTML/Mustache templates.
    for marker in [
        "ld+json",
        "application/json",
        "importmap",
        "speculationrules",
        "text/plain",
        "text/html",
        "text/template",
        "x-template",
    ] {
        if open_tag_lower.contains(marker) {
            return true;
        }
    }
    false
}

/// Mask everything outside Astro `--- ... ---` frontmatter and executable `<script...>` ... `</script>`
/// blocks with spaces while preserving `\n` / `\r`, so Vue / Svelte / Astro components parse cleanly
/// with exact 1-based line numbers and never choke on `<script type="application/ld+json">`.
pub fn extract_sfc_script_preserving_lines(source: &str) -> String {
    let bytes = source.as_bytes();
    let mut out = vec![b' '; bytes.len()];
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'\n' || b == b'\r' {
            out[i] = b;
        }
    }

    let mut search_from = 0usize;
    let bom_skip = if source.starts_with('\u{feff}') { 3 } else { 0 };
    let after_bom = &source[bom_skip..];
    if let Some(rest_after_open) = after_bom
        .strip_prefix("---\n")
        .or_else(|| after_bom.strip_prefix("---\r\n"))
    {
        let fm_start = source.len() - rest_after_open.len();
        let mut cursor = fm_start;
        for line in rest_after_open.split_inclusive('\n') {
            let trimmed = line.trim_end_matches(['\r', '\n']);
            if trimmed == "---" {
                out[fm_start..cursor].copy_from_slice(&bytes[fm_start..cursor]);
                search_from = cursor + line.len();
                break;
            }
            cursor += line.len();
        }
    }

    let lower = source.to_ascii_lowercase();
    while let Some(rel_open) = lower[search_from..].find("<script") {
        let open_start = search_from + rel_open;
        // Require `<script>` or `<script ...>` boundary (not `<scripture>`)
        let next_ch = lower.as_bytes().get(open_start + "<script".len()).copied();
        if !matches!(next_ch, Some(b'>' | b' ' | b'\t' | b'\r' | b'\n' | b'/')) {
            search_from = open_start + "<script".len();
            continue;
        }
        let Some(rel_gt) = lower[open_start..].find('>') else {
            break;
        };
        let open_end = open_start + rel_gt;
        let open_tag = &lower[open_start..=open_end];
        if open_tag.ends_with("/>") {
            search_from = open_end + 1;
            continue;
        }
        let body_start = open_end + 1;
        let Some(rel_close) = lower[body_start..].find("</script>") else {
            break;
        };
        let body_end = body_start + rel_close;
        if !is_non_code_script_open_tag(open_tag) {
            out[body_start..body_end].copy_from_slice(&bytes[body_start..body_end]);
        }
        search_from = body_end + "</script>".len();
    }

    String::from_utf8(out).unwrap_or_default()
}

#[derive(Debug, Clone)]
pub struct ParsedSource {
    pub lang: Option<BuiltinLang>,
    pub effective_code: String,
    pub comment_masked_code: String,
    pub syntax_ok: bool,
    pub syntax_error_line: Option<usize>,
}

fn collect_comments_and_errors(
    node: Node<'_>,
    comments: &mut Vec<Range<usize>>,
    first_err: &mut Option<usize>,
) {
    if (node.is_error() || node.is_missing()) && first_err.is_none() {
        *first_err = Some(node.start_position().row + 1);
    }
    let kind = node.kind();
    if kind.contains("comment") {
        comments.push(node.byte_range());
        return;
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_comments_and_errors(child, comments, first_err);
    }
}

/// Confirm that a proposed insertion belongs to the expression reported by the compiler.
pub fn at_diagnostic_expression(
    path: &Path,
    source: &[u8],
    anchor: usize,
    inserted: usize,
) -> bool {
    let Some(lang) = BuiltinLang::from_path(path) else {
        return false;
    };
    let Some(tree) = parse_with_cached_parser(lang, source) else {
        return false;
    };
    let mut current = tree
        .root_node()
        .descendant_for_byte_range(inserted, inserted + 1);
    let mut expression = false;
    while let Some(node) = current {
        let kind = node.kind();
        if kind.contains("comment")
            || kind.contains("string")
            || kind == "template_literal"
            || node.is_error()
        {
            return false;
        }
        if matches!(
            kind,
            "call_expression" | "reference_expression" | "await_expression" | "try_expression"
        ) {
            expression = true;
            if node.start_byte() == anchor {
                return true;
            }
        }
        // tsc can point at the declaration name rather than its initializer.
        if expression
            && matches!(lang, BuiltinLang::TypeScript | BuiltinLang::Tsx)
            && matches!(kind, "variable_declarator" | "assignment_expression")
            && node.start_byte() == anchor
        {
            return true;
        }
        current = node.parent();
    }
    false
}

pub fn parse_and_mask(path: &Path, raw_source: &str) -> ParsedSource {
    parse_tree_and_mask(path, raw_source).0
}

fn finish_parsed_source(
    lang: BuiltinLang,
    effective_code: String,
    tree: Option<tree_sitter::Tree>,
) -> (ParsedSource, Option<tree_sitter::Tree>) {
    let Some(tree) = tree else {
        return (
            ParsedSource {
                lang: Some(lang),
                comment_masked_code: effective_code.clone(),
                effective_code,
                syntax_ok: false,
                syntax_error_line: None,
            },
            None,
        );
    };

    let root = tree.root_node();
    let (comment_masked_code, first_err) = mask_tree_comments(root, &effective_code);
    let parsed = ParsedSource {
        lang: Some(lang),
        effective_code,
        comment_masked_code,
        syntax_ok: !root.has_error(),
        syntax_error_line: first_err,
    };
    (parsed, Some(tree))
}

pub(crate) fn parse_tree_and_mask(
    path: &Path,
    raw_source: &str,
) -> (ParsedSource, Option<tree_sitter::Tree>) {
    let Some(lang) = BuiltinLang::from_path(path) else {
        return (
            ParsedSource {
                lang: None,
                effective_code: raw_source.to_string(),
                comment_masked_code: raw_source.to_string(),
                syntax_ok: true,
                syntax_error_line: None,
            },
            None,
        );
    };

    let effective_code = if lang == BuiltinLang::WebSfc {
        extract_sfc_script_preserving_lines(raw_source)
    } else {
        raw_source.to_string()
    };

    let parse_lang = detect_effective_parse_lang(path, lang, raw_source);
    let tree = parse_with_cached_parser(parse_lang, effective_code.as_bytes());
    finish_parsed_source(lang, effective_code, tree)
}

pub(crate) fn mask_tree_comments(root: Node<'_>, effective_code: &str) -> (String, Option<usize>) {
    let mut comments = Vec::new();
    let mut first_err = None;
    collect_comments_and_errors(root, &mut comments, &mut first_err);
    if comments.is_empty() {
        return (effective_code.to_string(), first_err);
    }

    let mut masked = effective_code.as_bytes().to_vec();
    for r in comments {
        let end = r.end.min(masked.len());
        for b in &mut masked[r.start..end] {
            if *b != b'\n' && *b != b'\r' {
                *b = b' ';
            }
        }
    }

    (
        String::from_utf8(masked).unwrap_or_else(|_| effective_code.to_string()),
        first_err,
    )
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{
        detect_effective_parse_lang, finish_parsed_source, is_ignored_workspace_dir,
        parse_and_mask, BuiltinLang,
    };

    #[test]
    fn ignored_workspace_dir_covers_all_standard_artifacts() {
        for dir in [
            ".git",
            "node_modules",
            "target",
            "dist",
            "build",
            ".next",
            ".svelte-kit",
            ".wrangler",
            "__pycache__",
            ".muninn",
            ".orca",
        ] {
            assert!(is_ignored_workspace_dir(dir), "should ignore {dir}");
        }
        assert!(!is_ignored_workspace_dir("src"));
        assert!(!is_ignored_workspace_dir("crates"));
    }

    #[test]
    fn detect_effective_parse_lang_promotes_astro_and_tsx_sfc_only() {
        assert_eq!(
            detect_effective_parse_lang(
                Path::new("src/Page.astro"),
                BuiltinLang::WebSfc,
                "---\n---"
            ),
            BuiltinLang::Tsx
        );
        assert_eq!(
            detect_effective_parse_lang(
                Path::new("src/Badge.vue"),
                BuiltinLang::WebSfc,
                "<script setup lang=\"tsx\">\nexport const x = <div />;\n</script>"
            ),
            BuiltinLang::Tsx
        );
        assert_eq!(
            detect_effective_parse_lang(
                Path::new("src/Util.vue"),
                BuiltinLang::WebSfc,
                "<script lang=\"ts\">\nexport const id = <T>(v: T): T => v;\n</script>"
            ),
            BuiltinLang::WebSfc
        );
        let vue_ts = parse_and_mask(
            Path::new("src/Util.vue"),
            "<script lang=\"ts\">\nexport const id = <T>(v: T): T => v;\n</script>",
        );
        assert!(vue_ts.syntax_ok);
    }

    #[test]
    fn failed_tree_parse_never_reports_syntax_ok_true() {
        let (parsed, tree) =
            finish_parsed_source(BuiltinLang::Rust, "pub fn broken(".to_string(), None);
        assert!(tree.is_none());
        assert!(
            !parsed.syntax_ok,
            "missing parse tree must report syntax_ok = false"
        );
    }
}
