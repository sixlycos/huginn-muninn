//! Static sibling routes only. Require the old destination to be an
//! unchanged tracked page, not just a similar-looking URL.
use super::*;

fn stem(path: &str) -> &str {
    let path = path.trim_end_matches('/');
    path.strip_suffix(".html")
        .or_else(|| path.strip_suffix(".htm"))
        .unwrap_or(path)
}
fn route(file: &str, href: &str) -> Option<String> {
    let href = href.split(['?', '#']).next()?;
    if href.is_empty() || href.starts_with("//") || href.contains([':', '%', '\\']) {
        return None;
    }
    let mut parts: Vec<_> = if href.starts_with('/') {
        Vec::new()
    } else {
        let mut fields: Vec<_> = file.split('/').collect();
        fields.pop();
        fields
    };
    for part in stem(href).split('/') {
        match part {
            "" | "." => (),
            ".." => {
                parts.pop()?;
            }
            _ => parts.push(part),
        }
    }
    let (name, parents) = parts.split_last()?;
    let parent = parents.last()?;
    // Only compare neighboring directories. Preserve any site/language
    // prefix, so a locale switcher cannot masquerade as a lost content link.
    let (dir, source) = file.rsplit_once('/')?;
    if *name != stem(source)
        || matches!(*name, "index" | "default")
        || parent == &dir.rsplit('/').next()?
    {
        return None;
    }
    if href.starts_with('/') && parents.len() > 1 {
        let prefix = parents[..parents.len() - 1].join("/");
        let base = dir.rsplit_once('/')?.0;
        if base != prefix && !base.ends_with(&format!("/{prefix}")) {
            return None;
        }
    }
    let base = dir
        .rsplit_once('/')
        .map_or("", |(p, _)| &dir[..p.len() + 1]);
    if !href.starts_with('/') && format!("{base}{parent}/{name}") != parts.join("/") {
        return None;
    }
    let dest = format!("{base}{parent}/{source}");
    safe(&dest).then_some(dest)
}

pub(super) fn lost(file: &str, before: &BTreeSet<String>, after: &BTreeSet<String>) -> Vec<String> {
    if !matches!(file.rsplit('.').next(), Some("htm" | "html")) {
        return vec![];
    }
    let normalize = |hrefs: &BTreeSet<String>| {
        hrefs
            .iter()
            .filter_map(|v| route(file, v))
            .collect::<BTreeSet<_>>()
    };
    let mut current = normalize(after);
    // Rewriting to an absolute URL can retain the same page. Without a
    // trusted site origin we cannot prove that the destination was lost.
    for href in after {
        if let Some(rest) = href
            .strip_prefix("https://")
            .or_else(|| href.strip_prefix("http://"))
            .or_else(|| href.strip_prefix("//"))
        {
            if let Some(at) = rest.find('/') {
                current.extend(route(file, &rest[at..]));
            }
        }
    }
    normalize(before)
        .difference(&current)
        .take(2)
        .cloned()
        .collect()
}

pub(super) fn message(repo: &GitRepoPaths, reviews: &[facts::Review]) -> Option<String> {
    let pairs: Vec<_> = reviews
        .iter()
        .flat_map(|v| v.lost.iter().map(|p| (v.entry.path.as_str(), p.as_str())))
        .take(LIMIT)
        .collect();
    if pairs.is_empty() {
        return None;
    }
    let targets: Vec<_> = pairs
        .iter()
        .map(|(_, dest)| *dest)
        .filter(|dest| eligibility::existing_candidate(&repo.repo_top, &repo.repo_top.join(dest)))
        .collect();
    let files = read(repo, targets);
    let paths: Vec<_> = files.keys().map(String::as_str).collect();
    let old = locales::previous(&repo.repo_top, &paths)?;
    let mut confirmed = pairs.into_iter().filter(|(_, dest)| {
        let Some(contents) = files.get(*dest) else {
            return false;
        };
        if contents.trim().is_empty() || old.get(*dest).is_none_or(|s| s != contents.as_bytes()) {
            return false;
        }
        let body = contents.to_ascii_lowercase();
        !(body.contains("http-equiv") && body.contains("refresh")
            || body.contains("location.replace(")
            || body.contains("location.href")
            || body.contains("location.assign("))
    });
    let (source, dest) = confirmed.next()?;
    let n = 1 + confirmed.count();
    let label = if n == 1 {
        "cross-page link"
    } else {
        "cross-page links"
    };
    Some(format!(
        "? structure · {n} {label} removed · {source} → {dest} · destination unchanged"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn route_equivalence_is_scoped_to_an_adjacent_directory() {
        let src = "web/fr/news/fox.html";
        let dest = "web/fr/tags/fox.html";
        for value in ["/fr/tags/fox", "../tags/fox.html", "/fr/tags/fox/?q=1#use"] {
            assert_eq!(route(src, value).as_deref(), Some(dest), "{value}");
        }
        for value in [
            "//invalid.test/tags/fox",
            "https://invalid.test/tags/fox",
            "/en/tags/fox",
            "/fr/news/fox",
            "/fr/tags/other",
            "../../escape/fox",
            "/fr/%2e%2e/fox",
        ] {
            assert_eq!(route(src, value), None, "{value}");
        }
        assert_eq!(route("web/news/index.html", "/tags/index"), None);
    }
}
