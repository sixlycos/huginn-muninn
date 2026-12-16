//! Additional probes in the existing disposable control copy. Wrap only
//! values already evaluated by the program. No property enumeration or re-read.
use super::*;
use std::collections::BTreeSet;

#[derive(Clone, Copy)]
pub struct FieldSite {
    pub function: usize,
    pub line: usize,
    pub key: usize,
    pub output: bool,
    pub inputs: [Option<usize>; 4],
}

impl Wiring {
    fn field(&mut self, id: usize, key: &str, n: Node<'_>, output: bool) -> (usize, usize) {
        let next = self.keys.len();
        let key = *self.keys.entry(key.into()).or_insert(next);
        let site = self.fields.len();
        self.fields.push(FieldSite {
            function: id,
            line: n.start_position().row + 1,
            key,
            output,
            inputs: [None; 4],
        });
        (site, key)
    }
}

// A single plain object literal avoids overwrites, spreads, computed keys
// and returns superseded by a finally block.
fn outputs<'a, 's>(body: Node<'a>, s: &'s str) -> Option<Vec<(&'s str, Node<'a>)>> {
    let mut obj = body;
    if body.kind() == "statement_block" {
        if body.named_child_count() != 1 {
            return None;
        }
        let ret = body.named_child(0)?;
        if ret.kind() != "return_statement" {
            return None;
        }
        obj = ret.named_child(0)?;
    }
    if obj.kind() == "parenthesized_expression" {
        obj = obj.named_child(0)?;
    }
    if obj.kind() != "object" || obj.named_child_count() > 16 {
        return None;
    }
    let mut keys = BTreeSet::new();
    let mut result = vec![];
    let mut c = obj.walk();
    for item in obj.named_children(&mut c) {
        if item.kind() == "comment" {
            continue;
        }
        if item.kind() != "pair" {
            return None;
        }
        let key = item.child_by_field_name("key")?;
        let name = &s[key.byte_range()];
        if key.kind() != "property_identifier"
            || name == "__proto__"
            || name.contains('\\')
            || !keys.insert(name)
        {
            return None;
        }
        let val = item.child_by_field_name("value")?;
        // Avoid changing inferred names of anonymous classes and functions.
        if matches!(
            val.kind(),
            "string"
                | "number"
                | "true"
                | "false"
                | "null"
                | "identifier"
                | "call_expression"
                | "binary_expression"
                | "member_expression"
                | "ternary_expression"
        ) {
            result.push((name, val));
        }
    }
    Some(result)
}

// Wrap value operands only. Function references, assignments, computed
// properties and nested scopes cannot safely be instrumented this way.
fn operands<'a>(
    n: Node<'a>,
    s: &str,
    params: &str,
    out: &mut Vec<Node<'a>>,
    depth: usize,
) -> Option<()> {
    if depth > 8 || out.len() >= 4 {
        return None;
    }
    match n.kind() {
        "member_expression" => {
            let obj = n.child_by_field_name("object")?;
            if n.child_by_field_name("optional_chain").is_some()
                || n.child_by_field_name("property")?.kind() != "property_identifier"
            {
                return None;
            }
            if obj.kind() == "identifier" && params.split(',').any(|p| p == &s[obj.byte_range()]) {
                out.push(n);
            } else {
                operands(obj, s, params, out, depth + 1)?;
            }
        }
        "call_expression" => {
            let f = n.child_by_field_name("function")?;
            // The receiver of a method call must retain its JS binding.
            match f.kind() {
                "member_expression" => {
                    operands(f.child_by_field_name("object")?, s, params, out, depth + 1)?
                }
                "identifier" => (),
                _ => return None,
            }
            operands(
                n.child_by_field_name("arguments")?,
                s,
                params,
                out,
                depth + 1,
            )?;
        }
        "binary_expression" | "ternary_expression" | "arguments" | "parenthesized_expression" => {
            if n.named_child_count() > 8 {
                return None;
            }
            let mut c = n.walk();
            for v in n.named_children(&mut c) {
                operands(v, s, params, out, depth + 1)?;
            }
        }
        "string" | "number" | "null" | "true" | "false" | "comment" | "identifier" => (),
        _ => return None,
    }
    Some(())
}

