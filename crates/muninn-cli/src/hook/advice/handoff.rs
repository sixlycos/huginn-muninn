//! Independent review is a host action. The hook cannot grant delegation,
//! select a provider, or mistake requesting a review for having received one.
use super::*;
use std::collections::HashSet;

pub(super) struct Request {
    file: String,
    risk: &'static str,
    key: String,
    line: usize,
}

pub(in crate::hook) fn main_agent(p: &Value) -> bool {
    ["agent_id", "agent_type", "parent_thread_id", "subagent_id"]
        .iter()
        .all(|k| p[*k].is_null())
        && p["is_subagent"] != true
        && p["tool_target_is_remote"].as_bool() != Some(true)
}

fn meaningful(line: &str) -> bool {
    let s = line.trim();
    !["//", "#", "/*", "*", "<!--"]
        .iter()
        .any(|p| s.starts_with(p))
        && s.chars().any(char::is_alphanumeric)
}

// Ignore moves and isolated copy edits. Inspect only changed lines, not
// control flow elsewhere in a large file. No source enters the handoff.
fn code_shape(line: &str) -> String {
    let mut result = String::new();
    let mut quote = None;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            if c == q {
                quote = None;
            } else if c == '\\' {
                chars.next();
            }
        } else if c == '/' && chars.peek() == Some(&'/') || c == '#' {
            break;
        } else if matches!(c, '\'' | '"' | '\x60') {
            quote = Some(c);
            result.push_str(" STRING ");
        } else {
            result.push(c);
        }
    }
    result.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn risk(file: &str, old: &str, new: &str) -> Option<(&'static str, usize)> {
    let page = file.ends_with(".html") || file.ends_with(".htm");
    if file.ends_with(".json") || old.trim().is_empty() || new.trim().is_empty() {
        return None;
    }
    let before: HashSet<_> = old
        .lines()
        .map(str::trim)
        .filter(|s| meaningful(s))
        .collect();
    let after: HashSet<_> = new
        .lines()
        .map(str::trim)
        .filter(|s| meaningful(s))
        .collect();
    let removed = before.difference(&after);
    let added = after.difference(&before);
    let count = removed.clone().count() + added.clone().count();
    if count < 3 {
        return None;
    }
    let line = new
        .lines()
        .position(|s| meaningful(s) && !before.contains(s.trim()))?
        + 1;

    if page {
        // Parallel representations (e.g. links and sections, metadata and
        // visible content) can disagree even when each is valid separately.
        let mut surfaces = 0u8;
        for s in removed.chain(added) {
            for tag in s.split('<').skip(1) {
                surfaces |= match tag.split([' ', '\t', '>', '/']).next()? {
                    "meta" | "title" => 1,
                    "script" if tag.contains("application/ld+json") => 1,
                    "h1" | "h2" | "h3" => 2,
                    "a" | "nav" | "label" => 4,
                    "p" | "td" | "li" => 8,
                    "form" | "input" | "button" => 16,
                    _ => 0,
                };
            }
        }
        return (surfaces.count_ones() >= 2).then_some(("surfaces", line));
    }
    let (mut decisions, mut effects, mut interface) = (0, 0, 0);
    let a: HashSet<_> = removed.map(|s| code_shape(s)).collect();
    let b: HashSet<_> = added.map(|s| code_shape(s)).collect();
    let delta = a.symmetric_difference(&b);
    let count = delta.clone().count();
    if count < 3 {
        return None;
    }
    for s in delta {
        let words = s.split(|c: char| !c.is_ascii_alphanumeric() && c != '_');
        let mut branch = false;
        let mut action = false;
        let mut api = false;
        for w in words {
            branch |= matches!(
                w,
                "if" | "else" | "match" | "switch" | "case" | "except" | "catch" | "while"
            );
            action |= matches!(
                w,
                "return" | "yield" | "throw" | "raise" | "await" | "break" | "continue"
            );
            api |= matches!(w, "export" | "pub" | "def" | "func" | "import" | "require");
        }
        decisions +=
            usize::from(branch || s.contains(" ? ") || s.contains("&&") || s.contains("||"));
        effects += usize::from(action);
        interface += usize::from(api);
    }
    if decisions >= 2 && effects >= 1 {
        Some(("branches", line))
    } else if interface >= 1 && effects >= 2 && count >= 6 {
        Some(("interface", line))
    } else {
        None
    }
}

impl Request {
    pub(super) fn select<'a>(
        changes: &'a [(String, String, String)],
        mut paired: impl FnMut(&'a str) -> bool,
    ) -> Vec<Self> {
        changes
            .iter()
            .filter_map(|(file, old, new)| {
                let (risk, line) = risk(file, old, new)?;
                if paired(file) {
                    return None;
                }
                let mut key = blake3::Hasher::new();
                for value in ["independent-review/v1", file, old, new] {
                    for line in value.lines().map(str::trim).filter(|s| meaningful(s)) {
                        key.update(line.as_bytes());
                        key.update(&[0]);
                    }
                    key.update(&[0xff]);
                }
                Some(Self {
                    file: file.clone(),
                    risk,
                    key: key.finalize().to_hex().to_string(),
                    line,
                })
            })
            .collect()
    }

    pub(super) fn issue(requests: Vec<Self>, repo: &GitRepoPaths, home: &Path) -> Option<String> {
        if requests.is_empty() {
            return None;
        }
        // An approved workflow has priority. A changed test or an approval
        // suppresses speculative delegation, neither counts as a passing run.
        let watched = memory::auto::watched(repo, home).ok()?;
        let mut notes = Vec::new();
        let mut keys = Vec::new();
        for Self {
            file,
            risk,
            key,
            line,
        } in requests
        {
            if watched.contains(&file) {
                continue;
            }
            let note=format!(
                "HM-REVIEW/1 {} {risk} {file}:{line}\n\
                 If authorized and no current targeted check or review covers this change, \
                 delegate one fresh read-only review of this diff against the task. \
                 No project execution, network, writes or delegation by the reviewer. \
                 Return one concrete missed case with evidence or none. Verify before fixing. Otherwise skip.",
                &key[..24]
            );
            if !muninn_rules::local_safety::contains_secret(&note) {
                notes.push(note);
                keys.push(key);
            }
        }
        let index = memory::auto::turn::claim_review(repo, home, &keys)?;
        notes.into_iter().nth(index)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_only_and_head_only_do_not_request_delegation() {
        assert!(risk(
            "src/lib.ts",
            "if (!ok) return 'Old';\nreturn 'Yes';",
            "if (!ok) return 'Other';\nreturn 'No';"
        )
        .is_none());
        assert!(risk(
            "a.html",
            "<link href='x'>\n<title>before</title>",
            "<link href='y'>\n<title>after</title>"
        )
        .is_none());
        assert!(risk(
            "a.html",
            "<h1>One</h1>\n<p>Old</p>",
            "<h1>Two</h1>\n<p>New</p>"
        )
        .is_some());
    }
}
