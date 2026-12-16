//! Instrument copies of ordinary synchronous module functions. The runtime
//! receives numeric site ids only. No assumptions about exported names,
//! filenames or framework naming conventions.
use crate::languages::BuiltinLang;
use std::path::Path;
use tree_sitter::{Node, Parser};

mod checks;
mod fields;
pub use fields::FieldSite;
mod wiring;
pub use checks::{observe_assertions, weakened_assertion};
pub use wiring::Wiring;

const LIMIT: usize = 256;
const PROBE: &str = "__muninnFlow";
const INPUT: &str = "__muninnInput";

/// Minimize replay copies before they leave memory. Only whole top-level
/// interfaces and type aliases are erased. Never strip runtime constructs
/// such as enums, classes, decorators, namespace bodies or initializers.
pub fn runtime_source(path: &Path, src: String) -> String {
    let Some(lang @ (BuiltinLang::TypeScript | BuiltinLang::Tsx)) = BuiltinLang::from_path(path)
    else {
        return src;
    };
    let mut parser = Parser::new();
    if parser.set_language(&lang.ts_language()).is_err() {
        return src;
    }
    let Some(tree) = parser.parse(&src, None) else {
        return src;
    };
    let root = tree.root_node();
    if root.has_error() {
        return src;
    }
    let mut cursor = root.walk();
    let mut bytes = src.into_bytes();
    for stmt in root.named_children(&mut cursor) {
        let decl = stmt.child_by_field_name("declaration").unwrap_or(stmt);
        if matches!(
            decl.kind(),
            "interface_declaration" | "type_alias_declaration"
        ) {
            for b in &mut bytes[stmt.byte_range()] {
                if !matches!(*b, b'\n' | b'\r') {
                    *b = b' ';
                }
            }
        }
    }
    String::from_utf8(bytes).expect("whole syntax nodes replaced by ASCII")
}

/// Byte offsets are taken from the original tree. No newlines are added,
/// so source line numbers remain meaningful in both diagnostic runs.
pub fn instrument(path: &Path, src: &str, offset: usize) -> Option<(String, Vec<usize>)> {
    instrument_module(path, src, offset, &mut Wiring::default())
}

pub fn instrument_module(
    path: &Path,
    src: &str,
    offset: usize,
    wiring: &mut Wiring,
) -> Option<(String, Vec<usize>)> {
    let lang = BuiltinLang::from_path(path)?;
    if !matches!(
        lang,
        BuiltinLang::TypeScript | BuiltinLang::JavaScript | BuiltinLang::Tsx
    ) || src.len() > 300 * 1024
        || src.contains("__muninn")
        || !(src.contains("export") || src.contains("module.exports"))
    {
        return None;
    }
    let mut parser = Parser::new();
    parser.set_language(&lang.ts_language()).ok()?;
    let tree = parser.parse(src, None)?;
    let root = tree.root_node();
    if root.has_error() {
        return None;
    }
    let mut edits = Vec::new();
    let mut lines = Vec::new();
    let mut positions = Vec::new();
    let mut cursor = root.walk();
    for stmt in root.named_children(&mut cursor).take(512) {
        let Some(f) = function(stmt, src) else {
            continue;
        };
        let Some(params) = parameters(f, src) else {
            continue;
        };
        let body = f.child_by_field_name("body")?;
        if body.byte_range().len() > 64 * 1024 {
            continue;
        }
        let id = offset + lines.len();
        if id >= LIMIT {
            break;
        }
        let mut enter = format!(";const {INPUT}=globalThis.{PROBE}.enter({id},[{params}]);");
        let leave = format!(" globalThis.{PROBE}.leave({id},{INPUT},(");
        let mut ranges = Vec::new();
        if body.kind() == "statement_block"
            && (returns(body, &mut ranges, 0).is_none() || ranges.is_empty())
        {
            continue;
        }
        let mut inner = Vec::new();
        let (extra, has_outputs) = fields::insert(wiring, body, src, id, &params, &mut inner);
        let close = if has_outputs {
            "),__muninnFields)"
        } else {
            "))"
        };
        enter.push_str(&extra);
        if body.kind() == "statement_block" {
            let mut c = body.walk();
            // Preserve directive prologues such as 'use strict'.
            let mut start = body.start_byte() + 1;
            for child in body.named_children(&mut c) {
                if child.kind() == "comment" {
                    continue;
                }
                if child.kind() == "expression_statement"
                    && child.named_child(0).is_some_and(|n| n.kind() == "string")
                {
                    start = child.end_byte();
                } else {
                    break;
                }
            }
            edits.push((start, enter));
            for r in &ranges {
                edits.push((r.start, leave.clone()));
            }
            edits.extend(inner);
            for r in ranges {
                edits.push((r.end, close.to_owned()));
            }
        } else {
            edits.push((body.start_byte(), format!("{{{enter}return {leave}")));
            edits.extend(inner);
            edits.push((body.end_byte(), format!("{close}}}")));
        }
        positions.push(f.start_byte());
        lines.push(f.start_position().row + 1);
    }
    if lines.is_empty() {
        return None;
    }
    let mut out = String::new();
    let mut last = 0;
    edits.sort_by_key(|(at, _)| *at);
    for (at, insert) in edits {
        out.push_str(src.get(last..at)?);
        out.push_str(&insert);
        last = at;
    }
    out.push_str(&src[last..]);
    wiring.add(path, src, root, &positions, offset);
    Some((out, lines))
}

