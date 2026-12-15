//! A proposed failure-path test, never a claim that the branch is reachable.
use super::*;

type Key<'s> = (&'s str, &'s str, &'s str, &'s str, &'s str);
#[derive(Default)]
pub(super) struct Paths<'s>(BTreeMap<Key<'s>, Option<(Option<usize>, usize)>>);

pub(super) fn difference(old: &Paths<'_>, new: &Paths<'_>) -> Option<(usize, usize)> {
    new.0.iter().find_map(|(key, pair)| {
        let (Some(Some((None, _))), Some((Some(line), exit))) = (old.0.get(key), pair) else {
            return None;
        };
        Some((*line, *exit))
    })
}
fn state_pair<'s>(decl: Node<'_>, s: &'s str) -> Option<(&'s str, &'s str)> {
    if decl.kind() != "lexical_declaration" || decl.named_child_count() != 1 {
        return None;
    }
    let n = decl.named_child(0)?;
    let pattern = n.child_by_field_name("name")?;
    if pattern.kind() != "array_pattern" || pattern.named_child_count() != 2 {
        return None;
    }
    let call = n.child_by_field_name("value")?;
    if call.kind() != "call_expression"
        || !matches!(
            &s[call.child_by_field_name("function")?.byte_range()],
            "useState" | "React.useState"
        )
    {
        return None;
    }
    let id = |idx| {
        pattern
            .named_child(idx)
            .filter(|v| v.kind() == "identifier")
            .map(|v| &s[v.byte_range()])
    };
    Some((id(0)?, id(1)?))
}

fn unwrap(n: Node<'_>) -> Option<Node<'_>> {
    if n.kind() == "statement_block" {
        return (n.named_child_count() == 1)
            .then(|| n.named_child(0))
            .flatten();
    }
    Some(n)
}
fn write<'s>(n: Node<'_>, s: &'s str) -> Option<(&'s str, &'s str)> {
    if n.kind() != "if_statement" || n.child_by_field_name("alternative").is_some() {
        return None;
    }
    let cmp = n.child_by_field_name("condition")?.named_child(0)?;
    if cmp.kind() != "binary_expression"
        || &s[cmp.child_by_field_name("operator")?.byte_range()] != "!=="
    {
        return None;
    }
    let a = cmp.child_by_field_name("left")?;
    let b = cmp.child_by_field_name("right")?;
    let body = unwrap(n.child_by_field_name("consequence")?)?;
    if body.kind() != "expression_statement" {
        return None;
    }
    let call = body.named_child(0)?;
    if call.kind() != "call_expression" {
        return None;
    }
    let setter = call.child_by_field_name("function")?;
    let args = call.child_by_field_name("arguments")?;
    if setter.kind() != "identifier" || args.named_child_count() != 1 {
        return None;
    }
    let arg = args.named_child(0)?;
    if !matches!(
        arg.kind(),
        "identifier" | "member_expression" | "string" | "number" | "null" | "false" | "true"
    ) {
        return None;
    }
    let text = &s[arg.byte_range()];
    let other = if text == &s[a.byte_range()] {
        b
    } else if text == &s[b.byte_range()] {
        a
    } else {
        return None;
    };
    if other.kind() != "identifier" || text == &s[other.byte_range()] {
        return None;
    }
    Some((&s[other.byte_range()], &s[setter.byte_range()]))
}
// A direct reset is only evidence if this handler first passed the state
// as an argument. Do not treat unrelated loading or notice flags as inputs.
fn direct_call(n: Node<'_>) -> Option<Node<'_>> {
    let expr = match n.kind() {
        "expression_statement" => n.named_child(0)?,
        "lexical_declaration" if n.named_child_count() == 1 => {
            n.named_child(0)?.child_by_field_name("value")?
        }
        _ => return None,
    };
    let call = if expr.kind() == "await_expression" {
        expr.named_child(0)?
    } else {
        expr
    };
    (call.kind() == "call_expression").then_some(call)
}
fn clearing<'s>(n: Node<'_>, s: &'s str) -> Option<&'s str> {
    if n.kind() != "expression_statement" {
        return None;
    }
    let call = direct_call(n)?;
    let args = call.child_by_field_name("arguments")?;
    if args.named_child_count() != 1
        || !matches!(
            &s[args.named_child(0)?.byte_range()],
            "''" | "\"\"" | "null" | "undefined"
        )
    {
        return None;
    }
    Some(&s[call.child_by_field_name("function")?.byte_range()])
}
fn rejection<'s>(stmt: Node<'_>, src: &'s str) -> Option<(&'s str, usize)> {
    if stmt.kind() != "if_statement" || stmt.child_by_field_name("alternative").is_some() {
        return None;
    }
    let cond = stmt.child_by_field_name("condition")?.named_child(0)?;
    if cond.kind() != "unary_expression" || !src[cond.byte_range()].starts_with('!') {
        return None;
    }
    let value = cond.named_child(0)?;
    if !matches!(value.kind(), "member_expression" | "identifier") {
        return None;
    }
    let block = stmt.child_by_field_name("consequence")?;
    let exit = if block.kind() == "statement_block" {
        block.named_child(block.named_child_count().checked_sub(1)?)?
    } else {
        block
    };
    if !matches!(exit.kind(), "return_statement" | "throw_statement") {
        return None;
    }
    Some((&src[cond.byte_range()], exit.start_position().row + 1))
}

