//! Observe values already evaluated by a Node assertion. No callback,
//! comparison, getter or project function is evaluated a second time.
use super::*;
use std::ops::Range;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Check {
    // The expression accepts a result of this shape even when it is empty.
    Array,
    Text,
    // An empty array is truthy, an empty string is not.
    Truthy,
    // A direct comparison is evidence of scrutiny, not proof of coverage.
    Compared,
    NonemptyArray,
    NonemptyText,
    NonemptyLength,
}
impl Check {
    fn weak(self) -> bool {
        matches!(self, Self::Array | Self::Text | Self::Truthy)
    }
    fn tag(self) -> &'static str {
        match self {
            Self::Array | Self::Truthy => "array",
            Self::Text => "text",
            _ => "compared",
        }
    }
}
struct Site {
    value: Range<usize>,
    assertion: Range<usize>,
    line: usize,
    check: Check,
}

fn called<'a, 's>(n: Node<'a>, s: &'s str) -> Option<(&'s str, Node<'a>)> {
    if n.kind() != "call_expression" {
        return None;
    }
    let f = n.child_by_field_name("function")?;
    let args = n.child_by_field_name("arguments")?;
    (args.kind() == "arguments").then(|| (&s[f.byte_range()], args))
}
fn length<'a>(n: Node<'a>, s: &str) -> Option<Node<'a>> {
    if n.kind() == "member_expression"
        && &s[n.child_by_field_name("property")?.byte_range()] == "length"
    {
        return n.child_by_field_name("object");
    }
    None
}
fn classify<'a>(n: Node<'a>, s: &str) -> Option<(Node<'a>, Check)> {
    let (name, args) = called(n, s)?;
    let first = args.named_child(0)?;
    match name {
        "assert.deepEqual" | "assert.deepStrictEqual" | "assert.equal" | "assert.strictEqual" => {
            let other = args.named_child(1)?;
            if first.kind() == "unary_expression"
                && first.child(0)?.kind() == "typeof"
                && matches!(&s[other.byte_range()], "'string'" | "\"string\"")
            {
                return Some((first.child_by_field_name("argument")?, Check::Text));
            }
            if let Some(value) = length(first, s) {
                let positive = s[other.byte_range()].parse::<usize>().is_ok_and(|v| v > 0);
                return Some((
                    value,
                    if positive {
                        Check::NonemptyLength
                    } else {
                        Check::Compared
                    },
                ));
            }
            let check = match other.kind() {
                "array"
                    if other.named_child_count() > 0
                        && (0..other.named_child_count()).any(|i| {
                            other
                                .named_child(i)
                                .is_some_and(|x| !matches!(x.kind(), "spread_element" | "comment"))
                        }) =>
                {
                    Check::NonemptyArray
                }
                "string"
                    if other.byte_range().len() > 2 && !s[other.byte_range()].contains('\\') =>
                {
                    Check::NonemptyText
                }
                _ => Check::Compared,
            };
            Some((first, check))
        }
        "assert" | "assert.ok" => {
            if let Some(("Array.isArray", a)) = called(first, s) {
                return Some((a.named_child(0)?, Check::Array));
            }
            if first.kind() == "call_expression" {
                let f = first.child_by_field_name("function")?;
                if f.kind() == "member_expression"
                    && &s[f.child_by_field_name("property")?.byte_range()] == "every"
                {
                    return Some((f.child_by_field_name("object")?, Check::Array));
                }
            }
            if let Some(v) = length(first, s) {
                return Some((v, Check::NonemptyLength));
            }
            if first.kind() == "binary_expression" {
                let left = first.child_by_field_name("left")?;
                let op = &s[first.child_by_field_name("operator")?.byte_range()];
                let right = &s[first.child_by_field_name("right")?.byte_range()];
                if matches!(
                    (op, right),
                    (">", "0") | (">=", "1") | ("!==", "0") | ("!=", "0")
                ) {
                    return Some((length(left, s)?, Check::NonemptyLength));
                }
                if matches!(op, "===" | "==") {
                    return Some((length(left, s).unwrap_or(left), Check::Compared));
                }
                return None;
            }
            Some((first, Check::Truthy))
        }
        _ => None,
    }
}

