use std::collections::HashSet;
use std::path::Path;

use crate::diagnostic::{Issue, Scan};
use chrono::Utc;
use muninn_protocol::{resolve_muninn_home, HarnessKind, HookLifecycle, NormalizedEvent};
use muninn_recorder::cochange::CochangeCache;
use muninn_recorder::git_store::{discover_git_repo, GitRepoPaths};
use muninn_recorder::signals::{parse_agy_command_result, parse_claude_exit_code};

use super::book::{Book, Evidence, Fact, BOOK_FILE, DAY};
use super::recipe::{recognize, Recipe};
use super::repair::{self, Attempt, Recovery, Repair, Verification};
use super::{topic_matches, Hit, Memory};

#[derive(PartialEq)]
pub(super) enum Mode {
    Off,
    Project,
    Shared,
}

pub(super) fn mode() -> Mode {
    match std::env::var("MUNINN_LEARN").as_deref() {
        Err(std::env::VarError::NotPresent) | Ok("shared" | "1") => Mode::Shared,
        Ok(s) if s.eq_ignore_ascii_case("project") => Mode::Project,
        _ => Mode::Off,
    }
}

pub(super) fn learning_enabled() -> bool {
    mode() != Mode::Off
}

fn record(
    repo: &GitRepoPaths,
    home: &Path,
    recipe: Recipe,
    proof: Evidence,
    witness: &str,
    verification: Verification<'_>,
) {
    let share = mode() == Mode::Shared && recipe.shareable();
    if proof == Evidence::Observed && !recipe.shareable() {
        return;
    }
    let session = matches!(verification, Verification::Shell(_)).then_some(witness);
    let dir = repo.common_git_dir.join("muninn/memory");
    let now = Utc::now().timestamp_millis();
    let mut promoted = false;
    let mut recheck = None;
    let result = Book::edit(&dir, |book| {
        promoted = book.observe(&recipe, proof, witness, now);
        if proof != Evidence::Passed || book.attempts.is_empty() {
            return;
        }
        let direct = book.attempts.remove(&repair::key(repo, &recipe, None));
        let recovery = session
            .and_then(|s| book.attempts.remove(&repair::key(repo, &recipe, Some(s))))
            .or(direct)
            .and_then(|a| a.resolve(&repo.repo_top, &recipe, now, verification));
        let Some(Recovery { code, text, repair }) = recovery else {
            return;
        };
        if share {
            let share_command =
                book.confirm(&code, &recipe.command, Evidence::Recheck, witness, now);
            let shared = repair.as_ref().and_then(Repair::shared).filter(|r| {
                let pattern = format!(
                    "{}|{}|{}",
                    recipe.command,
                    r.types.as_deref().unwrap_or_default(),
                    r.edit.as_deref().unwrap_or_default()
                );
                book.confirm(
                    &format!("edit.{code}.{}", r.types.as_deref().unwrap_or_default()),
                    &pattern,
                    Evidence::Recheck,
                    witness,
                    now,
                )
            });
            if share_command || shared.is_some() {
                recheck = Some((code.clone(), shared));
            }
        }
        book.replace_with(&code, Some(&text), Evidence::Recovery, now, repair);
    });
    if result.is_ok() && (promoted || recheck.is_some()) && proof == Evidence::Passed && share {
        let _ = Book::edit(&home.join("memory"), |book| {
            if promoted {
                book.replace(&recipe.key, Some(&recipe.command), proof, now);
            }
            if let Some((code, repair)) = recheck {
                book.replace_with(&code, Some(&recipe.command), Evidence::Recheck, now, repair);
            }
        });
    }
}

