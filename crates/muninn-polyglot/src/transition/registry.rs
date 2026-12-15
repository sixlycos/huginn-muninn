//! Infer a local lookup only from named collections, a unique key, and
//! multiple distinct references that previously all resolved.
use super::*;
use serde_json::Value;

struct Row {
    fields: BTreeMap<String, String>,
    line: Option<usize>,
}
#[derive(Default)]
pub(super) struct Tables(BTreeMap<String, Option<Vec<Row>>>);
impl Tables {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    fn add(&mut self, name: &str, rows: Option<Vec<Row>>) {
        let key = name.to_owned();
        if self.0.contains_key(&key) {
            self.0.insert(key, None);
        } else if self.0.len() < 16 {
            self.0.insert(key, rows);
        }
    }
    fn get(&self, key: &str) -> Option<&[Row]> {
        self.0.get(key)?.as_deref()
    }
}
fn short(v: &str) -> bool {
    !v.is_empty() && v.len() <= 128 && !v.contains(['\\', '\n', '\r'])
}

fn literal<'a>(n: Node<'_>, src: &'a str) -> Option<&'a str> {
    let raw = &src[n.byte_range()];
    match n.kind() {
        "string" if raw.len() >= 2 => Some(&raw[1..raw.len() - 1]),
        "number" | "property_identifier" => Some(raw),
        _ => None,
    }
    .filter(|s| short(s))
}
fn row(obj: Node<'_>, src: &str) -> Option<Row> {
    if obj.kind() != "object" || obj.named_child_count() > 48 {
        return None;
    }
    let mut fields = BTreeMap::new();
    let mut c = obj.walk();
    for pair in obj.named_children(&mut c) {
        if pair.kind() == "comment" {
            continue;
        }
        if pair.kind() != "pair" {
            return None;
        }
        let key = literal(pair.child_by_field_name("key")?, src)?;
        if let Some(val) = literal(pair.child_by_field_name("value")?, src) {
            if fields.insert(key.to_owned(), val.to_owned()).is_some() {
                return None;
            }
        }
    }
    Some(Row {
        fields,
        line: Some(obj.start_position().row + 1),
    })
}
pub(super) fn collect(t: &mut Tables, n: Node<'_>, src: &str) {
    let Some(name) = n
        .child_by_field_name("name")
        .filter(|v| v.kind() == "identifier")
    else {
        return;
    };
    let Some(array) = n
        .child_by_field_name("value")
        .filter(|v| v.kind() == "array")
    else {
        return;
    };
    let name = &src[name.byte_range()];
    if !(1..=256).contains(&array.named_child_count()) || !short(name) {
        return;
    }
    let mut c = array.walk();
    let rows = array
        .named_children(&mut c)
        .filter(|n| n.kind() != "comment")
        .map(|n| row(n, src))
        .collect();
    t.add(name, rows);
}
fn json_tables(text: &str) -> Option<Tables> {
    let mut tables = Tables::default();
    let Value::Object(obj) = serde_json::from_str(text).ok()? else {
        return None;
    };
    for (k, v) in obj {
        let Some(list) = v.as_array().filter(|a| (1..=256).contains(&a.len())) else {
            continue;
        };
        let rows = list
            .iter()
            .map(|r| {
                let fields = r
                    .as_object()?
                    .iter()
                    .filter_map(|(k, v)| {
                        let val = match v {
                            Value::String(s) if short(s) => s.clone(),
                            Value::Number(n) => n.to_string(),
                            _ => return None,
                        };
                        Some((k.clone(), val))
                    })
                    .collect();
                Some(Row { fields, line: None })
            })
            .collect();
        tables.add(&k, rows);
    }
    Some(tables)
}
pub(super) fn json(old: &str, new: &str) -> Option<LostReference> {
    compare(&json_tables(old)?, &json_tables(new)?)
}

fn names_match(table: &str, field: &str, pk: &str) -> bool {
    let stem = field
        .trim_end_matches("Id")
        .trim_end_matches("_id")
        .trim_end_matches("Key")
        .trim_end_matches("_key");
    if stem.len() < 2 {
        return false;
    }
    if (field.ends_with("Id") || field.ends_with("_id")) && pk != "id" {
        return false;
    }
    if (field.ends_with("Key") || field.ends_with("_key")) && pk != "key" {
        return false;
    }
    let plural = stem
        .strip_suffix('y')
        .map_or_else(|| format!("{stem}s"), |s| format!("{s}ies"));
    let Some(pos) = table.len().checked_sub(plural.len()) else {
        return false;
    };
    table.get(pos..).is_some_and(|tail| {
        tail.eq_ignore_ascii_case(&plural)
            && (pos == 0
                || tail.starts_with(|c: char| c.is_ascii_uppercase())
                || table.as_bytes()[pos - 1] == b'_')
    })
}
fn keys<'a>(rows: &'a [Row], key: &str) -> Option<BTreeSet<&'a str>> {
    let ids = rows
        .iter()
        .map(|r| r.fields.get(key).map(String::as_str))
        .collect::<Option<BTreeSet<_>>>()?;
    (ids.len() == rows.len()).then_some(ids)
}
pub(super) fn compare(before: &Tables, after: &Tables) -> Option<LostReference> {
    for (child, prior) in &before.0 {
        let (Some(src), Some(now)) = (prior.as_deref(), after.get(child)) else {
            continue;
        };
        let Some(first) = src.first() else { continue };
        for fk in first.fields.keys() {
            let mut possible = Vec::new();
            for parent in before.0.keys().filter(|s| *s != child) {
                for pk in ["id", "key", "name"] {
                    if !names_match(parent, fk, pk) {
                        continue;
                    }
                    let Some(rows) = before.get(parent) else {
                        continue;
                    };
                    let Some(ids) = keys(rows, pk) else { continue };
                    let refs: BTreeSet<_> = src
                        .iter()
                        .filter_map(|r| r.fields.get(fk).map(String::as_str))
                        .collect();
                    if refs.len() >= 2
                        && refs.is_subset(&ids)
                        && src.iter().all(|r| r.fields.contains_key(fk))
                    {
                        possible.push((parent, pk));
                    }
                }
            }
            let [(table, key)] = possible.as_slice() else {
                continue;
            };
            let Some(ids) = after.get(table).and_then(|t| keys(t, key)) else {
                continue;
            };
            if !now.iter().all(|r| r.fields.contains_key(fk))
                || !now.iter().any(|r| ids.contains(r.fields[fk].as_str()))
            {
                continue;
            }
            let mut missing = now.iter().filter(|r| !ids.contains(r.fields[fk].as_str()));
            if let Some(row) = missing.next() {
                return Some(LostReference::Registry {
                    first_line: row.line,
                    count: 1 + missing.count(),
                });
            }
        }
    }
    None
}
