use super::*;

fn module(source: &Path, test: &Path, spec: &str) -> bool {
    if test.extension().is_some_and(|e| e == "py") {
        return source.extension().is_some_and(|e| e == "py")
            && !spec.starts_with('.')
            && source.with_extension("") == Path::new(&spec.replace('.', "/"));
    }
    if !spec.starts_with("./") && !spec.starts_with("../") {
        return false;
    }
    let mut target = test.parent().unwrap_or(Path::new("")).to_owned();
    for step in spec.split('/') {
        match step {
            "." => (),
            ".." => {
                if !target.pop() {
                    return false;
                }
            }
            part => target.push(part),
        }
    }
    target == source || (target.extension().is_none() && target == source.with_extension(""))
}

// Bind a direct named import. A similarly named call from a different
// module, prose, snapshots and setup outside the assertion don't count.
fn binding(source: &Path, test: &Path, root: Node<'_>, s: &str, name: u64) -> Option<u64> {
    let mut c = root.walk();
    for stmt in root.named_children(&mut c).take(128) {
        let items = match stmt.kind() {
            "import_statement" => {
                let Some(spec) = stmt.child_by_field_name("source") else {
                    continue;
                };
                let raw = text(spec, s);
                if raw.len() < 2 || !module(source, test, &raw[1..raw.len() - 1]) {
                    continue;
                }
                let clause = stmt.named_child(0)?;
                let mut cursor = clause.walk();
                let names = clause
                    .named_children(&mut cursor)
                    .find(|n| n.kind() == "named_imports");
                let Some(names) = names else {
                    continue;
                };
                names
            }
            "import_from_statement" => {
                if !module(
                    source,
                    test,
                    text(stmt.child_by_field_name("module_name")?, s),
                ) {
                    continue;
                }
                stmt
            }
            _ => continue,
        };
        let mut cursor = items.walk();
        for item in items.named_children(&mut cursor) {
            if item.kind() == "dotted_name"
                && stmt.child_by_field_name("module_name") != Some(item)
                && hash(text(item, s)) == name
            {
                return Some(name);
            }
            if !matches!(item.kind(), "import_specifier" | "aliased_import")
                || item.child(0)?.kind() == "type"
            {
                continue;
            }
            let id = item.child_by_field_name("name")?;
            if hash(text(id, s)) == name {
                return Some(hash(text(
                    item.child_by_field_name("alias").unwrap_or(id),
                    s,
                )));
            }
        }
    }
    None
}

fn operands<'a>(n: Node<'a>, s: &str) -> Option<(Node<'a>, Node<'a>)> {
    if n.kind() == "assert_statement" {
        let expr = n.named_child(0)?;
        return (expr.child(1)?.kind() == "==").then(|| comparison(expr))?;
    }
    if n.kind() != "call_expression" {
        return None;
    }
    let f = n.child_by_field_name("function")?;
    let args = n.child_by_field_name("arguments")?;
    match text(f, s) {
        "assert.strictEqual" | "assert.equal" | "assert.deepEqual" | "assert.deepStrictEqual" => {
            Some((args.named_child(0)?, args.named_child(1)?))
        }
        "assert" | "assert.ok" => {
            let expr = args.named_child(0)?;
            matches!(expr.child(1)?.kind(), "==" | "===").then(|| comparison(expr))?
        }
        _ => {
            let obj = f.child_by_field_name("object")?;
            if !matches!(
                text(f.child_by_field_name("property")?, s),
                "toBe" | "toEqual" | "toStrictEqual"
            ) || text(obj.child_by_field_name("function")?, s) != "expect"
            {
                return None;
            }
            Some((
                obj.child_by_field_name("arguments")?.named_child(0)?,
                args.named_child(0)?,
            ))
        }
    }
}

fn resolve<'a>(n: Node<'a>, s: &str) -> Option<Node<'a>> {
    if n.kind() != "identifier" {
        return Some(n);
    }
    let mut stmt = n;
    for _ in 0..12 {
        let parent = stmt.parent()?;
        if matches!(
            parent.kind(),
            "block" | "statement_block" | "program" | "module"
        ) {
            break;
        }
        stmt = parent;
    }
    // A single same-block const, or the immediately preceding Python assignment.
    for _ in 0..16 {
        stmt = stmt.prev_named_sibling()?;
        if stmt.kind() == "comment" {
            continue;
        }
        let decl = stmt.named_child(0)?;
        if decl.kind() == "assignment" {
            return (text(decl.child_by_field_name("left")?, s) == text(n, s))
                .then(|| decl.child_by_field_name("right"))?;
        }
        if stmt.kind() == "lexical_declaration"
            && stmt.child(0)?.kind() == "const"
            && text(decl.child_by_field_name("name")?, s) == text(n, s)
        {
            return decl.child_by_field_name("value");
        }
    }
    None
}

