//! Bounded explicit call paths. Only a literal that used to agree with the
//! other end can generate advice. Names and compared values stay in memory.
use super::*;
use std::collections::BTreeMap;
mod transform;
pub(super) use transform::{mapping, Mapping};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Step {
    pub file: String,
    pub line: usize,
    pub kind: Kind,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Forward,
    Project,
    Select,
}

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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub through: Vec<Step>,
    // Source positions alone can collide in a single-line module.
    #[serde(skip)]
    pub route_id: u64,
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
                    && self.route_id == v.route_id
                    && self.through == v.through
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
const MAX_CALLS: usize = 6;
pub struct Route {
    calls: Vec<Symbol>,
    forwards: Vec<(usize, Step)>,
    settled: [bool; MAX_CALLS],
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

pub(super) fn output<'a>(pair: Node<'a>, f: Node<'a>, field: u64, s: &str) -> Option<Node<'a>> {
    if !exported(f) {
        return None;
    }
    let obj = pair.parent()?;
    if obj != transform::returned(f)? || obj.named_child_count() > 32 {
        return None;
    }
    assertions::pair(obj, s, field)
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
    let mut calls = transform::chain(value, s, imports)?;
    calls.push(Symbol {
        file: file.into(),
        name: q.owner,
    });
    Some(Route {
        calls,
        forwards: vec![],
        settled: [false; MAX_CALLS],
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
    let mut calls = transform::chain(args.named_child(0)?, s, imports)?;
    calls.push(imports.get(&to)?.clone());
    Some(Route {
        calls,
        forwards: vec![],
        settled: [false; MAX_CALLS],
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
        if let Some(r) =
            route.filter(|r| r.calls.first().map(|c| &c.file) != r.calls.last().map(|c| &c.file))
        {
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
    pub fn files(&self) -> impl Iterator<Item = &str> {
        self.calls.iter().map(|c| c.file.as_str())
    }

    // Discover another batch only when a parsed body explicitly delegates.
    // Each intermediate site remains part of the revision fingerprint.
    pub fn expand(&mut self, texts: &BTreeMap<String, String>) -> bool {
        let mut changed = false;
        let n = self.calls.len();
        for (i, sym) in self.calls.iter_mut().enumerate() {
            if self.settled[i] {
                continue;
            }
            let Some(src) = texts.get(&sym.file) else {
                continue;
            };
            if let Some((next, step)) = transform::forward(sym, src, i == 0) {
                if self.forwards.len() + n >= MAX_CALLS
                    || self.forwards.iter().any(|(_, s)| s.file == next.file)
                {
                    self.forwards.clear();
                    self.calls.clear();
                    return false;
                }
                self.forwards.push((i, step));
                *sym = next;
                changed = true;
            } else {
                self.settled[i] = true;
            }
        }
        changed
    }

    pub fn compare(
        &self,
        file: &str,
        before: &[Question],
        delta: &[Question],
        texts: &BTreeMap<String, String>,
    ) -> Option<Link> {
        let from = self.calls.first()?;
        let to = self.calls.last()?;
        if self.calls.iter().filter(|s| s.file == file).count() != 1 || from.file == to.file {
            return None;
        }
        let data = self
            .calls
            .iter()
            .map(|s| inventory(Path::new(&s.file), texts.get(&s.file)?))
            .collect::<Option<Vec<_>>>()?;
        let mut checks = data
            .last()?
            .iter()
            .filter(|q| q.owner == to.name && q.subject == Subject::InputCase);
        let c = checks.next()?;
        if checks.next().is_some() || !c.can_link(self.usage == Usage::Production) {
            return None;
        }

        // Trace keys backwards first, then evaluate the old and new string
        // alternatives forwards. A renamed output must have a unique input.
        let mut field = c.field;
        let mut outputs = vec![];
        for (sym, questions) in self
            .calls
            .iter()
            .zip(&data)
            .take(self.calls.len() - 1)
            .rev()
        {
            let mut found = questions.iter().filter(|q| {
                q.owner == sym.name && q.subject == Subject::ResultField && q.field == field
            });
            let q = found.next()?;
            if found.next().is_some() {
                return None;
            }
            outputs.push(q);
            if outputs.len() < self.calls.len() - 1 {
                field = q.mapping?.input;
            }
        }
        outputs.reverse();
        let old = |q: &Question| {
            let mut values = before
                .iter()
                .filter(|b| b.subject == q.subject && b.owner == q.owner && b.field == q.field);
            let v = values.next()?;
            values.next().is_none().then_some(v)
        };
        let mut prior = None;
        let mut current = None;
        let mut slot = None;
        let mut steps = self.forwards.clone();
        for (i, q) in outputs.iter().copied().enumerate() {
            let sym = &self.calls[i];
            let prev = if sym.file == file {
                slot = Some(delta.iter().position(|v| v == q)?);
                old(q)?
            } else {
                q
            };
            if i == 0 {
                current = q.emitted;
                prior = prev.emitted;
            } else {
                let map = q.mapping?;
                let previous = prev.mapping?;
                if map.input != previous.input {
                    return None;
                }
                current = Some(map.apply(current?));
                prior = Some(previous.apply(prior?));
                let kind = if map.select.is_some() {
                    Kind::Select
                } else {
                    Kind::Project
                };
                steps.push((
                    i,
                    Step {
                        file: sym.file.clone(),
                        line: q.line,
                        kind,
                    },
                ));
            }
        }
        let expected = if to.file == file {
            slot = Some(delta.iter().position(|v| v == c)?);
            let previous = old(c)?;
            if !previous.can_link(self.usage == Usage::Production) {
                return None;
            }
            previous.value
        } else {
            c.value
        };
        let relation = if current? == c.value {
            Relation::SameLiteral
        } else if prior? == expected {
            Relation::LostMatch
        } else {
            Relation::DifferentLiteral
        };
        steps.sort_by_key(|(i, _)| *i);
        Some(Link {
            producer: from.file.clone(),
            produced_at: outputs.first()?.line,
            consumer: to.file.clone(),
            compared_at: c.line,
            via: self.via.clone(),
            call_at: self.line,
            relation,
            usage: self.usage,
            changed: file.into(),
            slot: slot?,
            route_id: self
                .calls
                .iter()
                .fold(0, |id, s| hash(&format!("{id}/{}", s.name))),
            through: steps.into_iter().map(|(_, s)| s).collect(),
        })
    }
}
