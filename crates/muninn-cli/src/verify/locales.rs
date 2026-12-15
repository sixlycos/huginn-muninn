//! Suggest a review only for locale siblings that agreed at HEAD and still
//! carry the prior field. Never turn a translation difference into a test.
use super::*;
use crate::hook::eligibility::eligible_texts;
use muninn_rules::local_safety::contains_secret;

const MAX_FILES: usize = 24;
const MAX_REVIEWS: usize = 12;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocaleReview {
    file: String,
    field: String,
    kind: String,
    peers: Vec<String>,
}

#[derive(PartialEq, Eq, PartialOrd, Ord, Clone)]
enum Shape {
    NonText,
    Slots(BTreeSet<String>),
    Instant(chrono::DateTime<chrono::FixedOffset>),
}

type Fields = BTreeMap<String, Shape>;

fn json_fields(value: &serde_json::Value, prefix: &str, fields: &mut Fields) {
    static SLOT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{([a-zA-Z_]\w*)\}").unwrap());
    match value {
        serde_json::Value::Object(map) => {
            if !prefix.is_empty() {
                fields.insert(prefix.into(), Shape::NonText);
            }
            for (key, child) in map {
                if key.is_empty()
                    || prefix.len() + key.len() > 150
                    || !key
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || "_-.".contains(c))
                {
                    continue;
                }
                json_fields(child, &format!("{prefix}/{key}"), fields);
            }
        }
        serde_json::Value::String(text) => {
            let slots = SLOT.captures_iter(text).map(|c| c[1].to_string()).collect();
            fields.insert(prefix.into(), Shape::Slots(slots));
        }
        _ => {
            fields.insert(prefix.into(), Shape::NonText);
        }
    }
}

fn fields(raw: &str, html: bool) -> Option<Fields> {
    let mut found = Fields::new();
    if !html {
        let obj: serde_json::Value = serde_json::from_str(raw).ok()?;
        obj.as_object()?;
        json_fields(&obj, "", &mut found);
        return Some(found);
    }

    // Unique, machine-readable instants only. Localized prose and display
    // times can legitimately differ. Compare actual instants across offsets.
    static OPAQUE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?is)<!--.*?-->|<script\b.*?</script\s*>|<style\b.*?</style\s*>").unwrap()
    });
    static PAGE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?i)<html\s[^>]*?\blang\s*=\s*["'][a-z-]+["']"#).unwrap());
    static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)<[a-z][^<>]*>").unwrap());
    static DATA: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)\s(data-[a-z0-9_-]{1,64})\s*=\s*["']([^"']{1,48})["']"#).unwrap()
    });
    let doc = OPAQUE.replace_all(raw, "");
    if !PAGE.is_match(&doc) {
        return None;
    }
    let mut seen = BTreeSet::new();
    for tag in TAG.find_iter(&doc) {
        for attr in DATA.captures_iter(tag.as_str()) {
            let name = attr[1].to_ascii_lowercase();
            if !seen.insert(name.clone()) {
                found.remove(&name);
            } else if let Ok(time) = chrono::DateTime::parse_from_rfc3339(&attr[2]) {
                found.insert(name, Shape::Instant(time));
            }
        }
    }
    Some(found)
}

fn locale(s: &str) -> bool {
    static LANG: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[a-z]{2}(?:[-_][a-zA-Z]{2,4}){0,2}$").unwrap());
    LANG.is_match(s)
}

// Limit the query to one exact relative path under sibling language folders.
// The unprefixed HTML page may be the site's default locale.
fn family(path: &str) -> Option<(String, String)> {
    if !path
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "/._-".contains(c))
        || path.split('/').any(|p| p.starts_with('.') || p.is_empty())
    {
        return None;
    }
    if path.ends_with(".json") {
        let parts: Vec<_> = path.split('/').collect();
        let i = parts.windows(3).position(|a| {
            matches!(
                a[0],
                "messages" | "locales" | "i18n" | "translations" | "lang"
            ) && locale(a[1])
        })?;
        return Some((
            format!("{}/", parts[..=i].join("/")),
            parts[i + 2..].join("/"),
        ));
    }
    if !path.ends_with(".html") {
        return None;
    }
    let (dir, file) = path.rsplit_once('/').unwrap_or(("", path));
    let (base, leaf) = dir.rsplit_once('/').unwrap_or(("", dir));
    let parent = if locale(leaf) { base } else { dir };
    Some((
        if parent.is_empty() {
            String::new()
        } else {
            format!("{parent}/")
        },
        file.into(),
    ))
}

