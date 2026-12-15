//! Conservative comparisons. All matches are local; return only counts,
//! line numbers and fixed descriptions, never the text being compared.
use super::*;
use serde_json::Value;

#[derive(Default)]
struct Page {
    ids: BTreeSet<String>,
    targets: BTreeSet<String>,
    labels: BTreeSet<String>,
    fields: BTreeSet<String>,
}
fn markup(src: &str, out: &mut facts::Facts, html: bool) -> Page {
    static OPAQUE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?is)<!--.*?-->|<script\b.*?</script\s*>|<style\b.*?</style\s*>|<pre\b.*?</pre\s*>|<code\b.*?</code\s*>|<textarea\b[^>]*>.*?</textarea\s*>|<template\b.*?</template\s*>").unwrap()
    });
    static TAG: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)<([a-z][a-z0-9-]*)\s(?:[^<>{}"']|\{[^{}]*\}|"[^"]*"|'[^']*')*>"#).unwrap()
    });
    static ATTR: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)\s([a-z][-a-z0-9]*)\s*=\s*(?:"([^"]*)"|'([^']*)')"#).unwrap()
    });
    let mut page = Page::default();
    let doc = OPAQUE.replace_all(src, |c: &regex::Captures| {
        // Preserve line locations without treating code samples as rendered text.
        let raw = &c[0];
        let open = if raw
            .get(..9)
            .is_some_and(|s| s.eq_ignore_ascii_case("<textarea"))
        {
            raw.split_once('>').map_or("", |(s, _)| &raw[..=s.len()])
        } else {
            ""
        };
        format!(
            "{}{}",
            open,
            "\n".repeat(raw[open.len()..].bytes().filter(|b| *b == b'\n').count())
        )
    });
    if html {
        out.text(&doc);
    }
    for tag in TAG.captures_iter(&doc) {
        let kind = tag[1].to_ascii_lowercase();
        let mut fields = BTreeMap::new();
        for attr in ATTR.captures_iter(&tag[0]) {
            let value = attr.get(2).or_else(|| attr.get(3)).unwrap().as_str();
            if value.is_empty() || value.len() > 180 || value.contains(['{', '}']) {
                continue;
            }
            match attr[1].to_ascii_lowercase().as_str() {
                key if key.starts_with("data-") => {
                    fields.insert(key[5..].to_owned(), value.to_owned());
                }
                "id" => {
                    page.ids.insert(value.into());
                }
                "href" if kind == "a" && value.starts_with('#') && value.len() > 1 => {
                    page.targets.insert(value[1..].into());
                }
                "href" if html && kind == "base" => out.has_base = true,
                "href" if html && kind == "a" => {
                    out.hrefs.insert(value.into());
                }
                "for" | "htmlfor" if kind == "label" => {
                    page.labels.insert(value.into());
                }
                "aria-labelledby" | "aria-describedby" | "aria-controls" => page
                    .labels
                    .extend(value.split_ascii_whitespace().map(String::from)),
                "name" if matches!(kind.as_str(), "input" | "select" | "textarea") => {
                    page.fields.insert(value.into());
                }
                _ => (),
            }
        }
        if !fields.is_empty() {
            out.item(|name| fields.get(name).cloned());
        }
    }
    for id in page.targets.union(&page.labels) {
        out.reference(id, page.ids.contains(id));
    }
    page
}

