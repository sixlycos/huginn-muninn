//! One explicit call boundary. Only a literal that used to agree with the
//! other end can generate advice. Names and compared values stay in memory.
use super::*;
use std::collections::BTreeMap;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Link {
    pub producer: String,
    pub produced_at: usize,
    pub consumer: String,
    pub compared_at: usize,
    pub via: String,
    pub call_at: usize,
    pub relation: Relation,
    pub usage: Usage,
    pub changed: String,
    pub slot: usize,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Relation {
    SameLiteral,
    DifferentLiteral,
    LostMatch,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Usage {
    Production,
    Presence,
    Comparison,
}

impl Link {
    pub fn needs_review(&self, all: &[Self]) -> bool {
        self.relation == Relation::LostMatch
            && !all.iter().any(|v| {
                v.usage == Usage::Comparison
                    && self.changed == v.changed
                    && self.slot == v.slot
                    && self.producer == v.producer
                    && self.produced_at == v.produced_at
                    && self.consumer == v.consumer
                    && self.compared_at == v.compared_at
            })
    }
}

#[derive(Clone)]
struct Symbol {
    file: String,
    name: u64,
}
pub struct Route {
    from: Symbol,
    to: Symbol,
    via: String,
    line: usize,
    usage: Usage,
}

// Restrict exports to named, synchronous standalone functions. A decorated,
// nested or async function may have a different externally visible result.
fn exported(f: Node<'_>) -> bool {
    (match f.kind() {
        "function_definition" => f.parent().is_some_and(|p| p.kind() == "module"),
        "function_declaration" => f.parent().is_some_and(|p| {
            p.kind() == "export_statement" && p.child(1).is_some_and(|n| n.kind() != "default")
        }),
        "arrow_function" => f.parent().and_then(|p| p.parent()).is_some_and(|p| {
            p.child(0).is_some_and(|c| c.kind() == "const")
                && p.parent().is_some_and(|p| p.kind() == "export_statement")
        }),
        _ => false,
    }) && f.child(0).is_some_and(|n| n.kind() != "async")
}

pub(super) fn direct_input(n: Node<'_>, f: Node<'_>, arg: Option<usize>) -> bool {
    let Some((a, b)) = comparison(n) else {
        return false;
    };
    if !exported(f) || !(a.kind() == "string" || b.kind() == "string") {
        return false;
    }
    let mut child = n;
    while child
        .parent()
        .is_some_and(|p| p.kind() == "parenthesized_expression")
    {
        child = child.parent().unwrap();
    }
    let Some(parent) = child.parent() else {
        return false;
    };
    if parent == f {
        return true;
    }
    if !matches!(parent.kind(), "return_statement" | "if_statement") {
        return false;
    }
    let Some(body) = f.child_by_field_name("body") else {
        return false;
    };
    if parent.parent() != Some(body) {
        return false;
    }
    arg.is_none() || body.named_child(0) == Some(parent)
}

pub(super) fn emitted(pair: Node<'_>, f: Node<'_>, field: u64, s: &str) -> Option<u64> {
    if !exported(f) {
        return None;
    }
    let obj = pair.parent()?;
    let body = f.child_by_field_name("body")?;
    let mut returned = body;
    if matches!(body.kind(), "block" | "statement_block") {
        if body.named_child_count() != 1 {
            return None;
        }
        let ret = body.named_child(0)?;
        if ret.kind() != "return_statement" {
            return None;
        }
        returned = ret.named_child(0)?;
    }
    if returned.kind() == "parenthesized_expression" {
        returned = returned.named_child(0)?;
    }
    if obj != returned || obj.named_child_count() > 32 {
        return None;
    }
    let value = assertions::pair(obj, s, field)?;
    (value.kind() == "string").then(|| literal(value, s))?
}

fn import_path(file: &str, spec: &str) -> Option<String> {
    if file.ends_with(".py") {
        if spec.split('.').any(|part| part.is_empty()) {
            return None;
        }
        return Some(format!("{}.py", spec.replace('.', "/")));
    }
    if !spec.starts_with("./") && !spec.starts_with("../") {
        return None;
    }
    let mut path = Path::new(file).parent()?.to_owned();
    for part in spec.split('/') {
        match part {
            "." => (),
            ".." => {
                if !path.pop() {
                    return None;
                }
            }
            "" => return None,
            _ => path.push(part),
        }
    }
    path.extension()?;
    Some(path.to_str()?.replace('\\', "/"))
}

fn imports(root: Node<'_>, file: &str, s: &str) -> Option<BTreeMap<u64, Symbol>> {
    let mut out = BTreeMap::new();
    let mut cur = root.walk();
    for stmt in root.named_children(&mut cur).take(128) {
        let (module, items) = match stmt.kind() {
            "import_statement" => {
                let Some(source) = stmt.child_by_field_name("source") else {
                    continue;
                };
                if stmt.child(1).is_some_and(|n| n.kind() == "type") {
                    continue;
                }
                let spec = text(source, s);
                let clause = stmt.named_child(0)?;
                let mut c = clause.walk();
                let Some(items) = clause
                    .named_children(&mut c)
                    .find(|n| n.kind() == "named_imports")
                else {
                    continue;
                };
                (spec.get(1..spec.len().checked_sub(1)?)?, items)
            }
            "import_from_statement" => (text(stmt.child_by_field_name("module_name")?, s), stmt),
            _ => continue,
        };
        let Some(path) = import_path(file, module) else {
            continue;
        };
        let mut c = items.walk();
        for item in items.named_children(&mut c) {
            if stmt.child_by_field_name("module_name") == Some(item)
                || item.child(0).is_some_and(|n| n.kind() == "type")
            {
                continue;
            }
            let name = match item.kind() {
                "dotted_name" => item,
                "aliased_import" | "import_specifier" => item.child_by_field_name("name")?,
                _ => continue,
            };
            let alias = item.child_by_field_name("alias").unwrap_or(name);
            let local = hash(text(alias, s));
            if out.len() >= 32
                || out
                    .insert(
                        local,
                        Symbol {
                            file: path.clone(),
                            name: hash(text(name, s)),
                        },
                    )
                    .is_some()
            {
                return None;
            }
        }
    }
    let mut ids = out.keys().copied().map(Some).collect::<Vec<_>>();
    assertions::reject_shadows(root, s, &mut ids)?;
    out.retain(|id, _| ids.contains(&Some(*id)));
    Some(out)
}

fn call<'a>(n: Node<'a>, s: &str) -> Option<(u64, Node<'a>)> {
    if !matches!(n.kind(), "call" | "call_expression")
        || n.child_by_field_name("optional_chain").is_some()
    {
        return None;
    }
    let f = n.child_by_field_name("function")?;
    if f.kind() != "identifier" {
        return None;
    }
    Some((key(f, s)?, n.child_by_field_name("arguments")?))
}

fn local(n: Node<'_>, s: &str, file: &str, imports: &BTreeMap<u64, Symbol>) -> Option<Route> {
    let q = question(n, s)?;
    if !q.can_link(true) {
        return None;
    }
    let f = owner(n)?;
    if !exported(f) {
        return None;
    }
    let body = f.child_by_field_name("body")?;
    let (a, b) = comparison(n)?;
    let (base, _) = member(a, s).or_else(|| member(b, s))?;
    let value = assertions::resolve(base, s)?;
    let mut stmt = n;
    while stmt.parent()? != body {
        stmt = stmt.parent()?;
    }
    let prev = stmt.prev_named_sibling()?;
    if prev.start_byte() > value.start_byte()
        || prev.end_byte() < value.end_byte()
        || prev.named_child_count() != 1
    {
        return None;
    }
    let (id, _) = call(value, s)?;
    Some(Route {
        from: imports.get(&id)?.clone(),
        to: Symbol {
            file: file.into(),
            name: q.owner,
        },
        via: file.into(),
        line: value.start_position().row + 1,
        usage: Usage::Production,
    })
}

// Recognize an existence check of a composed result. Explicit comparisons
// of the actual outcome do not need a second prompt.
fn test_call(n: Node<'_>, s: &str, file: &str, imports: &BTreeMap<u64, Symbol>) -> Option<Route> {
    let (outer, usage) = if let Some((actual, expected)) = assertions::operands(n, s) {
        literal(expected, s)?;
        (assertions::resolve(actual, s)?, Usage::Comparison)
    } else {
        let expr = match n.kind() {
            "assert_statement" => n.named_child(0)?,
            "call_expression"
                if matches!(
                    text(n.child_by_field_name("function")?, s),
                    "assert" | "assert.ok"
                ) =>
            {
                n.child_by_field_name("arguments")?.named_child(0)?
            }
            _ => return None,
        };
        if !matches!(expr.kind(), "comparison_operator" | "binary_expression")
            || expr.child_count() != 3
            || !matches!(expr.child(1)?.kind(), "!=" | "!==" | "is not")
            || !matches!(expr.child(2)?.kind(), "null" | "none" | "undefined")
        {
            return None;
        }
        (assertions::resolve(expr.child(0)?, s)?, Usage::Presence)
    };
    let (to, args) = call(outer, s)?;
    if args.named_child_count() != 1 {
        return None;
    }
    let input = args.named_child(0)?;
    let value = assertions::resolve(input, s)?;
    if input != value {
        let mut stmt = outer;
        while !matches!(
            stmt.parent()?.kind(),
            "statement_block" | "block" | "module" | "program"
        ) {
            stmt = stmt.parent()?;
        }
        let prev = stmt.prev_named_sibling()?;
        if prev.start_byte() > value.start_byte()
            || prev.end_byte() < value.end_byte()
            || prev.named_child_count() != 1
        {
            return None;
        }
    }
    let (from, _) = call(value, s)?;
    Some(Route {
        from: imports.get(&from)?.clone(),
        to: imports.get(&to)?.clone(),
        via: file.into(),
        line: outer.start_position().row + 1,
        usage,
    })
}

pub fn routes(file: &str, s: &str, test: bool) -> Vec<Route> {
    if !s.contains("import") || (test && !s.contains("assert")) {
        return vec![];
    }
    let Some(tree) = parse(Path::new(file), s) else {
        return vec![];
    };
    let root = tree.root_node();
    let Some(imports) = imports(root, file, s).filter(|v| !v.is_empty()) else {
        return vec![];
    };
    let mut paths = vec![];
    if visit(root, |n| {
        if paths.len() >= 4 {
            return;
        }
        let route = if test {
            test_call(n, s, file, &imports)
        } else if comparison(n).is_some() {
            local(n, s, file, &imports)
        } else {
            None
        };
        if let Some(r) = route.filter(|r| r.from.file != r.to.file) {
            paths.push(r);
        }
    })
    .is_none()
    {
        return vec![];
    }
    paths
}

impl Route {
    pub fn peer(&self, file: &str) -> Option<&str> {
        if self.from.file == file {
            Some(&self.to.file)
        } else if self.to.file == file {
            Some(&self.from.file)
        } else {
            None
        }
    }
    pub fn compare(
        &self,
        file: &str,
        before: &[Question],
        delta: &[Question],
        texts: &BTreeMap<String, String>,
    ) -> Option<Link> {
        let producer = inventory(Path::new(&self.from.file), texts.get(&self.from.file)?)?;
        let source = texts.get(&self.to.file)?;
        let consumer = inventory(Path::new(&self.to.file), source)?;
        let input = |q: &&Question| q.subject == Subject::InputCase && q.owner == self.to.name;
        let mut checks = consumer.iter().filter(input);
        let c = checks.next()?;
        if checks.next().is_some() || !c.can_link(self.usage == Usage::Production) {
            return None;
        }
        let output = |q: &&Question| {
            q.subject == Subject::ResultField && q.owner == self.from.name && q.field == c.field
        };
        let mut outputs = producer.iter().filter(output);
        let p = outputs.next()?;
        if outputs.next().is_some() {
            return None;
        }
        let v = p.emitted?;
        let old = if file == self.from.file && delta.contains(p) {
            let mut matches = before.iter().filter(output);
            let old = matches.next()?.emitted?;
            if matches.next().is_some() {
                return None;
            }
            old == c.value
        } else if file == self.to.file && delta.contains(c) {
            let mut matches = before.iter().filter(input);
            let old = matches.next()?;
            if matches.next().is_some()
                || old.field != c.field
                || !old.can_link(self.usage == Usage::Production)
            {
                return None;
            }
            old.value == v
        } else {
            return None;
        };
        let relation = if v == c.value {
            Relation::SameLiteral
        } else if old {
            Relation::LostMatch
        } else {
            Relation::DifferentLiteral
        };
        Some(Link {
            producer: self.from.file.clone(),
            produced_at: p.line,
            consumer: self.to.file.clone(),
            compared_at: c.line,
            via: self.via.clone(),
            call_at: self.line,
            relation,
            usage: self.usage,
            changed: file.to_owned(),
            slot: delta
                .iter()
                .position(|q| q == if file == self.from.file { p } else { c })?,
        })
    }
}