fn siblings(
    repo: &GitRepoPaths,
    base: &str,
    tail: &str,
    remaining: &mut usize,
) -> Vec<(String, String)> {
    let root = &repo.repo_top;
    let mut cmd = Command::new("git");
    cmd.current_dir(root)
        .args(["ls-files", "-z", "--"])
        .arg(format!(":(top,glob){base}*/{tail}"));
    if tail.ends_with(".html") {
        cmd.arg(format!(":(top,literal){base}{tail}"));
    }
    let Ok(out) = cmd.output() else { return vec![] };
    if !out.status.success() {
        return vec![];
    }
    let names: BTreeSet<_> = out
        .stdout
        .split(|&c| c == 0)
        .filter_map(|s| std::str::from_utf8(s).ok())
        .filter(|rel| {
            let Some(part) = rel.strip_prefix(base).and_then(|n| n.strip_suffix(tail)) else {
                return false;
            };
            part.is_empty() || part.strip_suffix('/').is_some_and(locale)
        })
        .take(*remaining + 1)
        .collect();
    if !(2..=*remaining).contains(&names.len()) {
        return vec![];
    }
    *remaining -= names.len();
    let paths = names.into_iter().map(|s| root.join(s)).collect();
    eligible_texts(repo, paths)
        .filter_map(|(p, raw)| {
            Some((
                p.strip_prefix(root).ok()?.to_str()?.replace('\\', "/"),
                raw?,
            ))
        })
        .collect()
}

fn previous(root: &Path, rel: &str, html: bool) -> Option<Fields> {
    let info = Command::new("git")
        .current_dir(root)
        .args(["ls-tree", "-l", "HEAD", "--", rel])
        .output()
        .ok()?;
    let meta = std::str::from_utf8(&info.stdout).ok()?.split_once('\t')?.0;
    let mut parts = meta.split_whitespace();
    if !matches!(parts.next(), Some("100644" | "100755")) || parts.next()? != "blob" {
        return None;
    }
    let oid = parts.next()?;
    if parts.next()?.parse::<usize>().ok()? > 300 * 1024 {
        return None;
    }
    let out = Command::new("git")
        .current_dir(root)
        .args(["cat-file", "blob", oid])
        .output()
        .ok()?;
    let raw = std::str::from_utf8(&out.stdout).ok()?;
    if !out.status.success() || contains_secret(raw) {
        return None;
    }
    fields(raw, html)
}

pub(super) fn review(
    repo: &GitRepoPaths,
    inspected: &[String],
    dirty: &[String],
) -> Vec<LocaleReview> {
    if dirty.is_empty() {
        return Vec::new();
    }
    let dirty: BTreeSet<_> = dirty.iter().collect();
    let mut families = BTreeMap::<_, BTreeSet<_>>::new();
    for path in inspected.iter().filter(|p| dirty.contains(p)) {
        if let Some(group) = family(path) {
            families.entry(group).or_default().insert(path);
        }
    }
    let mut reviews = Vec::new();
    let mut remaining = MAX_FILES;
    for ((base, tail), changed) in families.into_iter().take(4) {
        let html = tail.ends_with(".html");
        if remaining < 2 {
            break;
        }
        let mut snapshots = BTreeMap::new();
        for (path, raw) in siblings(repo, &base, &tail, &mut remaining) {
            let Some(now) = fields(&raw, html) else {
                continue;
            };
            let old = if dirty.contains(&path) {
                let Some(old) = previous(&repo.repo_top, &path, html) else {
                    continue;
                };
                old
            } else {
                now.clone()
            };
            snapshots.insert(path, (old, now));
        }
        let mut reported = BTreeSet::new();
        for file in changed {
            let Some((old, now)) = snapshots.get(file) else {
                continue;
            };
            // Compute vocabulary overlap once per pair, not for each new key.
            let related: BTreeSet<_> = snapshots
                .iter()
                .filter_map(|(peer, (prev, _))| {
                    (peer != file
                        && old.iter().any(|(k, v)| {
                            matches!(v, Shape::Slots(_))
                                && matches!(prev.get(k), Some(Shape::Slots(_)))
                        }))
                    .then_some(peer)
                })
                .collect();
            for field in old.keys().chain(now.keys()).collect::<BTreeSet<_>>() {
                let before = old.get(field);
                let after = now.get(field);
                if before == after {
                    continue;
                }
                let kind = match (before, after) {
                    (Some(Shape::Instant(_)), Some(Shape::Instant(_))) => "timestamp",
                    (Some(Shape::Slots(_)), Some(Shape::Slots(_))) => "placeholders",
                    (Some(Shape::Slots(_)), None) => "removed_key",
                    (None, Some(Shape::Slots(_))) => "added_key",
                    _ => continue,
                };
                let peers: Vec<_> = snapshots
                    .iter()
                    .filter(|(peer, (prev, current))| {
                        if *peer == file
                            || prev.get(field) != before
                            || current.get(field) != before
                        {
                            return false;
                        }
                        // Don't assume two unrelated dictionaries share newly added keys.
                        before.is_some() || related.contains(*peer)
                    })
                    .map(|(p, _)| p.clone())
                    .collect();
                if !peers.is_empty() && reported.insert((field, before, after, peers.clone())) {
                    reviews.push(LocaleReview {
                        file: file.clone(),
                        field: field.clone(),
                        kind: kind.to_owned(),
                        peers,
                    });
                    if reviews.len() == MAX_REVIEWS {
                        return reviews;
                    }
                }
            }
        }
    }
    reviews
}

impl LocaleReview {
    pub fn summary(&self) -> String {
        let more = self.peers.len().saturating_sub(2);
        let others = if more > 0 {
            format!(" (+{more} more)")
        } else {
            String::new()
        };
        format!(
            "  ? locale {} · {} {} · review {}{others}",
            self.kind,
            self.file,
            self.field,
            self.peers[..self.peers.len().min(2)].join(", ")
        )
    }
}
