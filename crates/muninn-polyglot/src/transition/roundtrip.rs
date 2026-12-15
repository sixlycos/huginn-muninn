//! Local format contracts inferred from an earlier working inverse.
//! Only static declarations participate. Names, literals and probe values
//! are transient and never become part of a finding.
use super::*;
use serde_json::Value;
use std::collections::BTreeMap;

mod syntax;

const MAX_PAIRS: usize = 16;
const MAX_FIELDS: usize = 64;
type Fields<'a> = BTreeMap<&'a str, &'a str>;

#[derive(Debug, PartialEq, Eq)]
pub struct Mismatch {
    pub lines: Option<(usize, usize)>,
    pub reason: &'static str,
}

#[derive(PartialEq)]
enum Side<'s> {
    Table(Fields<'s>),
    Serialize(Fields<'s>),
    Deserialize(Fields<'s>),
    Pack(Option<&'s str>, Vec<&'s str>),
    Unpack(Option<&'s str>, Vec<&'s str>),
    Join(&'s str),
    Split(&'s str),
    Wrap(&'s str, &'s str),
    Unwrap(&'s str, usize),
}

struct Item<'s> {
    line: usize,
    side: Side<'s>,
}
#[derive(Default)]
pub(super) struct Inventory<'s>(BTreeMap<&'s str, Item<'s>>);
impl<'s> Inventory<'s> {
    pub fn empty(&self) -> bool {
        self.0.len() < 2
    }
    pub fn remove_json(&mut self) {
        self.0.retain(|_, item| {
            !matches!(
                item.side,
                Side::Serialize(_)
                    | Side::Deserialize(_)
                    | Side::Pack(None, _)
                    | Side::Unpack(None, _)
            )
        });
    }
    fn add(&mut self, key: &'s str, line: usize, side: Side<'s>) -> Option<()> {
        if self.0.len() >= MAX_PAIRS || self.0.insert(key, Item { line, side }).is_some() {
            return None;
        }
        Some(())
    }
}
pub(super) use syntax::collect;

// Check the round trip, not equality of wire formats. Two coordinated
// changes may replace the entire wire representation and still be valid.
fn restored(key: &str, forward: &Fields<'_>, back: &Fields<'_>) -> bool {
    forward.get(key).and_then(|v| back.get(v)).copied() == Some(key)
}

fn linked(a: &Fields<'_>, b: &Fields<'_>, allow_identity: bool) -> bool {
    let mut count = 0;
    let mut distinct = allow_identity;
    for (k, v) in a {
        if b.get(v) == Some(k) {
            count += 1;
            distinct |= k != v;
            if count >= 2 && distinct {
                return true;
            }
        }
    }
    false
}

// A plain lookup has no designated write direction. If the old spelling
// still works alongside a new canonical spelling, it has become an alias.
fn lost_mapping(
    keys: &Fields<'_>,
    back: &Fields<'_>,
    old: &Fields<'_>,
    prior_back: &Fields<'_>,
) -> bool {
    keys.iter().any(|(k, v)| {
        if !restored(k, old, prior_back) || back.get(v) == Some(k) {
            return false;
        }
        let alias = old.get(k) == Some(v)
            && back.get(v).is_some_and(|other| {
                keys.get(other) == Some(v) && old.get(other).is_none_or(|x| x == v)
            });
        !alias
    })
}

fn probes(prefix: &str, suffix: &str, guard: &str, skip: usize) -> bool {
    ["A7", "é例"].into_iter().all(|sample| {
        let wire = format!("{prefix}{sample}{suffix}");
        wire.starts_with(guard) && wire.encode_utf16().skip(skip).eq(sample.encode_utf16())
    })
}

fn was_inverse(a: &Side<'_>, b: &Side<'_>) -> bool {
    match (a, b) {
        (Side::Table(a), Side::Table(b)) => linked(a, b, false),
        (Side::Serialize(a), Side::Deserialize(b)) => linked(a, b, true),
        (Side::Pack(sep, a), Side::Unpack(delim, b)) => {
            sep == delim
                && *sep != Some("")
                && a == b
                && a.len() >= 2
                && a.iter().collect::<BTreeSet<_>>().len() == a.len()
        }
        (Side::Join(a), Side::Split(b)) => !a.is_empty() && a == b,
        (Side::Wrap(prefix, suffix), Side::Unwrap(guard, n)) => {
            !guard.is_empty() && guard == prefix && probes(prefix, suffix, guard, *n)
        }
        _ => false,
    }
}

fn failure(
    a: &Side<'_>,
    b: &Side<'_>,
    prior: &Side<'_>,
    prior_b: &Side<'_>,
) -> Option<&'static str> {
    match (a, b, prior, prior_b) {
        (Side::Pack(sep, a), Side::Unpack(delim, b), Side::Pack(..), _) => {
            if sep != delim || *sep == Some("") {
                Some("record formats no longer match")
            } else {
                (a != b).then_some("decoded field count or order changed")
            }
        }
        (
            Side::Serialize(keys),
            Side::Deserialize(output),
            Side::Serialize(old),
            Side::Deserialize(read),
        ) => {
            // Encoding maps wire keys to source fields. Decoding maps
            // destination fields back to the wire keys they actually read.
            if output.iter().any(|(field, wire)| {
                keys.get(wire) != Some(field)
                    && (!read.contains_key(field) || restored(field, read, old))
            }) {
                return Some("decoded field missing or mismatched");
            }
            // Only infer a duty to restore newly added fields when the
            // previous format had no write-only metadata or exceptions.
            let complete = old.len() == read.len() && read.keys().all(|k| restored(k, read, old));
            keys.values()
                .any(|v| !output.contains_key(v) && (complete || restored(v, read, old)))
                .then_some("encoded field not read back")
        }
        (Side::Table(keys), Side::Table(back), Side::Table(old), Side::Table(prior_back)) => {
            (lost_mapping(keys, back, old, prior_back) || lost_mapping(back, keys, prior_back, old))
                .then_some("previous mapping no longer reversible")
        }
        (Side::Join(sep), Side::Split(delimiter), Side::Join(_), _) => {
            // Compare separators directly. A probe containing the new
            // separator could give a spurious failure on a coordinated edit.
            (sep != delimiter || sep.is_empty())
                .then_some("delimiter no longer restores both parts")
        }
        (Side::Wrap(prefix, suffix), Side::Unwrap(guard, n), Side::Wrap(..), _) => {
            (!probes(prefix, suffix, guard, *n)).then_some("formatted value no longer parses back")
        }
        _ => None,
    }
}

pub(super) fn compare(old: &Inventory<'_>, new: &Inventory<'_>) -> Option<Mismatch> {
    if old.empty() || new.empty() {
        return None;
    }
    let mut pairs = Vec::new();
    let mut counts = BTreeMap::new();
    for (&left, a) in &old.0 {
        for (&right, b) in &old.0 {
            if left == right || (matches!(a.side, Side::Table(_)) && left > right) {
                continue;
            }
            if was_inverse(&a.side, &b.side) {
                pairs.push((left, right));
                *counts.entry(left).or_insert(0) += 1;
                *counts.entry(right).or_insert(0) += 1;
            }
        }
    }
    for (left, right) in pairs {
        if counts[left] != 1 || counts[right] != 1 {
            continue;
        }
        let (Some(a), Some(b)) = (new.0.get(left), new.0.get(right)) else {
            continue;
        };
        let old_a = &old.0[left].side;
        let old_b = &old.0[right].side;
        if &a.side == old_a && &b.side == old_b {
            continue;
        }
        if let Some(reason) = failure(&a.side, &b.side, old_a, old_b) {
            return Some(Mismatch {
                lines: (a.line > 0).then_some((a.line, b.line)),
                reason,
            });
        }
    }
    None
}
fn short(v: &str) -> bool {
    !v.is_empty() && v.len() <= 128 && !matches!(v, "__proto__" | "prototype" | "constructor")
}

pub(super) fn json(old: &Value, new: &Value) -> Option<Mismatch> {
    fn tables(v: &Value) -> Option<Inventory<'_>> {
        let mut tables = Inventory::default();
        for (name, map) in v.as_object()? {
            let Some(entries) = map.as_object().filter(|x| x.len() <= MAX_FIELDS) else {
                continue;
            };
            let rows: Option<Fields> = entries
                .iter()
                .map(|(key, val)| {
                    let text = val.as_str()?;
                    (short(key) && short(text)).then_some((key.as_str(), text))
                })
                .collect();
            if let Some(rows) = rows {
                tables.add(name, 0, Side::Table(rows))?;
            }
        }
        Some(tables)
    }
    compare(&tables(old)?, &tables(new)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(before: &str, after: &str) -> bool {
        analyze("pair.ts", before, after).is_some_and(|a| a.mismatch.is_some())
    }

    #[test]
    fn tables_allow_new_aliases_but_reject_broken_existing_codes() {
        let a = r#"const t = {d: 'day', h:'hour'} as const;
                   const x = {day:'d', hour:'h'} as const;"#;
        let broken = a.replace("h:'hour'", "h:'hours'");
        assert!(check(a, &broken));
        assert!(!check(
            a,
            &broken.replace("hour:'h'", "hour:'h', hours:'h'")
        ));
        assert!(!check(a, &broken.replace("hour:'h'", "hours:'h'")));
        assert!(!check(&broken, &broken.replace("hour:'h'", "hour:'z'")));
        let ambiguous = format!("{a} const y = {{day:'d',hour:'h'}};");
        assert!(!check(
            &ambiguous,
            &ambiguous.replace("h:'hour'", "h:'hours'")
        ));
        let complex = a.replace("h:'hour'", "h:lookUp()");
        assert!(!check(a, &complex));
        assert!(!check(a, &a.replace("h:'hour'", "...extra")));
        let identity = "const f={a:'a',b:'b'}; const g={a:'a',b:'b'};";
        assert!(!check(identity, &identity.replacen("'a'", "'c'", 1)));
    }

    #[test]
    fn exceptions_are_local_to_the_affected_entry() {
        let maps = "const a={cat:'C',dog:'D',eel:'E'};const b={C:'cat',D:'dog',E:'other'};";
        assert!(check(maps, &maps.replace("dog:'D'", "dog:'F'")));
        assert!(!check(maps, &maps.replace("E:'other'", "E:'eel'")));
        assert!(!check(maps, &maps.replace("E:'other'", "E:'unknown'")));
        let migration = maps
            .replace("dog:'D'", "dog:'F'")
            .replace("D:'dog'", "D:'dog',F:'dog'");
        assert!(!check(maps, &migration));
        assert!(check(&migration, &migration.replace("C:'cat'", "C:'dog'")));
        let a = "const write = p => JSON.stringify({a:p.x,b:p.y,c:p.meta});
                 const read = s => {const r=JSON.parse(s);return {x:r.a,y:r.b};};";
        assert!(check(a, &a.replace("y:r.b", "y:r.a")));
        assert!(check(a, &a.replace("x:r.a,", "")));
        assert!(!check(a, &a.replace("c:p.meta", "c:p.other")));
        assert!(!check(a, &a.replace("x:r.a,y:r.b", "y:r.b,x:r.a")));
    }

    #[test]
    fn finite_cases_are_tables_only_when_unconditional() {
        let a = "function f(s:string){switch(s){case 'a':return '甲';case 'b':return '乙';default:return null;}}
                 function g(v:string){switch(v){case '甲':return 'a';case '乙':return 'b';}}";
        let b = a.replacen("'甲'", "'丙'", 1);
        assert!(check(a, &b));
        assert!(!check(a, &a.replace("'甲'", "'丙'")));
        assert!(!check(a, &a.replace("return '甲';", "")));
        assert!(!check(a, &b.replace("return 'a'", "return convert(v)")));
    }

    #[test]
    fn fields_can_move_together_and_missing_values_are_detected() {
        let a = "const send = p => JSON.stringify({a:p.x,b:p.y});
                 const read = s => { const r = JSON.parse(s); return {x:r.a,y:r.b}; };";
        assert!(check(a, &a.replace(",y:r.b", "")));
        assert!(check(a, &a.replace(",b:p.y", "")));
        assert!(check(a, &a.replace("b:p.y", "b:p.y,c:p.z")));
        assert!(!check(
            a,
            &a.replace("b:p.y", "c:p.y").replace("r.b", "r.c")
        ));
        assert!(!check(a, &a.replace(",b:p.y", "").replace(",y:r.b", "")));
        assert!(!check(a, &a.replace("b:p.y", "b:calc(p)")));
        assert!(!check(a, &a.replace("b:p.y", "b:p.x,b:p.z")));
        assert!(!check(a, &a.replace("x:r.a", "x:r.[")));
        let shadow = format!("const JSON = custom; {}", a.replace(",b:p.y", ""));
        assert!(!check(a, &shadow));
    }

    #[test]
    fn positional_fields_follow_bindings_instead_of_object_order() {
        for (write, read) in [
            ("JSON.stringify([r.w,r.h])", "JSON.parse(raw)"),
            ("[r.w,r.h].join('~')", "raw.split('~')"),
        ] {
            let a = format!(
                "const emit = r => {write};
                  const load = raw => {{const [u,v]={read}; return {{h:v,w:u}};}};"
            );
            let b = a.replace("r.w,r.h", "r.h,r.w");
            assert!(check(&a, &b));
            assert!(check(&a, &a.replace("[u,v]", "[v,u]")));
            assert!(!check(&a, &b.replace("[u,v]", "[v,u]")));
            assert!(!check(&a, &a.replace("h:v,w:u", "w:u,h:v")));
            assert!(!check(&a, &a.replace("[u,v]", "[u,,v]")));
            assert!(!check(&a, &a.replace("[u,v]", "[u,...v]")));
        }
        let a = "const pack = r => [r.x,r.y].join('/'); const open = s => {const [x,y]=s.split('/'); return {x,y}};";
        assert!(check(a, &a.replacen("'/'", "'-'", 1)));
    }

    #[test]
    fn separators_must_have_a_unique_partner() {
        let a = "const make = x => x.join('|'); const take = s => s.split('|');";
        assert!(check(a, &a.replacen("'|'", "';'", 1)));
        assert!(!check(a, &a.replace("'|'", "'A'")));
        assert!(!check(a, &a.replace("'|'", "delim")));
        let multi =
            format!("{a} const second = x => x.join('/'); const third = x => x.split('/');");
        assert!(check(&multi, &multi.replacen("'/'", "'?'", 1)));
        let duplicate = format!("{a} const other = s => s.split('|');");
        assert!(!check(&duplicate, &duplicate.replacen("'|'", "';'", 1)));
    }

    #[test]
    fn prefixes_use_javascript_utf16_lengths_and_both_guard_forms() {
        let a = "const make = x => `🌿${x}`;
                 const take = s => s.startsWith('🌿') ? s.slice(2) : null;";
        assert!(check(a, &a.replace("slice(2)", "slice(1)")));
        assert!(check(a, &a.replacen("🌿", "AB", 1)));
        assert!(!check(a, &a.replace("🌿", "AB")));
        assert!(!check(a, &a.replace("slice(2)", "slice(size)")));
        let b = "function make(x){return 'ab'+x;}
                 function take(s){if(!s.startsWith('ab'))return null;return s.substring(2);}";
        assert!(check(b, &b.replace("substring(2)", "substring(1)")));
        assert!(!check(
            b,
            &b.replace("ab", "abc")
                .replace("substring(2)", "substring(3)")
        ));
    }
}
