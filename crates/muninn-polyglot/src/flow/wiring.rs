//! A wiring hint needs an actual production expression, never just two
//! similar names. Resolve only known module-level bindings in the snapshot.
use super::*;
use std::collections::BTreeMap;
use std::path::PathBuf;

type Binding = (PathBuf, String);
#[derive(Default)]
pub struct Wiring {
    pub(super) keys: BTreeMap<String, usize>,
    pub fields: Vec<FieldSite>,
    exports: BTreeMap<Binding, usize>,
    direct: Vec<(Binding, Binding, usize)>,
}

fn named_call<'a, 's>(n: Node<'a>, s: &'s str) -> Option<(&'s str, Node<'a>)> {
    if n.kind() != "call_expression" || n.child_by_field_name("optional_chain").is_some() {
        return None;
    }
    let f = n.child_by_field_name("function")?;
    let a = n.child_by_field_name("arguments")?;
    (f.kind() == "identifier" && a.kind() == "arguments").then(|| (&s[f.byte_range()], a))
}

fn pair<'s>(body: Node<'_>, s: &'s str) -> Option<(&'s str, &'s str)> {
    let mut expr = body;
    let mut stored = None;
    if body.kind() == "statement_block" {
        let mut c = body.walk();
        let mut stmts = body
            .named_children(&mut c)
            .filter(|n| n.kind() != "comment");
        let mut ret = stmts.next()?;
        if ret.kind() == "lexical_declaration"
            && ret.child(0)?.kind() == "const"
            && ret.named_child_count() == 1
        {
            let decl = ret.named_child(0)?;
            let id = decl.child_by_field_name("name")?;
            if id.kind() != "identifier" {
                return None;
            }
            stored = Some((&s[id.byte_range()], decl.child_by_field_name("value")?));
            ret = stmts.next()?;
        }
        if ret.kind() != "return_statement" || stmts.next().is_some() {
            return None;
        }
        expr = ret.named_child(0)?;
    }
    let (to, args) = named_call(expr, s)?;
    if args.named_child_count() != 1 {
        return None;
    }
    let v = args.named_child(0)?;
    let inner = match stored {
        Some((name, call)) if name == &s[v.byte_range()] && name != to => call,
        Some(_) => return None,
        None => v,
    };
    let (from, _) = named_call(inner, s)?;
    (from != to).then_some((from, to))
}

fn import(
    stmt: Node<'_>,
    file: &Path,
    src: &str,
    imports: &mut BTreeMap<String, Binding>,
) -> Option<()> {
    let source = stmt.child_by_field_name("source")?;
    if source.kind() != "string" {
        return None;
    }
    let spec = src[source.byte_range()].get(1..source.byte_range().len() - 1)?;
    if !spec.starts_with("./") && !spec.starts_with("../") {
        return None;
    }
    let mut path = file.parent()?.to_owned();
    for step in spec.split('/') {
        match step {
            "." => {}
            ".." => {
                if !path.pop() {
                    return None;
                }
            }
            s => path.push(s),
        }
    }
    let clause = stmt.named_child(0)?;
    let mut c = clause.walk();
    let names = clause
        .named_children(&mut c)
        .find(|v| v.kind() == "named_imports")?;
    let mut c = names.walk();
    for item in names.named_children(&mut c) {
        if item.kind() != "import_specifier" || item.child(0)?.kind() == "type" {
            continue;
        }
        let name = item.child_by_field_name("name")?;
        let alias = item.child_by_field_name("alias").unwrap_or(name);
        imports.insert(
            src[alias.byte_range()].into(),
            (path.clone(), src[name.byte_range()].into()),
        );
    }
    Some(())
}

impl Wiring {
    pub(super) fn add(
        &mut self,
        path: &Path,
        src: &str,
        root: Node<'_>,
        positions: &[usize],
        offset: usize,
    ) {
        let mut imports = BTreeMap::new();
        let mut c = root.walk();
        for stmt in root
            .named_children(&mut c)
            .take(512)
            .filter(|n| n.kind() == "import_statement")
        {
            import(stmt, path, src, &mut imports);
        }
        let mut c = root.walk();
        for stmt in root
            .named_children(&mut c)
            .take(512)
            .filter(|n| n.kind() == "export_statement")
        {
            let Some(f) = function(stmt, src) else {
                continue;
            };
            let Ok(i) = positions.binary_search(&f.start_byte()) else {
                continue;
            };
            let name = if f.kind() == "function_declaration" {
                f.child_by_field_name("name")
            } else {
                f.parent().and_then(|p| p.child_by_field_name("name"))
            };
            let Some(name) = name.filter(|x| x.kind() == "identifier") else {
                continue;
            };
            let owner = &src[name.byte_range()];
            self.exports.insert((path.into(), owner.into()), offset + i);
            let Some((a, b)) = f
                .child_by_field_name("body")
                .and_then(|body| pair(body, src))
            else {
                continue;
            };
            let Some(params) = parameters(f, src) else {
                continue;
            };
            if a == owner
                || b == owner
                || params.split(',').any(|v| v == a || v == b)
                || self.direct.len() >= 64
            {
                continue;
            }
            let resolve = |key: &str| {
                imports
                    .get(key)
                    .cloned()
                    .unwrap_or_else(|| (path.into(), key.into()))
            };
            self.direct.push((resolve(a), resolve(b), offset + i));
        }
    }
    pub fn connections(&self) -> Vec<[usize; 3]> {
        let lookup = |key: &Binding| {
            if let Some(v) = self.exports.get(key) {
                return Some(*v);
            }
            if key.0.extension().is_some() {
                return None;
            }
            let mut matches = ["js", "ts", "mjs", "tsx", "jsx"]
                .into_iter()
                .filter_map(|ext| {
                    self.exports
                        .get(&(key.0.with_extension(ext), key.1.clone()))
                });
            let v = matches.next()?;
            matches.next().is_none().then_some(*v)
        };
        self.direct
            .iter()
            .filter_map(|(a, b, site)| Some([lookup(a)?, lookup(b)?, *site]))
            .filter(|[a, b, _]| a != b)
            .collect()
    }
}
