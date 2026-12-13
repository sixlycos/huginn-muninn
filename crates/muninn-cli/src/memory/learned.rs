use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::sync::OnceLock;

use chrono::Utc;
use muninn_protocol::{resolve_muninn_home, HarnessKind, HookLifecycle, NormalizedEvent};
use muninn_recorder::cochange::CochangeCache;
use muninn_recorder::git_store::{discover_git_repo, GitRepoPaths};
use muninn_recorder::ledger::FailuresLedger;
use muninn_recorder::signals::parse_agy_command_result;
use regex::Regex;

use super::book::{Book, Evidence, Fact, DAY};
use super::recipe::{recognize, Recipe};
use super::{topic_matches, Hit, Memory};

#[derive(PartialEq)]
enum Mode {
    Off,
    Project,
    Shared,
}

fn mode() -> Mode {
    match std::env::var("MUNINN_LEARN").as_deref() {
        Err(std::env::VarError::NotPresent) | Ok("shared" | "1") => Mode::Shared,
        Ok(s) if s.eq_ignore_ascii_case("project") => Mode::Project,
        _ => Mode::Off,
    }
}

fn record(
    repo: &GitRepoPaths,
    home: &Path,
    recipe: Recipe,
    proof: Evidence,
    witness: &str,
    recovery: Option<(String, String)>,
) {
    let dir = repo.common_git_dir.join("muninn/memory");
    let now = Utc::now().timestamp_millis();
    let mut promoted = false;
    let mut recheck = None;
    let result = Book::edit(&dir, |book| {
        promoted = book.observe(&recipe, proof, witness, now);
        if let Some((code, text)) = recovery {
            book.replace(&code, Some(&text), Evidence::Recovery, now);
            if mode() == Mode::Shared
                && book.confirm(&code, recipe.command, Evidence::Recheck, witness, now)
            {
                recheck = Some(code);
            }
        }
    });
    // A global recheck can carry a compiler code, never a project path or diagnostic text.
    if result.is_ok()
        && (promoted || recheck.is_some())
        && proof == Evidence::Passed
        && mode() == Mode::Shared
    {
        let _ = Book::edit(&home.join("memory"), |book| {
            if promoted {
                book.replace(recipe.key, Some(recipe.command), proof, now);
            }
            if let Some(code) = recheck {
                book.replace(&code, Some(recipe.command), Evidence::Recheck, now);
            }
        });
    }
}

fn reject(repo: &GitRepoPaths, recipe: Recipe) {
    let dir = repo.common_git_dir.join("muninn/memory");
    if dir.join("learned.json").is_file() {
        let _ = Book::edit(&dir, |book| book.reject(&recipe));
    }
}

pub(crate) fn observe_batch(commands: &[&[String]], results: &[crate::runner::Outcome]) {
    if mode() == Mode::Off {
        return;
    }
    let Ok(cwd) = std::env::current_dir() else {
        return;
    };
    let witness = format!(
        "run:{}:{}",
        std::process::id(),
        Utc::now().timestamp_micros()
    );
    for (cmd, result) in commands.iter().zip(results) {
        if cmd
            .iter()
            .any(|s| s.is_empty() || s.contains(char::is_whitespace))
        {
            continue;
        }
        let Some(recipe) = recognize(&cmd.join(" "), &cwd) else {
            continue;
        };
        if let Some(repo) = discover_git_repo(&cwd).filter(|r| r.repo_top == cwd) {
            if result.exit == 0 {
                record(
                    &repo,
                    &resolve_muninn_home(),
                    recipe,
                    Evidence::Passed,
                    &witness,
                    None,
                );
            } else {
                reject(&repo, recipe);
            }
        }
    }
}

pub(crate) fn observe_shell(repo: &GitRepoPaths, home: &Path, ev: &NormalizedEvent, cmd: &str) {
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
        return;
    }
    let Some(session) = ev.session_id.as_deref() else {
        return;
    };
    let Some(recipe) = recognize(cmd, &repo.repo_top) else {
        return;
    };
    if ev.error.is_some() || ev.event == HookLifecycle::PostToolUseFailure {
        return reject(repo, recipe);
    }
    let proof = match ev.harness {
        HarnessKind::Claude => Evidence::Passed,
        HarnessKind::Antigravity => {
            match ev.tool_response.as_str().and_then(parse_agy_command_result) {
                Some((0, _)) => Evidence::Passed,
                Some(_) => return reject(repo, recipe),
                None => return,
            }
        }
        HarnessKind::Codex => Evidence::Observed,
    };
    let recovery = if proof == Evidence::Passed {
        recovered(repo, session, &recipe)
    } else {
        None
    };
    record(repo, home, recipe, proof, session, recovery);
}

