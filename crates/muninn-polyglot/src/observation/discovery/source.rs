//! Extract location-bearing facts from bounded snapshots. Declaration names,
//! message bodies and field keys stay local to the comparison.
use super::*;

pub(super) struct Guard {
    pub(super) axis: (u64, i32),
    pub(super) low: bool,
    pub(super) inclusive: bool,
    pub(super) line: usize,
}

fn guard(n: Node<'_>, s: &str) -> Option<Guard> {
    if n.kind() != "if_statement" || n.child_by_field_name("alternative").is_some() {
        return None;
    }
    let mut branch = n.child_by_field_name("consequence")?;
    if matches!(branch.kind(), "block" | "statement_block") && branch.named_child_count() == 1 {
        branch = branch.named_child(0)?;
    }
    if branch.kind() != "return_statement" {
        return None;
    }
    let mut expr = n.child_by_field_name("condition")?;
    if expr.kind() == "parenthesized_expression" {
        expr = expr.named_child(0)?
    }
    if !matches!(expr.kind(), "binary_expression" | "comparison_operator")
        || expr.child_count() != 3
    {
        return None;
    }
    let op = expr.child(1)?.kind();
    let (id, num) = (expr.child(0)?, expr.child(2)?);
    if id.kind() != "identifier"
        || !matches!(op, "<" | "<=" | ">" | ">=")
        || !matches!(num.kind(), "number" | "integer")
    {
        return None;
    }
    let digits = text(num, s);
    if digits.starts_with('0') && digits.len() > 1 {
        return None;
    }
    let value = digits.parse::<i32>().ok()?;
    Some(Guard {
        axis: (key(id, s)?, value),
        low: op.starts_with('<'),
        inclusive: op.ends_with('='),
        line: n.start_position().row + 1,
    })
}

fn pairs<'a>(obj: Node<'a>, s: &str) -> Option<Vec<(u64, Node<'a>)>> {
    if !matches!(obj.kind(), "object" | "dictionary") || obj.named_child_count() > 64 {
        return None;
    }
    let mut seen = Fields::new();
    let mut items = vec![];
    let mut cursor = obj.walk();
    for pair in obj.named_children(&mut cursor) {
        if pair.kind() == "comment" {
            continue;
        }
        if pair.kind() != "pair" {
            return None;
        }
        let k = pair.child_by_field_name("key")?;
        if obj.kind() == "dictionary" && k.kind() != "string" {
            return None;
        }
        let id = key(k, s)?;
        if !seen.insert(id) {
            return None;
        }
        items.push((id, pair.child_by_field_name("value")?));
    }
    Some(items)
}

fn record(n: Node<'_>, s: &str) -> Option<Record> {
    match n.kind() {
        "function_definition" | "function_declaration" | "arrow_function" => {
            let body = n.child_by_field_name("body")?;
            if !matches!(body.kind(), "block" | "statement_block") {
                return None;
            }
            let first = guard(body.named_child(0)?, s)?;
            let second = guard(body.named_child(1)?, s)?;
            Some(Record::Guards { first, second })
        }
        "array" | "list" if (3..=96).contains(&n.named_child_count()) => {
            let mut rows = vec![];
            let mut c = n.walk();
            for item in n.named_children(&mut c) {
                if item.kind() == "comment" {
                    continue;
                }
                let keys = pairs(item, s)?.into_iter().map(|(key, _)| key).collect();
                rows.push((keys, item.start_position().row + 1));
            }
            Some(Record::Rows(rows))
        }
        "object" | "dictionary" => {
            let mut words = Messages::new();
            for (id, val) in pairs(n, s)? {
                let v = text(val, s);
                if val.kind() == "string" && v.len() <= 1024 && key(val, s).is_some() {
                    words.insert(
                        id,
                        (v[1..v.len() - 1].to_owned(), val.start_position().row + 1),
                    );
                }
            }
            (!words.is_empty()).then_some(Record::Text(words))
        }
        _ => None,
    }
}

// Match declarations and nested properties by name. Positional matching
// would silently join unrelated records after a reorder.
fn anchor(mut n: Node<'_>, s: &str) -> Option<Vec<u64>> {
    let mut path = vec![];
    for _ in 0..6 {
        let p = n.parent()?;
        if p.kind() == "pair" && p.child_by_field_name("value") == Some(n) {
            let k = p.child_by_field_name("key")?;
            if p.parent()?.kind() == "dictionary" && k.kind() != "string" {
                return None;
            }
            path.push(key(k, s)?);
            n = p.parent()?;
            continue;
        }
        let (decl, id) = match n.kind() {
            "function_definition" | "function_declaration" => (p, n.child_by_field_name("name")?),
            _ if p.kind() == "variable_declarator" && p.child_by_field_name("value") == Some(n) => {
                (p.parent()?.parent()?, p.child_by_field_name("name")?)
            }
            _ if p.kind() == "assignment" && p.child_by_field_name("right") == Some(n) => {
                (p.parent()?.parent()?, p.child_by_field_name("left")?)
            }
            _ => return None,
        };
        if !matches!(decl.kind(), "module" | "program" | "export_statement")
            || id.kind() != "identifier"
        {
            return None;
        }
        path.push(key(id, s)?);
        return Some(path);
    }
    None
}

