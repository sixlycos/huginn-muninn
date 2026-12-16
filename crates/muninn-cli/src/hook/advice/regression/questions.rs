//! Transient questions belong to a worktree and turn, never to a user profile.
//! Nothing here schedules work or contributes a verification proof.
use super::*;
use crate::memory::{auto, patterns};
use crate::verify::evidence::observe;
use muninn_polyglot::observation::{difference, inventory, Question, Subject};
use std::collections::VecDeque;

pub(super) mod links;
mod plan;
use plan::{Check, Scope};

const FILE: &str = "questions-v1.json";
const AGE: i64 = 2 * 60 * 60;
#[derive(Serialize, Deserialize)]
pub(super) struct Pending {
    turn: String,
    at: i64,
    file: String,
    revision: u64,
    baseline: Vec<Question>,
    questions: Vec<Question>,
    // Suppress redundant advice when the agent already targeted this slot.
    // A planned comparison can quiet advice, never count as a pass.
    addressed: Vec<Focus>,
    #[serde(default, skip_serializing_if = "Boundaries::empty")]
    boundaries: Boundaries,
}

#[derive(Serialize, Deserialize, PartialEq, Clone)]
struct Focus {
    slot: usize,
    test: Option<(String, u64)>,
    // A composed assertion covers only this exact peer revision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    peer: Option<u64>,
}
type Queue = VecDeque<Pending>;
pub(super) type Tracking = BTreeMap<String, Pending>;

pub(super) fn pending(repo: &GitRepoPaths, home: &Path, turn: &str) -> Option<Tracking> {
    let dir = directory(repo, home)?;
    let queue: Queue = patterns::load(&dir, FILE)?;
    let now = Utc::now().timestamp();
    Some(
        queue
            .into_iter()
            .filter(|r| r.turn == turn && (0..AGE).contains(&now.saturating_sub(r.at)))
            .map(|r| (r.file.clone(), r))
            .collect(),
    )
}

fn directory(repo: &GitRepoPaths, home: &Path) -> Option<PathBuf> {
    let dir = auto::directory(repo, home).ok()?;
    for path in [&dir, &home.join("auto-v2")] {
        if path.symlink_metadata().is_ok_and(|m| !m.is_dir()) {
            return None;
        }
    }
    Some(dir)
}

pub(super) fn relevant(file: &str, lines: &[&str]) -> bool {
    (script(file) || file.ends_with(".py"))
        && lines.iter().filter_map(|l| l.strip_prefix('+')).any(|l| {
            ((l.contains("==") || l.contains("!=")) && l.contains(['.', '['])) || l.contains(':')
        })
}

pub(super) fn track(
    repo: &GitRepoPaths,
    home: &Path,
    turn: &str,
    changes: &[(String, String, String)],
    edits: Option<&BTreeMap<String, Vec<&str>>>,
    mut previous: Tracking,
) {
    let now = Utc::now().timestamp();
    let mut rows = Vec::new();
    for (file, old, new) in changes
        .iter()
        .filter(|(f, _, _)| script(f) || f.ends_with(".py"))
        .take(4)
    {
        let prior = previous.remove(file).filter(|r| r.revision == digest(old));
        if prior.is_none()
            && edits.is_some_and(|m| !m.get(file).is_some_and(|lines| relevant(file, lines)))
        {
            continue;
        }
        let Some(after) = inventory(Path::new(file), new) else {
            continue;
        };
        if after.is_empty() && prior.is_none() {
            continue;
        }
        let had_prior = prior.is_some();
        let Some(baseline) = prior
            .map(|r| r.baseline)
            .or_else(|| inventory(Path::new(file), old))
        else {
            continue;
        };
        let questions = difference(&baseline, after);
        if !questions.is_empty() || had_prior {
            rows.push(Pending {
                turn: turn.to_owned(),
                at: now,
                file: file.clone(),
                revision: digest(new),
                questions,
                baseline,
                addressed: vec![],
                boundaries: Boundaries::default(),
            });
        }
    }
    if rows.is_empty() {
        return;
    }
    let Some(dir) = directory(repo, home) else {
        return;
    };
    patterns::update(&dir, FILE, |queue: &mut Queue| {
        queue.retain(|r| (0..AGE).contains(&(now.saturating_sub(r.at))));
        for item in rows {
            if queue
                .iter()
                .any(|r| r.turn == turn && r.file == item.file && r.revision == item.revision)
            {
                continue;
            }
            queue.retain(|r| r.turn != turn || r.file != item.file);
            if !item.questions.is_empty() {
                queue.push_back(item);
            }
        }
        while queue.len() > 24 {
            queue.pop_front();
        }
    });
}

