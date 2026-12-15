//! Transient questions belong to a worktree and turn, never to a user profile.
//! Nothing here schedules work or contributes a verification proof.
use super::*;
use crate::memory::{auto, patterns};
use crate::verify::evidence::observe;
use muninn_polyglot::observation::{difference, inventory, Question, Subject};
use std::collections::VecDeque;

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
}

#[derive(Serialize, Deserialize, PartialEq, Clone)]
struct Focus {
    slot: usize,
    test: Option<(String, u64)>,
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

enum Check<'a> {
    Static(Option<&'a str>),
    Suite(bool),
    Delivery(&'a [u8], Delivery),
    Test(&'a str),
    Inline(&'static str, &'a str),
}
fn classify(cmd: &str) -> Option<Check<'_>> {
    if cmd.len() > 8192 {
        return None;
    }
    for (prefix, file) in [
        ("node --input-type=module -e ", "check.mjs"),
        ("node -e ", "check.mjs"),
        ("python3 -c ", "check.py"),
        ("python -c ", "check.py"),
    ] {
        if let Some(arg) = cmd.strip_prefix(prefix) {
            let quote = arg.chars().next()?;
            let body = arg.strip_prefix(quote)?.strip_suffix(quote)?;
            if !matches!(quote, '\'' | '"')
                || body.contains(quote)
                || (quote == '"' && body.contains(['$', '`', '\\']))
                || contains_secret(body)
            {
                return None;
            }
            return Some(Check::Inline(file, body));
        }
    }
    if cmd.len() > 256
        || !cmd
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b" -_./".contains(&b))
    {
        return None;
    }
    let words = cmd.split_ascii_whitespace().collect::<Vec<_>>();
    match words.as_slice() {
        ["node", "--check", file] | ["python" | "python3", "-m", "py_compile", file]
            if safe(file) =>
        {
            Some(Check::Static(Some(file)))
        }
        ["tsc", "--noEmit"]
        | ["npx" | "pnpm", "tsc", "--noEmit"]
        | ["npm" | "pnpm" | "bun" | "yarn", "run", "typecheck"]
        | ["pnpm" | "yarn", "typecheck"] => Some(Check::Static(None)),
        ["node", "--test", test]
        | ["pytest", test]
        | ["pytest", "-q", test]
        | ["python" | "python3", "-m", "pytest", test]
            if safe(test) && is_test_rel_path(test) =>
        {
            Some(Check::Test(test))
        }
        ["pytest"]
        | ["pytest", "-q"]
        | ["python" | "python3", "-m", "pytest"]
        | ["python" | "python3", "-m", "pytest", "-q"] => Some(Check::Suite(true)),
        ["node", "--test"]
        | ["npm" | "pnpm" | "yarn" | "bun", "test"]
        | ["npm" | "pnpm" | "yarn" | "bun", "run", "test"] => Some(Check::Suite(false)),
        _ => None,
    }
}

// For a wrapped command keep the candidate in memory until the real result.
// Re-read both sides before emitting. A native pre-hook describes intent only.
#[derive(PartialEq)]
pub(crate) struct Candidate {
    fingerprint: Vec<(String, u64)>,
    detail: Option<String>,
    focus: Vec<(String, u64, Focus)>,
}

pub(crate) fn inspect(
    repo: &GitRepoPaths,
    home: &Path,
    turn: &str,
    cmd: &str,
) -> Option<Candidate> {
    examine(repo, home, turn, classify(cmd)?)
}

pub(in crate::hook::advice) fn delivery_check(
    repo: &GitRepoPaths,
    home: &Path,
    turn: &str,
    entries: &[u8],
    scope: Delivery,
) -> Option<String> {
    examine(repo, home, turn, Check::Delivery(entries, scope))?.deliver(repo, home, turn, false)
}

fn examine(repo: &GitRepoPaths, home: &Path, turn: &str, check: Check<'_>) -> Option<Candidate> {
    let dir = directory(repo, home)?;
    let now = Utc::now().timestamp();
    let queue: Queue = patterns::load(&dir, FILE)?;
    let rows = queue
        .iter()
        .rev()
        .filter(|r| {
            r.turn == turn
                && (0..AGE).contains(&now.saturating_sub(r.at))
                && candidate(&r.file)
                && r.questions.len() <= 8
        })
        .filter(|r| {
            let py = r.file.ends_with(".py");
            match check {
                Check::Delivery(entries, scope) => entries.split(|b| *b == 0).any(|e| {
                    e.get(3..) == Some(r.file.as_bytes())
                        && match scope {
                            Delivery::Working => &e[..2] == b" M",
                            Delivery::Head => matches!(&e[..2], b"M " | b" M" | b"MM"),
                            Delivery::Staged => &e[..2] == b"M ",
                        }
                }),
                Check::Static(Some(file)) => file == r.file,
                Check::Static(None) => !py,
                Check::Suite(python) => python == py,
                Check::Test(test) | Check::Inline(test, _) => test.ends_with(".py") == py,
            }
        })
        .take(4)
        .collect::<Vec<_>>();
    if rows.is_empty() {
        return None;
    }
    let mut files = rows.iter().map(|r| r.file.clone()).collect::<Vec<_>>();
    match check {
        Check::Test(test) => files.push(test.into()),
        Check::Suite(_) | Check::Static(_) | Check::Delivery(..) => {
            for r in &rows {
                for name in test_paths(&r.file, None) {
                    if files.len() >= 8 {
                        break;
                    }
                    if safe(&name)
                        && eligibility::existing_candidate(
                            &repo.repo_top,
                            &repo.repo_top.join(&name),
                        )
                    {
                        files.push(name);
                    }
                }
            }
        }
        Check::Inline(..) => (),
    }
    for address in rows.iter().flat_map(|r| &r.addressed) {
        if let Some((test, _)) = &address.test {
            if files.len() < 10 && !files.contains(test) && safe(test) && is_test_rel_path(test) {
                files.push(test.clone());
            }
        }
    }
    let texts = read(repo, files.iter().map(String::as_str).collect());
    let mut sites = vec![];
    let mut input = None;
    let mut focus = vec![];
    for r in rows {
        if texts.get(&r.file).is_none_or(|t| digest(t) != r.revision) {
            continue;
        }
        let addressed = |slot| {
            r.addressed.iter().any(|a| {
                a.slot == slot
                    && a.test.as_ref().is_none_or(|(test, rev)| {
                        texts.get(test).is_some_and(|t| digest(t) == *rev)
                    })
            })
        };
        if let Check::Inline(file, body) = check {
            observe(&mut sites, &r.file, &r.questions, file, body);
        } else {
            for (test, raw) in texts.iter().filter(|(f, _)| {
                is_test_rel_path(f) && !matches!(check,Check::Test(name) if name!=*f)
            }) {
                observe(&mut sites, &r.file, &r.questions, test, raw);
            }
        }
        sites.retain(|s| s.source != r.file || !addressed(s.slot));
        if matches!(check, Check::Test(_) | Check::Inline(..) | Check::Suite(_)) {
            for site in sites
                .iter()
                .filter(|s| s.source == r.file && s.gap().is_none())
            {
                let test = texts
                    .get(&site.test)
                    .map(|t| (site.test.clone(), digest(t)));
                focus.push((
                    r.file.clone(),
                    r.revision,
                    Focus {
                        slot: site.slot,
                        test,
                    },
                ));
            }
        }
        if matches!(check, Check::Static(_) | Check::Delivery(..)) {
            for (slot, q) in r.questions.iter().enumerate() {
                if !addressed(slot)
                    && q.subject == Subject::InputCase
                    && !sites.iter().any(|s| s.source == r.file && s.slot == slot)
                {
                    let kind = if matches!(check, Check::Static(_)) {
                        "Static checks do not exercise this branch."
                    } else {
                        "No matching input check observed for this branch."
                    };
                    input.get_or_insert_with(|| format!(
                        "{}:{} · {kind} Check what the producer emits and how this branch responds.",
                        r.file, q.line
                    ));
                }
            }
        }
    }
    let nearby = if matches!(
        check,
        Check::Suite(_) | Check::Static(_) | Check::Delivery(..)
    ) {
        "nearby "
    } else {
        ""
    };
    let detail = sites
        .iter()
        .filter(|s| s.strongest(&sites))
        .find_map(|s| {
            let test = if matches!(check, Check::Inline(..)) {
                "inline"
            } else {
                &s.test
            };
            Some(format!(
                "{}:{} · {nearby}{test}:{} · {}",
                s.source,
                s.line,
                s.assertion_line,
                s.gap()?
            ))
        })
        .or(input);
    if detail.is_none() && focus.is_empty() {
        return None;
    }
    let fingerprint = texts.iter().map(|(f, t)| (f.clone(), digest(t))).collect();
    Some(Candidate {
        fingerprint,
        detail,
        focus,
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
        if !self.focus.is_empty() {
            let dir = directory(repo, home)?;
            patterns::update(&dir, FILE, |queue: &mut Queue| {
                for (file, revision, item) in self.focus {
                    if let Some(row) = queue
                        .iter_mut()
                        .find(|r| r.turn == turn && r.file == file && r.revision == revision)
                    {
                        if row.addressed.len() < 8 && !row.addressed.contains(&item) {
                            row.addressed.push(item);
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
        let token = blake3::hash(format!("question\0{turn}").as_bytes()).to_hex();
        (note.len() <= 360
            && !note.chars().any(char::is_control)
            && !contains_secret(&note)
            && auto::turn::remember_notice(repo, home, &[token.as_str()]))
        .then_some(note)
    }
}