// Key an expression by its enclosing declaration and role. Repeated
// alternatives within that declaration make the association ambiguous.
fn definition(mut n: Node<'_>, s: &str) -> Option<(Vec<u64>, Record)> {
    let kind = match n.kind() {
        "regex" => ChangeKind::Pattern,
        "return_statement"
            if n.named_child_count() == 1 && literal(n.named_child(0)?, s).is_some() =>
        {
            ChangeKind::ReturnLiteral
        }
        "if_statement" if guard(n, s).is_some() => ChangeKind::NumericGuard,
        _ => return None,
    };
    let value = if kind == ChangeKind::NumericGuard {
        n.child_by_field_name("condition")?
    } else if kind == ChangeKind::ReturnLiteral {
        n.named_child(0)?
    } else {
        n
    };
    let record = Record::Definition(kind, expression(value, s), value.start_position().row + 1);
    for _ in 0..10 {
        if let Some(mut path) = anchor(n, s) {
            path.push(hash(&format!("role:{kind:?}")));
            return Some((path, record));
        }
        if matches!(
            n.kind(),
            "function_definition"
                | "function_declaration"
                | "function_expression"
                | "arrow_function"
                | "method_definition"
                | "lambda"
                | "class_definition"
        ) {
            return None;
        }
        n = n.parent()?;
    }
    None
}

pub(super) fn collect(path: &Path, src: &str, detail: bool) -> Option<Records> {
    let wrapped;
    let (path, s) = if path.extension()?.to_str()? == "json" {
        serde_json::from_str::<serde::de::IgnoredAny>(src).ok()?;
        wrapped = format!("const data={src};");
        (Path::new("data.js"), wrapped.as_str())
    } else {
        (path, src)
    };
    let tree = parse(path, s)?;
    let mut out = Records::new();
    visit(tree.root_node(), |n| {
        if out.len() > 128 {
            return;
        }
        if detail {
            if let Some((id, r)) = definition(n, s) {
                out.entry(id).and_modify(|v| *v = None).or_insert(Some(r));
            }
        }
        if !matches!(
            n.kind(),
            "object"
                | "dictionary"
                | "array"
                | "list"
                | "function_declaration"
                | "function_definition"
                | "arrow_function"
        ) {
            return;
        }
        if let Some(id) = anchor(n, s) {
            let r = record(n, s);
            out.entry(id).and_modify(|v| *v = None).or_insert(r);
        }
    })?;
    if out.len() > 128 {
        return None;
    }
    out.retain(|_, v| v.is_some());
    Some(out)
}

pub(super) fn markup(s: &str) -> Option<Messages> {
    static TAG: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?is)<!--.*?-->|<(script|style|pre|textarea|template|code)\b[^>]*>.*?</(?:script|style|pre|textarea|template|code)\s*>|<meta\s+([^<>]*)>|<(title|h[1-6]|p|span|li|label)\b[^<>]*>\s*([^<>]+?)\s*</([a-z0-9]+)\s*>"#).unwrap()
    });
    static ATTR: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)(?:^|\s)(name|property|content)\s*=\s*(?:"([^"]*)"|'([^']*)')"#).unwrap()
    });
    let mut slots = BTreeMap::new();
    let mut last = 0;
    let mut line = 1;
    for (i, cap) in TAG.captures_iter(s).enumerate() {
        if i >= 512 {
            return None;
        }
        let at = cap.get(0)?.start();
        line += s[last..at].bytes().filter(|&b| b == b'\n').count();
        last = at;
        let (role, value) = if let Some(attrs) = cap.get(2) {
            let (mut name, mut content) = (None, None);
            for a in ATTR.captures_iter(attrs.as_str()) {
                let value = a.get(2).or_else(|| a.get(3))?.as_str();
                let slot = if a[1].eq_ignore_ascii_case("content") {
                    &mut content
                } else {
                    &mut name
                };
                if slot.replace(value).is_some() {
                    return None;
                }
            }
            let (Some(name), Some(value)) = (name, content) else {
                continue;
            };
            (format!("meta:{}", name.to_ascii_lowercase()), value)
        } else if let Some(tag) = cap.get(3) {
            if !tag.as_str().eq_ignore_ascii_case(&cap[5]) {
                return None;
            }
            (tag.as_str().to_ascii_lowercase(), cap.get(4)?.as_str())
        } else {
            continue;
        };
        let v = value.trim();
        let entry = (!v.is_empty() && v.len() <= 1024 && !v.contains(['{', '}']))
            .then(|| (v.to_string(), line));
        slots
            .entry(hash(&role))
            .and_modify(|v| *v = None)
            .or_insert(entry);
    }
    Some(
        slots
            .into_iter()
            .filter_map(|(k, v)| Some((k, v?)))
            .collect(),
    )
}