fn pair<'a>(obj: Node<'a>, s: &str, field: u64) -> Option<Node<'a>> {
    if !matches!(obj.kind(), "object" | "dictionary") {
        return None;
    }
    let mut result = None;
    let mut c = obj.walk();
    for item in obj.named_children(&mut c) {
        if item.kind() == "comment" {
            continue;
        }
        if item.kind() != "pair" {
            return None;
        }
        if key(item.child_by_field_name("key")?, s)? == field {
            if result.is_some() {
                return None;
            }
            result = item.child_by_field_name("value");
        }
    }
    result
}

fn observe(q: &Question, id: u64, n: Node<'_>, s: &str) -> Option<Observation> {
    let (actual, expected) = operands(n, s)?;
    let (base, field) = member(actual, s).map_or((actual, None), |(base, k)| (base, Some(k)));
    let mut call = resolve(base, s)?;
    if matches!(call.kind(), "await" | "await_expression") {
        call = call.named_child(0)?;
    }
    if !matches!(call.kind(), "call_expression" | "call")
        || key(call.child_by_field_name("function")?, s)? != id
    {
        return None;
    }
    match q.subject {
        Subject::ResultField => {
            if let Some(k) = field {
                literal(expected, s)?;
                Some(if k == q.field {
                    Observation::FieldComparison
                } else {
                    Observation::OtherField
                })
            } else {
                pair(expected, s, q.field).map(|_| Observation::FieldComparison)
            }
        }
        Subject::InputCase => {
            let arg = resolve(
                call.child_by_field_name("arguments")?.named_child(q.arg?)?,
                s,
            )?;
            if matches!(arg.kind(), "call" | "call_expression") {
                return Some(Observation::CallInput);
            }
            let value = literal(pair(arg, s, q.field)?, s)?;
            Some(if value == q.value {
                Observation::Fixture
            } else {
                Observation::OtherCase
            })
        }
    }
}

/// Per-question strongest observation in one test, including its location.
/// A call-supplied input still does not establish which value was produced.
pub fn observations(
    source: &Path,
    questions: &[Question],
    test: &Path,
    s: &str,
) -> Vec<Option<(Observation, usize)>> {
    let empty = || vec![None; questions.len()];
    if !s.contains("assert") && !s.contains("expect") {
        return empty();
    }
    let Some(tree) = parse(test, s) else {
        return empty();
    };
    let root = tree.root_node();
    let mut names = questions
        .iter()
        .map(|q| binding(source, test, root, s, q.owner))
        .collect::<Vec<_>>();
    // A local parameter, declaration or reassignment can shadow the
    // import. Decline attribution for that binding throughout this test.
    if names.iter().all(Option::is_none)
        || visit(root, |n| {
            if n.kind() != "identifier" {
                return;
            }
            let Some(parent) = n.parent() else {
                return;
            };
            let shadow = match parent.kind() {
                "parameters" | "formal_parameters" | "required_parameter"
                | "optional_parameter" | "typed_parameter" | "default_parameter"
                | "object_pattern" | "array_pattern" | "catch_clause" => true,
                "variable_declarator"
                | "function_declaration"
                | "function_definition"
                | "class_declaration" => parent.child_by_field_name("name") == Some(n),
                "arrow_function" => parent.child_by_field_name("parameter") == Some(n),
                "assignment" | "assignment_expression" | "augmented_assignment" => {
                    parent.child_by_field_name("left") == Some(n)
                }
                _ => false,
            };
            if shadow {
                let name = hash(text(n, s));
                for id in &mut names {
                    if *id == Some(name) {
                        *id = None;
                    }
                }
            }
        })
        .is_none()
    {
        return empty();
    }
    let mut out = empty();
    let mut count = 0;
    let complete = visit(root, |n| {
        if count >= 256 || !matches!(n.kind(), "call_expression" | "assert_statement") {
            return;
        }
        count += 1;
        for ((q, id), slot) in questions.iter().zip(&names).zip(&mut out) {
            if let Some(obs) = id.and_then(|name| observe(q, name, n, s)) {
                if slot.is_none_or(|(old, _)| obs > old) {
                    *slot = Some((obs, n.start_position().row + 1));
                }
            }
        }
    });
    if complete.is_none() || count >= 256 {
        empty()
    } else {
        out
    }
}
