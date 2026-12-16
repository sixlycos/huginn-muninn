//! Discover a local expectation from the previous version, without a schema,
//! user prompt or test result. Keep only two locations and a reason.
use super::*;
mod source;
use regex::Regex;
use source::{collect, markup, Guard};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    UncoveredBoundary,
    OverlappingBoundary,
    InconsistentRow,
    MissingPlaceholder,
    PartialReplacement,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Finding {
    pub source: String,
    pub line: usize,
    pub related_line: usize,
    pub kind: Kind,
}

impl Finding {
    pub fn note(&self) -> String {
        let reason = match self.kind {
            Kind::UncoveredBoundary => "Neither guard now accepts the cutoff. Check equality.",
            Kind::OverlappingBoundary => "Both guards now include the cutoff. Check which return should win.",
            Kind::InconsistentRow => "One record differs from the previous common set of fields. Check the record shape.",
            Kind::MissingPlaceholder => "One template lost a shared placeholder. Check the rendered result.",
            Kind::PartialReplacement => "One copy kept the old text while the others changed together. Check whether they should agree.",
        };
        format!(
            "? verification gap · source comparison · {}:{} · compare line {} · {reason}",
            self.source, self.line, self.related_line
        )
    }
}

// Cap the aggregate input to two full-size comparisons per check. This
// runs only against snapshots already selected for delivery or verification.
pub struct Budget(usize);
impl Default for Budget {
    fn default() -> Self {
        Self(384 * 1024)
    }
}
impl Budget {
    pub fn discover(&mut self, file: &str, old: &str, new: &str) -> Option<Finding> {
        self.inspect(file, old, new, None)
    }

