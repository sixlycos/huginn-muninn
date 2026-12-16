//! One bounded, evidence-backed review of a transition. No graph build,
//! project commands, prompt storage or changes to the verification plan.
use super::*;
use muninn_polyglot::causal::is_test_rel_path;
use muninn_recorder::{cochange::CochangeCache, git_store::read_head_and_branch};
use muninn_rules::local_safety::contains_secret;
use regex::Regex;
use std::sync::{LazyLock, OnceLock};

mod facts;
pub(crate) mod questions;
mod routes;
mod signals;
use crate::memory::patterns::{digest, Index};
use muninn_polyglot::transition::script;
const LIMIT: usize = 8;
const MAX_BYTES: usize = 300 * 1024;

fn safe(rel: &str) -> bool {
    safe_path(rel, false)
}
fn safe_path(rel: &str, snapshot: bool) -> bool {
    rel.len() <= 150
        && rel.bytes().all(|b| {
            b.is_ascii_alphanumeric() || b"._-/".contains(&b) || (snapshot && b"[]()".contains(&b))
        })
        && rel.split('/').all(|p| !p.is_empty() && !p.starts_with('.'))
        && !contains_secret(rel)
}
fn candidate(rel: &str) -> bool {
    allowed(rel, false)
}
// Brackets in a Git-reported filename are literal. Keep the stricter
// grammar for paths extracted from commands, imports and hook patches.
fn allowed(rel: &str, snapshot: bool) -> bool {
    safe_path(rel, snapshot)
        && !is_test_rel_path(rel)
        && !rel.ends_with(".min.js")
        && !rel.ends_with("-lock.json")
        && matches!(
            rel.rsplit_once('.').map(|(_, ext)| ext),
            Some(
                "html"
                    | "htm"
                    | "json"
                    | "ts"
                    | "tsx"
                    | "js"
                    | "jsx"
                    | "mjs"
                    | "cjs"
                    | "mts"
                    | "cts"
                    | "rs"
                    | "py"
                    | "go"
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

struct Related {
    index: Index,
    cache: OnceLock<Option<CochangeCache>>,
}
impl Related {
    fn new(repo: &GitRepoPaths, home: &Path) -> Self {
        Self {
            index: Index::open(repo, home),
            cache: OnceLock::new(),
        }
    }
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
    fn relevant(
        &self,
        repo: &GitRepoPaths,
        rules: &SharedContractManifest,
        file: &str,
        inspect_script: bool,
    ) -> bool {
        if !eligibility::existing_candidate(&repo.repo_top, &repo.repo_top.join(file)) {
            return false;
        }
        (inspect_script && script(file))
            || matches!(
                file.rsplit('.').next(),
                Some("htm" | "html" | "jsx" | "tsx" | "json")
            )
            || self
                .index
                .files()
                .any(|e| e.path == file && !e.tests.is_empty())
            || rules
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
    let mut comparisons: Vec<_> = changes
        .iter()
        .map(|(f, old, new)| facts::Review::inspect(f, old, new))
        .collect();
    facts::peers(repo, &related.index, &mut comparisons);
    related
        .index
        .observe(comparisons.iter().map(facts::Review::observation));
    for (file, old, new) in changes {
        if let Some(note) = broken_rule(rules, file, old, new) {
            return Some(note);
        }
    }
    if let Some(note) = comparisons.iter().find_map(|r| r.local.as_ref()) {
        return Some(note.clone());
    }
    if let Some(note) = routes::message(repo, &comparisons) {
        return Some(note);
    }
    let mut findings = comparisons.iter().filter_map(|v| v.message(&related.index));
    if let Some((learned, first)) = findings.next() {
        return Some(if learned {
            first
        } else {
            findings.find(|v| v.0).map_or(first, |v| v.1)
        });
    }
    let mut remaining = LIMIT;
    for ((file, old, new), comparison) in changes.iter().zip(&comparisons) {
        let mut names = related.tests(repo, file);
        // Add only previously mapped tests for this exact source revision.
        let indexed = related.index.files().find(|e| {
            e.path == *file
                && !e.tests.is_empty()
                && (e.hash == digest(old) || e.hash == digest(new))
        });
        let conventional = names.len();
        if let Some(entry) = indexed {
            for test in entry.tests.keys() {
                if safe(test) && is_test_rel_path(test) && !names.contains(test) {
                    names.push(test.clone());
                }
            }
        }
        let paths: Vec<_> = names.iter().take(remaining).map(String::as_str).collect();
        if paths.is_empty() {
            if let Some(note) = comparison.example_note(std::iter::empty()) {
                return Some(note);
            }
            continue;
        }
        let edge = signals::edge(file, old, new);
        let literals = signals::removed(old, new);
        if comparison.example.is_none() && edge.is_none() && literals.is_empty() {
            continue;
        }
        remaining -= paths.len();
        let mut texts = read(repo, paths);
        texts.retain(|name, text| {
            names[..conventional].contains(name)
                || indexed.is_some_and(|e| e.tests.get(name) == Some(&digest(text)))
        });
        for (test, body) in &texts {
            if let Some(n) = signals::expectation(body, &literals) {
                return Some(format!(
                    "? expectation · {file} lost a literal still asserted at {test}:{n}"
                ));
            }
        }
        if comparison.example.is_some() {
            if let Some(note) = comparison.example_note(texts.values()) {
                return Some(note);
            }
            continue;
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

// If the only edit is to a plain text node, no tag, attribute,
// assertion literal, template expression or field relationship changed.
// The independent locale pass below still evaluates its own criteria.
fn text_only(file: &str, lines: &[&str]) -> bool {
    if !matches!(
        file.rsplit('.').next(),
        Some("html" | "htm" | "jsx" | "tsx")
    ) {
        return false;
    }
    let mut delta = lines.iter().filter(|s| s.starts_with(['+', '-']));
    let (Some(a), Some(b), None) = (delta.next(), delta.next(), delta.next()) else {
        return false;
    };
    fn parts(line: &str) -> Option<(&str, &str)> {
        let (start, end) = line.split_once('>')?;
        let (text, close) = end.split_once('<')?;
        if !close.starts_with('/')
            || !start.contains('<')
            || start.contains("data-")
            || text.is_empty()
            || !text.chars().all(|c| c.is_alphabetic() || c == ' ')
        {
            return None;
        }
        Some((start, close))
    }
    let Some(before) = a.strip_prefix('-').and_then(parts) else {
        return false;
    };
    b.strip_prefix('+').and_then(parts) == Some(before)
}

type Prior<'a> = dyn Fn(&str, &str) -> Option<String> + 'a;

// A literal initializer changed, but the declaration and any consumers did
// not. Still check explicit contracts, indexed expectations and nearby tests.
fn literal_only(lines: &[&str]) -> bool {
    fn declaration(line: &str) -> Option<&str> {
        let (binding, value) = line.split_once('=')?;
        let decl = binding
            .trim()
            .strip_prefix("export ")
            .unwrap_or(binding.trim());
        let id = decl
            .strip_prefix("const ")
            .or_else(|| decl.strip_prefix("let "))?
            .trim();
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            return None;
        }
        let val = value.trim().trim_end_matches(';').trim_end();
        let quote = val.chars().next()?;
        if !matches!(quote, '\'' | '"')
            || val.len() < 2
            || !val.ends_with(quote)
            || val[1..val.len() - 1].contains([quote, '\\'])
        {
            return None;
        }
        Some(binding.trim())
    }
    let mut changes = lines.iter().filter(|l| l.starts_with(['+', '-']));
    let (Some(a), Some(b), None) = (changes.next(), changes.next(), changes.next()) else {
        return false;
    };
    let Some(old) = a.strip_prefix('-').and_then(declaration) else {
        return false;
    };
    b.strip_prefix('+').and_then(declaration) == Some(old)
}

// Only inspect a replaced assertion in a test patch. Avoid a new read or
// parser on ordinary edits, and preserve existing higher priority advice.
fn weakened_test(
    repo: &GitRepoPaths,
    paths: &[&str],
    edits: &BTreeMap<String, Vec<&str>>,
    prior: &Prior<'_>,
) -> Option<String> {
    let files = paths
        .iter()
        .copied()
        .filter(|file| {
            let Some(lines) = edits.get(*file) else {
                return false;
            };
            lines.len() <= 512
                && script(file)
                && is_test_rel_path(file)
                && lines.iter().any(|s| {
                    s.starts_with('-')
                        && s.contains("assert")
                        && (s.contains(".length") || s.contains("Equal(") || s.contains(".equal("))
                })
                && lines.iter().any(|s| {
                    s.starts_with('+')
                        && (s.contains(".every(")
                            || s.contains("Array.isArray(")
                            || s.contains("typeof ")
                            || s.contains("assert.ok("))
                })
                && safe(file)
        })
        .take(2)
        .collect::<Vec<_>>();
    if files.is_empty() {
        return None;
    }
    read(repo, files).into_iter().find_map(|(file, after)| {
        let before = prior(&file, &after)?;
        if before.len() > MAX_BYTES || before.contains('\0') || contains_secret(&before) {
            return None;
        }
        let n = muninn_polyglot::flow::weakened_assertion(Path::new(&file), &before, &after)?;
        Some(format!(
            "? test gap · {file}:{n} · replacement check can pass with an empty result. Verify the expected contents."
        ))
    })
}

pub(super) fn edited(
    repo: &GitRepoPaths,
    home: &Path,
    paths: &[&str],
    edits: Option<&BTreeMap<String, Vec<&str>>>,
    prior: &Prior<'_>,
    check_rules: bool,
    turn: Option<&str>,
) -> Option<String> {
    let pending = turn
        .filter(|_| paths.iter().any(|f| script(f) || f.ends_with(".py")))
        .and_then(|id| questions::pending(repo, home, id))
        .unwrap_or_default();
    // The full recorder already reports project invariants.
    let rules = if check_rules {
        rules(repo)
    } else {
        SharedContractManifest::default()
    };
    let files: Vec<_> = paths
        .iter()
        .copied()
        .filter(|f| candidate(f))
        .filter(|f| {
            edits.is_none_or(|map| {
                map.get(*f).is_some_and(|lines| {
                    let js = script(f);
                    let watch = pending.contains_key(*f)
                        || (turn.is_some() && questions::relevant(f, lines));
                    lines.len() <= 4096
                        && (watch
                            || lines.iter().any(|l| {
                                (js && l.starts_with(['+', '-'])
                                    && (l.contains("const ")
                                        || l.contains("let ")
                                        || l.contains("var ")
                                        || l.contains("function ")
                                        || l.contains("import ")
                                        || l.contains("class ")
                                        || l.contains('`')
                                        || l.contains(".slice(")
                                        || l.contains(".substring(")
                                        || l.contains("JSON.stringify(")
                                        || l.contains("===")
                                        || l.contains("!==")
                                        || l.contains("(null)")
                                        || l.contains("(undefined)")
                                        || l.contains("('')")
                                        || l.contains("(\"\")")
                                        || l.contains(':')))
                                    || (f.ends_with(".json")
                                        && l.starts_with('+')
                                        && l.contains(':'))
                                    || (!rules.invariants.is_empty() && l.starts_with(['+', '-']))
                                    || (l.starts_with('+')
                                        && (l.contains("\\n")
                                            || l.contains("\\t")
                                            || l.contains("data-")
                                            || l.contains("sku")))
                                    || (l.starts_with('-')
                                        && (l.contains(['<', '>', '"', '\''])
                                            || l.contains("||")
                                            || l.contains("??")))
                            }))
                })
            })
        })
        .take(LIMIT)
        .collect();
    let test_gap = || weakened_test(repo, paths, edits?, prior);
    if files.is_empty() {
        return test_gap();
    }
    let related = Related::new(repo, home);
    let files = files
        .into_iter()
        .filter(|f| {
            !rules.invariants.is_empty()
                || related.index.files().any(|e| e.path == *f)
                || !edits
                    .and_then(|m| m.get(*f))
                    .is_some_and(|lines| text_only(f, lines))
        })
        .filter(|f| {
            pending.contains_key(*f)
                || (turn.is_some()
                    && f.ends_with(".py")
                    && edits.is_some_and(|m| {
                        m.get(*f).is_some_and(|lines| questions::relevant(f, lines))
                    }))
                || related.relevant(
                    repo,
                    &rules,
                    f,
                    !edits
                        .and_then(|m| m.get(*f))
                        .is_some_and(|lines| literal_only(lines)),
                )
        })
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
    let note = review(&related, repo, &rules, &changes).or_else(test_gap);
    if let Some(turn) = turn.filter(|_| note.is_none()) {
        questions::track(repo, home, turn, &changes, edits, pending);
    }
    note
}

pub(super) enum CheckResult {
    Review(String),
    Discovery(muninn_polyglot::observation::discovery::Finding),
}

pub(super) fn checked(
    repo: &GitRepoPaths,
    home: &Path,
    scope: Delivery,
    status: &locales::DiffInputs,
) -> Option<CheckResult> {
    let mut files: Vec<_> = status
        .entries
        .split(|b| *b == 0)
        .filter(|e| e.len() > 3)
        .filter(|e| match scope {
            Delivery::Working => &e[..2] == b" M",
            Delivery::Head => matches!(&e[..2], b" M" | b"M " | b"MM"),
            Delivery::Staged => &e[..2] == b"M ",
        })
        .filter_map(|e| std::str::from_utf8(&e[3..]).ok())
        .filter(|f| allowed(f, true))
        .collect();
    if files.is_empty() {
        return None;
    }
    let related = Related::new(repo, home);
    let rules = rules(repo);
    if files.len() > LIMIT {
        files.sort_by_key(|s| (s.matches('/').count(), s.len()));
        let mut seen = BTreeSet::new();
        files.retain(|s| seen.insert(s.rsplit('/').next().unwrap_or(s).to_owned()));
        files.truncate(LIMIT);
    }
    files.retain(|f| {
        f.ends_with(".json") || f.ends_with(".py") || related.relevant(repo, &rules, f, true)
    });
    let texts = read(repo, files);
    let mut previous = BTreeMap::new();
    let mut missing = Vec::new();
    for file in texts.keys() {
        let Some(oid) = status.blobs.get(file) else {
            continue;
        };
        match muninn_recorder::git_store::bounded_loose_blob(repo, oid, MAX_BYTES) {
            Some(raw) => {
                if let Ok(text) = std::str::from_utf8(&raw) {
                    if !text.contains('\0') && !contains_secret(text) {
                        previous.insert(file.clone(), raw);
                    }
                }
            }
            None => missing.push(file.as_str()),
        }
    }
    previous.extend(locales::previous(&repo.repo_top, &missing)?);
    let changes = texts
        .into_iter()
        .filter_map(|(file, after)| {
            let old = String::from_utf8(previous.remove(&file)?).ok()?;
            (old != after).then_some((file, old, after))
        })
        .collect::<Vec<_>>();
    review(&related, repo, &rules, &changes)
        .map(CheckResult::Review)
        .or_else(|| {
            let mut budget = muninn_polyglot::observation::discovery::Budget::default();
            changes.iter().find_map(|(file, old, new)| {
                budget.discover(file, old, new).map(CheckResult::Discovery)
            })
        })
}

// Reuse the verifier's existing per-file graph. A link helps find a test on
// the next edit, but never substitutes for a current successful execution.
pub(crate) fn verification(
    repo: &GitRepoPaths,
    inspected: &[String],
    dirty: &[String],
    evidence: &mut crate::verify::evidence::Evidence,
    preview: bool,
) -> Vec<String> {
    let links = &evidence.test_links;
    let dirty: BTreeSet<_> = dirty.iter().map(String::as_str).collect();
    let roots = inspected
        .iter()
        .filter(|f| allowed(f, true))
        .filter(|f| {
            links.contains_key(*f)
                || script(f)
                || matches!(
                    f.rsplit('.').next(),
                    Some("htm" | "html" | "json" | "jsx" | "tsx" | "py")
                )
        })
        .take(LIMIT)
        .map(String::as_str)
        .collect::<Vec<_>>();
    if roots.is_empty() {
        return Vec::new();
    }
    let home = muninn_protocol::resolve_muninn_home();
    let index = Index::open(repo, &home);
    if !index.enabled() && !roots.iter().any(|f| dirty.contains(f)) {
        return vec![];
    }
    let mut paths = roots.clone();
    for f in &roots {
        if (preview || !index.enabled()) && !dirty.contains(f) {
            continue;
        }
        if let Some(tests) = links.get(*f) {
            for t in tests
                .iter()
                .filter(|s| safe(s) && is_test_rel_path(s))
                .take(3)
            {
                if paths.len() < LIMIT * 2 && !paths.contains(&t.as_str()) {
                    paths.push(t);
                }
            }
        }
    }
    let mut input = read(repo, paths);
    let changed: Vec<_> = roots
        .iter()
        .copied()
        .filter(|f| input.contains_key(*f) && dirty.contains(f))
        .collect();
    let previous = locales::previous(&repo.repo_top, &changed).unwrap_or_default();
    let mut reviews = Vec::new();
    let mut test_budget = LIMIT;
    let mut transfers = questions::links::Links::default();
    let mut budget = muninn_polyglot::observation::discovery::Budget::default();
    let mut deltas = Vec::new();
    for file in roots {
        let Some(new) = input.get(file) else { continue };
        let old = previous
            .get(file)
            .and_then(|b| std::str::from_utf8(b).ok())
            .unwrap_or("");
        let mut r = facts::Review::inspect(file, old, new);
        let count = evidence.change_points.len();
        let fact = budget.inspect(file, old, new, Some(&mut evidence.change_points));
        if fact.is_some() || count != evidence.change_points.len() {
            evidence.observation_inputs.insert(file.into(), digest(new));
        }
        evidence.discoveries.extend(fact);
        let questions = muninn_polyglot::observation::changed(Path::new(file), old, new);
        if !questions.is_empty() {
            evidence.observation_inputs.insert(file.into(), digest(new));
            transfers.add(file, file, new, &questions);
        }
        evidence
            .questions
            .extend(questions.iter().enumerate().map(|(slot, q)| {
                crate::verify::evidence::ReviewPoint {
                    source: file.into(),
                    line: q.line,
                    subject: q.subject,
                    slot,
                }
            }));
        if let Some(tests) = links.get(file) {
            for t in tests {
                if let Some(raw) = input.get(t).filter(|_| is_test_rel_path(t)) {
                    if !questions.is_empty() {
                        evidence.observation_inputs.insert(t.clone(), digest(raw));
                        transfers.add(file, t, raw, &questions);
                        crate::verify::evidence::observe(
                            &mut evidence.observations,
                            file,
                            &questions,
                            t,
                            raw,
                        );
                    }
                    r.entry.tests.insert(t.clone(), digest(raw));
                }
            }
        }
        if !questions.is_empty() {
            deltas.push((file, old, questions));
        }
        if r.example.is_some() {
            let mut names: Vec<_> = links
                .get(file)
                .into_iter()
                .flatten()
                .filter(|t| safe(t) && is_test_rel_path(t))
                .cloned()
                .collect();
            names.extend(test_paths(file, None).into_iter().filter(|t| {
                safe(t) && eligibility::existing_candidate(&repo.repo_top, &repo.repo_top.join(t))
            }));
            let mut seen = BTreeSet::new();
            names.retain(|t| seen.insert(t.clone()));
            names.truncate(test_budget);
            test_budget -= names.len();
            let extra = read(
                repo,
                names
                    .iter()
                    .filter(|t| !input.contains_key(*t))
                    .map(String::as_str)
                    .collect(),
            );
            r.local = r.example_note(
                names
                    .iter()
                    .filter_map(|n| input.get(n).or_else(|| extra.get(n))),
            );
        }
        reviews.push(r);
    }
    transfers.load(repo, &mut input, 4);
    for (file, old, delta) in deltas {
        if !transfers.tracks(file) {
            continue;
        }
        let Some(before) = muninn_polyglot::observation::inventory(Path::new(file), old) else {
            continue;
        };
        for link in transfers.compare(file, &before, &delta, &input) {
            for path in [&link.producer, &link.consumer, &link.via]
                .into_iter()
                .chain(link.through.iter().map(|step| &step.file))
            {
                evidence
                    .observation_inputs
                    .insert(path.clone(), digest(&input[path]));
            }
            if !evidence.static_links.contains(&link) {
                evidence.static_links.push(link);
            }
        }
    }
    facts::peers(repo, &index, &mut reviews);
    if !preview {
        index.observe(reviews.iter().map(facts::Review::observation));
    }
    routes::message(repo, &reviews)
        .into_iter()
        .chain(reviews.iter().filter_map(|r| {
            r.local
                .clone()
                .or_else(|| r.message(&index).map(|(_, note)| note))
        }))
        .collect()
}

// Test code and other editors can change either side during verification.
// Drop uncertain associations without changing any test receipt.
pub(crate) fn revalidate(repo: &GitRepoPaths, evidence: &mut crate::verify::evidence::Evidence) {
    let inputs = std::mem::take(&mut evidence.observation_inputs);
    if inputs.is_empty() {
        return;
    }
    let current = read(repo, inputs.keys().map(String::as_str).collect());
    let unchanged = |path: &str| {
        current
            .get(path)
            .is_some_and(|text| inputs.get(path) == Some(&digest(text)))
    };
    evidence.change_points.retain(|v| unchanged(&v.source));
    evidence.discoveries.retain(|v| unchanged(&v.source));
    evidence.questions.retain(|q| unchanged(&q.source));
    evidence.static_links.retain(|l| {
        unchanged(&l.producer)
            && unchanged(&l.consumer)
            && unchanged(&l.via)
            && l.through.iter().all(|s| unchanged(&s.file))
    });
    evidence
        .observations
        .retain(|s| unchanged(&s.source) && unchanged(&s.test));
}
