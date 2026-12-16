//! Offline, paired evaluation of the project hook. Only explicitly labelled
//! observations have a verdict. A changed hint is never a recovered task.
mod pack;
mod workspace;

use anyhow::{ensure, Context, Result};
use pack::{Case, Event, Expect, Source};
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Instant;
use workspace::Workspace;

const USAGE: &str = "muninn replay PACK.json [TRUSTED_BASELINE [TRUSTED_CANDIDATE]] [--json]";

#[derive(Serialize, PartialEq, Eq, Debug, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum Signal {
    Quiet,
    Gap,
    Hint,
}
#[derive(Serialize, PartialEq, Eq, Debug, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum Action {
    Unchanged,
    Rewritten,
    Denied,
    Allowed,
}

#[derive(Serialize)]
struct Sample {
    signal: Signal,
    #[serde(skip_serializing_if = "Option::is_none")]
    target: Option<(usize, usize)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    peer: Option<(usize, usize)>,
    action: Action,
    elapsed_us: u64,
    hint_bytes: usize,
    #[serde(skip)]
    digest: blake3::Hash,
    #[serde(skip_serializing_if = "Option::is_none")]
    matched: Option<bool>,
}

impl Sample {
    fn new(
        v: &Value,
        elapsed_us: u64,
        expect: Option<&Expect>,
        files: &pack::Files,
    ) -> Result<Self> {
        let output = &v["hookSpecificOutput"];
        let note = output
            .get("additionalContext")
            .or_else(|| v.get("systemMessage"))
            .map(|s| s.as_str().context("Invalid hint"))
            .transpose()?
            .unwrap_or("")
            .trim();
        let signal = if note.is_empty() {
            Signal::Quiet
        } else if note.starts_with("? verification gap ·") {
            Signal::Gap
        } else {
            Signal::Hint
        };
        let decision = output
            .get("permissionDecision")
            .map(|v| v.as_str().context("Invalid decision"))
            .transpose()?;
        if let Some(input) = output.get("updatedInput") {
            ensure!(input["command"].is_string(), "Invalid replacement");
        }
        let action = match decision {
            Some("deny") => Action::Denied,
            Some("allow") | None if output.get("updatedInput").is_some() => Action::Rewritten,
            Some("allow") => Action::Allowed,
            None => Action::Unchanged,
            _ => anyhow::bail!("Unexpected hook decision"),
        };
        let location = |file: &str, line: usize| {
            let index = files.keys().position(|name| name == file)?;
            Some((index + 1, line))
        };
        let target = (signal == Signal::Gap)
            .then(|| note.split(" · ").nth(2))
            .flatten()
            .and_then(|s| s.rsplit_once(':'))
            .and_then(|(file, line)| location(file, line.parse().ok()?));
        let peer = target.and_then(|_| {
            let part = note.split(" · ").nth(3)?;
            let (file, line) = part
                .strip_prefix("from ")
                .or_else(|| part.strip_prefix("to "))?
                .rsplit_once(':')?;
            location(file, line.parse().ok()?)
        });
        let matched = expect.map(|e| match e {
            Expect::Quiet => signal == Signal::Quiet,
            Expect::Hint => signal != Signal::Quiet,
            Expect::Gap {
                file,
                line,
                peer: expected,
            } => {
                target.is_some()
                    && target == location(file, *line)
                    && expected
                        .as_ref()
                        .is_none_or(|p| peer.is_some() && peer == location(&p.file, p.line))
            }
        });
        Ok(Self {
            signal,
            target,
            peer,
            action,
            elapsed_us,
            hint_bytes: note.len(),
            digest: blake3::hash(note.as_bytes()),
            matched,
        })
    }
    fn change(&self, prior: &Self) -> Option<&'static str> {
        if prior.digest != self.digest {
            return Some(match (prior.signal, self.signal) {
                (Signal::Quiet, _) => "added",
                (_, Signal::Quiet) => "lost",
                _ => "changed",
            });
        }
        (self.action != prior.action).then_some("action")
    }
}