    /// Verification can report changed definitions even without a contradiction.
    /// They are never fed to the intervention queue or test receipts.
    pub fn inspect(
        &mut self,
        file: &str,
        old: &str,
        new: &str,
        mut points: Option<&mut Vec<ChangePoint>>,
    ) -> Option<Finding> {
        if old.is_empty() || new.is_empty() || old == new || old.len().max(new.len()) > 96 * 1024 {
            return None;
        }
        let path = Path::new(file);
        let ext = path.extension()?.to_str()?;
        let html = matches!(ext, "html" | "htm");
        if !(html
            || ext == "json"
            || matches!(
                BuiltinLang::from_path(path),
                Some(
                    BuiltinLang::JavaScript
                        | BuiltinLang::Tsx
                        | BuiltinLang::TypeScript
                        | BuiltinLang::Python
                )
            ))
        {
            return None;
        }
        if !(points.is_some()
            || html
            || old.matches(':').take(3).count() == 3
            || (old.contains("if") && old.contains('<') && old.contains('>')))
        {
            return None;
        }
        self.0 = self.0.checked_sub(old.len() + new.len())?;
        let (kind, line, related_line) = if html {
            let (left, right) = (markup(old)?, markup(new)?);
            if let Some(out) = points {
                changed_text(file, &left, &right, out);
            }
            compare_text(&left, &right)?
        } else {
            let before = collect(path, old, points.is_some())?;
            if before.is_empty() {
                return None;
            }
            let after = collect(path, new, points.is_some())?;
            let mut finding = None;
            for (key, left) in before {
                let (Some(a), Some(Some(b))) = (left, after.get(&key)) else {
                    continue;
                };
                if let Some(out) = points.as_deref_mut() {
                    match (&a, b) {
                        (Record::Text(x), Record::Text(y)) => changed_text(file, x, y, out),
                        (
                            Record::Definition(k, hash, old_line),
                            Record::Definition(other, now, line),
                        ) if k == other && hash != now => point(file, *k, *old_line, *line, out),
                        _ => (),
                    }
                }
                finding = finding.or_else(|| compare(&a, b));
            }
            finding?
        };
        Some(Finding {
            source: file.into(),
            line,
            related_line,
            kind,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Text,
    Pattern,
    NumericGuard,
    ReturnLiteral,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ChangePoint {
    pub source: String,
    pub kind: ChangeKind,
    pub before_line: usize,
    pub line: usize,
}
fn point(
    file: &str,
    kind: ChangeKind,
    before_line: usize,
    line: usize,
    out: &mut Vec<ChangePoint>,
) {
    if out.len() < 32
        && !out
            .iter()
            .any(|v| v.source == file && v.line == line && v.kind == kind)
    {
        out.push(ChangePoint {
            source: file.into(),
            kind,
            before_line,
            line,
        });
    }
}
fn changed_text(file: &str, a: &Messages, b: &Messages, out: &mut Vec<ChangePoint>) {
    for (id, (new, line)) in b {
        if let Some((old, first)) = a.get(id) {
            if new != old {
                point(file, ChangeKind::Text, *first, *line, out);
            }
        }
    }
}
type Change = (Kind, usize, usize);
type Fields = BTreeSet<u64>;
type Messages = BTreeMap<u64, (String, usize)>;
enum Record {
    Guards { first: Guard, second: Guard },
    Rows(Vec<(Fields, usize)>),
    Text(Messages),
    Definition(ChangeKind, u64, usize),
}
type Records = BTreeMap<Vec<u64>, Option<Record>>;
fn compare(a: &Record, b: &Record) -> Option<Change> {
    match (a, b) {
        (
            Record::Guards {
                first: x,
                second: y,
            },
            Record::Guards {
                first: p,
                second: q,
            },
        ) => {
            if x.axis != y.axis
                || x.axis != p.axis
                || p.axis != q.axis
                || x.low == y.low
                || x.low != p.low
                || y.low != q.low
                || x.inclusive == y.inclusive
                || p.inclusive != q.inclusive
            {
                return None;
            }
            let kind = if p.inclusive {
                Kind::OverlappingBoundary
            } else {
                Kind::UncoveredBoundary
            };
            let (site, peer) = if x.inclusive != p.inclusive {
                (p, q)
            } else {
                (q, p)
            };
            Some((kind, site.line, peer.line))
        }
        (Record::Rows(old), Record::Rows(new)) => {
            let shape = &old.first()?.0;
            if old.len() < 3
                || shape.len() < 2
                || !old.iter().all(|(k, _)| k == shape)
                || new.len() < old.len()
            {
                return None;
            }
            let mut out = new.iter().filter(|(k, _)| k != shape);
            let (fields, line) = out.next()?;
            if out.next().is_some()
                || shape.difference(fields).count() != 1
                || fields.difference(shape).count() > 1
            {
                return None;
            }
            Some((
                Kind::InconsistentRow,
                *line,
                new.iter().find(|(k, _)| k == shape)?.1,
            ))
        }
        (Record::Text(a), Record::Text(b)) => compare_text(a, b),
        _ => None,
    }
}

fn slots(v: &str) -> Option<Fields> {
    static SLOT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\{([A-Za-z_][A-Za-z_0-9]{0,47})\}").unwrap());
    let mut set = Fields::new();
    let mut rest = v;
    while let Some(i) = rest.find(['{', '}']) {
        let cap = SLOT.captures(&rest[i..])?;
        let m = cap.get(0)?;
        if m.start() != 0 || set.len() >= 12 {
            return None;
        }
        set.insert(hash(&cap[1]));
        rest = &rest[i + m.end()..];
    }
    Some(set)
}

fn compare_text(a: &Messages, b: &Messages) -> Option<Change> {
    if a.len() < 3 || !a.keys().eq(b.keys()) {
        return None;
    }
    let mut copies: BTreeMap<&str, Vec<u64>> = BTreeMap::new();
    let mut groups: BTreeMap<Fields, Vec<u64>> = BTreeMap::new();
    for (&id, (s, _)) in a {
        if s.chars().count() >= 12 {
            copies.entry(s).or_default().push(id);
        }
        if s.contains('{') {
            if let Some(names) = slots(s).filter(|v| !v.is_empty()) {
                groups.entry(names).or_default().push(id);
            }
        }
    }
    for (names, ids) in groups.into_iter().filter(|(_, v)| v.len() >= 3) {
        let mut lost = None;
        let mut peer = None;
        for id in ids {
            let (s, line) = &b[&id];
            let now = slots(s)?;
            if now == names {
                peer = Some(*line)
            } else if !now.is_subset(&names) || lost.replace(*line).is_some() {
                return None;
            }
        }
        if let (Some(line), Some(other)) = (lost, peer) {
            return Some((Kind::MissingPlaceholder, line, other));
        }
    }
    for (old, ids) in copies.into_iter().filter(|(_, v)| v.len() >= 3) {
        let mut retained = ids.iter().filter(|id| b[id].0 == old);
        let Some(&id) = retained.next() else { continue };
        if retained.next().is_some() {
            continue;
        }
        let (new, peer) = &b[ids.iter().find(|&&key| key != id)?];
        if new.chars().count() >= 12 && ids.iter().all(|&key| key == id || b[&key].0 == *new) {
            return Some((Kind::PartialReplacement, b[&id].1, *peer));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn non_contradictory_edits_stay_out_of_the_prompt() {
        let old="const map={a:'Red',b:'Green'};\nconst match=/ab+/g;\nfunction title(){return 'A'}\nfunction cost(n){if(n<2)return true}";
        let new="function title(){return 'B'}\nfunction cost(n){if(n<3)return true}\nconst map={b:'Blue',a:'Red'};\nconst match=/abc/g;";
        let mut changes = vec![];
        let mut b = Budget::default();
        assert!(b.inspect("ui.js", old, new, Some(&mut changes)).is_none());
        assert_eq!(changes.len(), 4);
        for (i, k) in [
            ChangeKind::ReturnLiteral,
            ChangeKind::NumericGuard,
            ChangeKind::Text,
            ChangeKind::Pattern,
        ]
        .into_iter()
        .enumerate()
        {
            assert!(changes.iter().any(|v| v.line == i + 1 && v.kind == k));
        }
        assert!(b.discover("ui.js", old, new).is_none());
    }
    #[test]
    fn ambiguous_shapes_and_non_rendered_markup_are_quiet() {
        for (file, a) in [
            (
                "table.js",
                "const records=[{x:1,y:2},{x:2,y:3},{x:1,y:4,...z}];",
            ),
            (
                "table.json",
                r#"[{"x":0,"y":2},{"x":0,"y":3},{"x":0,"y":4,"x":2}]"#,
            ),
            (
                "table.py",
                "r=[{'x':2,'y':2},{'x':2,'y':3},{'x':2,'y':4,**d}]",
            ),
        ] {
            let new = a
                .replace("y:3", "z:3")
                .replace("\"y\":3", "\"z\":3")
                .replace("'y':3", "'z':3");
            assert_ne!(new, a);
            assert!(Budget::default().discover(file, a, &new).is_none());
        }
        let a="<title>Very long sentence</title><h1>Very long sentence</h1><!-- <p>Very long sentence</p> --><script>'<p>Very long sentence</p>'</script>";
        assert!(Budget::default()
            .discover("a.html", a, &a.replacen("long", "short", 2))
            .is_none());
    }
    #[test]
    fn do_not_transfer_a_boundary_across_variables_or_changes_in_scale() {
        let a = "function f(x,y){if(x<8)return 1;if(x>=8)return 2;}";
        for b in ["y>8", "x>9", "x>get()", "x>=8", "x>08"] {
            assert!(
                Budget::default()
                    .discover("a.js", a, &a.replace("x>=8", b))
                    .is_none(),
                "{b}"
            );
        }
        assert!(Budget(8)
            .discover("a.js", a, &a.replace(">=", ">"))
            .is_none());
    }
}