pub(crate) fn finish(repo: &GitRepoPaths, home: &Path, turn: &str) {
    if let Some(dir) = directory(repo, home).filter(|d| d.join(FILE).is_file()) {
        patterns::update(&dir, FILE, |q: &mut Queue| q.retain(|r| r.turn != turn));
    }
}

// Two independent kinds of intent, scoped to an exact source revision.
// Repeating the same check never strengthens the signal.
#[derive(Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Boundaries {
    targeted: bool,
    delivery: bool,
}

impl Boundaries {
    fn empty(&self) -> bool {
        !self.targeted && !self.delivery
    }
    fn merge(&mut self, other: Self) {
        self.targeted |= other.targeted;
        self.delivery |= other.delivery;
    }
}

#[derive(PartialEq)]
struct Update {
    file: String,
    revision: u64,
    boundaries: Boundaries,
    focus: Vec<Focus>,
}

// For a wrapped command keep the candidate in memory until the real result.
// Re-read both sides before emitting. A native pre-hook describes intent only.
#[derive(PartialEq)]
pub(crate) struct Candidate {
    fingerprint: Vec<(String, u64)>,
    detail: Option<String>,
    updates: Vec<Update>,
}

pub(crate) fn inspect(
    repo: &GitRepoPaths,
    home: &Path,
    turn: &str,
    cmd: &str,
) -> Option<Candidate> {
    examine(repo, home, turn, &plan::parse(cmd)?, None)
}

pub(in crate::hook::advice) fn delivery_check(
    repo: &GitRepoPaths,
    home: &Path,
    turn: &str,
    entries: &[u8],
    scope: Delivery,
) -> Option<String> {
    examine(
        repo,
        home,
        turn,
        &[Check::Delivery(scope, vec![])],
        Some(entries),
    )?
    .deliver(repo, home, turn, false)
}