fn reject(
    repo: &GitRepoPaths,
    recipe: &Recipe,
    session: Option<&str>,
    exit: i32,
    issue: Option<&Issue>,
) {
    let dir = repo.common_git_dir.join("muninn/memory");
    let now = Utc::now().timestamp_millis();
    let attempt =
        issue.and_then(|i| Attempt::capture(repo, recipe, i, exit, now, session.is_none()));
    if attempt.is_none() && !dir.join(BOOK_FILE).is_file() {
        return;
    }
    let _ = Book::edit(&dir, |book| {
        book.reject(recipe);
        if session.is_some() && !book.attempts.is_empty() {
            book.attempts.remove(&repair::key(repo, recipe, None));
        }
        if attempt.is_some() || !book.attempts.is_empty() {
            book.failed(repair::key(repo, recipe, session), attempt, now);
        }
    });
}

pub(crate) fn pending(repo: &GitRepoPaths, context: &str) -> Option<String> {
    if mode() == Mode::Off || context.contains("muninn run ") {
        return None;
    }
    let line = Attempt::handoff(repo)?;
    (context.chars().count() + line.chars().count() + 2
        <= muninn_recorder::signals::BLACKBOX_MAX_CHARS)
        .then_some(line)
}

fn similar(repo: &GitRepoPaths, home: &Path, issue: &Issue) -> Option<Hit> {
    let types = issue.types.as_deref()?;
    let mem = Memory::new(Some(repo), home);
    let code = issue.code.to_lowercase();
    let manual = mem.notes(false, false).ok()?;
    hits(&mem, false, false, Some(&code))
        .into_iter()
        .find(|h| h.lesson(&issue.code, types, &manual))
}

pub(crate) struct Check {
    repo: GitRepoPaths,
    recipe: Recipe,
    started: Option<String>,
}

pub(crate) fn start_run(cmd: &[String]) -> Option<Check> {
    if mode() == Mode::Off
        || cmd.len() > 12
        || cmd
            .iter()
            .any(|arg| arg.is_empty() || arg.len() > 128 || arg.contains(char::is_whitespace))
    {
        return None;
    }
    let command = cmd.join(" ");
    let cwd = std::env::current_dir().ok()?;
    let recipe = recognize(&command, &cwd)?;
    let repo = discover_git_repo(&cwd).filter(|r| r.repo_top == cwd)?;
    let started = Attempt::begin(&repo, &recipe, None, "");
    Some(Check {
        repo,
        recipe,
        started,
    })
}

pub(crate) fn observe_batch(
    witness: &str,
    results: &mut [crate::runner::Outcome],
    focus_limit: Option<usize>,
) {
    for result in results {
        let Some(Check {
            repo,
            recipe,
            started,
        }) = result.check.take()
        else {
            continue;
        };
        if result.inconclusive || result.incomplete {
            reject(&repo, &recipe, None, 0, None);
        } else if result.exit == 0 {
            record(
                &repo,
                &resolve_muninn_home(),
                recipe,
                Evidence::Passed,
                witness,
                Verification::Run(started),
            );
        } else {
            if let (Some(issue), Some(limit)) = (
                result
                    .issue
                    .as_ref()
                    .filter(|i| code_matches(&i.code, &recipe)),
                focus_limit,
            ) {
                if let Some(hit) = similar(&repo, &resolve_muninn_home(), issue) {
                    if let Some(edit) = hit.repair.and_then(|r| r.edit) {
                        result.add_hint(&format!("{} history: {edit}", hit.scope), limit);
                    }
                }
            }
            reject(&repo, &recipe, None, result.exit, result.issue.as_ref());
        }
    }
}

