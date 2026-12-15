//! A small allow-list over the existing TypeScript tree. Never evaluate
//! calls, getters, dynamic property names, or arbitrary expressions.
use super::*;

fn literal<'s>(n: Node<'_>, src: &'s str) -> Option<&'s str> {
    let text = &src[n.byte_range()];
    (n.kind() == "string" && text.len() <= 130 && !text.contains('\\'))
        .then(|| &text[1..text.len() - 1])
}
fn plain(mut node: Node<'_>) -> Option<Node<'_>> {
    for _ in 0..4 {
        match node.kind() {
            "parenthesized_expression" | "as_expression" | "satisfies_expression" => {
                node = node.named_child(0)?
            }
            _ => return Some(node),
        }
    }
    None
}
fn member_access(n: Node<'_>) -> Option<(Node<'_>, Node<'_>)> {
    if n.kind() != "member_expression" || n.child_by_field_name("optional_chain").is_some() {
        return None;
    }
    let obj = n.child_by_field_name("object")?;
    let property = n.child_by_field_name("property")?;
    (property.kind() == "property_identifier").then_some((obj, property))
}
fn member<'s>(n: Node<'_>, src: &'s str) -> Option<(&'s str, &'s str)> {
    let (obj, prop) = member_access(n)?;
    (obj.kind() == "identifier").then(|| (&src[obj.byte_range()], &src[prop.byte_range()]))
}
fn method_call(n: Node<'_>) -> Option<(Node<'_>, Node<'_>, Node<'_>)> {
    if n.kind() != "call_expression" || n.child_by_field_name("optional_chain").is_some() {
        return None;
    }
    let (obj, method) = member_access(n.child_by_field_name("function")?)?;
    let args = n.child_by_field_name("arguments")?;
    if args.kind() != "arguments" || args.named_child_count() != 1 {
        return None;
    }
    Some((obj, method, args.named_child(0)?))
}
fn call<'a, 's>(n: Node<'a>, src: &'s str) -> Option<(&'s str, &'s str, Node<'a>)> {
    let (obj, method, arg) = method_call(n)?;
    (obj.kind() == "identifier").then(|| (&src[obj.byte_range()], &src[method.byte_range()], arg))
}

fn fields<'s>(obj: Node<'_>, src: &'s str, base: Option<&str>) -> Option<Fields<'s>> {
    if obj.kind() != "object" || obj.named_child_count() > MAX_FIELDS {
        return None;
    }
    let mut map = Fields::new();
    let mut c = obj.walk();
    for pair in obj.named_children(&mut c) {
        if pair.kind() == "comment" {
            continue;
        }
        if pair.kind() != "pair" {
            return None;
        }
        let name = pair.child_by_field_name("key")?;
        let key = match name.kind() {
            "property_identifier" => &src[name.byte_range()],
            "string" => literal(name, src)?,
            _ => return None,
        };
        let value = pair.child_by_field_name("value")?;
        let target = if let Some(base) = base {
            let (source, field) = member(value, src)?;
            if source != base {
                return None;
            }
            field
        } else {
            literal(value, src)?
        };
        if !short(key) || !short(target) || map.insert(key, target).is_some() {
            return None;
        }
    }
    Some(map)
}

fn declaration(n: Node<'_>) -> Option<(Node<'_>, Node<'_>)> {
    if n.kind() != "lexical_declaration"
        || n.named_child_count() != 1
        || n.child(0)?.kind() != "const"
    {
        return None;
    }
    let decl = n.named_child(0)?;
    let id = decl.child_by_field_name("name")?;
    Some((id, plain(decl.child_by_field_name("value")?)?))
}

fn argument<'s>(f: Node<'_>, s: &'s str) -> Option<&'s str> {
    let mut arg = if let Some(x) = f.child_by_field_name("parameter") {
        x
    } else {
        let params = f.child_by_field_name("parameters")?;
        if params.named_child_count() != 1 {
            return None;
        }
        params.named_child(0)?
    };
    if arg.kind() == "required_parameter" && arg.child_by_field_name("value").is_none() {
        arg = arg.child_by_field_name("pattern")?;
    }
    (arg.kind() == "identifier").then(|| &s[arg.byte_range()])
}

