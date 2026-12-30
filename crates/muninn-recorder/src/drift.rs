#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::Path;

use muninn_polyglot::languages::{extract_sfc_script_preserving_lines, BuiltinLang};
use serde::{Deserialize, Serialize};
use tree_sitter::{Node, Parser};

use crate::git_store::{read_blob, read_head_and_branch, read_head_file_blob, GitRepoPaths};
use crate::ledger::{WriteEntry, WritesLedger};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hunk {
    /// Content anchor: `blake3(normalized hunk tokens)` for overwrite tracking independent of line shifts.
    pub anchor: String,
    /// Number of non-empty normalized lines in this hunk (used for shift-resilient survival checks).
    #[serde(default)]
    pub line_count: usize,
    /// 1-based inclusive line numbers in current disk file (display-only).
    pub start_line: usize,
    pub end_line: usize,
    /// Up to 2 verbatim lines immediately above the hunk.
    pub context_before: Vec<String>,
    /// Up to 2 verbatim lines immediately below the hunk.
    pub context_after: Vec<String>,
    /// Concise first changed line (trimmed, <= 120 chars) for human/agent prompts.
    pub first_line: String,
}

/// Format a hunk's line range concisely (`L40` or `L40-52`).
pub fn format_hunk_range(h: &Hunk) -> String {
    if h.start_line == h.end_line {
        format!("L{}", h.start_line)
    } else {
        format!("L{}-{}", h.start_line, h.end_line)
    }
}

fn normalize_ws_line(line: &str) -> Option<Cow<'_, str>> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    let bytes = trimmed.as_bytes();
    let mut prev_space = false;
    let mut already_canonical = true;
    for &b in bytes {
        if b >= 0x80 || (b <= b' ' && b != b' ') {
            already_canonical = false;
            break;
        }
        if b == b' ' {
            if prev_space {
                already_canonical = false;
                break;
            }
            prev_space = true;
        } else {
            prev_space = false;
        }
    }
    if already_canonical {
        return Some(Cow::Borrowed(trimmed));
    }

    let mut out = String::with_capacity(trimmed.len());
    for word in trimmed.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    (!out.is_empty()).then_some(Cow::Owned(out))
}

fn hex_to_blake3_bytes(hex: &str) -> Option<[u8; 32]> {
    if hex.len() != 64 {
        return None;
    }
    let bytes = hex.as_bytes();
    let decode_nibble = |b: u8| -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    };
    let mut out = [0u8; 32];
    for (i, slot) in out.iter_mut().enumerate() {
        let hi = decode_nibble(bytes[i * 2])?;
        let lo = decode_nibble(bytes[i * 2 + 1])?;
        *slot = (hi << 4) | lo;
    }
    Some(out)
}

/// Pre-normalized source lines reused across multiple hunks without redundant allocations.
pub(crate) struct NormalizedSourceLines<'a> {
    lines: Vec<Cow<'a, str>>,
}

impl<'a> NormalizedSourceLines<'a> {
    pub(crate) fn new(source: &'a str) -> Self {
        let lines = source.lines().filter_map(normalize_ws_line).collect();
        Self { lines }
    }

    pub(crate) fn hunk_survives(&self, hunk: &Hunk) -> bool {
        if hunk.first_line.starts_with("- ") || hunk.line_count == 0 {
            return true;
        }
        if self.lines.len() < hunk.line_count {
            return false;
        }
        let Some(expected_hash) = hex_to_blake3_bytes(&hunk.anchor) else {
            return false;
        };

        // Prefilter window start by normalized first-line equality whenever `first_line` was not truncated (`…`).
        let exact_first = (!hunk.first_line.is_empty() && !hunk.first_line.ends_with('…'))
            .then(|| normalize_ws_line(&hunk.first_line))
            .flatten();

        for win in self.lines.windows(hunk.line_count) {
            if let Some(ref first_norm) = exact_first {
                if win[0].as_ref() != first_norm.as_ref() {
                    continue;
                }
            }
            let mut hasher = blake3::Hasher::new();
            for (idx, line) in win.iter().enumerate() {
                if idx > 0 {
                    hasher.update(b"\n");
                }
                hasher.update(line.as_bytes());
            }
            if hasher.finalize().as_bytes() == &expected_hash {
                return true;
            }
        }
        false
    }
}

