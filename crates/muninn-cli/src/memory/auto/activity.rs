//! An explicit human receipt. Hook responses never serialize this history.
use super::*;
use std::collections::VecDeque;

const LIMIT: usize = 32;
pub(super) type History = VecDeque<Batch>;

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Outcome {
    Started,
    Passed,
    Failed,
    Superseded,
    Revoked,
    Reused,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Batch {
    at_ms: i64,
    command: String,
    source_changes: u64,
    outcome: Outcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    tests_passed: Option<usize>,
}

pub(super) fn record(
    history: &mut History,
    command: String,
    source_changes: u64,
    outcome: Outcome,
) {
    history.push_back(Batch {
        at_ms: chrono::Utc::now().timestamp_millis(),
        command,
        source_changes,
        outcome,
        tests_passed: None,
    });
    while history.len() > LIMIT {
        history.pop_front();
    }
}

// Cargo is serialized per worktree. Revoke --all may have cleared the row.
pub(super) fn finish(history: &mut History, command: &str, result: Outcome, count: Option<usize>) {
    if let Some(last) = history
        .back_mut()
        .filter(|b| b.command == command && b.outcome == Outcome::Started)
    {
        last.outcome = result;
        if result == Outcome::Passed {
            last.tests_passed = count;
        }
    }
}

#[derive(Default, Serialize)]
struct Current {
    verified: usize,
    failed: usize,
    pending: usize,
    paused: usize,
    unverified: usize,
}

#[derive(Default, Serialize)]
struct Report {
    source_changes: u64,
    merged: u64,
    runs: usize,
    passed: usize,
    failed: usize,
    reused: usize,
    superseded: usize,
    revoked: usize,
    unfinished: usize,
    current: Current,
    batches: History,
}

impl Report {
    fn build(repo: &GitRepoPaths, ledger: Ledger) -> Self {
        let mut report = Self {
            batches: ledger.history,
            ..Self::default()
        };
        for batch in &report.batches {
            report.source_changes = report.source_changes.saturating_add(batch.source_changes);
            report.merged = report
                .merged
                .saturating_add(batch.source_changes.saturating_sub(1));
            if batch.outcome != Outcome::Reused {
                report.runs += 1;
            }
            match batch.outcome {
                Outcome::Started => report.unfinished += 1,
                Outcome::Passed => report.passed += 1,
                Outcome::Failed => report.failed += 1,
                Outcome::Reused => report.reused += 1,
                Outcome::Superseded => report.superseded += 1,
                Outcome::Revoked => report.revoked += 1,
            }
        }
        let mut stale = worker::stale_results(repo, &ledger.rules);
        let live = &mut report.current;
        for (source, rule) in &ledger.rules {
            match rule.state {
                State::Trial => (),
                State::Queued | State::Running => live.pending += 1,
                State::Paused => live.paused += 1,
                State::Watching | State::Unverified => live.unverified += 1,
                _ if current(repo, source, rule).is_err() || stale(rule) => live.unverified += 1,
                State::Passed(_) | State::Reused(_) => live.verified += 1,
                State::Failed(_) => live.failed += 1,
            }
        }
        report
    }

    fn print(&self) {
        println!("Huginn & Muninn · After-edit tests");
        if let Some(last) = self.batches.back() {
            println!("  Recent batches in this worktree · {}", self.batches.len());
            println!(
                "  {} source changes · {} merged · {} Cargo runs · {} passes reused",
                self.source_changes, self.merged, self.runs, self.reused
            );
            counts(
                "Runs",
                &[
                    (self.passed, "passed"),
                    (self.failed, "failed"),
                    (self.superseded, "superseded"),
                    (self.revoked, "revoked"),
                    (self.unfinished, "unfinished"),
                ],
            );
            let label = match last.outcome {
                Outcome::Started => "started",
                Outcome::Passed => "passed",
                Outcome::Failed => "failed",
                Outcome::Superseded => "superseded",
                Outcome::Reused => "reused pass",
                Outcome::Revoked => "revoked",
            };
            println!("  Latest · {} · {label}", last.command);
        } else {
            println!("  No automatic runs or reused passes recorded in this worktree.");
        }
        let c = &self.current;
        counts(
            "Approved sources now",
            &[
                (c.verified, "verified"),
                (c.failed, "failed"),
                (c.pending, "pending"),
                (c.paused, "paused"),
                (c.unverified, "unverified"),
            ],
        );
        if c.failed + c.pending + c.paused + c.unverified > 0 {
            println!("  Inspect with muninn auto status");
        }
    }
}

fn counts(title: &str, fields: &[(usize, &str)]) {
    let parts: Vec<_> = fields
        .iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, label)| format!("{n} {label}"))
        .collect();
    if !parts.is_empty() {
        println!("  {title} · {}", parts.join(" · "));
    }
}

pub(super) fn show(repo: &GitRepoPaths, ledger: Ledger, json: bool) -> Result<()> {
    let report = Report::build(repo, ledger);
    if json {
        println!("{}", serde_json::to_string(&report)?);
    } else {
        report.print();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_grants_start_empty_and_history_cannot_restore_revoked_work() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        fs::write(dir.join("tests.json"), br#"{"a.rs":{"command":"cargo test --test a","test":"tests/a.rs","inputs":"","source_hash":"","state":{"passed":1}}}"#).unwrap();
        let old = load(dir).unwrap();
        assert!(old.history.is_empty());
        assert!(matches!(old.rules["a.rs"].state, State::Passed(1)));
        update(dir, |ledger| {
            for i in 0..=LIMIT {
                record(
                    &mut ledger.history,
                    "cargo test --test a".into(),
                    i as u64,
                    Outcome::Started,
                );
                finish(
                    &mut ledger.history,
                    "cargo test --test a",
                    Outcome::Passed,
                    Some(1),
                );
            }
            Ok(())
        })
        .unwrap();
        let ledger = load(dir).unwrap();
        assert!(ledger.rules.contains_key("a.rs"));
        assert_eq!(ledger.history.len(), LIMIT);
        assert_eq!(ledger.history[0].source_changes, 1);
        store::publish(&dir.join("tests.json"), b"{}").unwrap();
        update(dir, |ledger| {
            finish(
                &mut ledger.history,
                "cargo test --test a",
                Outcome::Passed,
                Some(1),
            );
            Ok(())
        })
        .unwrap();
        assert!(load(dir).unwrap().history.is_empty());
    }
}
