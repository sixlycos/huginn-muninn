//! Compare only explicit relationships. A missing dependency in the available
//! context, a branch count or an unfamiliar value is never itself a defect.
use super::*;
use crate::memory::patterns::{digest, Entry, Index, Key, Kind, Observation};
use serde_json::Value;

#[derive(Default)]
pub(super) struct Facts {
    values: BTreeMap<u64, Vec<u64>>,
    links: BTreeMap<u64, BTreeSet<u64>>,
    plain: BTreeSet<u64>,
    refs: BTreeMap<u64, bool>,
    escaped: Option<usize>,
    markup: bool,
    pub(super) has_base: bool,
    pub(super) hrefs: BTreeSet<String>,
}

impl Facts {
    // Require a stable ID, field and unit. Never compare anonymous numbers,
    // translated prose, different quantities or different currencies.
    pub(super) fn item(&mut self, get: impl Fn(&str) -> Option<String>) {
        let Some((attr, id)) = ["sku", "product-id", "plan-id", "item-id"]
            .iter()
            .find_map(|key| Some((*key, get(key)?)))
        else {
            return;
        };
        if id.is_empty() || id.len() > 100 {
            return;
        }
        let unit = get("currency").unwrap_or_default();
        for name in ["price", "amount", "quantity", "limit", "duration", "count"] {
            let Some(raw) = get(name) else { continue };
            if raw.is_empty()
                || raw.len() > 20
                || !raw.bytes().all(|b| b.is_ascii_digit() || b == b'.')
            {
                continue;
            }
            let Ok(value) = raw.parse::<f64>() else {
                continue;
            };
            if !value.is_finite() {
                continue;
            }
            let id = digest(&format!("{attr}\0{id}\0{unit}\0{name}"));
            if self.values.len() < 32 || self.values.contains_key(&id) {
                self.values
                    .entry(id)
                    .or_default()
                    .push(digest(&value.to_string()));
            }
        }
    }

    fn json(&mut self, v: &Value) {
        match v {
            Value::Array(a) => {
                for child in a {
                    self.json(child);
                }
            }
            Value::Object(obj) => {
                if obj
                    .keys()
                    .any(|k| matches!(k.as_str(), "sku" | "product-id" | "plan-id" | "item-id"))
                {
                    self.item(|key| match obj.get(key)? {
                        Value::String(s) => Some(s.clone()),
                        Value::Number(n) => Some(n.to_string()),
                        _ => None,
                    });
                }
                for child in obj.values() {
                    self.json(child);
                }
            }
            _ => (),
        }
    }
    pub(super) fn reference(&mut self, id: &str, present: bool) {
        self.refs.insert(digest(id), present);
    }

    pub(super) fn text(&mut self, html: &str) {
        static ESCAPE: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r">[ \t]*(?:\\[rnt][ \t]*)+<").unwrap());
        static TEXT: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r#"(?is)<(a|p|li|strong|span|b|em|td|h[1-6])\b([^<>]*)>\s*([^<>]{2,120}?)\s*</[a-z0-9]+\s*>"#).unwrap()
        });
        static HREF: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r#"(?i)\shref\s*=\s*["'](/[^/"'\s][^"'\s]*)["']"#).unwrap()
        });
        if html.contains('\\') {
            self.escaped = ESCAPE.find(html).map(|m| {
                html.as_bytes()[..m.start()]
                    .iter()
                    .filter(|b| **b == b'\n')
                    .count()
                    + 1
            });
        }
        self.markup = html.contains("</");
        for (count, t) in TEXT.captures_iter(html).enumerate() {
            if count >= 1024 {
                self.links.clear();
                self.plain.clear();
                return;
            }
            let label = t[3].trim();
            if label.chars().count() < 3 || label.contains(['{', '}']) {
                continue;
            }
            let key = digest(label);
            if t[1].eq_ignore_ascii_case("a") {
                if let Some(dest) = HREF.captures(&t[2]) {
                    self.links.entry(key).or_default().insert(digest(&dest[1]));
                }
            } else {
                self.plain.insert(key);
            }
        }
    }

    fn good(&self) -> BTreeSet<Key> {
        let mut ok = BTreeSet::new();
        if self.markup && self.escaped.is_none() {
            ok.insert(Key(Kind::Escape, 0));
        }
        for (&key, &present) in &self.refs {
            if present {
                ok.insert(Key(Kind::Reference, key));
            }
        }
        for (&id, v) in &self.values {
            if v.len() > 1 && unanimous(v).is_some() {
                ok.insert(Key(Kind::Value, id));
            }
        }
        for paths in self.links.values() {
            for &path in paths {
                ok.insert(Key(Kind::Link, path));
            }
        }
        ok
    }
}

fn unanimous(v: &[u64]) -> Option<u64> {
    let value = *v.first()?;
    v.iter().all(|x| *x == value).then_some(value)
}

struct Finding {
    key: Key,
    note: String,
}

