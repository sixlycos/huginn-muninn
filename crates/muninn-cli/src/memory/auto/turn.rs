//! Transient, per-turn receipts. Foreground commands never modify test approvals.
use super::*;
use crate::runner::Outcome;
use std::collections::VecDeque;

#[derive(Default, Serialize, Deserialize)]
struct Checks {
    passed: usize,
    failed: usize,
    #[serde(default)]
    incomplete: usize,
    inconclusive: usize,
    hidden_bytes: usize,
    hints: usize,
}

const FILE: &str = "codex.json";
type Turns = VecDeque<(String, Checks)>;

#[derive(Default, Serialize, Deserialize)]
struct StateFile {
    active: Turns,
    #[serde(default)]
    notices: VecDeque<String>,
    last: Option<TurnReceipt>,
}

#[derive(Serialize, Deserialize)]
struct TurnReceipt {
    at_ms: i64,
    checks: Checks,
    auto: activity::TurnAuto,
}

impl TurnReceipt {
    fn message(&self) -> Option<String> {
        let c = &self.checks;
        let mut parts = Vec::new();
        count(&mut parts, c.passed, "check(s) passed");
        count(&mut parts, c.incomplete, "incomplete");
        count(&mut parts, c.failed, "check(s) failed");
        count(&mut parts, c.inconclusive, "inconclusive");
        count(&mut parts, c.hidden_bytes, "B of successful output hidden");
        count(&mut parts, c.hints, "history hint(s) shown");
        self.auto.describe(&mut parts);
        (!parts.is_empty()).then(|| format!("Huginn & Muninn · {}", parts.join(" · ")))
    }
}

fn read(path: &Path) -> Result<StateFile> {
    Ok(if path.try_exists()? {
        let meta = path.symlink_metadata()?;
        ensure!(
            meta.is_file() && meta.len() <= 16 * 1024,
            "Invalid turn file"
        );
        serde_json::from_reader(File::open(path)?.take(16 * 1024))?
    } else {
        StateFile::default()
    })
}

fn change<T>(dir: &Path, f: impl FnOnce(&mut StateFile) -> T) -> Result<T> {
    fs::create_dir_all(dir)?;
    let writer = lockfile(dir, "codex.lock")?;
    writer.lock()?;
    let path = dir.join(FILE);
    let mut state = read(&path)?;
    let before = serde_json::to_vec(&state)?;
    let result = f(&mut state);
    while state.active.len() > 32 {
        state.active.pop_front();
    }
    let bytes = serde_json::to_vec(&state)?;
    if bytes != before {
        store::publish(&path, &bytes)?;
    }
    Ok(result)
}

pub(crate) fn focused(repo: &GitRepoPaths, home: &Path, turn: &str, row: &Outcome) -> Result<()> {
    change(&directory(repo, home)?, |state| {
        let turns = &mut state.active;
        let mut checks = remove(turns, turn).unwrap_or_default();
        if row.incomplete {
            checks.incomplete = checks.incomplete.saturating_add(1);
        } else if row.exit != 0 {
            checks.failed = checks.failed.saturating_add(1);
        } else if row.inconclusive {
            checks.inconclusive = checks.inconclusive.saturating_add(1);
        } else {
            checks.passed = checks.passed.saturating_add(1);
            checks.hidden_bytes = checks.hidden_bytes.saturating_add(row.bytes);
        }
        if row.history_hint {
            checks.hints = checks.hints.saturating_add(1);
        }
        turns.push_back((turn.to_owned(), checks));
    })
}

fn remove(turns: &mut Turns, turn: &str) -> Option<Checks> {
    let index = turns.iter().position(|(id, _)| id == turn)?;
    turns.remove(index).map(|(_, checks)| checks)
}

pub(super) fn count(parts: &mut Vec<String>, n: usize, label: &str) {
    if n > 0 {
        let label = label
            .replace("(s)", if n == 1 { "" } else { "s" })
            .replace("(es)", if n == 1 { "" } else { "es" });
        parts.push(format!("{n} {label}"));
    }
}