// Treat a switch as a finite table only when each case immediately
// returns a literal. Fallthrough and generated labels are unknown.
fn cases<'s>(stmt: Node<'_>, s: &'s str, param: &str) -> Option<Side<'s>> {
    let arg = plain(stmt.child_by_field_name("value")?)?;
    let body = stmt.child_by_field_name("body")?;
    if &s[arg.byte_range()] != param || body.named_child_count() > MAX_FIELDS + 1 {
        return None;
    }
    let mut pairs = Fields::new();
    let mut c = body.walk();
    for case in body.named_children(&mut c) {
        match case.kind() {
            "comment" => continue,
            "switch_default" if case.named_child_count() == 1 => {
                let exit = case.named_child(0)?;
                if exit.kind() == "throw_statement"
                    || (exit.kind() == "return_statement"
                        && matches!(exit.named_child(0)?.kind(), "null" | "undefined"))
                {
                    continue;
                }
                return None;
            }
            "switch_case" if case.named_child_count() == 2 => {}
            _ => return None,
        }
        let key = literal(case.child_by_field_name("value")?, s)?;
        let ret = case.named_child(1)?;
        if ret.kind() != "return_statement" || pairs.len() >= MAX_FIELDS {
            return None;
        }
        let value = literal(ret.named_child(0)?, s)?;
        if !short(key) || !short(value) || pairs.insert(key, value).is_some() {
            return None;
        }
    }
    Some(Side::Table(pairs))
}

fn unwrap<'s>(guard: Node<'_>, read: Node<'_>, s: &'s str, param: &str) -> Option<Side<'s>> {
    let (source, "startsWith", prefix) = call(guard, s)? else {
        return None;
    };
    let (target, "slice" | "substring", index) = call(read, s)? else {
        return None;
    };
    if source != param || target != param || index.kind() != "number" {
        return None;
    }
    let offset = s[index.byte_range()].parse().ok()?;
    Some(Side::Unwrap(literal(prefix, s)?, offset))
}

// Holes, rest elements and default assignments can shift positions.
fn columns(n: Node<'_>) -> Option<Vec<Node<'_>>> {
    let count = n.named_child_count();
    if !(1..=MAX_FIELDS).contains(&count) || n.child_count() != count * 2 + 1 {
        return None;
    }
    (0..count).map(|i| n.child(i * 2 + 1)).collect()
}

fn pack<'s>(arr: Node<'_>, sep: Option<&'s str>, s: &'s str, param: &str) -> Option<Side<'s>> {
    let fields = columns(arr)?
        .into_iter()
        .map(|n| {
            let (base, field) = member(n, s)?;
            (base == param && short(field)).then_some(field)
        })
        .collect::<Option<Vec<_>>>()?;
    Some(Side::Pack(sep, fields))
}

fn read_record<'s>(decl: Node<'_>, ret: Node<'_>, s: &'s str, param: &str) -> Option<Side<'s>> {
    let (id, init) = declaration(decl)?;
    let sep = match call(init, s)? {
        ("JSON", "parse", arg) if &s[arg.byte_range()] == param => None,
        (obj, "split", arg) if obj == param => Some(literal(arg, s)?),
        _ => return None,
    };
    let out = plain(ret.named_child(0)?)?;
    if id.kind() == "identifier" && sep.is_none() {
        return Some(Side::Deserialize(fields(
            out,
            s,
            Some(&s[id.byte_range()]),
        )?));
    }
    if id.kind() != "array_pattern"
        || out.kind() != "object"
        || out.named_child_count() > MAX_FIELDS
    {
        return None;
    }
    // Resolve the destination field of each local binding. Object property
    // order is irrelevant, while the order of array elements is observable.
    let mut names = Fields::new();
    let mut cursor = out.walk();
    for entry in out.named_children(&mut cursor) {
        let (key, local) = match entry.kind() {
            "shorthand_property_identifier" => (entry, entry),
            "pair" => {
                let (k, v) = (
                    entry.child_by_field_name("key")?,
                    entry.child_by_field_name("value")?,
                );
                if k.kind() != "property_identifier" || v.kind() != "identifier" {
                    return None;
                }
                (k, v)
            }
            _ => return None,
        };
        let target = &s[key.byte_range()];
        if !short(target) || names.insert(&s[local.byte_range()], target).is_some() {
            return None;
        }
    }
    let mut fields = Vec::new();
    for binding in columns(id)? {
        if binding.kind() != "identifier" {
            return None;
        }
        fields.push(names.remove(&s[binding.byte_range()])?);
    }
    names.is_empty().then_some(Side::Unpack(sep, fields))
}