fn examine(
    repo: &GitRepoPaths,
    home: &Path,
    turn: &str,
    checks: &[Check<'_>],
    entries: Option<&[u8]>,
) -> Option<Candidate> {
    let dir = directory(repo, home)?;
    let now = Utc::now().timestamp();
    let queue: Queue = patterns::load(&dir, FILE)?;
    let pending = queue.iter().rev().filter(|r| {
        r.turn == turn
            && (0..AGE).contains(&now.saturating_sub(r.at))
            && candidate(&r.file)
            && (1..=8).contains(&r.questions.len())
    });
    // Defer Git until at least one tracked file is in the requested scope.
    let status = if entries.is_none() && pending.clone().any(|r| {
        checks.iter().any(|c| matches!(c, Check::Delivery(_, paths) if paths.is_empty() || paths.contains(&r.file.as_str())))
    }) {
        locales::diff_candidates(&repo.repo_top)
    } else { None };
    let entries = entries
        .or_else(|| status.as_ref().map(|s| s.entries.as_slice()))
        .unwrap_or_default();
    // A named downstream syntax check may be the only reference to an
    // upstream edit. Consult only the named source. Never search for callers.
    let mut rows = pending
        .clone()
        .filter_map(|r| Some((r, Scope::for_file(&r.file, checks, entries)?)))
        .take(4)
        .collect::<Vec<_>>();
    let downstream = match checks {
        [Check::Static(Some(file))] if candidate(file) => Some(*file),
        _ => None,
    };
    if let Some(file) = downstream {
        for r in pending
            .filter(|r| {
                r.file != file
                    && file.ends_with(".py") == r.file.ends_with(".py")
                    && r.questions.iter().any(Question::produces_field)
            })
            .take(4 - rows.len())
        {
            rows.push((r, Scope::default()));
        }
    }
    if rows.is_empty() {
        return None;
    }
    let mut names: BTreeSet<_> = rows.iter().map(|(r, _)| r.file.clone()).collect();
    if let Some(file) = downstream {
        names.insert(file.into());
    }
    for check in checks {
        if let Check::Test(test) = check {
            names.insert((*test).to_owned());
        }
    }
    for (r, _) in &rows {
        for address in &r.addressed {
            if let Some((test, _)) = &address.test {
                if names.len() < 10 && safe(test) && is_test_rel_path(test) {
                    names.insert(test.clone());
                }
            }
        }
    }
    for (r, scope) in &rows {
        if !scope.direct && (scope.static_check || scope.delivery || scope.suite) {
            for name in test_paths(&r.file, None) {
                if names.len() >= 10 {
                    break;
                }
                if safe(&name)
                    && eligibility::existing_candidate(&repo.repo_top, &repo.repo_top.join(&name))
                {
                    names.insert(name);
                }
            }
        }
    }
    let mut texts = read(repo, names.iter().map(String::as_str).collect());
    let mut links = links::Links::default();
    for (r, scope) in &rows {
        let Some(source) = texts.get(&r.file).filter(|s| digest(s) == r.revision) else {
            continue;
        };
        if scope.direct {
            for check in checks {
                if let Check::Test(test) = check {
                    if let Some(text) = texts.get(*test) {
                        links.add(&r.file, test, text, &r.questions);
                    }
                }
            }
        } else if scope.static_check || scope.delivery {
            links.add(&r.file, &r.file, source, &r.questions);
        } else if let Some(file) = downstream {
            if let Some(text) = texts.get(file) {
                links.add(&r.file, file, text, &r.questions);
            }
        }
    }
    links.load(repo, &mut texts, 10usize.saturating_sub(names.len()));
    let mut transfer = None;
    let mut updates = vec![];
    let mut direct_gap = None;
    let mut nearby_gap = None;
    let mut input = None;
    let mut result = None;
    for (r, scope) in rows {
        if texts.get(&r.file).is_none_or(|t| digest(t) != r.revision) {
            continue;
        }
        let addressed = |slot| {
            r.addressed.iter().any(|a| {
                a.peer.is_none()
                    && a.slot == slot
                    && a.test.as_ref().is_none_or(|(test, rev)| {
                        texts.get(test).is_some_and(|t| digest(t) == *rev)
                    })
            })
        };
        // Join all targeted assertions in the command before selecting a gap.
        // A directory neighbour never earns credit as an explicitly selected test.
        let mut sites = vec![];
        let mut inline = false;
        if scope.direct {
            for check in checks {
                match check {
                    Check::Inline(file, body) => {
                        inline = true;
                        observe(&mut sites, &r.file, &r.questions, file, body);
                    }
                    Check::Test(test) if test.ends_with(".py") == r.file.ends_with(".py") => {
                        observe(&mut sites, &r.file, &r.questions, test, texts.get(*test)?);
                    }
                    _ => (),
                }
            }
        } else if scope.static_check || scope.delivery || scope.suite {
            for (test, raw) in texts.iter().filter(|(f, _)| is_test_rel_path(f)) {
                observe(&mut sites, &r.file, &r.questions, test, raw);
            }
        }
        sites.retain(|s| !addressed(s.slot));
        let mut update = Update {
            file: r.file.clone(),
            revision: r.revision,
            boundaries: Boundaries::default(),
            focus: vec![],
        };
        for site in sites.iter().filter(|s| s.strongest(&sites)) {
            if let Some(gap) = site.gap() {
                let (best, nearby) = if scope.direct {
                    (&mut direct_gap, "")
                } else {
                    (&mut nearby_gap, "nearby ")
                };
                let test = if inline { "inline" } else { &site.test };
                best.get_or_insert_with(|| {
                    format!(
                        "{}:{} · {nearby}{test}:{} · {gap}",
                        r.file, site.line, site.assertion_line
                    )
                });
            } else if scope.direct {
                let test = texts
                    .get(&site.test)
                    .map(|t| (site.test.clone(), digest(t)));
                update.focus.push(Focus {
                    slot: site.slot,
                    test,
                    peer: None,
                });
            }
        }
        let facts = links.compare(&r.file, &r.baseline, &r.questions, &texts);
        let gap = links::review(&facts, r, &texts, &mut update.focus);
        transfer = transfer.or(gap);
        if (scope.static_check || scope.delivery) && !scope.direct && !scope.suite {
            for (slot, q) in r.questions.iter().enumerate() {
                if addressed(slot) || sites.iter().any(|s| s.slot == slot) {
                    continue;
                }
                if q.subject == Subject::InputCase {
                    let kind = if scope.static_check {
                        "Static checks do not exercise this branch."
                    } else {
                        "No matching input check observed for this branch."
                    };
                    input.get_or_insert_with(|| format!(
                        "{}:{} · {kind} Check what the producer emits and how this branch responds.",
                        r.file, q.line
                    ));
                }
                if r.questions.len() == 1 && q.revises_result(&r.baseline) {
                    let mut seen = r.boundaries;
                    seen.merge(Boundaries {
                        targeted: scope.targeted,
                        delivery: scope.delivery,
                    });
                    if seen != r.boundaries {
                        update.boundaries = seen;
                        if seen.targeted && seen.delivery {
                            result.get_or_insert_with(||format!(
                                "{}:{} · Syntax checks do not compare the changed return field. Check its value for a representative input.",
                                r.file, q.line));
                        }
                    }
                }
            }
        }
        if !update.focus.is_empty() || !update.boundaries.empty() {
            updates.push(update);
        }
    }
    let detail = transfer.or(direct_gap).or(nearby_gap).or(input).or(result);
    if detail.is_none() && updates.is_empty() {
        return None;
    }
    let fingerprint = texts.iter().map(|(f, t)| (f.clone(), digest(t))).collect();
    Some(Candidate {
        fingerprint,
        detail,
        updates,
    })
}

impl Candidate {
    pub(crate) fn deliver(
        self,
        repo: &GitRepoPaths,
        home: &Path,
        turn: &str,
        passed: bool,
    ) -> Option<String> {
        if !self.updates.is_empty() {
            let dir = directory(repo, home)?;
            patterns::update(&dir, FILE, |queue: &mut Queue| {
                for Update {
                    file,
                    revision,
                    boundaries,
                    focus,
                } in self.updates
                {
                    if let Some(row) = queue
                        .iter_mut()
                        .find(|r| r.turn == turn && r.file == file && r.revision == revision)
                    {
                        row.boundaries.merge(boundaries);
                        for item in focus {
                            if row.addressed.len() < 8 && !row.addressed.contains(&item) {
                                row.addressed.push(item);
                            }
                        }
                    }
                }
            });
        }
        let phase = if passed {
            "command passed"
        } else {
            "planned check"
        };
        let note = format!("? verification gap · {phase} · {}", self.detail?);
        deliver_gap(repo, home, turn, note)
    }
}

pub(in crate::hook::advice) fn deliver_gap(
    repo: &GitRepoPaths,
    home: &Path,
    turn: &str,
    note: String,
) -> Option<String> {
    let token = blake3::hash(format!("question\0{turn}").as_bytes()).to_hex();
    (note.len() <= 360
        && !note.chars().any(char::is_control)
        && !contains_secret(&note)
        && auto::turn::remember_notice(repo, home, &[token.as_str()]))
    .then_some(note)
}
