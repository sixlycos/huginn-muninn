//! One bounded, evidence-backed review of a transition. No graph build,
//! project commands, prompt storage or changes to the verification plan.
use super::*;
use muninn_polyglot::causal::is_test_rel_path;
use muninn_recorder::{cochange::CochangeCache, git_store::read_head_and_branch};
use muninn_rules::local_safety::contains_secret;
use regex::Regex;
use std::sync::{LazyLock, OnceLock};

mod signals;
const LIMIT: usize = 8;
const MAX_BYTES: usize = 300 * 1024;

fn safe(rel: &str) -> bool {
    rel.len() <= 150
        && rel
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-/".contains(&b))
        && rel.split('/').all(|p| !p.is_empty() && !p.starts_with('.'))
        && !contains_secret(rel)
}
fn candidate(rel: &str) -> bool {
    safe(rel)
        && !is_test_rel_path(rel)
        && !rel.ends_with(".min.js")
        && !rel.ends_with("-lock.json")
        && matches!(
            rel.rsplit_once('.').map(|(_, ext)| ext),
            Some(
                "html" | "htm" | "json" | "ts" | "tsx" | "js" | "jsx" | "mjs" | "rs" | "py" | "go"
            )
        )
}

fn read(repo: &GitRepoPaths, files: Vec<&str>) -> BTreeMap<String, String> {
    let paths = files.into_iter().map(|f| repo.repo_top.join(f)).collect();
    eligibility::eligible_texts(repo, paths)
        .filter_map(|(p, text)| Some((repo_relative_path(repo, &p), text?)))
        .collect()
}

// Existing rules are authoritative. A positive baseline and a new failure
// are both necessary. Do not send rule bodies, regexes or source excerpts.
fn broken_rule(
    manifest: &SharedContractManifest,
    file: &str,
    old: &str,
    new: &str,
) -> Option<String> {
    for rule in &manifest.invariants {
        if !anchor_matches_any_path(&rule.anchor, &[file.to_string()]) {
            continue;
        }
        let lost = rule
            .must_contain
            .iter()
            .any(|v| old.contains(v) && !new.contains(v));
        let added = rule
            .must_not_contain
            .iter()
            .any(|v| !old.contains(v) && new.contains(v));
        let forbidden = rule
            .forbid_regex
            .as_ref()
            .and_then(|v| Regex::new(v).ok())
            .is_some_and(|r| !r.is_match(old) && r.is_match(new));
        if lost || added || forbidden {
            return Some(format!("? project invariant · {file} · review {}", rule.id));
        }
    }
    None
}

// Only consult an existing cache for the current commit. History suggests
// where to look, never what to assert or what to execute.
fn history(repo: &GitRepoPaths) -> Option<CochangeCache> {
    let path = CochangeCache::path(repo);
    let dir = path.parent()?;
    if !dir.symlink_metadata().ok()?.is_dir() {
        return None;
    }
    let meta = path.symlink_metadata().ok()?;
    if !meta.is_file() || meta.len() > 1024 * 1024 {
        return None;
    }
    let cache = CochangeCache::load(repo)?;
    (cache.head_oid == read_head_and_branch(repo).0?).then_some(cache)
}

fn test_paths(file: &str, cache: Option<&CochangeCache>) -> Vec<String> {
    let (base, ext) = file.rsplit_once('.').unwrap();
    let name = base.rsplit('/').next().unwrap();
    let mut paths = Vec::new();
    if let Some(links) = cache.and_then(|c| c.partners.get(file)) {
        paths.extend(
            links
                .iter()
                .filter(|f| safe(f) && is_test_rel_path(f))
                .take(2)
                .cloned(),
        );
    }
    let dir = &base[..base.len() - name.len()];
    match ext {
        "py" => paths.extend([
            format!("{dir}test_{name}.py"),
            format!("{base}_test.py"),
            format!("tests/test_{name}.py"),
        ]),
        "go" => paths.push(format!("{base}_test.go")),
        "rs" => paths.push(format!("tests/{name}.rs")),
        _ => {
            let lang = match ext {
                "tsx" | "ts" => "ts",
                "js" | "jsx" => "js",
                "mjs" => "mjs",
                _ => "ts",
            };
            for suffix in ["test", "spec"] {
                paths.push(format!("{base}.{suffix}.{lang}"));
                paths.push(format!("{dir}__tests__/{name}.{suffix}.{lang}"));
                paths.push(format!("tests/{name}.{suffix}.{lang}"));
                if ext != lang && matches!(ext, "jsx" | "tsx") {
                    paths.push(format!("{base}.{suffix}.{ext}"))
                }
            }
        }
    }
    paths
}