pub(crate) fn observe_shell(
    repo: &GitRepoPaths,
    home: &Path,
    ev: &NormalizedEvent,
    cmd: &str,
) -> Option<String> {
    if mode() == Mode::Off
        || ev.is_interrupt
        || ev.cwd.as_ref().is_some_and(|p| p != &repo.repo_top)
        || ["cwd", "Cwd", "workdir", "working_directory"]
            .iter()
            .any(|k| {
                ev.tool_args
                    .get(*k)
                    .and_then(|v| v.as_str())
                    .is_some_and(|dir| dir != "." && Path::new(dir) != repo.repo_top)
            })
    {
        return None;
    }
    let session = ev.session_id.as_deref()?;
    let recipe = recognize(cmd, &repo.repo_top)?;
    let call = format!(
        "{}:{session}:{}",
        ev.harness.as_str(),
        ev.tool_use_id.as_deref().unwrap_or_default()
    );
    if ev.event == HookLifecycle::PreToolUse {
        Attempt::begin(repo, &recipe, Some(session), &call);
        return None;
    }
    let diagnostic = |exit: Option<i32>, body: &str| {
        let mut scan = Scan::default();
        scan.push(body.as_bytes());
        let report = scan.finish();
        if let Some(exit) = exit {
            let short = report.file_only(body);
            reject(
                repo,
                &recipe,
                Some(session),
                exit,
                report.single_issue().or(short.as_ref()),
            );
        }
        let issue = report.single_issue()?;
        if !code_matches(&issue.code, &recipe) {
            return None;
        }
        let line = similar(repo, home, issue)?.line();
        (line.chars().count() <= 120).then_some(line)
    };
    if ev.error.is_some() || ev.event == HookLifecycle::PostToolUseFailure {
        let body = ev.error.as_deref().unwrap_or("");
        return diagnostic(Some(parse_claude_exit_code(body).unwrap_or(1)), body);
    }
    let proof = match ev.harness {
        HarnessKind::Claude => Evidence::Passed,
        HarnessKind::Antigravity => {
            match ev.tool_response.as_str().and_then(parse_agy_command_result) {
                Some((0, _)) => Evidence::Passed,
                Some((exit, body)) => return diagnostic(Some(exit), body),
                None => return None,
            }
        }
        HarnessKind::Codex => {
            let body = ev.tool_response.as_str().unwrap_or_default();
            if body.contains("error[E") || body.contains("error TS") {
                return diagnostic(None, body);
            }
            Evidence::Observed
        }
    };
    let mut scan = Scan::default();
    for stream in [
        ev.tool_response.as_str(),
        ev.tool_response["stdout"].as_str(),
        ev.tool_response["stderr"].as_str(),
    ]
    .into_iter()
    .flatten()
    {
        scan.push(stream.as_bytes());
        scan.push(b"\n");
    }
    if scan.finish().contradicts_success() {
        reject(repo, &recipe, Some(session), 0, None);
        return None;
    }
    record(
        repo,
        home,
        recipe,
        proof,
        session,
        Verification::Shell(&call),
    );
    None
}

pub(super) fn safe_path(path: &str) -> bool {
    path.len() <= 96
        && path.split('/').all(|part| {
            !part.is_empty()
                && !part.starts_with('.')
                && part
                    .chars()
                    .all(|c| c.is_alphanumeric() || "-_.".contains(c))
        })
}

pub(super) fn source_path(path: &str) -> bool {
    safe_path(path)
        && matches!(
            path.rsplit('.').next(),
            Some("rs" | "ts" | "tsx" | "js" | "jsx" | "go" | "py")
        )
}

pub(super) fn code_matches(code: &str, recipe: &Recipe) -> bool {
    let prefix = if recipe.key.starts_with("rust.") {
        "E"
    } else if recipe.key.starts_with("node.") {
        "TS"
    } else {
        return false;
    };
    code.strip_prefix(prefix)
        .is_some_and(|n| n.len() == 4 && n.bytes().all(|b| b.is_ascii_digit()))
}

