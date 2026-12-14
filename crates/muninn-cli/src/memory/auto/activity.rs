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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    turn: Option<String>,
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
    turn: Option<String>,
) {
    history.push_back(Batch {
        at_ms: chrono::Utc::now().timestamp_millis(),
        turn,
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

#[derive(Default, Serialize, Deserialize)]
struct Totals {
    source_changes: u64,
    merged: u64,
    runs: usize,
    passed: usize,
    failed: usize,
    reused: usize,
    superseded: usize,
    revoked: usize,
    unfinished: usize,
}

impl Totals {
    fn add(&mut self, batch: &Batch) {
        self.source_changes = self.source_changes.saturating_add(batch.source_changes);
        self.merged = self
            .merged
            .saturating_add(batch.source_changes.saturating_sub(1));
        if batch.outcome != Outcome::Reused {
            self.runs += 1;
        }
        match batch.outcome {
            Outcome::Started => self.unfinished += 1,
            Outcome::Passed => self.passed += 1,
            Outcome::Failed => self.failed += 1,
            Outcome::Reused => self.reused += 1,
            Outcome::Superseded => self.superseded += 1,
            Outcome::Revoked => self.revoked += 1,
        }
    }
}

#[derive(Default, Serialize)]
struct Report {
    #[serde(flatten)]
    totals: Totals,
    current: Current,
    batches: History,
}

impl Report {
    fn build(repo: &GitRepoPaths, ledger: Ledger) -> Self {
        let mut report = Self::default();
        for mut batch in ledger.history {
            report.totals.add(&batch);
            batch.turn = None;
            report.batches.push_back(batch);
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
                self.totals.source_changes,
                self.totals.merged,
                self.totals.runs,
                self.totals.reused
            );
            counts(
                "Runs",
                &[
                    (self.totals.passed, "passed"),
                    (self.totals.failed, "failed"),
                    (self.totals.superseded, "superseded"),
                    (self.totals.revoked, "revoked"),
                    (self.totals.unfinished, "unfinished"),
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

// Consume only the delivery tags, never the history shown by auto receipt.
pub(super) fn take_turn(ledger: &mut Ledger, id: &str) -> TurnAuto {
    let mut report = Totals::default();
    for batch in &mut ledger.history {
        if batch.turn.as_deref() == Some(id) {
            batch.turn = None;
            report.add(batch);
        }
    }
    let mut queued = std::collections::BTreeSet::new();
    let mut skipped = 0;
    for rule in ledger.rules.values_mut() {
        if rule.pending_turn.as_deref() == Some(id) {
            rule.pending_turn = None;
            if rule.state == State::Queued {
                queued.insert(&rule.command);
            } else {
                skipped += 1;
            }
        }
    }
    TurnAuto {
        totals: report,
        queued: queued.len(),
        unverified: skipped,
    }
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct TurnAuto {
    #[serde(flatten)]
    totals: Totals,
    queued: usize,
    unverified: usize,
}

impl TurnAuto {
    pub(super) fn describe(&self, parts: &mut Vec<String>) {
        use super::turn::count;
        let report = &self.totals;
        let pending = self.queued.saturating_add(report.unfinished);
        count(parts, report.passed, "auto run(s) passed");
        count(parts, report.failed, "auto run(s) failed");
        count(parts, report.merged as usize, "change(s) merged");
        count(parts, report.reused, "reused pass(es)");
        count(parts, report.superseded, "superseded");
        count(parts, report.revoked, "revoked");
        count(parts, pending, "auto check(s) pending");
        count(parts, self.unverified, "source(s) unverified");
        if [report.failed, pending, self.unverified, report.superseded]
            .iter()
            .any(|n| *n > 0)
        {
            parts.push("muninn auto status".to_owned());
        }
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
        assert!(load(dir).is_err(), "a legacy rules map is not an approval");
        fs::write(dir.join("tests.json"), br#"{"rules":{},"history":[]}"#).unwrap();
        assert!(load(dir).is_err(), "never import a 4.x ledger");
        let empty = serde_json::to_vec(&Ledger::default()).unwrap();
        store::publish(&dir.join("tests.json"), &empty).unwrap();
        update(dir, |ledger| {
            for i in 0..=LIMIT {
                record(
                    &mut ledger.history,
                    "cargo test --test a".into(),
                    i as u64,
                    Outcome::Started,
                    None,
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
        assert!(ledger.rules.is_empty());
        assert_eq!(ledger.history.len(), LIMIT);
        assert_eq!(ledger.history[0].source_changes, 1);
        store::publish(&dir.join("tests.json"), &empty).unwrap();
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
