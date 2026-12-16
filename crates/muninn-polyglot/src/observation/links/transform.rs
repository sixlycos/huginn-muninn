//! Bounded symbolic transfers. Keep only hashed string alternatives on disk.
//! An opaque call, extra assignment or unresolved branch breaks the chain.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(in crate::observation) struct Mapping {
    pub(super) input: u64,
    pub(super) select: Option<[u64; 3]>,
}
impl Mapping {
    pub(super) fn apply(self, value: u64) -> u64 {
        match self.select {
            None => value,
            Some([condition, yes, no]) => {
                if value == condition {
                    yes
                } else {
                    no
                }
            }
        }
    }
}

fn parameter(f: Node<'_>, s: &str) -> Option<u64> {
    let id = if let Some(one) = f.child_by_field_name("parameter") {
        one
    } else {
        let args = f.child_by_field_name("parameters")?;
        if args.named_child_count() != 1 {
            return None;
        }
        let arg = args.named_child(0)?;
        if arg.child_by_field_name("value").is_some() {
            return None;
        }
        arg.child_by_field_name("pattern").unwrap_or(arg)
    };
    (id.kind() == "identifier").then(|| key(id, s))?
}

pub(super) fn returned(f: Node<'_>) -> Option<Node<'_>> {
    let body = f.child_by_field_name("body")?;
    let mut expr = body;
    if matches!(body.kind(), "block" | "statement_block") {
        if body.named_child_count() != 1 {
            return None;
        }
        let ret = body.named_child(0)?;
        if ret.kind() != "return_statement" || ret.named_child_count() != 1 {
            return None;
        }
        expr = ret.named_child(0)?;
    }
    if expr.kind() == "parenthesized_expression" {
        expr = expr.named_child(0)?;
    }
    Some(expr)
}

pub(in crate::observation) fn mapping(val: Node<'_>, f: Node<'_>, s: &str) -> Option<Mapping> {
    if !matches!(
        val.kind(),
        "member_expression"
            | "attribute"
            | "subscript"
            | "subscript_expression"
            | "conditional_expression"
            | "ternary_expression"
    ) {
        return None;
    }
    let arg = parameter(f, s)?;
    let source = |v| {
        let (base, k) = member(v, s)?;
        (base.kind() == "identifier" && key(base, s)? == arg).then_some(k)
    };
    // Object values are evaluated left to right. An earlier sibling may
    // assign to the parameter or pass it to a function that mutates it.
    let mut previous = val.parent()?.prev_named_sibling();
    while let Some(pair) = previous {
        if pair.kind() != "comment" {
            let other = pair.child_by_field_name("value")?;
            if literal(other, s).is_none() && source(other).is_none() {
                return None;
            }
        }
        previous = pair.prev_named_sibling();
    }
    if let Some(input) = source(val) {
        return Some(Mapping {
            input,
            select: None,
        });
    }
    let (cond, yes, no) = match val.kind() {
        "ternary_expression" => (
            val.child_by_field_name("condition")?,
            val.child_by_field_name("consequence")?,
            val.child_by_field_name("alternative")?,
        ),
        "conditional_expression" if val.named_child_count() == 3 => (
            val.named_child(1)?,
            val.named_child(0)?,
            val.named_child(2)?,
        ),
        _ => return None,
    };
    if yes.kind() != "string" || no.kind() != "string" {
        return None;
    }
    let (a, b) = comparison(cond)?;
    let (access, test) = if a.kind() == "string" { (b, a) } else { (a, b) };
    if test.kind() != "string" {
        return None;
    }
    let (yes, no) = if matches!(cond.child(1)?.kind(), "!=" | "!==") {
        (no, yes)
    } else {
        (yes, no)
    };
    Some(Mapping {
        input: source(access)?,
        select: Some([literal(test, s)?, literal(yes, s)?, literal(no, s)?]),
    })
}

// Resolve only an immediately preceding binding. Never follow an identifier
// past a statement that could have replaced or mutated its contents.
fn preceding<'a>(value: Node<'a>, s: &str) -> Option<Node<'a>> {
    if value.kind() != "identifier" {
        return Some(value);
    }
    let decl = assertions::resolve(value, s)?;
    let mut stmt = value;
    while !matches!(
        stmt.parent()?.kind(),
        "statement_block" | "block" | "module" | "program"
    ) {
        stmt = stmt.parent()?;
    }
    let prev = stmt.prev_named_sibling()?;
    (prev.start_byte() <= decl.start_byte()
        && prev.end_byte() >= decl.end_byte()
        && prev.named_child_count() == 1)
        .then_some(decl)
}