pub(super) fn collect<'s>(out: &mut Paths<'s>, owner: &'s str, body: Node<'_>, src: &'s str) {
    let mut c = body.walk();
    let stmts: Vec<_> = body.named_children(&mut c).take(128).collect();
    let pairs: Vec<_> = stmts
        .iter()
        .filter_map(|n| state_pair(*n, src))
        .take(24)
        .collect();
    if pairs.is_empty() {
        return;
    }
    for stmt in stmts {
        let Some((name, f)) = function(stmt, src) else {
            continue;
        };
        let Some(block) = f
            .child_by_field_name("body")
            .filter(|n| n.kind() == "statement_block" && n.byte_range().len() <= 16384)
        else {
            continue;
        };
        let mut cur = block.walk();
        let mut writes = BTreeMap::new();
        let mut passed = BTreeSet::new();
        let mut blocked = BTreeSet::new();
        let active: Vec<_> = pairs
            .iter()
            .copied()
            .filter(|(value, setter)| {
                let params = &src[f.start_byte()..block.start_byte()];
                !params.contains(value) && !params.contains(setter)
            })
            .collect();
        for child in block.named_children(&mut cur).take(96) {
            if matches!(child.kind(), "return_statement" | "throw_statement") {
                break;
            }
            if let Some(args) = direct_call(child).and_then(|n| n.child_by_field_name("arguments"))
            {
                let mut c = args.walk();
                for a in args
                    .named_children(&mut c)
                    .filter(|a| a.kind() == "identifier")
                {
                    passed.insert(&src[a.byte_range()]);
                }
            }
            let clear = clearing(child, src);
            let update = write(child, src);
            let guard = rejection(child, src);
            for &pair in &active {
                let (value, setter) = pair;
                if blocked.contains(setter) {
                    continue;
                }
                if (update == Some(pair) || (clear == Some(setter) && passed.contains(value)))
                    && !writes.contains_key(setter)
                {
                    writes.insert(setter, child.start_position().row + 1);
                    continue;
                }
                // Veto another write, alias, rollback, or shadowed setter.
                if src[child.byte_range()].contains(setter) {
                    blocked.insert(setter);
                    continue;
                }
                if let Some((cond, exit)) = guard {
                    if cond.contains(value) || out.0.len() >= 256 {
                        continue;
                    }
                    let key = (owner, name, value, setter, cond);
                    out.0
                        .entry(key)
                        .and_modify(|v| *v = None)
                        .or_insert(Some((writes.get(setter).copied(), exit)));
                }
            }
        }
    }
}
impl Paths<'_> {
    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}