fn collapse(before: usize, after: usize) -> bool {
    before >= 3 && after * 3 <= before
}
fn key_loss(a: &Value, b: &Value) -> Option<(usize, usize)> {
    let (a, b) = (a.as_object()?, b.as_object()?);
    if collapse(a.len(), b.len()) && b.keys().all(|k| a.contains_key(k)) {
        return Some((a.len(), b.len()));
    }
    a.iter().find_map(|(k, v)| key_loss(v, b.get(k)?))
}
#[cfg(test)]
fn structure(file: &str, old: &str, new: &str) -> Option<String> {
    structure_with_facts(
        file,
        old,
        new,
        &mut facts::Facts::default(),
        &mut facts::Facts::default(),
    )
}
pub(super) fn structure_with_facts(
    file: &str,
    old: &str,
    new: &str,
    left: &mut facts::Facts,
    right: &mut facts::Facts,
) -> Option<String> {
    if file.ends_with(".json") {
        let (a, b) = key_loss(
            &serde_json::from_str(old).ok()?,
            &serde_json::from_str(new).ok()?,
        )?;
        return Some(format!(
            "{a} keys reduced to {b} in one object · check removed entries"
        ));
    }
    if !matches!(
        file.rsplit('.').next(),
        Some("html" | "htm" | "jsx" | "tsx")
    ) || (!old.contains('<') && !new.contains('<'))
    {
        return None;
    }
    // Dynamic props and nested JSX expressions can obscure an entire tag.
    // Compare only the statically readable subset when tag boundaries are clear.
    if matches!(file.rsplit('.').next(), Some("jsx" | "tsx"))
        && [old, new]
            .iter()
            .any(|s| s.contains("={{") || s.contains("{...") || s.contains("=>"))
    {
        return None;
    }
    let html = file.ends_with(".html") || file.ends_with(".htm");
    let (a, b) = (markup(old, left, html), markup(new, right, html));
    for (before, after, kind) in [
        (&a.targets, &b.targets, "fragment link"),
        (&a.labels, &b.labels, "control reference"),
    ] {
        if before
            .intersection(after)
            .any(|id| a.ids.contains(id) && !b.ids.contains(id))
        {
            return Some(format!("{kind} now lacks its previous target"));
        }
    }
    let lost = a
        .targets
        .difference(&b.targets)
        .filter(|id| a.ids.contains(*id) && b.ids.contains(*id))
        .count();
    if lost >= 3 && lost * 2 >= a.targets.len() {
        return Some(format!(
            "{lost} local links disappeared but their targets remain"
        ));
    }
    if collapse(a.fields.len(), b.fields.len()) && b.fields.is_subset(&a.fields) {
        return Some(format!(
            "named form fields reduced from {} to {}",
            a.fields.len(),
            b.fields.len()
        ));
    }
    None
}

fn quoted(line: &str) -> impl Iterator<Item = (usize, &str)> {
    static QUOTE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#""([^"\\\n]+)"|'([^'\\\n]+)'"#).unwrap());
    QUOTE.captures_iter(line).filter_map(|c| {
        let value = c.get(1).or_else(|| c.get(2))?.as_str();
        ((4..=160).contains(&value.chars().count())
            && value.trim() == value
            && !value.contains("://")
            && !value.starts_with('.')
            && value.chars().any(char::is_alphabetic))
        .then_some((c.get(0)?.start(), value))
    })
}
pub(super) fn removed<'a>(old: &'a str, new: &str) -> BTreeSet<&'a str> {
    let remains: BTreeSet<_> = quoted(new).map(|(_, s)| s).collect();
    quoted(old)
        .map(|(_, s)| s)
        .filter(|s| !remains.contains(*s))
        .take(32)
        .collect()
}
pub(super) fn expectation(test: &str, lost: &BTreeSet<&str>) -> Option<usize> {
    if lost.is_empty() {
        return None;
    }
    static POSITIVE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?:\b(?:assert_eq!|assert(?:\.(?:equal|strictEqual|deepEqual|deepStrictEqual)|Equal))\s*\([^,\n]+,\s*|\bassert\s+[^#\n]+?==\s*|\.(?:toEqual|toBe|toContain|toHaveText)\(\s*)$"#).unwrap()
    });
    test.lines().enumerate().find_map(|(idx, line)| {
        let line = line.trim();
        if line.starts_with(['#', '/', '*'])
            || line.contains(".not.")
            || line.contains("assert not ")
            || line.contains("//")
            || line.contains("/*")
            || line.len() > 2048
        {
            return None;
        }
        quoted(line)
            .any(|(offset, s)| lost.contains(s) && POSITIVE.is_match(&line[..offset]))
            .then_some(idx + 1)
    })
}