pub(super) fn chain(
    mut expr: Node<'_>,
    s: &str,
    imports: &BTreeMap<u64, Symbol>,
) -> Option<Vec<Symbol>> {
    let mut reverse = Vec::new();
    loop {
        if reverse.len() >= MAX_CALLS - 1 {
            return None;
        }
        let node = preceding(expr, s)?;
        let (id, args) = call(node, s)?;
        reverse.push(imports.get(&id)?.clone());
        if args.named_child_count() != 1 {
            break;
        }
        let input = args.named_child(0)?;
        if !matches!(input.kind(), "call" | "call_expression" | "identifier") {
            break;
        }
        // The innermost producer may take an unrelated scalar argument.
        if input.kind() == "identifier" && preceding(input, s).and_then(|v| call(v, s)).is_none() {
            break;
        }
        expr = input;
    }
    reverse.reverse();
    Some(reverse)
}

// A wrapper must delegate its only parameter unchanged, or be a zero-arg
// factory calling another zero-arg factory. Never follow arbitrary imports.
pub(super) fn forward(sym: &Symbol, src: &str, producer: bool) -> Option<(Symbol, Step)> {
    if !src.contains("import") {
        return None;
    }
    let tree = parse(Path::new(&sym.file), src)?;
    let root = tree.root_node();
    let mut found = None;
    let mut c = root.walk();
    for stmt in root.named_children(&mut c).take(128) {
        let decl = stmt.child_by_field_name("declaration").unwrap_or(stmt);
        let (f, ident) = if decl.kind() == "lexical_declaration" && decl.named_child_count() == 1 {
            let d = decl.named_child(0)?;
            (
                d.child_by_field_name("value")?,
                d.child_by_field_name("name")?,
            )
        } else if matches!(decl.kind(), "function_declaration" | "function_definition") {
            (decl, decl.child_by_field_name("name")?)
        } else {
            continue;
        };
        if key(ident, src) != Some(sym.name) {
            continue;
        }
        if found.is_some() || !exported(f) {
            return None;
        }
        let result = returned(f)?;
        let (target, args) = call(result, src)?;
        match args.named_child_count() {
            0 if producer && f.child_by_field_name("parameters")?.named_child_count() == 0 => {}
            1 if args.named_child(0)?.kind() == "identifier"
                && key(args.named_child(0)?, src)? == parameter(f, src)? => {}
            _ => return None,
        }
        let next = imports(root, &sym.file, src)?.get(&target)?.clone();
        found = Some((
            next,
            Step {
                file: sym.file.clone(),
                line: result.start_position().row + 1,
                kind: Kind::Forward,
            },
        ));
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn earlier_field_evaluation_can_change_the_input() {
        for (value, ok) in [
            ("1", true),
            ("x.kind", true),
            ("reset(x)", false),
            ("(x.mode='open')", false),
            ("(x=other)", false),
        ] {
            let src = format!("export const adapt=x=>({{extra:{value},state:x.mode}});");
            let items = inventory(Path::new("a.js"), &src).unwrap();
            let state = items.iter().find(|q| q.field == hash("state")).unwrap();
            assert_eq!(state.mapping.is_some(), ok, "{value}");
        }
    }
}