fn function<'a>(stmt: Node<'a>, src: &str) -> Option<Node<'a>> {
    let f = match stmt.kind() {
        "export_statement" => {
            let decl = stmt.child_by_field_name("declaration")?;
            match decl.kind() {
                "function_declaration" => decl,
                "lexical_declaration" if decl.named_child_count() == 1 => {
                    decl.named_child(0)?.child_by_field_name("value")?
                }
                _ => return None,
            }
        }
        "expression_statement" => {
            let expr = stmt.named_child(0)?;
            if expr.kind() != "assignment_expression" {
                return None;
            }
            let lhs = &src[expr.child_by_field_name("left")?.byte_range()];
            if !(lhs.starts_with("exports.")
                || lhs.starts_with("module.exports.")
                || lhs == "module.exports")
            {
                return None;
            }
            expr.child_by_field_name("right")?
        }
        _ => return None,
    };
    (matches!(
        f.kind(),
        "function_declaration" | "function_expression" | "arrow_function"
    ) && f.child(0)?.kind() != "async")
        .then_some(f)
}

fn parameters(f: Node<'_>, src: &str) -> Option<String> {
    if let Some(id) = f.child_by_field_name("parameter") {
        return (id.kind() == "identifier").then(|| src[id.byte_range()].to_owned());
    }
    let params = f.child_by_field_name("parameters")?;
    if params.named_child_count() > 8 {
        return None;
    }
    let mut c = params.walk();
    let mut names = vec![];
    for p in params.named_children(&mut c) {
        let id = match p.kind() {
            "identifier" => p,
            "required_parameter" | "optional_parameter"
                if p.child_by_field_name("value").is_none() =>
            {
                p.child_by_field_name("pattern")?
            }
            "comment" => continue,
            _ => return None,
        };
        if id.kind() != "identifier" || &src[id.byte_range()] == "this" {
            return None;
        }
        names.push(&src[id.byte_range()]);
    }
    Some(names.join(","))
}

fn returns(n: Node<'_>, slots: &mut Vec<std::ops::Range<usize>>, depth: usize) -> Option<()> {
    if depth > 64 || slots.len() > 128 {
        return None;
    }
    match n.kind() {
        "arrow_function"
        | "function_expression"
        | "function_declaration"
        | "generator_function"
        | "generator_function_declaration"
        | "method_definition"
        | "class"
        | "class_declaration" => return Some(()),
        "return_statement" => {
            let mut c = n.walk();
            if let Some(value) = n.named_children(&mut c).find(|v| v.kind() != "comment") {
                slots.push(value.byte_range());
            }
            return Some(());
        }
        _ => {}
    }
    let mut c = n.walk();
    for v in n.named_children(&mut c) {
        returns(v, slots, depth + 1)?
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn passive_advice_requires_a_known_empty_compatible_replacement() {
        let path = Path::new("case.test.ts");
        let js = |expr: &str| format!("import assert from 'node:assert/strict';\n{expr};");
        let old = js("assert.ok(value.length > 0)");
        assert_eq!(
            weakened_assertion(path, &old, &js("assert.ok(value)")),
            None
        );
        let new = js("assert.equal(typeof value, 'string')");
        assert_eq!(weakened_assertion(path, &old, &new), Some(2));
        assert_eq!(
            weakened_assertion(path, &old, &new.replace("value", "other")),
            None
        );
        let custom = |x: &str| x.replace("node:assert/strict", "./custom");
        assert!(weakened_assertion(path, &custom(&old), &custom(&new)).is_none());
        assert!(observe_assertions(path, &custom(&new)).is_none());
    }

    #[test]
    fn connections_resolve_by_binding_even_on_one_line_and_ignore_shadowed_calls() {
        let src = "export const a=x=>'wire'+x; export const b=x=>[x]; export const c=x=>b(a(x)); export const d=(x,b)=>b(a(x));";
        let mut w = Wiring::default();
        instrument_module(Path::new("unit.js"), src, 1, &mut w).unwrap();
        let wrapper = "import {a as send, b as read} from '../unit.js'; export function transfer(x){const v=send(x);return read(v);}";
        instrument_module(Path::new("app/io.js"), wrapper, 5, &mut w).unwrap();
        assert_eq!(w.connections(), [[1, 2, 3], [1, 2, 5]]);
    }
    #[test]
    fn edits_preserve_layout_directives_and_inner_scopes() {
        let src="export function f(x:string){'use strict';function g(){return x;}return /* edge */ [g()];}\nexport const z=(y:number)=>({y});\nexport async function a(x){return x;}\nexport function b({k}){return k;}";
        let (out, lines) = instrument(Path::new("file.ts"), src, 7).unwrap();
        assert_eq!(lines, [1, 2]);
        assert!(out.contains("'use strict';;const __muninnInput"));
        assert!(out.contains("function g(){return x;}"));
        assert_eq!(out.matches(".leave(").count(), 2);
        assert_eq!(out.lines().count(), src.lines().count());
        assert!(out.contains("enter(8,[y])"));
        assert!(instrument(Path::new("file.ts"), &out, 0).is_none());
    }
}