fn scan(path: &Path, src: &str) -> Option<Vec<Site>> {
    if src.len() > 300 * 1024 || src.contains("__muninn") || !src.contains("assert") {
        return None;
    }
    let lang = BuiltinLang::from_path(path)?;
    if !matches!(
        lang,
        BuiltinLang::JavaScript | BuiltinLang::TypeScript | BuiltinLang::Tsx
    ) {
        return None;
    }
    let mut parser = Parser::new();
    parser.set_language(&lang.ts_language()).ok()?;
    let tree = parser.parse(src, None)?;
    let root = tree.root_node();
    if root.has_error() {
        return None;
    }
    let mut c = root.walk();
    let bound = root.named_children(&mut c).any(|stmt| {
        if !matches!(
            stmt.kind(),
            "import_statement" | "lexical_declaration" | "variable_declaration"
        ) {
            return false;
        }
        let decl = src[stmt.byte_range()]
            .split_whitespace()
            .collect::<String>()
            .replace('"', "'");
        [
            "node:assert",
            "node:assert/strict",
            "assert",
            "assert/strict",
        ]
        .iter()
        .any(|m| {
            decl.trim_end_matches(';') == format!("importassertfrom'{m}'")
                || decl.trim_end_matches(';') == format!("import*asassertfrom'{m}'")
                || decl.trim_end_matches(';') == format!("constassert=require('{m}')")
        })
    });
    if !bound {
        return None;
    }
    let mut sites = vec![];
    let mut c = root.walk();
    let mut count = 0;
    loop {
        count += 1;
        if count > 60_000 || sites.len() > 512 {
            return None;
        }
        let n = c.node();
        if let Some((value, check)) = classify(n, src) {
            if matches!(
                value.kind(),
                "identifier" | "call_expression" | "member_expression"
            ) {
                sites.push(Site {
                    value: value.byte_range(),
                    assertion: n.byte_range(),
                    line: n.start_position().row + 1,
                    check,
                });
            }
        } else if c.goto_first_child() {
            continue;
        }
        while !c.goto_next_sibling() {
            if !c.goto_parent() {
                return Some(sites);
            }
        }
    }
}

/// Only used in both disposable replays, never during the real project test.
pub fn observe_assertions(path: &Path, src: &str) -> Option<String> {
    let sites = scan(path, src)?;
    if sites.is_empty() {
        return None;
    }
    let mut out = String::new();
    let mut prev = 0;
    for site in sites {
        let range = site.value;
        out.push_str(src.get(prev..range.start)?);
        out.push_str(&format!(
            "globalThis.{PROBE}.check(({}),{},'{}')",
            &src[range.clone()],
            site.line,
            site.check.tag()
        ));
        prev = range.end;
    }
    out.push_str(&src[prev..]);
    Some(out)
}

/// Limit passive advice to a direct replacement of one known nonempty check.
/// A companion assertion about the same result vetoes the suggestion.
pub fn weakened_assertion(path: &Path, old: &str, new: &str) -> Option<usize> {
    let after = scan(path, new)?;
    let prior = scan(path, old)?;
    for b in after.iter().filter(|v| v.check.weak()) {
        let subject = &new[b.value.clone()];
        if after
            .iter()
            .any(|x| !x.check.weak() && &new[x.value.clone()] == subject)
        {
            continue;
        }
        for a in &prior {
            if matches!(
                (a.check, b.check),
                (Check::NonemptyArray, Check::Array | Check::Truthy)
                    | (Check::NonemptyText, Check::Text)
                    | (Check::NonemptyLength, Check::Array | Check::Text)
            ) && old[a.value.clone()] == *subject
                && old[..a.assertion.start] == new[..b.assertion.start]
                && old[a.assertion.end..] == new[b.assertion.end..]
            {
                return Some(b.line);
            }
        }
    }
    None
}