#[derive(Default)]
struct Related {
    cache: OnceLock<Option<CochangeCache>>,
}
impl Related {
    fn tests(&self, repo: &GitRepoPaths, file: &str) -> Vec<String> {
        let known = self.cache.get_or_init(|| history(repo));
        let mut seen = BTreeSet::new();
        test_paths(file, known.as_ref())
            .into_iter()
            .filter(|n| {
                safe(n)
                    && seen.insert(n.clone())
                    && eligibility::existing_candidate(&repo.repo_top, &repo.repo_top.join(n))
            })
            .collect()
    }
    fn relevant(&self, repo: &GitRepoPaths, rules: &SharedContractManifest, file: &str) -> bool {
        if !eligibility::existing_candidate(&repo.repo_top, &repo.repo_top.join(file)) {
            return false;
        }
        matches!(
            file.rsplit('.').next(),
            Some("htm" | "html" | "jsx" | "tsx" | "json")
        ) || rules
            .invariants
            .iter()
            .any(|r| anchor_matches_any_path(&r.anchor, &[file.to_owned()]))
            || !self.tests(repo, file).is_empty()
    }
}

fn review(
    related: &Related,
    repo: &GitRepoPaths,
    rules: &SharedContractManifest,
    changes: &[(String, String, String)],
) -> Option<String> {
    for (file, old, new) in changes {
        if let Some(note) = broken_rule(rules, file, old, new) {
            return Some(note);
        }
    }
    for (file, old, new) in changes {
        if let Some(note) = signals::structure(file, old, new) {
            return Some(format!("? structure · {file} · {note}"));
        }
    }
    let mut remaining = LIMIT;
    for (file, old, new) in changes {
        let names = related.tests(repo, file);
        let paths: Vec<_> = names.iter().take(remaining).map(String::as_str).collect();
        if paths.is_empty() {
            continue;
        }
        let edge = signals::edge(file, old, new);
        let literals = signals::removed(old, new);
        if edge.is_none() && literals.is_empty() {
            continue;
        }
        remaining -= paths.len();
        let texts = read(repo, paths);
        for (test, body) in &texts {
            if let Some(n) = signals::expectation(body, &literals) {
                return Some(format!(
                    "? expectation · {file} lost a literal still asserted at {test}:{n}"
                ));
            }
        }
        if let Some((line, kind)) = edge {
            // A changed test may already cover this case. Do not imply we ran it.
            let paths: Vec<_> = texts.keys().map(String::as_str).collect();
            let prior = locales::previous(&repo.repo_top, &paths)?;
            if let Some((test, _)) = texts.first_key_value() {
                if texts
                    .iter()
                    .all(|(test, text)| prior.get(test).is_some_and(|old| old == text.as_bytes()))
                {
                    return Some(format!(
                        "? boundary · {file}:{line} · {kind} · review {test}"
                    ));
                }
            }
        }
        if remaining == 0 {
            break;
        }
    }
    None
}

fn rules(repo: &GitRepoPaths) -> SharedContractManifest {
    SharedContractManifest::load(&repo.repo_top).unwrap_or_default()
}

type Prior<'a> = dyn Fn(&str, &str) -> Option<String> + 'a;