pub(crate) fn observe_edits(repo: &GitRepoPaths, history: &CochangeCache, paths: &[&str]) {
    if paths.is_empty() || mode() == Mode::Off {
        return;
    }
    let dir = repo.common_git_dir.join("muninn/memory");
    let changes: Vec<_> =
        paths
            .iter()
            .copied()
            .filter(|p| source_path(p) && !test_path(p))
            .map(|path| {
                let test =
                    history.partners.get(path).into_iter().flatten().find(|p| {
                        source_path(p) && test_path(p) && repo.repo_top.join(p).is_file()
                    });
                (path, test.map(String::as_str))
            })
            .collect();
    if changes.is_empty()
        || (changes.iter().all(|(_, test)| test.is_none())
            && !dir.join(BOOK_FILE).is_file()
            && !dir.join("learned.json").is_file())
    {
        return;
    }
    let _ = Book::edit(&dir, |b| {
        let now = Utc::now().timestamp_millis();
        for (rel, partner) in changes {
            b.replace(rel, partner, Evidence::Cochange, now);
        }
    });
}

pub(super) fn test_path(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.starts_with("test_")
        || name.contains("_test.")
        || name.contains(".test.")
        || name.contains(".spec.")
        || path
            .split('/')
            .any(|part| matches!(part, "tests" | "__tests__" | "test"))
}

pub(super) fn hits(
    mem: &Memory,
    global_only: bool,
    archived: bool,
    prompt: Option<&str>,
) -> Vec<Hit> {
    let Some(root) = mem.root.as_ref() else {
        return Vec::new();
    };
    let mode = mode();
    if mode == Mode::Off {
        return Vec::new();
    }
    let now = Utc::now().timestamp_millis();
    let mut hits = Vec::new();
    let mut local = HashSet::new();
    for (scope, dir) in [
        ("project", mem.project.as_ref()),
        ("global", Some(&mem.global)),
    ] {
        let Some(dir) = dir else { continue };
        let global = scope == "global";
        if (global && mode != Mode::Shared) || (!global && global_only) {
            continue;
        }
        let Ok(book) = Book::load(dir) else { continue };
        for (past, entries) in [(false, book.active), (true, book.archive)] {
            if past && !archived {
                continue;
            }
            for Fact {
                evidence,
                note,
                repair,
            } in entries
            {
                let slot = (
                    note.key.clone(),
                    repair.as_ref().and_then(|r| r.types.clone()),
                );
                if global
                    && (!matches!(evidence, Evidence::Passed | Evidence::Recheck)
                        || local.contains(&slot))
                {
                    continue;
                }
                let mut hit = Hit {
                    scope,
                    evidence: Some(evidence),
                    repair,
                    file_state: None,
                    note,
                };
                if prompt.is_some_and(|p| !matches_topic(&hit, p)) {
                    continue;
                }
                let note = &hit.note;
                let valid =
                    match evidence {
                        Evidence::Passed | Evidence::Observed => recognize(&note.text, root)
                            .is_some_and(|r| {
                                r.key == note.key
                                    && r.command == note.text
                                    && (r.shareable() || (!global && evidence == Evidence::Passed))
                            }),
                        Evidence::Cochange => {
                            source_path(&note.key)
                                && source_path(&note.text)
                                && root.join(&note.key).is_file()
                                && root.join(&note.text).is_file()
                        }
                        Evidence::Recheck => recognize(&note.text, root).is_some_and(|r| {
                            r.shareable() && r.command == note.text && code_matches(&note.key, &r)
                        }),
                        Evidence::Recovery => note.text.split_once(" changed before ").is_some_and(
                            |(path, suffix)| {
                                source_path(path)
                                    && root.join(path).is_file()
                                    && suffix
                                        .strip_suffix(" passed")
                                        .and_then(|cmd| recognize(cmd, root))
                                        .is_some_and(|r| code_matches(&note.key, &r))
                            },
                        ),
                    };
                if global && !valid {
                    continue;
                }
                if archived != (past || !valid || now.saturating_sub(note.at) >= 90 * DAY) {
                    continue;
                }
                if let Some(repair) = hit.repair.as_mut() {
                    if !repair.valid(&note.key) || (global && repair.site.is_some()) {
                        continue;
                    }
                    if !global {
                        if let Some((path, _)) = note.text.split_once(" changed before ") {
                            hit.file_state = repair.file_state(root, path);
                        }
                    }
                }
                if !global {
                    local.insert((note.key.clone(), None));
                    local.insert(slot);
                }
                hits.push(hit);
            }
        }
    }
    hits
}

