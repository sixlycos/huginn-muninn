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
    Revision(String),
    Alternate(String),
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

// A common patch replaces one complete translation line. Compare its
// structure in memory before deciding whether to ask Git about siblings.
pub(crate) fn prose_only(lines: &[&str]) -> bool {
    let [before, after] = lines else {
        return false;
    };
    let fragment = |s: &str| {
        let text = s.trim().trim_end_matches(',');
        if text.starts_with('{') {
            fields(text, false)
        } else {
            fields(&format!("{{{text}}}"), false)
        }
    };
    if let (Some(a), Some(b)) = (before.strip_prefix('-'), after.strip_prefix('+')) {
        if let Some(old) = fragment(a) {
            return fragment(b).is_some_and(|new| old == new);
        }
    }
    false
}

fn fields(raw: &str, html: bool) -> Option<Fields> {
    let mut found = Fields::new();
    if !html {
        let obj: serde_json::Value = serde_json::from_str(raw).ok()?;
        obj.as_object()?;
        json_fields(&obj, "", &mut found);
        return Some(found);
    }

    // Keep external script tags but skip their bodies, CSS and comments.
    static OPAQUE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?is)<!--.*?-->|(<script\b[^>]*>).*?</script\s*>|<style\b.*?</style\s*>")
            .unwrap()
    });
    static PAGE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?i)<html\s[^>]*?\blang\s*=\s*["'][a-z-]+["']"#).unwrap());
    static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)<[a-z][^<>]*>").unwrap());
    static DATA: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)\s(data-[a-z0-9_-]{1,64})\s*=\s*["']([^"']{1,48})["']"#).unwrap()
    });
    static ASSET: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)\s(?:src|href)\s*=\s*["'](/[-a-z0-9_./]{1,128}\.(?:css|js|mjs))\?v=([-a-z0-9_.]{1,48})["']"#).unwrap()
    });
    static ALTERNATE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?i)\srel\s*=\s*["']alternate["']"#).unwrap());
    static LANG: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?i)\shreflang\s*=\s*["']([a-z-]{2,20})["']"#).unwrap());
    static HREF: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)\shref\s*=\s*["']((?:https?://|/)[-a-z0-9_./]{1,240})["']"#).unwrap()
    });
    let doc = OPAQUE.replace_all(raw, "$1");
    if !PAGE.is_match(&doc) {
        return None;
    }
    let mut seen = BTreeSet::new();
    for tag in TAG.find_iter(&doc) {
        let text = tag.as_str();
        if text
            .get(..5)
            .is_some_and(|p| p.eq_ignore_ascii_case("<link"))
            || text
                .get(..7)
                .is_some_and(|p| p.eq_ignore_ascii_case("<script"))
        {
            if ALTERNATE.is_match(text) {
                if let (Some(lang), Some(url)) = (LANG.captures(text), HREF.captures(text)) {
                    let key = format!("hreflang={}", lang[1].to_ascii_lowercase());
                    if seen.insert(key.clone()) {
                        found.insert(key, Shape::Alternate(url[1].to_owned()));
                    } else {
                        found.remove(&key);
                    }
                }
            }
            for attr in ASSET.captures_iter(text) {
                let path = &attr[1];
                if path.starts_with("//") || path.split('/').any(|p| p.starts_with('.')) {
                    continue;
                }
                if seen.insert(path.to_string()) {
                    found.insert(path.to_string(), Shape::Revision(attr[2].to_string()));
                } else {
                    found.remove(path);
                }
            }
        }
        for attr in DATA.captures_iter(text) {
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
pub(crate) fn family(path: &str) -> Option<(String, String)> {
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

pub(crate) fn local_git(root: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(root)
        .args(["--no-optional-locks", "-c", "core.fsmonitor=false"])
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env("GIT_NO_LAZY_FETCH", "1");
    cmd
}

// A hook need only inspect the tracked siblings of this edit. Avoid a full
// status scan and do not assume that peers changed in earlier tools are clean.
type Prior<'a> = dyn Fn(&str, &str) -> Option<String> + 'a;
enum Scope<'a> {
    Verify,
    Edit(&'a Prior<'a>),
    Diff,
}

pub(crate) fn after_edit(
    repo: &GitRepoPaths,
    paths: &[String],
    prior: &Prior<'_>,
) -> Vec<LocaleReview> {
    review_scoped(repo, paths, paths, Scope::Edit(prior))
}

// Even a read-only status can refresh content through a configured filter.
// Query names only. Exit 1 is Git's "no matching keys" result.
pub(crate) fn status_without_filters(root: &Path) -> bool {
    local_git(root)
        .args([
            "config",
            "--name-only",
            "--get-regexp",
            r"^filter\..*\.(clean|process)$",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.code() == Some(1))
}

// A fresh checkout can require a slow stat refresh. Limit the optional
// discovery process, never the user's own Git command. Treat a full pipe,
// a slow repository or a large change as insufficient evidence.
pub(crate) fn diff_candidates(root: &Path) -> Option<DiffInputs> {
    if !status_without_filters(root) {
        return None;
    }
    // Integration tests run the real CLI, so cfg(test) is false in the child.
    // Allow for process scheduling in isolated debug fixtures, without changing
    // the interactive budget or making a full pipe wait indefinitely.
    let budget = if cfg!(debug_assertions) && std::env::var_os("MUNINN_TEST_HOME").is_some() {
        Duration::from_secs(1)
    } else {
        Duration::from_millis(50)
    };
    let start = Instant::now();
    let mut child = local_git(root)
        .args([
            "status",
            "--porcelain=v2",
            "-z",
            "--no-renames",
            "--untracked-files=no",
            "--ignore-submodules=all",
            "--",
            "*.html",
            "*.json",
            "*.htm",
            "*.ts",
            "*.tsx",
            "*.js",
            "*.jsx",
            "*.mjs",
            "*.cjs",
            "*.mts",
            "*.cts",
            "*.py",
            "*.rs",
            "*.go",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) => return None,
            Ok(None) if start.elapsed() < budget => {
                thread::sleep(Duration::from_millis(1));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let mut bytes = Vec::new();
    child
        .stdout
        .take()?
        .take(64 * 1024 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > 64 * 1024 {
        return None;
    }
    DiffInputs::parse(&bytes)
}

// Git already supplies HEAD blob identities in porcelain v2. Reuse them
// without reading a second tree or changing the meaning of staged changes.
#[derive(Default)]
pub(crate) struct DiffInputs {
    pub entries: Vec<u8>,
    pub blobs: BTreeMap<String, String>,
}
impl DiffInputs {
    fn parse(raw: &[u8]) -> Option<Self> {
        let mut result = Self::default();
        for row in raw.split(|b| *b == 0).filter(|r| !r.is_empty()) {
            let text = std::str::from_utf8(row).ok()?;
            let mut fields = text.splitn(9, ' ');
            if fields.next()? != "1" {
                return None;
            }
            let xy = fields.next()?;
            if xy.len() != 2 || !xy.is_ascii() {
                return None;
            }
            let mode = fields.nth(1)?;
            let oid = fields.nth(2)?;
            let name = fields.nth(1)?;
            result
                .entries
                .extend_from_slice(xy.replace('.', " ").as_bytes());
            result.entries.push(b' ');
            result.entries.extend_from_slice(name.as_bytes());
            result.entries.push(0);
            if matches!(mode, "100644" | "100755") {
                result.blobs.insert(name.to_owned(), oid.into());
            }
        }
        Some(result)
    }
}

// A whole-diff check can include changes by other tools. Only inspect groups
// with at least two modified members, and never mix index and worktree bases.
pub(crate) fn checked_diff(repo: &GitRepoPaths, head: bool, bytes: &[u8]) -> Vec<LocaleReview> {
    let mut groups = BTreeMap::<_, Vec<String>>::new();
    let mut excluded = BTreeSet::new();
    for entry in bytes.split(|&b| b == 0).filter(|e| e.len() > 3) {
        let Ok(path) = std::str::from_utf8(&entry[3..]) else {
            continue;
        };
        let Some(group) = family(path) else { continue };
        match &entry[..2] {
            b" M" => (),
            b"M " | b"MM" if head => (),
            _ => {
                excluded.insert(group);
                continue;
            }
        }
        groups.entry(group).or_default().push(path.to_owned());
    }
    let paths: Vec<_> = groups
        .into_iter()
        .filter(|(group, files)| files.len() >= 2 && !excluded.contains(group))
        .flat_map(|(_, files)| files)
        .take(MAX_FILES + 1)
        .collect();
    if paths.len() > MAX_FILES {
        return vec![];
    }
    review_scoped(repo, &paths, &paths, Scope::Diff)
}

fn siblings(
    repo: &GitRepoPaths,
    base: &str,
    tail: &str,
    remaining: &mut usize,
) -> Vec<(String, String)> {
    let root = &repo.repo_top;
    let mut cmd = local_git(root);
    cmd.args(["ls-files", "-z", "--"])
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

// Only request already eligible files. Tree modes and sizes are checked
// before reading any blob. Fast in-process Git ODB lookup avoids spawning Git.
pub(crate) fn previous(root: &Path, paths: &[&str]) -> Option<BTreeMap<String, Vec<u8>>> {
    use crate::verify::git_odb::{lookup_head_regular_blobs_batch, OdbHeadLookup};
    use std::io::Write;
    if paths.is_empty() {
        return Some(BTreeMap::new());
    }
    match lookup_head_regular_blobs_batch(root, paths, MAX_FILES, 300 * 1024) {
        OdbHeadLookup::Found(raw_map) => {
            let mut result = BTreeMap::new();
            for (path, raw) in raw_map {
                if let Ok(text) = std::str::from_utf8(&raw) {
                    if !text.contains('\0') && !contains_secret(text) {
                        result.insert(path, raw);
                    }
                }
            }
            return Some(result);
        }
        OdbHeadLookup::NotInHead => return None,
        OdbHeadLookup::UnsupportedFallback => {}
    }
    let info = local_git(root)
        .args(["--literal-pathspecs", "ls-tree", "-l", "-z", "HEAD", "--"])
        .args(paths)
        .output()
        .ok()?;
    if !info.status.success() {
        return None;
    }
    let mut request = String::new();
    let mut expected = Vec::new();
    for entry in info.stdout.split(|b| *b == 0).filter(|r| !r.is_empty()) {
        let (meta, path) = std::str::from_utf8(entry).ok()?.split_once('\t')?;
        let mut parts = meta.split_whitespace();
        if !paths.contains(&path)
            || !matches!(parts.next(), Some("100644" | "100755"))
            || parts.next()? != "blob"
        {
            continue;
        }
        let id = parts.next()?;
        let size = parts.next()?.parse::<usize>().ok()?;
        if size > 300 * 1024 || expected.len() >= MAX_FILES {
            continue;
        }
        request.push_str(id);
        request.push('\n');
        expected.push((path, id, size));
    }
    let mut result = BTreeMap::new();
    if expected.is_empty() {
        return Some(result);
    }
    let mut child = local_git(root)
        .args(["cat-file", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let sent = child.stdin.take()?.write_all(request.as_bytes());
    let out = child.wait_with_output().ok()?;
    if sent.is_err() || !out.status.success() {
        return None;
    }
    let mut data = out.stdout.as_slice();
    for (path, id, size) in expected {
        data = data.strip_prefix(format!("{id} blob {size}\n").as_bytes())?;
        let raw = data.get(..size)?;
        data = data.get(size..)?.strip_prefix(b"\n")?;
        if let Ok(text) = std::str::from_utf8(raw) {
            if !text.contains('\0') && !contains_secret(text) {
                result.insert(path.to_owned(), raw.to_vec());
            }
        }
    }
    data.is_empty().then_some(result)
}

pub(crate) fn review(
    repo: &GitRepoPaths,
    inspected: &[String],
    dirty: &[String],
) -> Vec<LocaleReview> {
    review_scoped(repo, inspected, dirty, Scope::Verify)
}

fn review_scoped(
    repo: &GitRepoPaths,
    inspected: &[String],
    dirty: &[String],
    scope: Scope<'_>,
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
        let mut previous_edits = BTreeMap::new();
        let peers = siblings(repo, &base, &tail, &mut remaining);
        // Hook payloads do not enumerate earlier edits. Check the committed
        // versions of all eligible siblings, without running status or diff.
        let needs_head = |path: &String| !matches!(scope, Scope::Verify) || dirty.contains(path);
        let paths: Vec<_> = peers
            .iter()
            .filter(|(p, _)| needs_head(p))
            .map(|(p, _)| p.as_str())
            .collect();
        let Some(mut committed) = previous(&repo.repo_top, &paths) else {
            continue;
        };
        for (path, raw) in peers {
            let Some(now) = fields(&raw, html) else {
                continue;
            };
            if let Scope::Edit(prior) = scope {
                if changed.contains(&path) {
                    if let Some(prev) = prior(&path, &raw).and_then(|before| fields(&before, html))
                    {
                        previous_edits.insert(path.clone(), prev);
                    }
                }
            }
            let old = if needs_head(&path) {
                let Some(prev) = committed.remove(&path) else {
                    continue;
                };
                if prev == raw.as_bytes() {
                    now.clone()
                } else {
                    let Some(old) = std::str::from_utf8(&prev)
                        .ok()
                        .and_then(|raw| fields(raw, html))
                    else {
                        continue;
                    };
                    old
                }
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
                if before == after
                    || (matches!(scope, Scope::Edit(_))
                        && previous_edits
                            .get(file)
                            .is_none_or(|prev| prev.get(field) == after))
                {
                    continue;
                }
                let kind = match (before, after) {
                    (Some(Shape::Instant(_)), Some(Shape::Instant(_))) => "timestamp",
                    (Some(Shape::Revision(_)), Some(Shape::Revision(_))) => "asset_version",
                    (Some(Shape::Alternate(_)), Some(Shape::Alternate(_))) => "alternate",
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
                if peers.is_empty() {
                    continue;
                }
                if matches!(scope, Scope::Diff) {
                    // Do not interrupt for a single region, a tie, or conflicting
                    // target shapes. Count only files that used to agree.
                    let mut moved = 0;
                    let mut conflict = false;
                    for (path, (prev, current)) in &snapshots {
                        if prev.get(field) != before
                            || current.get(field) == before
                            || (before.is_none() && path != file && !related.contains(path))
                        {
                            continue;
                        }
                        if current.get(field) != after || !dirty.contains(path) {
                            conflict = true;
                            break;
                        }
                        moved += 1;
                    }
                    if conflict || moved <= peers.len() {
                        continue;
                    }
                }
                if reported.insert((field, before, after, peers.clone())) {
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
    pub(crate) fn topic(&self) -> String {
        let (base, tail) = family(&self.file).expect("reviewed locale path");
        format!("{base}*/{tail} {} {}", self.kind, self.field)
    }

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