pub(super) fn edited(
    repo: &GitRepoPaths,
    paths: &[&str],
    edits: Option<&BTreeMap<String, Vec<&str>>>,
    prior: &Prior<'_>,
    check_rules: bool,
) -> Option<String> {
    // The full recorder already reports project invariants.
    let rules = if check_rules {
        rules(repo)
    } else {
        SharedContractManifest::default()
    };
    let related = Related::default();
    let files: Vec<_> = paths
        .iter()
        .copied()
        .filter(|f| candidate(f))
        .filter(|f| {
            edits.is_none_or(|map| {
                map.get(*f).is_some_and(|lines| {
                    lines.len() <= 4096
                        && lines.iter().any(|l| {
                            (!rules.invariants.is_empty() && l.starts_with(['+', '-']))
                                || (l.starts_with('-')
                                    && (l.contains(['<', '>', '"', '\''])
                                        || l.contains("||")
                                        || l.contains("??")))
                        })
                })
            })
        })
        .take(LIMIT + 1)
        .collect();
    if files.is_empty() || files.len() > LIMIT {
        return None;
    }
    let files = files
        .into_iter()
        .filter(|f| related.relevant(repo, &rules, f))
        .collect();
    let changes: Vec<_> = read(repo, files)
        .into_iter()
        .filter_map(|(file, after)| {
            let old = prior(&file, &after)?;
            (old != after
                && old.len() <= MAX_BYTES
                && !old.contains('\0')
                && !contains_secret(&old))
            .then_some((file, old, after))
        })
        .collect();
    review(&related, repo, &rules, &changes)
}

#[derive(Default)]
pub(super) struct Check {
    pub(super) hint: Option<String>,
    pub(super) requests: Vec<handoff::Request>,
}

pub(super) fn checked(
    repo: &GitRepoPaths,
    head: bool,
    status: &[u8],
    independent: bool,
) -> Option<Check> {
    let entries = || {
        status
            .split(|b| *b == 0)
            .filter(|e| e.len() > 3)
            .filter(|e| &e[..2] == b" M" || (head && matches!(&e[..2], b"M " | b"MM")))
            .filter_map(|e| std::str::from_utf8(&e[3..]).ok())
    };
    let mut files: Vec<_> = entries().filter(|f| candidate(f)).collect();
    let broad = files.len() > LIMIT;
    if files.is_empty() || (broad && !independent) {
        return None;
    }
    if broad {
        // Do not sample across arbitrary large diffs. Prefer an entry file
        // for each repeated basename, then stop at the normal file budget.
        files.sort_by_key(|s| (s.matches('/').count(), s.len()));
        let mut seen = BTreeSet::new();
        files.retain(|s| seen.insert(s.rsplit('/').next().unwrap_or(s).to_owned()));
        files.truncate(LIMIT);
    }
    let related = Related::default();
    let rules = rules(repo);
    if !independent {
        files.retain(|f| related.relevant(repo, &rules, f));
    }
    let texts = read(repo, files);
    let mut previous = locales::previous(
        &repo.repo_top,
        &texts.keys().map(String::as_str).collect::<Vec<_>>(),
    )?;
    let changes: Vec<_> = texts
        .into_iter()
        .filter_map(|(file, after)| {
            let old = String::from_utf8(previous.remove(&file)?).ok()?;
            (old != after && !old.contains('\0') && !contains_secret(&old))
                .then_some((file, old, after))
        })
        .collect();
    let hint = if broad {
        None
    } else {
        review(&related, repo, &rules, &changes)
    };
    let requests = if independent && hint.is_none() {
        let changed_tests: BTreeSet<_> = status
            .split(|b| *b == 0)
            .filter(|e| e.len() > 3)
            .filter(|e| {
                &e[..2] == b" M" || (head && matches!(&e[..2], b"M " | b"MM" | b"A " | b"AM"))
            })
            .filter_map(|e| std::str::from_utf8(&e[3..]).ok())
            .filter(|s| is_test_rel_path(s))
            .collect();
        handoff::Request::select(&changes, |f| {
            !changed_tests.is_empty()
                && related
                    .tests(repo, f)
                    .iter()
                    .any(|t| changed_tests.contains(t.as_str()))
        })
    } else {
        vec![]
    };
    Some(Check { hint, requests })
}