/// Check whether an external hunk's normalized content anchor still survives anywhere in `new_source`
/// (resilient to line number shifts and indentation changes).
pub fn hunk_survives_in_source(hunk: &Hunk, new_source: &str) -> bool {
    if hunk.first_line.starts_with("- ") || hunk.line_count == 0 {
        return true;
    }
    NormalizedSourceLines::new(new_source).hunk_survives(hunk)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Drift {
    None,
    GitOp,
    FormatOnly,
    ImportReorder,
    External(Vec<Hunk>),
}

/// Classify the difference between `disk` and the last AI-written `ledger_entry` in strict order:
/// 1. `disk == agent_blob` -> `Drift::None`
/// 2. Current `HEAD != ledger_entry.head_oid` and `disk == HEAD:path` (exact or LF-normalized) ->
///    `Drift::GitOp` (and removes stale ledger entry from `writes.json`)
/// 3. LF-only difference (`\r\n` <-> `\n`) -> `Drift::FormatOnly`
/// 4. Tree-sitter syntax parse error (half-written file) -> fall back to line diff (`External`), NEVER `FormatOnly`
/// 5. Tree-sitter token sequence (ignoring whitespace; comments preserved as tokens) equal -> `Drift::FormatOnly`
/// 6. Non-import tokens equal and canonical import items multiset equal -> `Drift::ImportReorder`
/// 7. Otherwise -> `Drift::External(Vec<Hunk>)` with content anchor + ±2 context lines + 1-based line range.
pub fn classify_drift(
    rel_path: &str,
    disk: &[u8],
    ledger_entry: &WriteEntry,
    repo: &GitRepoPaths,
) -> Drift {
    let norm_rel = rel_path.replace('\\', "/");

    let Some(agent_bytes) = read_blob(repo, &ledger_entry.agent_blob_oid).ok().flatten() else {
        return Drift::None;
    };

    // 1. Exact byte match
    if disk == agent_bytes.as_slice() {
        return Drift::None;
    }

    // 2. Git operation (branch switch / pull / reset / commit + checkout):
    //    HEAD or branch changed AND disk matches HEAD:path (exact or LF-normalized for `core.autocrlf=true`).
    let (cur_head, cur_branch) = read_head_and_branch(repo);
    let head_changed = cur_head
        .as_deref()
        .is_some_and(|oid| !ledger_entry.head_oid.is_empty() && oid != ledger_entry.head_oid);
    let branch_changed = !ledger_entry.branch.is_empty()
        && !cur_branch.is_empty()
        && cur_branch != ledger_entry.branch;
    if head_changed || branch_changed {
        if let Some(head_bytes) = read_head_file_blob(repo, &norm_rel) {
            if bytes_equal_exact_or_lf(disk, &head_bytes) {
                remove_gitop_ledger_entry(repo, &norm_rel, &ledger_entry.agent_blob_oid);
                return Drift::GitOp;
            }
        }
    }

    classify_content(&norm_rel, disk, &agent_bytes)
}

/// Pure comparison once the caller has checked HEAD.
pub(crate) fn classify_content(norm_rel: &str, disk: &[u8], agent_bytes: &[u8]) -> Drift {
    if disk == agent_bytes {
        return Drift::None;
    }
    // CRLF <-> LF line-ending-only change is never a real logic edit.
    if normalize_lf(disk) == normalize_lf(agent_bytes) {
        return Drift::FormatOnly;
    }

    // Decode UTF-8 (binary files fall back to single-hunk External)
    let (Ok(old_raw), Ok(new_raw)) = (std::str::from_utf8(agent_bytes), std::str::from_utf8(disk))
    else {
        let h = Hunk {
            anchor: blake3::hash(disk).to_hex().to_string(),
            line_count: 0,
            start_line: 1,
            end_line: 1,
            context_before: Vec::new(),
            context_after: Vec::new(),
            first_line: "<binary content changed>".to_string(),
        };
        return Drift::External(vec![h]);
    };

    // Steps 3, 4, 5: AST-aware classification for supported Tree-sitter languages
    if let Some(lang) = BuiltinLang::from_path(Path::new(norm_rel)) {
        let old_code = prepare_ast_source(lang, old_raw);
        let new_code = prepare_ast_source(lang, new_raw);

        if let (Some(old_tree), Some(new_tree)) =
            (parse_tree(lang, &old_code), parse_tree(lang, &new_code))
        {
            // Step 5: syntax error (half-written file) MUST NOT return FormatOnly or ImportReorder!
            if !old_tree.root_node().has_error() && !new_tree.root_node().has_error() {
                // Step 3: Tree-sitter token sequence (whitespace ignored, comments preserved)
                let old_tokens = collect_tokens(old_tree.root_node(), old_code.as_bytes(), lang);
                let new_tokens = collect_tokens(new_tree.root_node(), new_code.as_bytes(), lang);
                if hash_tokens(&old_tokens) == hash_tokens(&new_tokens) {
                    return Drift::FormatOnly;
                }

                // Step 4: Only import block changed and canonical import multiset is identical
                if is_import_reorder_only(
                    old_tree.root_node(),
                    old_code.as_bytes(),
                    new_tree.root_node(),
                    new_code.as_bytes(),
                    lang,
                ) {
                    return Drift::ImportReorder;
                }
            }
        }
    }

    // Step 6: Line-level diff -> External(Vec<Hunk>)
    let hunks = compute_line_hunks(old_raw, new_raw);
    if hunks.is_empty() {
        Drift::None
    } else {
        Drift::External(hunks)
    }
}

fn remove_gitop_ledger_entry(repo: &GitRepoPaths, norm_rel: &str, expected_agent_blob: &str) {
    let p = WritesLedger::path(repo);
    if !p.is_file() {
        return;
    }
    let mut ledger = WritesLedger::load(repo);
    let matches = ledger
        .entries
        .get(norm_rel)
        .is_some_and(|e| e.agent_blob_oid == expected_agent_blob);
    if matches {
        ledger.entries.remove(norm_rel);
        let _ = ledger.save(repo);
    }
}

pub(crate) fn normalize_lf(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\r' && i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
            out.push(b'\n');
            i += 2;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out
}

pub(crate) fn bytes_equal_exact_or_lf(a: &[u8], b: &[u8]) -> bool {
    a == b || normalize_lf(a) == normalize_lf(b)
}

fn prepare_ast_source(lang: BuiltinLang, raw: &str) -> String {
    if lang == BuiltinLang::WebSfc {
        extract_sfc_script_preserving_lines(raw)
    } else {
        raw.to_string()
    }
}

fn parse_tree(lang: BuiltinLang, code: &str) -> Option<tree_sitter::Tree> {
    let mut parser = Parser::new();
    parser.set_language(&lang.ts_language()).ok()?;
    parser.parse(code, None)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum AstToken {
    Comment(String),
    Code(String),
    Open(String),
    Close(String),
    Elision,
}

fn collect_tokens(root: Node, src: &[u8], lang: BuiltinLang) -> Vec<AstToken> {
    let mut out = Vec::new();
    collect_ast_tokens(root, src, lang, &mut out);
    out
}

fn is_structural_boundary_kind(_lang: BuiltinLang, kind: &str) -> bool {
    matches!(
        kind,
        "block"
            | "suite"
            | "statement_block"
            | "class_static_block"
            | "return_statement"
            | "return_expression"
            | "break_statement"
            | "continue_statement"
            | "throw_statement"
            | "yield_expression"
            | "yield"
            | "if_statement"
            | "elif_clause"
            | "else_clause"
            | "for_statement"
            | "for_in_statement"
            | "while_statement"
            | "try_statement"
            | "except_clause"
            | "catch_clause"
            | "finally_clause"
            | "with_statement"
            | "function_definition"
            | "class_definition"
            | "tuple"
            | "tuple_pattern"
            | "tuple_expression"
            | "tuple_type"
            | "elision"
            | "call_expression"
            | "call"
            | "subscript_expression"
            | "subscript"
    )
}

fn collect_js_array_tokens(node: Node, src: &[u8], lang: BuiltinLang, out: &mut Vec<AstToken>) {
    let kind = node.kind();
    out.push(AstToken::Open(kind.to_string()));
    let mut cursor = node.walk();
    let children: Vec<Node> = node.children(&mut cursor).collect();
    let mut expect_elem = false;
    for (i, child) in children.iter().enumerate() {
        let ckind = child.kind();
        if ckind.contains("comment") {
            collect_ast_tokens(*child, src, lang, out);
            continue;
        }
        if !child.is_named() && ckind == "[" {
            out.push(AstToken::Code("[".to_string()));
            expect_elem = true;
            continue;
        }
        if !child.is_named() && ckind == "]" {
            out.push(AstToken::Code("]".to_string()));
            expect_elem = false;
            continue;
        }
        if !child.is_named() && ckind == "," {
            if expect_elem {
                // Sparse array / destructuring elision (`[,]`, `[1,,]`, `[1, , 2]`, `[, b]`)
                out.push(AstToken::Elision);
                out.push(AstToken::Code(",".to_string()));
                expect_elem = true;
            } else {
                let next_nc = children[i + 1..]
                    .iter()
                    .find(|n| !n.kind().contains("comment"));
                if next_nc.is_some_and(|n| !n.is_named() && n.kind() == "]") {
                    // Semantically inert trailing comma after a real element (`[1,]` == `[1]`)
                    continue;
                }
                out.push(AstToken::Code(",".to_string()));
                expect_elem = true;
            }
            continue;
        }
        collect_ast_tokens(*child, src, lang, out);
        expect_elem = false;
    }
    out.push(AstToken::Close(kind.to_string()));
}

fn collect_ast_tokens(node: Node, src: &[u8], lang: BuiltinLang, out: &mut Vec<AstToken>) {
    let kind = node.kind();

    // Preserve comments as a dedicated token class (never discarded as whitespace!)
    if kind.contains("comment") {
        if let Ok(txt) = node.utf8_text(src) {
            let norm = txt.lines().map(str::trim).collect::<Vec<_>>().join("\n");
            if !norm.is_empty() {
                out.push(AstToken::Comment(norm));
            }
        }
        return;
    }

    // Normalize simple plain string quote style (`'foo'` <-> `"foo"`) in JS/TS/Python (Prettier/Black),
    // while keeping Go/Rust char/string tokens strictly untouched.
    if matches!(
        lang,
        BuiltinLang::TypeScript
            | BuiltinLang::Tsx
            | BuiltinLang::JavaScript
            | BuiltinLang::WebSfc
            | BuiltinLang::Python
    ) && kind == "string"
    {
        if let Ok(txt) = node.utf8_text(src) {
            if let Some(norm) = normalize_simple_quotes(txt) {
                out.push(AstToken::Code(norm));
                return;
            }
        }
    }

    if matches!(
        lang,
        BuiltinLang::TypeScript | BuiltinLang::Tsx | BuiltinLang::JavaScript | BuiltinLang::WebSfc
    ) && matches!(kind, "array" | "array_pattern")
    {
        collect_js_array_tokens(node, src, lang, out);
        return;
    }

    if node.child_count() == 0 {
        if let Ok(txt) = node.utf8_text(src) {
            let trimmed = txt.trim();
            if !trimmed.is_empty() {
                out.push(AstToken::Code(trimmed.to_string()));
            }
        }
        return;
    }

    let wrap = is_structural_boundary_kind(lang, kind);
    if wrap {
        out.push(AstToken::Open(kind.to_string()));
    }

    let mut cursor = node.walk();
    let children: Vec<Node> = node.children(&mut cursor).collect();
    let is_tuple_like = matches!(
        kind,
        "tuple" | "tuple_pattern" | "tuple_expression" | "tuple_type"
    );
    let named_non_comment_count = if is_tuple_like {
        children
            .iter()
            .filter(|c| c.is_named() && !c.kind().contains("comment"))
            .count()
    } else {
        0
    };

    for (i, child) in children.iter().enumerate() {
        // Safely strip trailing commas at the AST container level (never stripping singleton tuple commas!).
        if !child.is_named() && child.kind() == "," {
            let allow_trailing_strip = !is_tuple_like || named_non_comment_count >= 2;
            if allow_trailing_strip {
                let prev_nc = children[..i]
                    .iter()
                    .rev()
                    .find(|n| !n.kind().contains("comment"));
                let next_nc = children[i + 1..]
                    .iter()
                    .find(|n| !n.kind().contains("comment"));
                let has_elem_before = prev_nc.is_some_and(|p| {
                    p.is_named() || !matches!(p.kind(), "(" | "[" | "{" | "<" | ",")
                });
                let closes_after = next_nc
                    .is_some_and(|n| !n.is_named() && matches!(n.kind(), ")" | "]" | "}" | ">"));
                if has_elem_before && closes_after {
                    continue;
                }
            }
        }
        collect_ast_tokens(*child, src, lang, out);
    }

    if wrap {
        out.push(AstToken::Close(kind.to_string()));
    }
}

fn normalize_simple_quotes(txt: &str) -> Option<String> {
    if txt.len() < 2 {
        return None;
    }
    let bytes = txt.as_bytes();
    let first = bytes[0];
    let last = *bytes.last()?;
    if (first == b'\'' && last == b'\'') || (first == b'"' && last == b'"') {
        let inner = &txt[1..txt.len() - 1];
        // Only normalize simple strings with no escapes or embedded quotes/newlines
        if !inner.contains('\\')
            && !inner.contains('\'')
            && !inner.contains('"')
            && !inner.contains('\n')
        {
            return Some(format!("\"{inner}\""));
        }
    }
    None
}

fn hash_tokens(tokens: &[AstToken]) -> blake3::Hash {
    let mut hasher = blake3::Hasher::new();
    for t in tokens {
        match t {
            AstToken::Comment(s) => {
                hasher.update(b"C:");
                hasher.update(s.as_bytes());
                hasher.update(&[0]);
            }
            AstToken::Code(s) => {
                hasher.update(b"K:");
                hasher.update(s.as_bytes());
                hasher.update(&[0]);
            }
            AstToken::Open(k) => {
                hasher.update(b"O:");
                hasher.update(k.as_bytes());
                hasher.update(&[0]);
            }
            AstToken::Close(k) => {
                hasher.update(b"X:");
                hasher.update(k.as_bytes());
                hasher.update(&[0]);
            }
            AstToken::Elision => {
                hasher.update(b"E:\0");
            }
        }
    }
    hasher.finalize()
}

fn is_import_node_kind(lang: BuiltinLang, kind: &str) -> bool {
    match lang {
        BuiltinLang::TypeScript
        | BuiltinLang::Tsx
        | BuiltinLang::JavaScript
        | BuiltinLang::WebSfc => kind == "import_statement",
        BuiltinLang::Python => {
            matches!(
                kind,
                "import_statement" | "import_from_statement" | "future_import_statement"
            )
        }
        BuiltinLang::Go => kind == "import_declaration",
        BuiltinLang::Rust => kind == "use_declaration",
    }
}

fn is_import_reorder_only(
    old_root: Node,
    old_src: &[u8],
    new_root: Node,
    new_src: &[u8],
    lang: BuiltinLang,
) -> bool {
    let (old_imports, old_rest) = partition_imports_and_rest(old_root, old_src, lang);
    let (new_imports, new_rest) = partition_imports_and_rest(new_root, new_src, lang);

    if old_imports.is_empty() || new_imports.is_empty() {
        return false;
    }
    if hash_tokens(&old_rest) != hash_tokens(&new_rest) {
        return false;
    }

    let mut old_sorted = old_imports;
    let mut new_sorted = new_imports;
    old_sorted.sort();
    new_sorted.sort();
    old_sorted == new_sorted
}

fn partition_imports_and_rest(
    root: Node,
    src: &[u8],
    lang: BuiltinLang,
) -> (Vec<String>, Vec<AstToken>) {
    let mut imports = Vec::new();
    let mut rest = Vec::new();

    let mut cursor = root.walk();
    for child in root.children(&mut cursor) {
        if is_import_node_kind(lang, child.kind()) {
            extract_canonical_import_items(child, src, lang, &mut imports);
        } else {
            collect_ast_tokens(child, src, lang, &mut rest);
        }
    }
    (imports, rest)
}

/// Extract canonical, order-invariant per-import item strings so reordering import lines OR
/// reordering specifiers within the same module (`from x import b, a` <-> `from x import a, b`,
/// `import { b, a } from './x'`, `use std::{io, fs}`, Go `import ("os"; "fmt")`) match, while
/// moving a symbol between different modules does NOT match.
fn extract_canonical_import_items(
    node: Node,
    src: &[u8],
    lang: BuiltinLang,
    out: &mut Vec<String>,
) {
    match lang {
        BuiltinLang::Go => {
            // Collect every `import_spec` regardless of grouped vs single-line import block
            let mut specs = Vec::new();
            collect_nodes_by_kind(node, "import_spec", &mut specs);
            for sp in specs {
                let toks = collect_tokens(sp, src, lang);
                out.push(format!("go:{}", render_token_list(&toks)));
            }
        }
        BuiltinLang::Python => {
            if node.kind() == "import_from_statement" {
                // Separate module prefix (before `import` keyword) from imported names (after `import`)
                let toks = collect_tokens(node, src, lang);
                let code_strs: Vec<&str> = toks
                    .iter()
                    .filter_map(|t| match t {
                        AstToken::Code(s) => Some(s.as_str()),
                        _ => None,
                    })
                    .collect();
                if let Some(imp_pos) = code_strs.iter().position(|&s| s == "import") {
                    let prefix = code_strs[..imp_pos].join(" ");
                    let names_slice = &code_strs[imp_pos + 1..];
                    let items = split_comma_items(names_slice, "(", ")");
                    for item in items {
                        out.push(format!("pyfrom:{prefix}|{item}"));
                    }
                    return;
                }
            } else if node.kind() == "import_statement" {
                let toks = collect_tokens(node, src, lang);
                let code_strs: Vec<&str> = toks
                    .iter()
                    .filter_map(|t| match t {
                        AstToken::Code(s) => Some(s.as_str()),
                        _ => None,
                    })
                    .collect();
                if code_strs.first() == Some(&"import") {
                    for item in split_comma_items(&code_strs[1..], "(", ")") {
                        out.push(format!("pyimp:{item}"));
                    }
                    return;
                }
            }
            let toks = collect_tokens(node, src, lang);
            out.push(format!("py:{}", render_token_list(&toks)));
        }
        BuiltinLang::TypeScript
        | BuiltinLang::Tsx
        | BuiltinLang::JavaScript
        | BuiltinLang::WebSfc => {
            let toks = collect_tokens(node, src, lang);
            let mut code_strs: Vec<&str> = toks
                .iter()
                .filter_map(|t| match t {
                    AstToken::Code(s) => Some(s.as_str()),
                    _ => None,
                })
                .collect();
            if code_strs.last() == Some(&";") {
                code_strs.pop();
            }
            if let Some(from_pos) = code_strs.iter().rposition(|&s| s == "from") {
                let source_mod = code_strs[from_pos + 1..].join(" ");
                let clause = &code_strs[1..from_pos];
                // Split optional `{ a, b }` named bindings so specifier order inside `{}` is invariant
                if let (Some(lb), Some(rb)) = (
                    clause.iter().position(|&s| s == "{"),
                    clause.iter().rposition(|&s| s == "}"),
                ) {
                    let before_brace = clause[..lb]
                        .iter()
                        .copied()
                        .filter(|&s| s != ",")
                        .collect::<Vec<_>>()
                        .join(" ");
                    if !before_brace.is_empty() {
                        out.push(format!("js:{source_mod}|def:{before_brace}"));
                    }
                    for item in split_comma_items(&clause[lb + 1..rb], "{", "}") {
                        out.push(format!("js:{source_mod}|named:{item}"));
                    }
                    return;
                }
                out.push(format!("js:{source_mod}|{}", clause.join(" ")));
                return;
            }
            out.push(format!("js:{}", code_strs.join(" ")));
        }
        BuiltinLang::Rust => {
            let toks = collect_tokens(node, src, lang);
            let mut code_strs: Vec<&str> = toks
                .iter()
                .filter_map(|t| match t {
                    AstToken::Code(s) => Some(s.as_str()),
                    _ => None,
                })
                .collect();
            if code_strs.last() == Some(&";") {
                code_strs.pop();
            }
            // Flatten simple `use prefix::{A, B}` into sorted individual paths `prefix::A`, `prefix::B`
            if let (Some(lb), Some(rb)) = (
                code_strs.iter().position(|&s| s == "{"),
                code_strs.iter().rposition(|&s| s == "}"),
            ) {
                let prefix = code_strs[..lb].join(" ");
                let inner = &code_strs[lb + 1..rb];
                if !inner.contains(&"{") {
                    for item in split_comma_items(inner, "{", "}") {
                        out.push(format!("rs:{prefix}{item}"));
                    }
                    return;
                }
            }
            out.push(format!("rs:{}", code_strs.join(" ")));
        }
    }
}

fn collect_nodes_by_kind<'a>(node: Node<'a>, target_kind: &str, out: &mut Vec<Node<'a>>) {
    if node.kind() == target_kind {
        out.push(node);
        return;
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_nodes_by_kind(child, target_kind, out);
    }
}

fn split_comma_items(tokens: &[&str], open_wrap: &str, close_wrap: &str) -> Vec<String> {
    let mut slice = tokens;
    if slice.first() == Some(&open_wrap) && slice.last() == Some(&close_wrap) && slice.len() >= 2 {
        slice = &slice[1..slice.len() - 1];
    }
    let mut items = Vec::new();
    let mut cur: Vec<&str> = Vec::new();
    for &t in slice {
        if t == "," {
            if !cur.is_empty() {
                items.push(cur.join(" "));
                cur.clear();
            }
        } else {
            cur.push(t);
        }
    }
    if !cur.is_empty() {
        items.push(cur.join(" "));
    }
    items
}

fn render_token_list(tokens: &[AstToken]) -> String {
    tokens
        .iter()
        .filter_map(|t| match t {
            AstToken::Comment(s) => Some(format!("/*{s}*/")),
            AstToken::Code(s) => Some(s.clone()),
            AstToken::Open(_) | AstToken::Close(_) | AstToken::Elision => None,
        })
        .collect::<Vec<_>>()
        .join(" ")
}

// ============================================================================
// Pure-Rust Line Diff -> Hunks with content anchor & ±2 lines of context
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiffOp {
    Equal(usize, usize), // (old_idx, new_idx)
    Delete(usize),       // old_idx
    Insert(usize),       // new_idx
}

fn split_lines_no_cr(s: &str) -> Vec<&str> {
    s.lines().map(|l| l.trim_end_matches('\r')).collect()
}

fn compute_line_hunks(old_str: &str, new_str: &str) -> Vec<Hunk> {
    let old_lines = split_lines_no_cr(old_str);
    let new_lines = split_lines_no_cr(new_str);
    let ops = diff_lines(&old_lines, &new_lines);

    let mut hunks = Vec::new();
    let mut i = 0;
    while i < ops.len() {
        if matches!(ops[i], DiffOp::Equal(_, _)) {
            i += 1;
            continue;
        }
        let start_op = i;
        while i < ops.len() && !matches!(ops[i], DiffOp::Equal(_, _)) {
            i += 1;
        }
        let group = &ops[start_op..i];

        let mut deleted_texts = Vec::new();
        let mut inserted_indices = Vec::new();
        for op in group {
            match *op {
                DiffOp::Delete(oi) => deleted_texts.push(old_lines[oi]),
                DiffOp::Insert(ni) => inserted_indices.push(ni),
                DiffOp::Equal(_, _) => {}
            }
        }

        // Determine 0-based anchor position in `new_lines`
        let (new_start_0, new_end_0_excl) = if let (Some(&first_ni), Some(&last_ni)) =
            (inserted_indices.first(), inserted_indices.last())
        {
            (first_ni, last_ni + 1)
        } else {
            // Pure deletion: locate insertion point in `new_lines` from neighboring Equal op
            let anchor_ni = ops[..start_op]
                .iter()
                .rev()
                .find_map(|op| match *op {
                    DiffOp::Equal(_, ni) => Some(ni + 1),
                    _ => None,
                })
                .unwrap_or(0)
                .min(new_lines.len());
            (anchor_ni, anchor_ni)
        };

        let ctx_before_start = new_start_0.saturating_sub(2);
        let context_before: Vec<String> = new_lines[ctx_before_start..new_start_0]
            .iter()
            .map(|s| (*s).to_string())
            .collect();

        let ctx_after_end = (new_end_0_excl + 2).min(new_lines.len());
        let context_after: Vec<String> = new_lines[new_end_0_excl..ctx_after_end]
            .iter()
            .map(|s| (*s).to_string())
            .collect();

        let (start_line, end_line) = if inserted_indices.is_empty() {
            let l = (new_start_0 + 1).min(new_lines.len().max(1));
            (l, l)
        } else {
            (new_start_0 + 1, new_end_0_excl)
        };

        let (anchor_source, line_count, first_line) = if !inserted_indices.is_empty() {
            let added_lines: Vec<&str> = inserted_indices.iter().map(|&ni| new_lines[ni]).collect();
            let first = added_lines
                .iter()
                .find(|l| !l.trim().is_empty())
                .copied()
                .unwrap_or(added_lines[0]);
            let norm_non_empty: Vec<String> = added_lines
                .iter()
                .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
                .filter(|l| !l.is_empty())
                .collect();
            let count = norm_non_empty.len();
            (norm_non_empty.join("\n"), count, truncate_line(first, 120))
        } else {
            let first = deleted_texts
                .iter()
                .find(|l| !l.trim().is_empty())
                .copied()
                .unwrap_or("");
            (
                format!("DEL:{}", normalize_hunk_text(&deleted_texts)),
                0,
                truncate_line(&format!("- {}", first.trim()), 120),
            )
        };

        let anchor = blake3::hash(anchor_source.as_bytes()).to_hex().to_string();
        hunks.push(Hunk {
            anchor,
            line_count,
            start_line,
            end_line,
            context_before,
            context_after,
            first_line,
        });
    }

    hunks
}

fn normalize_hunk_text(lines: &[&str]) -> String {
    lines
        .iter()
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn truncate_line(s: &str, max_chars: usize) -> String {
    let trimmed = s.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_string()
    } else {
        let mut out: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

const MAX_MYERS_EDIT_DISTANCE: usize = 4096;

/// Myers O((M+N)D) shortest-edit-script line diff with common prefix/suffix trimming,
/// `u32` line interning, and bounded fallback for gigantic completely disjoint files.
fn diff_lines(old_lines: &[&str], new_lines: &[&str]) -> Vec<DiffOp> {
    let mut prefix = 0;
    while prefix < old_lines.len()
        && prefix < new_lines.len()
        && old_lines[prefix] == new_lines[prefix]
    {
        prefix += 1;
    }

    let mut suffix = 0;
    while suffix < (old_lines.len() - prefix)
        && suffix < (new_lines.len() - prefix)
        && old_lines[old_lines.len() - 1 - suffix] == new_lines[new_lines.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let mut ops = Vec::with_capacity(old_lines.len().max(new_lines.len()));
    for i in 0..prefix {
        ops.push(DiffOp::Equal(i, i));
    }

    let old_mid = &old_lines[prefix..old_lines.len() - suffix];
    let new_mid = &new_lines[prefix..new_lines.len() - suffix];
    let m = old_mid.len();
    let n = new_mid.len();

    if m == 0 {
        for j in 0..n {
            ops.push(DiffOp::Insert(prefix + j));
        }
    } else if n == 0 {
        for i in 0..m {
            ops.push(DiffOp::Delete(prefix + i));
        }
    } else if let Some(mid_ops) = myers_diff_interned(old_mid, new_mid, prefix) {
        ops.extend(mid_ops);
    } else {
        for i in 0..m {
            ops.push(DiffOp::Delete(prefix + i));
        }
        for j in 0..n {
            ops.push(DiffOp::Insert(prefix + j));
        }
    }

    let old_suf_start = old_lines.len() - suffix;
    let new_suf_start = new_lines.len() - suffix;
    for k in 0..suffix {
        ops.push(DiffOp::Equal(old_suf_start + k, new_suf_start + k));
    }

    ops
}

fn myers_diff_interned(old_mid: &[&str], new_mid: &[&str], prefix: usize) -> Option<Vec<DiffOp>> {
    let m = old_mid.len();
    let n = new_mid.len();
    let max_d = (m + n).min(MAX_MYERS_EDIT_DISTANCE);

    // Intern unique middle lines into dense `u32` IDs so inner snake loops do 1-cycle integer comparisons.
    let mut interner: HashMap<&str, u32> = HashMap::with_capacity(m + n);
    let mut next_id = 0u32;
    let mut old_ids = Vec::with_capacity(m);
    for &line in old_mid {
        let id = *interner.entry(line).or_insert_with(|| {
            let cur = next_id;
            next_id += 1;
            cur
        });
        old_ids.push(id);
    }
    let mut new_ids = Vec::with_capacity(n);
    for &line in new_mid {
        let id = *interner.entry(line).or_insert_with(|| {
            let cur = next_id;
            next_id += 1;
            cur
        });
        new_ids.push(id);
    }

    let m_isize = m as isize;
    let n_isize = n as isize;
    let offset = (max_d + 1) as isize;
    let mut v = vec![0isize; 2 * (max_d + 2) + 1];

    // Compact forward trace: at step `d`, store only the `d + 1` active diagonals `k = -d, -d + 2, ..., +d`.
    let mut trace: Vec<Vec<isize>> = Vec::with_capacity(max_d.min(64) + 1);
    let mut found_d: Option<usize> = None;

    for d in 0..=max_d {
        let d_isize = d as isize;
        let mut snap = Vec::with_capacity(d + 1);
        let mut k = -d_isize;
        while k <= d_isize {
            let mut x = if k == -d_isize
                || (k != d_isize && v[(offset + k - 1) as usize] < v[(offset + k + 1) as usize])
            {
                v[(offset + k + 1) as usize]
            } else {
                v[(offset + k - 1) as usize] + 1
            };
            let mut y = x - k;
            while x < m_isize && y < n_isize && old_ids[x as usize] == new_ids[y as usize] {
                x += 1;
                y += 1;
            }
            v[(offset + k) as usize] = x;
            snap.push(x);
            if x >= m_isize && y >= n_isize {
                found_d = Some(d);
            }
            k += 2;
        }
        trace.push(snap);
        if found_d.is_some() {
            break;
        }
    }

    let end_d = found_d?;
    let mut rev_ops = Vec::with_capacity(m + n);
    let mut x = m_isize;
    let mut y = n_isize;

    for d in (1..=end_d).rev() {
        let d_isize = d as isize;
        let prev_step = d - 1;
        let prev_d = prev_step as isize;
        let v_prev = &trace[prev_step];
        let get_v_prev = |diag: isize| -> isize { v_prev[((diag + prev_d) / 2) as usize] };

        let k = x - y;
        let down = k == -d_isize || (k != d_isize && get_v_prev(k - 1) < get_v_prev(k + 1));
        let prev_k = if down { k + 1 } else { k - 1 };
        let prev_x = get_v_prev(prev_k);
        let prev_y = prev_x - prev_k;

        while x > prev_x && y > prev_y {
            x -= 1;
            y -= 1;
            rev_ops.push(DiffOp::Equal(prefix + x as usize, prefix + y as usize));
        }

        if down {
            y -= 1;
            rev_ops.push(DiffOp::Insert(prefix + y as usize));
        } else {
            x -= 1;
            rev_ops.push(DiffOp::Delete(prefix + x as usize));
        }
    }

    while x > 0 && y > 0 {
        x -= 1;
        y -= 1;
        rev_ops.push(DiffOp::Equal(prefix + x as usize, prefix + y as usize));
    }

    rev_ops.reverse();
    Some(rev_ops)
}