pub(crate) fn notice(repo: &GitRepoPaths, home: &Path, session: &str) -> Option<String> {
    worker::next_warning(repo, home, |hint, at| {
        let token = blake3::hash(format!("{at}\0{session}\0{hint}").as_bytes()).to_hex();
        remember_notice(repo, home, &[token.as_str()])
    })
}

// Persist only a bounded digest of the scope and topic, never source or prompts.
pub(crate) fn remember_notice(repo: &GitRepoPaths, home: &Path, tokens: &[&str]) -> bool {
    let Ok(dir) = directory(repo, home) else {
        return false;
    };
    change(&dir, |state| {
        if state.notices.iter().any(|t| tokens.contains(&t.as_str())) {
            return false;
        }
        state.notices.extend(tokens.iter().map(|t| t.to_string()));
        while state.notices.len() > 32 {
            state.notices.pop_front();
        }
        true
    })
    .unwrap_or(false)
}

// One request covers the whole diff. Start at the first new risk, and
// remember its peers atomically so repeated checks cannot rotate the focus.
pub(crate) fn claim_review(repo: &GitRepoPaths, home: &Path, keys: &[String]) -> Option<usize> {
    if keys.is_empty() {
        return None;
    }
    let dir = directory(repo, home).ok()?;
    change(&dir, |state| {
        let first = keys.iter().position(|k| !state.notices.contains(k))?;
        state.notices.retain(|k| !keys.contains(k));
        state.notices.extend(keys.iter().cloned());
        while state.notices.len() > 32 {
            state.notices.pop_front();
        }
        Some(first)
    })
    .ok()
    .flatten()
}

pub(crate) fn take(repo: &GitRepoPaths, home: &Path, turn: &str) -> Option<String> {
    let dir = directory(repo, home).ok()?;
    let has_auto = dir.join("tests.json").is_file();
    if !has_auto && !dir.join(FILE).is_file() {
        return None;
    }
    change(&dir, |state| {
        let checks = remove(&mut state.active, turn).unwrap_or_default();
        let auto = if has_auto {
            update(&dir, |ledger| Ok(activity::take_turn(ledger, turn))).unwrap_or_default()
        } else {
            Default::default()
        };
        let last = TurnReceipt {
            at_ms: chrono::Utc::now().timestamp_millis(),
            checks,
            auto,
        };
        let message = last.message()?;
        state.last = Some(last);
        Some(message)
    })
    .ok()?
}

pub(crate) fn show(repo: &GitRepoPaths, home: &Path, json: bool) -> Result<()> {
    let dir = directory(repo, home)?;
    let path = dir.join(FILE);
    let last = if path.try_exists()? {
        let file = File::open(dir.join("codex.lock"))?;
        file.lock_shared()?;
        read(&path)?.last
    } else {
        None
    };
    if json {
        println!("{}", serde_json::to_string(&last)?);
    } else if let Some(row) = last {
        let time =
            chrono::DateTime::from_timestamp_millis(row.at_ms).context("Invalid receipt time")?;
        println!(
            "Last recorded Codex turn · {time}\n{}",
            row.message().context("Empty receipt")?
        );
    } else {
        println!("No Codex turn receipt recorded in this worktree.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_results_are_not_lost_and_only_recent_turns_are_kept() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    change(dir, |state| {
                        let mut checks = remove(&mut state.active, "shared").unwrap_or_default();
                        checks.passed += 1;
                        state.active.push_back(("shared".into(), checks));
                    })
                    .unwrap()
                });
            }
        });
        let state = read(&dir.join(FILE)).unwrap();
        assert_eq!(state.active.len(), 1);
        assert_eq!(state.active[0].1.passed, 8);
        change(dir, |state| {
            for n in 0..32 {
                state.active.push_back((n.to_string(), Checks::default()));
            }
        })
        .unwrap();
        let state = read(&dir.join(FILE)).unwrap();
        assert_eq!(state.active.len(), 32);
        assert_eq!(state.active[0].0, "0");
    }
}