#[derive(Default, Serialize)]
struct Score {
    events: usize,
    hints: usize,
    hint_bytes: usize,
    cases_with_hints: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pairs: Option<PairScore>,
    rewrites: usize,
    denials: usize,
    expected_hints: usize,
    hits: usize,
    misses: usize,
    wrong_target: usize,
    expected_quiet: usize,
    unexpected_hints: usize,
    #[serde(skip)]
    times: Vec<u64>,
    total_us: u64,
    median_us: u64,
    p95_us: u64,
}
#[derive(Default, Serialize)]
struct PairScore {
    total: usize,
    passed: usize,
    defect_passed: usize,
    repair_passed: usize,
}
impl PairScore {
    fn record(&mut self, defect: &Row, repair: &Row, baseline: bool) {
        let passes = |row: &Row| {
            row.steps.iter().all(|s| {
                let v = if baseline {
                    s.baseline.as_ref().unwrap()
                } else {
                    &s.candidate
                };
                (v.matched == Some(true) || (s.kind == "stop" && v.signal == Signal::Quiet))
                    && v.action == Action::Unchanged
            })
        };
        let (a, b) = (passes(defect), passes(repair));
        self.total += 1;
        self.defect_passed += usize::from(a);
        self.repair_passed += usize::from(b);
        self.passed += usize::from(a && b);
    }
}
impl Score {
    fn record(&mut self, s: &Sample, label: Option<&Expect>) {
        self.events += 1;
        self.hints += usize::from(s.signal != Signal::Quiet);
        self.hint_bytes += s.hint_bytes;
        self.rewrites += usize::from(s.action == Action::Rewritten);
        self.denials += usize::from(s.action == Action::Denied);
        self.times.push(s.elapsed_us);
        self.total_us += s.elapsed_us;
        match label {
            None => (),
            Some(Expect::Quiet) => {
                self.expected_quiet += 1;
                self.unexpected_hints += usize::from(s.matched == Some(false));
            }
            Some(_) => {
                self.expected_hints += 1;
                if s.matched == Some(true) {
                    self.hits += 1;
                } else if s.signal == Signal::Quiet {
                    self.misses += 1;
                } else {
                    self.wrong_target += 1;
                }
            }
        }
    }
    fn finish(&mut self) {
        self.times.sort_unstable();
        let n = self.times.len();
        if n > 0 {
            self.median_us = (self.times[(n - 1) / 2] + self.times[n / 2]) / 2;
            self.p95_us = self.times[(95 * n).div_ceil(100) - 1];
        }
    }
}

#[derive(Default, Serialize)]
struct Group {
    cases: usize,
    missing_events: usize,
    partial_cases: usize,
    candidate: Score,
    #[serde(skip_serializing_if = "Option::is_none")]
    baseline: Option<Score>,
    #[serde(skip_serializing_if = "Option::is_none")]
    differences: Option<Delta>,
}
#[derive(Default, Serialize)]
struct Delta {
    cases: usize,
    added: usize,
    lost: usize,
    changed: usize,
    actions_changed: usize,
    improved_labels: usize,
    regressed_labels: usize,
}
#[derive(Serialize)]
struct Step {
    event: usize,
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    baseline: Option<Sample>,
    candidate: Sample,
    #[serde(skip_serializing_if = "Option::is_none")]
    difference: Option<&'static str>,
}
#[derive(Serialize)]
struct Row {
    id: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    repair_of: Option<u32>,
    source: Source,
    missing_events: usize,
    first_difference: Option<usize>,
    steps: Vec<Step>,
}
#[derive(Serialize)]
struct Report {
    version: u8,
    pack_blake3: String,
    candidate_blake3: String,
    baseline_blake3: Option<String>,
    groups: BTreeMap<Source, Group>,
    cases: Vec<Row>,
    elapsed_ms: u128,
}

fn play(case: &Case, exe: &Path) -> Result<Vec<Sample>> {
    let mut ws = Workspace::create(case)?;
    let mut samples = vec![];
    for (i, event) in case.events.iter().enumerate() {
        if matches!(event, Event::Missing { .. }) {
            continue;
        }
        let (v, us) = ws
            .play(exe, i + 1, event)
            .with_context(|| format!("Event {}", i + 1))?;
        samples.push(Sample::new(&v, us, event.expected(), &ws.files)?);
    }
    Ok(samples)
}