#[derive(Default)]
pub(super) struct Review {
    notes: Vec<Finding>,
    pub(super) lost: Vec<String>,
    pub(super) local: Option<String>,
    pub(super) example: Option<muninn_polyglot::transition::Example>,
    moved: BTreeMap<u64, u64>,
    pub(super) entry: Entry,
    pub(super) prior: u64,
    ok: BTreeSet<Key>,
}
impl Review {
    fn add(&mut self, key: Key, note: String) {
        if self.notes.len() < 8 {
            self.notes.push(Finding { key, note });
        }
    }

    pub(super) fn compare(&mut self, before: &Facts, after: &Facts) {
        self.ok = after.good();
        if let (true, None, Some(line)) = (before.markup, before.escaped, after.escaped) {
            self.add(
                Key(Kind::Escape, 0),
                format!("line {line} · new literal whitespace escape between tags"),
            );
        }
        for (&id, &was_valid) in &before.refs {
            if was_valid && after.refs.get(&id) == Some(&false) {
                self.add(
                    Key(Kind::Reference, id),
                    "reference lost its previous target".into(),
                );
            }
        }
        let destinations: BTreeSet<_> = after.links.values().flatten().copied().collect();
        for (label, paths) in &before.links {
            if paths.len() == 1
                && !before.plain.contains(label)
                && after.plain.contains(label)
                && !after.links.contains_key(label)
                && destinations.is_disjoint(paths)
            {
                self.add(
                    Key(Kind::Link, *paths.first().unwrap()),
                    "link label remains as plain text · destination disappeared".into(),
                );
            }
        }
        for (&id, values) in &after.values {
            if let Some(value) = unanimous(values) {
                self.entry.values.insert(id, value);
            } else if before
                .values
                .get(&id)
                .is_some_and(|v| v.len() == values.len() && unanimous(v).is_some())
            {
                self.add(
                    Key(Kind::Value, id),
                    format!(
                        "{} values for the same item and unit now disagree",
                        values.len()
                    ),
                );
            }
        }
    }

    pub(super) fn inspect(file: &str, old: &str, new: &str) -> Self {
        let mut review = Self {
            entry: Entry::new(file, new),
            prior: digest(old),
            ..Self::default()
        };
        use muninn_polyglot::transition::{analyze, Behavior, LostReference};
        let analysis = analyze(file, old, new).unwrap_or_default();
        review.local = analysis.lost.map(|found| match found {
            LostReference::Binding { first_line, count } => {
                let noun = if count == 1 { "binding" } else { "bindings" };
                format!("? reference · {file}:{first_line} · {count} removed {noun} still referenced")
            }
            LostReference::Registry { first_line, count } => {
                let at = first_line.map(|n| format!(":{n}")).unwrap_or_default();
                let noun = if count == 1 { "reference" } else { "references" };
                format!("? registry · {file}{at} · {count} unresolved {noun} in a previously complete lookup")
            }
        });
        if review.local.is_none() {
            if let Some(issue) = analysis.mismatch {
                let at = issue
                    .lines
                    .map(|(a, b)| format!(":{a} ↔ line {b}"))
                    .unwrap_or_default();
                review.local = Some(format!("? round trip · {file}{at} · {}", issue.reason));
            }
        }
        if review.local.is_none() {
            match analysis.behavior {
                Some(Behavior::BeforeReturn { write, exit }) => {
                    review.local=Some(format!("? failure path · {file}:{write} · new state write before early return at line {exit} · test whether rejected input keeps its value"));
                }
                Some(Behavior::Boundary(example)) => review.example = Some(example),
                None => {}
            }
        }
        if !matches!(
            file.rsplit('.').next(),
            Some("json" | "jsx" | "tsx" | "html" | "htm")
        ) {
            return review;
        }
        let mut a = Facts::default();
        let mut b = Facts::default();
        let legacy = signals::structure_with_facts(file, old, new, &mut a, &mut b);
        if file.ends_with(".json") {
            for (s, f) in [(old, &mut a), (new, &mut b)] {
                if s.contains("\"sku\"") || s.contains("-id\"") {
                    if let Ok(v) = serde_json::from_str(s) {
                        f.json(&v);
                    }
                }
            }
        }
        if !a.has_base && !b.has_base {
            review.lost = routes::lost(file, &a.hrefs, &b.hrefs);
        }
        review.compare(&a, &b);
        if let Some(note) = legacy {
            if let Some(existing) = review.notes.iter_mut().find(|n| n.key.0 == Kind::Reference) {
                existing.note = note;
            } else {
                // Existing aggregate checks have no unique identity to learn.
                review.add(Key(Kind::Reference, 0), note);
            }
        }
        for (&id, values) in &a.values {
            if let (Some(prev), Some(&next)) = (unanimous(values), review.entry.values.get(&id)) {
                if prev != next {
                    review.moved.insert(id, prev);
                }
            }
        }
        review
    }