fn expression<'s>(f: Node<'_>, s: &'s str) -> Option<Side<'s>> {
    if f.child(0)?.kind() == "async" || f.byte_range().len() > 8192 {
        return None;
    }
    let param = argument(f, s)?;
    if param == "JSON" {
        return None;
    }
    let mut body = f.child_by_field_name("body")?;
    if body.kind() == "statement_block" {
        let mut c = body.walk();
        let mut lines = body
            .named_children(&mut c)
            .filter(|n| n.kind() != "comment");
        let ret = lines.next()?;
        let second = lines.next();
        if lines.next().is_some() {
            return None;
        }
        if let Some(second) = second {
            if second.kind() != "return_statement" {
                return None;
            }
            if ret.kind() == "if_statement" && ret.child_by_field_name("alternative").is_none() {
                let cond = plain(ret.child_by_field_name("condition")?)?;
                let rejected = ret.child_by_field_name("consequence")?;
                if cond.kind() != "unary_expression"
                    || cond.child(0)?.kind() != "!"
                    || rejected.kind() != "return_statement"
                    || !matches!(rejected.named_child(0)?.kind(), "null" | "undefined")
                {
                    return None;
                }
                return unwrap(
                    cond.child_by_field_name("argument")?,
                    second.named_child(0)?,
                    s,
                    param,
                );
            }
            return read_record(ret, second, s, param);
        } else if ret.kind() == "switch_statement" {
            return cases(ret, s, param);
        }
        if ret.kind() != "return_statement" {
            return None;
        }
        body = ret.named_child(0)?;
    }
    let body = plain(body)?;
    if body.kind() == "template_string" {
        let mut c = body.walk();
        let mut vars = body
            .named_children(&mut c)
            .filter(|v| v.kind() == "template_substitution");
        let var = vars.next()?;
        if vars.next().is_some()
            || var.named_child_count() != 1
            || &s[var.named_child(0)?.byte_range()] != param
        {
            return None;
        }
        let left = &s[body.start_byte() + 1..var.start_byte()];
        let right = &s[var.end_byte()..body.end_byte() - 1];
        if left.len() + right.len() > 128 || left.contains('\\') || right.contains('\\') {
            return None;
        }
        return Some(Side::Wrap(left, right));
    }
    if body.kind() == "binary_expression"
        && body.child_by_field_name("operator")?.kind() == "+"
        && &s[body.child_by_field_name("right")?.byte_range()] == param
    {
        return Some(Side::Wrap(
            literal(body.child_by_field_name("left")?, s)?,
            "",
        ));
    }
    if body.kind() == "ternary_expression" {
        if !matches!(
            body.child_by_field_name("alternative")?.kind(),
            "null" | "undefined"
        ) {
            return None;
        }
        return unwrap(
            body.child_by_field_name("condition")?,
            body.child_by_field_name("consequence")?,
            s,
            param,
        );
    }
    let (obj, method, arg) = method_call(body)?;
    let receiver = &s[obj.byte_range()];
    match &s[method.byte_range()] {
        "stringify" if receiver == "JSON" && arg.kind() == "array" => pack(arg, None, s, param),
        "stringify" if receiver == "JSON" => Some(Side::Serialize(fields(arg, s, Some(param))?)),
        "join" if obj.kind() == "array" => pack(obj, Some(literal(arg, s)?), s, param),
        "join" if receiver == param => Some(Side::Join(literal(arg, s)?)),
        "split" if receiver == param => Some(Side::Split(literal(arg, s)?)),
        _ => None,
    }
}

pub(in crate::transition) fn collect<'s>(root: Node<'_>, s: &'s str) -> Inventory<'s> {
    let mut result = Inventory::default();
    if !(s.contains("JSON.")
        || s.contains(".join(")
        || s.contains(".startsWith(")
        || s.contains("switch")
        || (s.contains('{') && s.contains(':') && s.contains("const ") && s.contains(['\'', '"'])))
    {
        return result;
    }
    let mut c = root.walk();
    for stmt in root.named_children(&mut c).take(256) {
        let stmt = stmt.child_by_field_name("declaration").unwrap_or(stmt);
        let item = if let Some((name, f)) = behavior::function(stmt, s) {
            expression(f, s).map(|side| (name, side))
        } else {
            declaration(stmt)
                .filter(|(key, _)| key.kind() == "identifier")
                .and_then(|(key, obj)| {
                    fields(obj, s, None).map(|v| (&s[key.byte_range()], Side::Table(v)))
                })
        };
        if let Some((id, side)) = item {
            if result
                .add(id, stmt.start_position().row + 1, side)
                .is_none()
            {
                return Inventory::default();
            }
        }
    }
    result
}