pub(super) fn insert(
    wiring: &mut Wiring,
    body: Node<'_>,
    s: &str,
    id: usize,
    params: &str,
    edits: &mut Vec<(usize, String)>,
) -> (String, bool) {
    let mut prefix = String::new();
    // Opening delimiters go from outer to inner, closing ones in reverse.
    let mut close = vec![];
    let mut capture = false;
    if let Some(items) =
        outputs(body, s).filter(|v| !v.is_empty() && wiring.fields.len() + v.len() <= 512)
    {
        prefix.push_str("const __muninnFields=[];");
        for (name, val) in items {
            let (site, key) = wiring.field(id, name, val, true);
            edits.push((
                val.start_byte(),
                format!("globalThis.{PROBE}.put(__muninnFields,{site},{key},("),
            ));
            close.push((val.end_byte(), "))".into()));
            let mut sources = vec![];
            if !params.is_empty() && operands(val, s, params, &mut sources, 0).is_some() {
                for (i, member) in sources.into_iter().enumerate() {
                    let base = &s[member.child_by_field_name("object").unwrap().byte_range()];
                    let name = &s[member.child_by_field_name("property").unwrap().byte_range()];
                    let next = wiring.keys.len();
                    let key = *wiring.keys.entry(name.to_owned()).or_insert(next);
                    wiring.fields[site].inputs[i] = Some(key);
                    let index = params.split(',').position(|p| p == base).unwrap();
                    capture = true;
                    edits.push((member.start_byte(),format!("globalThis.{PROBE}.operand(__muninnFields,{site},{key},__muninnArgs[{index}],{base},(")));
                    close.push((member.end_byte(), "))".into()));
                }
            }
        }
    }
    let has_outputs = !prefix.is_empty();
    if !params.is_empty() && s[body.byte_range()].contains("===") {
        let mut c = body.walk();
        let start = wiring.fields.len();
        'walk: for _ in 0..4096 {
            let n = c.node();
            let nested = n != body
                && matches!(
                    n.kind(),
                    "arrow_function"
                        | "function_expression"
                        | "function_declaration"
                        | "method_definition"
                        | "class"
                        | "class_declaration"
                );
            if n.kind() == "binary_expression" && n.child(1).is_some_and(|op| op.kind() == "===") {
                if let Some((base, key, read, expected)) = comparison(n, s, params) {
                    if wiring.fields.len() >= 512 || wiring.fields.len() - start >= 16 {
                        break;
                    }
                    let (site, key) = wiring.field(id, key, read, false);
                    let index = params.split(',').position(|p| p == base).unwrap();
                    edits.push((
                        read.start_byte(),
                        format!(
                            "globalThis.{PROBE}.read({site},{key},__muninnArgs[{index}],{base},("
                        ),
                    ));
                    close.push((read.end_byte(), format!("),{expected})")));
                }
            }
            if !nested && c.goto_first_child() {
                continue;
            }
            while !c.goto_next_sibling() {
                if !c.goto_parent() {
                    break 'walk;
                }
            }
        }
        capture |= wiring.fields.len() > start;
    }
    edits.extend(close.into_iter().rev());
    if capture {
        prefix.push_str(&format!("const __muninnArgs=[{params}];"));
    }
    (prefix, has_outputs)
}

fn comparison<'a, 's>(
    n: Node<'a>,
    s: &'s str,
    params: &str,
) -> Option<(&'s str, &'s str, Node<'a>, &'s str)> {
    let left = n.child_by_field_name("left")?;
    let right = n.child_by_field_name("right")?;
    let (read, lit) = if left.kind() == "member_expression" {
        (left, right)
    } else {
        (right, left)
    };
    if read.kind() != "member_expression"
        || read.child_by_field_name("optional_chain").is_some()
        || !matches!(lit.kind(), "string" | "true" | "false" | "null" | "number")
        || lit.byte_range().len() > 256
        || s[lit.byte_range()].contains(['\n', '\r'])
    {
        return None;
    }
    let obj = read.child_by_field_name("object")?;
    let key = read.child_by_field_name("property")?;
    let base = &s[obj.byte_range()];
    if obj.kind() != "identifier"
        || key.kind() != "property_identifier"
        || !params.split(',').any(|p| p == base)
    {
        return None;
    }
    Some((base, &s[key.byte_range()], read, &s[lit.byte_range()]))
}