pub(super) fn matches_topic(hit: &Hit, prompt: &str) -> bool {
    let key = hit.note.key.to_lowercase();
    match hit.evidence {
        Some(Evidence::Passed | Evidence::Observed) => {
            if let Some(target) = key.strip_prefix("rust.test.") {
                let test = target.rsplit('.').next().unwrap_or(target);
                return topic_matches(prompt, &format!("{test}.rs"))
                    || topic_matches(prompt, &format!("--test {test}"));
            }
            for (stack, names) in [
                ("rust", &["rust", "cargo", "clippy"][..]),
                (
                    "node",
                    &["node", "npm", "pnpm", "yarn", "bun", "typescript"],
                ),
                ("python", &["python", "python3", "pytest"]),
                ("go", &["go", "golang"]),
            ] {
                if !key.starts_with(stack) && names.iter().any(|name| topic_matches(prompt, name)) {
                    return false;
                }
            }
            let words: &[&str] = match key.split_once('.').map(|(_, task)| task) {
                Some("test") => &["test", "tests", "pytest", "测试", "单测"],
                Some("check") => &["check", "检查", "静态检查"],
                Some("lint") => &["lint", "clippy", "代码规范"],
                Some("build") => &["build", "构建", "打包"],
                Some("typecheck") => &["typecheck", "类型检查"],
                Some("fmt") => &["fmt", "format", "格式化"],
                _ => &[],
            };
            words.iter().any(|w| topic_matches(prompt, w))
        }
        Some(Evidence::Cochange) => topic_matches(prompt, key.rsplit('/').next().unwrap_or(&key)),
        Some(Evidence::Recovery | Evidence::Recheck) => topic_matches(prompt, &key),
        None => false,
    }
}

pub(super) fn hint(mem: &Memory, prompt: &str, original: &str, manual: &[Hit]) -> Option<String> {
    let types = crate::diagnostic::mismatch(original).ok()?;
    let mut relevant: Vec<_> = hits(mem, false, false, Some(prompt))
        .into_iter()
        .filter(|h| !manual.iter().any(|m| m.shadows(h)))
        .filter(|h| {
            types.as_ref().is_none_or(|pair| {
                h.repair
                    .as_ref()
                    .is_none_or(|r| r.types.as_ref() == Some(pair))
            })
        })
        .collect();
    let priority = |h: &Hit| match h.evidence {
        Some(Evidence::Recovery | Evidence::Recheck) => 3,
        Some(Evidence::Cochange) => 1,
        Some(Evidence::Passed) if h.note.key.starts_with("rust.test.") => 2,
        _ => 0,
    };
    relevant.sort_by_key(|h| std::cmp::Reverse(priority(h)));
    let hit = relevant.first()?;
    if relevant
        .get(1)
        .is_some_and(|h| priority(h) == priority(hit))
    {
        return None;
    }
    if hit.evidence == Some(Evidence::Cochange) {
        if let Some(target) = super::target::for_file(mem.root.as_ref()?, &hit.note.text) {
            let query = hit.note.text.rsplit('/').next()?.to_lowercase();
            if let Some(check) = hits(mem, false, false, Some(&query)).into_iter().find(|h| {
                h.note.key == target.key
                    && h.evidence == Some(Evidence::Passed)
                    && !manual.iter().any(|m| m.shadows(h))
            }) {
                let line = format!("[project passed] {} -> {}", hit.note.key, check.note.text);
                if line.chars().count() <= 120 {
                    return Some(line);
                }
            }
        }
    }
    let line = hit.line();
    (line.chars().count() <= 120).then_some(line)
}
