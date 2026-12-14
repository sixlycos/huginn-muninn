use std::fs;
use std::path::Path;

use muninn_polyglot::languages::at_diagnostic_expression;
use muninn_recorder::git_store::{read_head_and_branch, GitRepoPaths};
use serde::{Deserialize, Serialize};

use super::book::Book;
use super::learned::{code_matches, source_path};
use super::recipe::Recipe;
use crate::diagnostic::{known_types, Issue};

const HOUR: i64 = 3_600_000;
const MAX_FILE: u64 = 300 * 1024;

// Only these literal insertions can be named. No identifiers, expressions or diffs are saved.
const RUST: &[(&str, &str)] = &[
    ("", ".to_owned()"),
    ("", ".to_string()"),
    ("", ".into()"),
    ("", ".clone()"),
    ("", ".as_ref()"),
    ("", ".as_str()"),
    ("", ".await"),
    ("", "?"),
    ("String::from(", ")"),
    ("Some(", ")"),
    ("Ok(", ")"),
    ("Box::new(", ")"),
    ("&", ""),
];
const TS: &[(&str, &str)] = &[
    ("String(", ")"),
    ("Number(", ")"),
    ("Boolean(", ")"),
    ("await ", ""),
];

fn edits(code: &str) -> &'static [(&'static str, &'static str)] {
    if code.starts_with("TS") {
        TS
    } else {
        RUST
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct Attempt {
    issue: Issue,
    exit: i32,
    at: i64,
    digest: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    started: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    direct_scope: Option<String>,
}

pub(super) enum Verification<'a> {
    Shell(&'a str),
    Run(Option<String>),
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Site {
    pub line: usize,
    pub column: usize,
    pub exit: i32,
    pub failed_at: i64,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    digest: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Repair {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub types: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub site: Option<Site>,
}

impl Repair {
    pub fn pattern(&self) -> (Option<&str>, Option<&str>) {
        (self.types.as_deref(), self.edit.as_deref())
    }

    pub fn valid(&self, code: &str) -> bool {
        self.types.as_deref().is_none_or(known_types)
            && self.edit.as_ref().is_none_or(|edit| {
                edits(code)
                    .iter()
                    .any(|(left, right)| edit == &format!("{left}x{right}"))
            })
    }

    pub fn shared(&self) -> Option<Self> {
        Some(Self {
            types: Some(self.types.clone()?),
            edit: Some(self.edit.clone()?),
            site: None,
        })
    }

    pub fn file_state(&mut self, root: &Path, path: &str) -> Option<&'static str> {
        let site = self.site.as_mut()?;
        let digest = std::mem::take(&mut site.digest);
        Some(match read_source(root, path) {
            Some(bytes) if blake3::hash(&bytes).to_hex().as_str() == digest => "same",
            Some(_) => "changed",
            None => "unavailable",
        })
    }
}

pub(super) struct Recovery {
    pub code: String,
    pub text: String,
    pub repair: Option<Repair>,
}

fn read_source(root: &Path, path: &str) -> Option<Vec<u8>> {
    if !source_path(path) {
        return None;
    }
    let file = root.join(path);
    let meta = fs::symlink_metadata(&file).ok()?;
    if !meta.is_file()
        || meta.len() > MAX_FILE
        || !file
            .canonicalize()
            .ok()?
            .starts_with(root.canonicalize().ok()?)
    {
        return None;
    }
    let bytes = fs::read(file).ok()?;
    (bytes.len() <= MAX_FILE as usize).then_some(bytes)
}

fn scope(repo: &GitRepoPaths) -> String {
    let (head, branch) = read_head_and_branch(repo);
    let git_dir = std::path::absolute(&repo.git_dir).unwrap_or_else(|_| repo.git_dir.clone());
    blake3::hash(&serde_json::to_vec(&(git_dir, head, branch)).unwrap_or_default())
        .to_hex()
        .to_string()
}

pub(super) fn key(repo: &GitRepoPaths, recipe: &Recipe, session: Option<&str>) -> String {
    let input = (scope(repo), &recipe.command, session);
    blake3::hash(&serde_json::to_vec(&input).unwrap_or_default())
        .to_hex()
        .to_string()
}

impl Attempt {
    pub fn capture(
        repo: &GitRepoPaths,
        recipe: &Recipe,
        issue: &Issue,
        exit: i32,
        at: i64,
        direct: bool,
    ) -> Option<Self> {
        let root = &repo.repo_top;
        if !code_matches(&issue.code, recipe)
            || issue.types.as_deref().is_some_and(|s| !known_types(s))
            || (issue.line == 0) != (issue.column == 0)
            || exit == 0
            || !matches!(
                (issue.code.starts_with("TS"), issue.path.rsplit('.').next()),
                (true, Some("ts" | "tsx")) | (false, Some("rs"))
            )
        {
            return None;
        }
        let bytes = read_source(root, &issue.path)?;
        if issue.line != 0 {
            let line = std::str::from_utf8(&bytes)
                .ok()?
                .lines()
                .nth(issue.line - 1)?;
            if issue.column > line.len() + 1 {
                return None;
            }
        }
        Some(Self {
            issue: issue.clone(),
            exit,
            at,
            digest: blake3::hash(&bytes).to_hex().to_string(),
            started: None,
            direct_scope: direct.then(|| scope(repo)),
        })
    }

    // IDE failures already have a worktree ledger. Expose only outstanding direct checks.
    pub fn handoff(repo: &GitRepoPaths) -> Option<String> {
        let book = Book::load(&repo.common_git_dir.join("muninn/memory")).ok()?;
        let now = chrono::Utc::now().timestamp_millis();
        let here = scope(repo);
        let mut pending: Vec<_> = book
            .attempts
            .values()
            .filter(|a| a.direct_scope.as_ref() == Some(&here) && a.live(now))
            .collect();
        pending.sort_by_key(|a| std::cmp::Reverse(a.at));
        pending.into_iter().find_map(|a| {
            let Issue {
                code,
                path,
                line,
                column,
                ..
            } = &a.issue;
            let digits = code.strip_prefix("TS").or_else(|| code.strip_prefix('E'))?;
            if digits.len() != 4
                || !digits.bytes().all(|n| n.is_ascii_digit())
                || *line == 0
                || *column == 0
            {
                return None;
            }
            let bytes = read_source(&repo.repo_top, path)?;
            let state = if blake3::hash(&bytes).to_hex().as_str() == a.digest {
                "last failure"
            } else {
                "changed, unverified"
            };
            let hint = format!("[{state}] {code} {path}:{line}:{column}");
            (hint.chars().count() <= 120).then_some(hint)
        })
    }

    pub fn live(&self, now: i64) -> bool {
        (0..=HOUR).contains(&now.saturating_sub(self.at))
    }

    fn stamp(&self, digest: &str, call: &str) -> String {
        blake3::hash(format!("{}:{}:{digest}:{call}", self.at, self.digest).as_bytes())
            .to_hex()
            .to_string()
    }

    // Direct commands carry the stamp in memory. Only separate pre/post hook processes
    // need to persist it, and only for an outstanding matching failure.
    pub fn begin(
        repo: &GitRepoPaths,
        recipe: &Recipe,
        session: Option<&str>,
        call: &str,
    ) -> Option<String> {
        let dir = repo.common_git_dir.join("muninn/memory");
        let book = Book::load(&dir).ok()?;
        if book.attempts.is_empty() {
            return None;
        }
        let scoped = key(repo, recipe, session);
        let key = if session.is_some() && !book.attempts.contains_key(&scoped) {
            key(repo, recipe, None)
        } else {
            scoped
        };
        let attempt = book
            .attempts
            .get(&key)
            .filter(|a| a.live(chrono::Utc::now().timestamp_millis()))?;
        let bytes = read_source(&repo.repo_top, &attempt.issue.path)?;
        let stamp = attempt.stamp(blake3::hash(&bytes).to_hex().as_str(), call);
        if session.is_some() {
            let _ = Book::edit(&dir, |book| {
                if let Some(current) = book
                    .attempts
                    .get_mut(&key)
                    .filter(|a| a.at == attempt.at && a.digest == attempt.digest)
                {
                    current.started = Some(stamp.clone());
                }
            });
        }
        Some(stamp)
    }

    pub fn resolve(
        self,
        root: &Path,
        recipe: &Recipe,
        now: i64,
        verification: Verification<'_>,
    ) -> Option<Recovery> {
        if !self.live(now) || !code_matches(&self.issue.code, recipe) {
            return None;
        }
        let issue = &self.issue;
        let bytes = read_source(root, &issue.path)?;
        let digest = blake3::hash(&bytes).to_hex().to_string();
        let stable = match verification {
            // A hook finishing a direct run needs its own matching pre-event.
            Verification::Shell(call) => self
                .started
                .as_ref()
                .map_or(self.direct_scope.is_none(), |stamp| {
                    *stamp == self.stamp(&digest, call)
                }),
            Verification::Run(stamp) => stamp? == self.stamp(&digest, ""),
        };
        if digest == self.digest || !stable {
            return None;
        }
        let repair = (issue.line != 0).then(|| Repair {
            edit: identify(&bytes, issue, &self.digest),
            types: issue.types.clone(),
            site: Some(Site {
                line: issue.line,
                column: issue.column,
                exit: self.exit,
                failed_at: self.at,
                digest,
            }),
        });
        if repair.as_ref().is_some_and(|r| !r.valid(&issue.code)) {
            return None;
        }
        Some(Recovery {
            code: issue.code.clone(),
            text: format!("{} changed before {} passed", issue.path, recipe.command),
            repair,
        })
    }
}

impl Book {
    pub fn failed(&mut self, key: String, attempt: Option<Attempt>, now: i64) {
        self.attempts.retain(|k, a| k != &key && a.live(now));
        if let Some(attempt) = attempt {
            if self.attempts.len() >= 16 {
                if let Some((oldest, _)) = self.attempts.iter().min_by_key(|(_, a)| a.at) {
                    self.attempts.remove(&oldest.clone());
                }
            }
            self.attempts.insert(key, attempt);
        }
    }
}

// Removing just the proposed insertion must reconstruct the whole previous file byte-for-byte.
fn identify(after: &[u8], issue: &Issue, before: &str) -> Option<String> {
    let text = std::str::from_utf8(after).ok()?;
    let offset = text
        .split_inclusive('\n')
        .take(issue.line.checked_sub(1)?)
        .map(str::len)
        .sum::<usize>();
    let line = text[offset..].lines().next()?;
    if line.len() > 2048 {
        return None;
    }
    // tsc counts UTF-16 code units, rustc counts Unicode scalar values.
    let utf16 = issue.code.starts_with("TS");
    let mut column = 1;
    let (index, _) = line.char_indices().find(|(_, ch)| {
        let hit = column == issue.column;
        column += if utf16 { ch.len_utf16() } else { 1 };
        hit
    })?;
    let anchor = offset + index;
    let mut remaining = 32usize;
    for &(left, right) in edits(&issue.code) {
        for (idx, _) in line.match_indices(if left.is_empty() { right } else { left }) {
            let a = idx + left.len();
            let candidates = line[a..].match_indices(right).map(|(i, _)| a + i);
            for b in candidates {
                remaining = remaining.checked_sub(1)?;
                let mut hash = blake3::Hasher::new();
                hash.update(&after[..offset + idx]);
                hash.update(&after[offset + a..offset + b]);
                hash.update(&after[offset + b + right.len()..]);
                if hash.finalize().to_hex().as_str() == before
                    && at_diagnostic_expression(Path::new(&issue.path), after, anchor, offset + idx)
                {
                    return Some(format!("{left}x{right}"));
                }
                if left.is_empty() || right.is_empty() {
                    break;
                }
            }
        }
    }
    None
}