fn source_path(path: &str) -> bool {
    path.len() <= 96
        && path.split('/').all(|part| {
            !part.is_empty()
                && !part.starts_with('.')
                && part
                    .chars()
                    .all(|c| c.is_alphanumeric() || "-_.".contains(c))
        })
        && matches!(
            path.rsplit('.').next(),
            Some("rs" | "ts" | "tsx" | "js" | "jsx" | "go" | "py")
        )
}

// Only a code and a single changed relative file survive the failure ledger.
fn recovered(repo: &GitRepoPaths, session: &str, recipe: &Recipe) -> Option<(String, String)> {
    let command = recipe.command;
    let ledger = FailuresLedger::load(repo);
    let failure = ledger
        .entries
        .values()
        .filter(|f| f.command == command && f.session_id == session)
        .max_by_key(|f| f.at)?;
    if failure.mentioned_file_hashes.len() != 1
        || !(0..=3600).contains(&(Utc::now().timestamp().saturating_sub(failure.at)))
    {
        return None;
    }
    let (file, hash) = failure.mentioned_file_hashes.first_key_value()?;
    if !source_path(file) {
        return None;
    }
    let path = repo.repo_top.join(file);
    let meta = fs::symlink_metadata(&path).ok()?;
    if !meta.is_file()
        || meta.len() > 300 * 1024
        || !path
            .canonicalize()
            .ok()?
            .starts_with(repo.repo_top.canonicalize().ok()?)
    {
        return None;
    }
    if blake3::hash(&fs::read(path).ok()?).to_hex().as_str() == hash {
        return None;
    }
    static CODE: OnceLock<Regex> = OnceLock::new();
    let re =
        CODE.get_or_init(|| Regex::new(r"\berror(?:\[(E[0-9]{4})\]| (TS[0-9]{4})\b)").unwrap());
    let mut codes = failure
        .stderr_tail
        .iter()
        .flat_map(|l| re.captures_iter(l))
        .filter_map(|c| c.get(1).or_else(|| c.get(2)))
        .map(|m| m.as_str());
    let code = codes.next()?;
    if codes.any(|other| other != code)
        || !code_matches(code, recipe)
        || !(file.ends_with(".rs") && code.starts_with('E')
            || (file.ends_with(".ts") || file.ends_with(".tsx")) && code.starts_with("TS"))
    {
        return None;
    }
    Some((
        code.into(),
        format!("{file} changed before {command} passed"),
    ))
}

fn code_matches(code: &str, recipe: &Recipe) -> bool {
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
        || (changes.iter().all(|(_, test)| test.is_none()) && !dir.join("learned.json").is_file())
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

fn test_path(path: &str) -> bool {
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
            for Fact { evidence, note } in entries {
                if global
                    && (!matches!(evidence, Evidence::Passed | Evidence::Recheck)
                        || local.contains(&note.key))
                {
                    continue;
                }
                let hit = Hit {
                    scope,
                    evidence: Some(evidence),
                    note,
                };
                if prompt.is_some_and(|p| !matches_topic(&hit, p)) {
                    continue;
                }
                let note = &hit.note;
                let valid =
                    match evidence {
                        Evidence::Passed | Evidence::Observed => recognize(&note.text, root)
                            .is_some_and(|r| r.key == note.key && r.command == note.text),
                        Evidence::Cochange => {
                            source_path(&note.key)
                                && source_path(&note.text)
                                && root.join(&note.key).is_file()
                                && root.join(&note.text).is_file()
                        }
                        Evidence::Recheck => recognize(&note.text, root)
                            .is_some_and(|r| r.command == note.text && code_matches(&note.key, &r)),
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
                if !global {
                    local.insert(note.key.clone());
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

pub(super) fn hint(mem: &Memory, prompt: &str, manual: &[Hit]) -> Option<String> {
    let mut relevant: Vec<_> = hits(mem, false, false, Some(prompt))
        .into_iter()
        .filter(|h| !manual.iter().any(|m| m.shadows(h)))
        .collect();
    let priority = |h: &Hit| match h.evidence {
        Some(Evidence::Recovery | Evidence::Recheck) => 2,
        Some(Evidence::Cochange) => 1,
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
    let line = hit.line();
    (line.chars().count() <= 120).then_some(line)
}