fn compare(case: &Case, group: &mut Group, before: Option<Vec<Sample>>, after: Vec<Sample>) -> Row {
    let mut row = Row {
        id: case.id,
        repair_of: case.repair_of,
        source: case.source,
        missing_events: 0,
        first_difference: None,
        steps: vec![],
    };
    group.cases += 1;
    let mut before = before.map(Vec::into_iter);
    let mut after = after.into_iter();
    let mut prior_hint = false;
    let mut now_hint = false;
    for (i, event) in case.events.iter().enumerate() {
        let kind = match event {
            Event::Missing { count } => {
                row.missing_events += count;
                continue;
            }
            Event::Edit { .. } => "edit",
            Event::Shell { .. } => "shell",
            Event::Stop {} => "stop",
        };
        let candidate = after.next().unwrap();
        now_hint |= candidate.signal != Signal::Quiet;
        group.candidate.record(&candidate, event.expected());
        let baseline = before.as_mut().and_then(Iterator::next);
        let difference = baseline.as_ref().and_then(|old| {
            prior_hint |= old.signal != Signal::Quiet;
            group
                .baseline
                .get_or_insert_default()
                .record(old, event.expected());
            let delta = group.differences.get_or_insert_default();
            delta.actions_changed += usize::from(old.action != candidate.action);
            delta.improved_labels +=
                usize::from(old.matched == Some(false) && candidate.matched == Some(true));
            delta.regressed_labels +=
                usize::from(old.matched == Some(true) && candidate.matched == Some(false));
            let change = candidate.change(old)?;
            match change {
                "added" => delta.added += 1,
                "lost" => delta.lost += 1,
                "changed" => delta.changed += 1,
                _ => (),
            }
            row.first_difference.get_or_insert(i + 1);
            Some(change)
        });
        row.steps.push(Step {
            event: i + 1,
            kind,
            baseline,
            candidate,
            difference,
        });
    }
    group.partial_cases += usize::from(row.missing_events > 0);
    group.missing_events += row.missing_events;
    group.candidate.cases_with_hints += usize::from(now_hint);
    if let Some(old) = &mut group.baseline {
        old.cases_with_hints += usize::from(prior_hint);
    }
    if let Some(delta) = &mut group.differences {
        delta.cases += usize::from(row.first_difference.is_some());
    }
    row
}

fn binary(path: &str) -> Result<PathBuf> {
    let p = Path::new(path);
    ensure!(
        p.is_absolute() && p.is_file(),
        "Choose an absolute path to a trusted Muninn binary"
    );
    p.canonicalize().context("Cannot resolve hook binary")
}
fn fingerprint(path: &Path) -> Result<String> {
    Ok(blake3::Hasher::new()
        .update_reader(std::fs::File::open(path)?)?
        .finalize()
        .to_hex()
        .to_string())
}