// Compare a full predicate line with only the operator or threshold abstracted.
// Ambiguous sites, reordered code, comments, strings and formatting are quiet.
fn comparisons(src: &str) -> BTreeMap<String, Option<(usize, &str, &str)>> {
    static CMP: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\b[A-Za-z_]\w*(?:\.[A-Za-z_]\w*)*\s*(<=|>=|<|>|\|\||\?\?)\s*(-?[0-9]+(?:\.[0-9]+)?|[A-Za-z_]\w*(?:\.[A-Za-z_]\w*)*)\b").unwrap()
    });
    let mut map = BTreeMap::new();
    for (n, line) in src.lines().enumerate() {
        let line = line.trim();
        if line.len() > 512
            || line.contains(['"', '\'', '\x60'])
            || line.starts_with(['#', '/', '*', '<'])
            || line.contains("//")
            || line.contains("/*")
            || line.contains('#')
            || !(line.contains(['<', '>']) || line.contains("??") || line.contains("||"))
        {
            continue;
        }
        let mut found = CMP.captures_iter(line);
        let Some(c) = found.next() else { continue };
        if found.next().is_some() {
            continue;
        }
        let (op, rhs) = (c.get(1).unwrap(), c.get(2).unwrap());
        let key = format!("{}?{}", line[..op.start()].trim_end(), &line[rhs.end()..]);
        map.entry(key).and_modify(|v| *v = None).or_insert(Some((
            n + 1,
            op.as_str(),
            rhs.as_str(),
        )));
    }
    map
}
pub(super) fn edge(file: &str, old: &str, new: &str) -> Option<(usize, &'static str)> {
    if matches!(file.rsplit('.').next(), Some("html" | "htm" | "json"))
        || !(old.contains(['<', '>']) || old.contains("??") || old.contains("||"))
    {
        return None;
    }
    let before = comparisons(old);
    for (key, site) in comparisons(new) {
        let (Some(Some((_, op, rhs))), Some((line, next, arg))) = (before.get(&key), site) else {
            continue;
        };
        if *rhs == arg
            && matches!((*op, next), ("??", "||") | ("||", "??"))
            && matches!(
                file.rsplit('.').next(),
                Some("js" | "mjs" | "jsx" | "tsx" | "ts")
            )
        {
            return Some((line, "fallback changed · check zero, false and empty input"));
        }
        if *rhs == arg && *op != next && op.as_bytes()[0] == next.as_bytes()[0] {
            return Some((line, "equality changed"));
        }
        if !matches!(*op, "??" | "||")
            && *op == next
            && *rhs != arg
            && rhs
                .parse::<i64>()
                .ok()
                .zip(arg.parse::<i64>().ok())
                .is_some_and(|(a, b)| a != b)
        {
            return Some((line, "threshold changed · check both sides"));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shape_preserves_renames_and_ignores_opaque_markup() {
        let initial = "<label for='in'>X</label><input id='in'>";
        assert!(structure(
            "field.html",
            initial,
            "<label for='in'>X</label><input id='out'>"
        )
        .is_some());
        assert!(structure("field.html", initial, &initial.replace("'in'", "'out'")).is_none());
        assert!(structure(
            "Field.tsx",
            initial,
            "<label htmlFor='in'>X</label><input onChange={() => save()} id='in'/>"
        )
        .is_none());
        let fake = format!("<!--{initial}--><script>{initial}</script>");
        assert!(structure("example.html", &fake, "<label for='in'>X</label>").is_none());
        let form = "<input name='city'><select name='region'><textarea name='memo'>";
        assert!(structure("Address.tsx", form, "<input name='city'>").is_some());
        assert!(structure(
            "Address.tsx",
            form,
            "<input name='city'><input name='region'>"
        )
        .is_none());
        assert!(structure("routing.json", r#"{"x":0,"y":1,"z":2}"#, r#"{"new":3}"#).is_none());
    }
    #[test]
    fn edge_needs_an_unambiguous_comparison() {
        for (a, b) in [
            ("if limit<9:", "if limit<10:"),
            ("return value || base", "return value ?? base"),
            ("if(a > b)", "if(a >= b)"),
        ] {
            assert!(edge("lib.js", a, b).is_some());
            assert!(edge("lib.js", &format!("{a}\n{a}"), b).is_none());
            assert!(edge("lib.js", &format!("// {a}"), &format!("// {b}")).is_none());
        }
        assert!(edge("lib.rs", "return x || y", "return x ?? y").is_none());
        assert!(edge("lib.ts", "if (length < 2)", "if (length < 2 )").is_none());
        assert!(edge("lib.py", "if a >= 2:", "if b > 2:").is_none());
    }
    #[test]
    fn positive_assertion_only() {
        let lost = removed("const t = '今天天气很好';", "const t = 'Welcome';");
        assert_eq!(
            expectation("expect(answer).toBe('今天天气很好');", &lost),
            Some(1)
        );
        for line in [
            "expect(answer).not.toBe('今天天气很好');",
            "assert not answer == '今天天气很好'",
            "// assert.equal(a, '今天天气很好')",
            "'今天天气很好'",
        ] {
            assert_eq!(expectation(line, &lost), None);
        }
    }
}