    pub(super) fn example_note<'a>(
        &self,
        tests: impl Iterator<Item = &'a String>,
    ) -> Option<String> {
        let sample = self.example.as_ref()?;
        if tests.into_iter().any(|t| sample.asserted_by(t)) {
            return None;
        }
        Some(format!(
            "? boundary · {}:{} · input {} · {} → {} · check intended result",
            self.entry.path, sample.line, sample.input, sample.before, sample.after
        ))
    }

    pub(super) fn observation(&self) -> Observation<'_> {
        let keys = self
            .notes
            .iter()
            .map(|f| f.key)
            .filter(|k| *k != Key(Kind::Reference, 0))
            .collect::<Vec<_>>();
        Observation {
            entry: self.entry.clone(),
            prior: self.prior,
            broken: keys,
            ok: &self.ok,
        }
    }
    pub(super) fn message(&self, index: &Index) -> Option<(bool, String)> {
        let found = self
            .notes
            .iter()
            .find(|f| index.known(f.key.0))
            .or_else(|| self.notes.first())?;
        let learned = index.known(found.key.0);
        let suffix = if learned {
            " · recurring repair pattern"
        } else {
            ""
        };
        Some((
            learned,
            format!("? structure · {} · {}{suffix}", self.entry.path, found.note),
        ))
    }
}

// A previously seen sibling is just a candidate. Its current contents must
// still match the indexed revision and pass the privacy checks again.
pub(super) fn peers(repo: &GitRepoPaths, index: &Index, reviews: &mut [Review]) {
    if !reviews.iter().any(|r| !r.moved.is_empty()) {
        return;
    }
    let mut pool: Vec<_> = reviews.iter().map(|r| r.entry.clone()).collect();
    let wanted = |e: &&Entry| {
        safe(&e.path)
            && candidate(&e.path)
            && !reviews.iter().any(|r| r.entry.path == e.path)
            && reviews
                .iter()
                .any(|r| r.moved.iter().any(|(id, v)| e.values.get(id) == Some(v)))
    };
    let cold: Vec<_> = index.files().filter(wanted).take(LIMIT).collect();
    if !cold.is_empty() {
        let peers = read(repo, cold.iter().map(|e| e.path.as_str()).collect());
        for e in cold {
            if let Some(raw) = peers.get(&e.path).filter(|raw| digest(raw) == e.hash) {
                pool.push(Review::inspect(&e.path, "", raw).entry);
            }
        }
    }
    for review in reviews {
        for (&id, prev) in &review.moved {
            if let Some(peer) = pool
                .iter()
                .find(|e| e.path != review.entry.path && e.values.get(&id) == Some(prev))
            {
                review.notes.push(Finding {
                    key: Key(Kind::Value, id),
                    note: format!(
                        "same item and unit · {} still has the previous value",
                        peer.path
                    ),
                });
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn note(file: &str, a: &str, b: &str) -> Option<String> {
        Review::inspect(file, a, b)
            .message(&Index::default())
            .map(|(_, m)| m)
    }
    #[test]
    fn visible_escapes_exclude_code_examples_and_preexisting_problems() {
        let a = "<ul><li>One</li> <li>Two</li></ul>";
        let b = a.replace(" ", r"\n");
        assert!(note("index.htm", a, &b)
            .unwrap()
            .contains("literal whitespace"));
        assert!(note("index.htm", &b, &b.replace("One", "Three")).is_none());
        for tag in ["pre", "code", "script", "template", "style", "textarea"] {
            assert!(note("index.htm", a, &format!("<{tag}>{b}</{tag}>{a}")).is_none());
        }
        assert!(note("index.htm", a, &format!("<!--{b}-->{a}")).is_none());
        assert!(note("index.htm", "", &b).is_none());
    }
    #[test]
    fn no_inference_from_anonymous_prices_unrelated_units_and_renamed_links() {
        let x = "<a href='/manual'>Quick start</a>";
        for y in [
            "<a href='/guide'>Quick start</a>",
            "<a href='/manual'>Docs</a><p>Quick start</p>",
            "<p>Another topic</p>",
        ] {
            assert!(note("doc.html", x, y).is_none());
        }
        for field in ["currency", "sku"] {
            let a = format!(
                r#"[{{"sku":"a","currency":"EUR","price":10}},{{"sku":"{}","currency":"{}","price":10}}]"#,
                if field == "sku" { "b" } else { "a" },
                if field == "sku" { "EUR" } else { "GBP" }
            );
            assert!(note("data.json", &a, &a.replacen("10", "11", 1)).is_none());
        }
        let a = r#"[{"price":1},{"price":1}]"#;
        assert!(note("data.json", a, &a.replacen("1", "3", 1)).is_none());
        let a = r#"[{"sku":"one","quantity":5},{"sku":"one","quantity":"5.0"}]"#;
        assert!(note("data.json", a, &a.replacen("5", "6", 1))
            .unwrap()
            .contains("disagree"));
    }
}