pub(super) fn run(args: &[String]) -> Result<i32> {
    let start = Instant::now();
    let json = args.last().is_some_and(|s| s == "--json");
    let args = &args[..args.len() - usize::from(json)];
    ensure!((1..=3).contains(&args.len()), "{USAGE}");
    let (pack, pack_blake3) = pack::load(Path::new(&args[0]))?;
    let baseline = args.get(1).map(|p| binary(p)).transpose()?;
    let candidate = args
        .get(2)
        .map(|p| binary(p))
        .transpose()?
        .unwrap_or(std::env::current_exe()?);
    let mut report = Report {
        version: 1,
        pack_blake3,
        candidate_blake3: fingerprint(&candidate)?,
        baseline_blake3: baseline.as_deref().map(fingerprint).transpose()?,
        groups: BTreeMap::new(),
        cases: vec![],
        elapsed_ms: 0,
    };
    for (i, case) in pack.cases.iter().enumerate() {
        let old = || {
            baseline
                .as_ref()
                .map(|exe| play(case, exe).with_context(|| format!("Baseline case {}", case.id)))
                .transpose()
        };
        let new = || play(case, &candidate).with_context(|| format!("Candidate case {}", case.id));
        let (before, after) = if i % 2 == 0 {
            (old()?, new()?)
        } else {
            let a = new()?;
            (old()?, a)
        };
        report.cases.push(compare(
            case,
            report.groups.entry(case.source).or_default(),
            before,
            after,
        ));
    }
    for repair in &report.cases {
        if let Some(id) = repair.repair_of {
            let defect = report
                .cases
                .iter()
                .find(|r| r.id == id)
                .context("Missing defect report")?;
            let group = report
                .groups
                .get_mut(&repair.source)
                .context("Missing source group")?;
            group
                .candidate
                .pairs
                .get_or_insert_default()
                .record(defect, repair, false);
            if let Some(old) = &mut group.baseline {
                old.pairs
                    .get_or_insert_default()
                    .record(defect, repair, true);
            }
        }
    }
    for group in report.groups.values_mut() {
        group.candidate.finish();
        if let Some(old) = &mut group.baseline {
            old.finish();
        }
    }
    report.elapsed_ms = start.elapsed().as_millis();
    if json {
        println!("{}", serde_json::to_string(&report)?);
    } else {
        println!(
            "Offline replay · {} cases · {} ms · hook responses only",
            report.cases.len(),
            report.elapsed_ms
        );
        for (source, group) in &report.groups {
            println!(
                "{source:?} · {} cases · {} partial · {} missing events",
                group.cases, group.partial_cases, group.missing_events
            );
            let show = |name: &str, s: &Score| {
                let labels = if s.expected_hints + s.expected_quiet == 0 {
                    "unlabelled".to_owned()
                } else {
                    format!(
                        "{} hits / {} expected · {} wrong target · {} unexpected / {} quiet labels",
                        s.hits,
                        s.expected_hints,
                        s.wrong_target,
                        s.unexpected_hints,
                        s.expected_quiet
                    )
                };
                println!("  {name} · {} hints / {} events · {labels} · {} rewrites · {} denials · median {} µs · p95 {} µs",
                    s.hints, s.events, s.rewrites, s.denials, s.median_us, s.p95_us);
                if let Some(p) = &s.pairs {
                    println!(
                        "    {}/{} pairs passed · {} defects located · {} repairs quiet",
                        p.passed, p.total, p.defect_passed, p.repair_passed
                    );
                }
            };
            if let Some(old) = &group.baseline {
                show("baseline", old);
            }
            show("candidate", &group.candidate);
            if let Some(d) = &group.differences {
                println!(
                    "  {} changed cases · +{} hints · {} lost · {} changed · {} action changes",
                    d.cases, d.added, d.lost, d.changed, d.actions_changed
                );
            }
        }
        for row in &report.cases {
            if let Some(event) = row.first_difference {
                println!("  case {} · first difference at event {event}", row.id);
            }
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn compare_by_event_even_when_hint_totals_are_equal() {
        let case: Case = serde_json::from_value(json!({
            "id": 1, "source":"simulated","base":{},
            "events":[{"kind":"shell","command":"a","expect":"quiet"},
                {"kind":"shell","command":"b","expect":"hint"},
                {"kind":"shell","command":"c"},{"kind":"stop"}]
        }))
        .unwrap();
        let samples = |notes: [&str; 4], us| {
            notes
                .into_iter()
                .zip(&case.events)
                .map(|(note, ev)| {
                    let v = json!({"hookSpecificOutput":{"additionalContext":note}});
                    Sample::new(&v, us, ev.expected(), &case.base).unwrap()
                })
                .collect()
        };
        let mut group = Group::default();
        let row = compare(
            &case,
            &mut group,
            Some(samples(["old", "", "A", ""], 1)),
            samples(["", "new", "B", ""], 5),
        );
        assert_eq!(row.first_difference, Some(1));
        assert!(row.steps[3].difference.is_none());
        let d = group.differences.unwrap();
        assert_eq!(
            (d.added, d.lost, d.changed, d.improved_labels),
            (1, 1, 1, 2)
        );
    }
}
