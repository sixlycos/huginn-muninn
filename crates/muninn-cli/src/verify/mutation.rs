//! A deliberately separate diagnostic, never a test receipt. Reuse the
//! selected project command and challenge only a witnessed relationship.
use super::*;
use muninn_rules::local_safety::contains_secret;
mod replay;
use replay::Snapshot;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Skipped,
    NoFlow,
    Inconclusive,
    Survived,
    Caught,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Unobserved {
    producer: String,
    consumer: String,
    connection: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Operand {
    source: String,
    output: String,
    retained: usize,
    converted: usize,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
struct FieldRead {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    operands: Vec<Operand>,
    producer: String,
    consumer: String,
    reads: usize,
    same_value: usize,
    matched_literal: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Report {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    field_reads: Vec<FieldRead>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    unobserved: Option<Unobserved>,
    status: Outcome,
    reason: String,
    test: Option<String>,
    producer: Option<String>,
    consumer: Option<String>,
    operation: Option<Operation>,
    selection: Option<Selection>,
    candidate_count: usize,
    assertion_line: Option<usize>,
    distinct_inputs: usize,
    changed_inputs: usize,
    replays: usize,
    elapsed_ms: u64,
}
impl Report {
    fn finish(&mut self, status: Outcome, reason: &str) {
        self.status = status;
        self.reason = reason.into();
    }
    pub fn summary(&self) -> String {
        let tag = match self.status {
            Outcome::Survived => "? mutation survived",
            Outcome::Caught => "mutation caught",
            Outcome::Inconclusive => "? mutation inconclusive",
            Outcome::NoFlow => "mutation not exercised",
            Outcome::Skipped => "mutation skipped",
        };
        let mut line = format!("  {tag} · ");
        if let (Some(a), Some(b), Some(op)) = (&self.producer, &self.consumer, self.operation) {
            let value = match op {
                Operation::EmptyArray => "[]",
                Operation::EmptyString => "empty string",
            };
            line.push_str(&format!(
                "{a} → {b} · {value} for {} distinct input(s) · ",
                self.changed_inputs
            ));
        }
        if let (Some(test), Some(n)) = (&self.test, self.assertion_line) {
            line.push_str(&format!("empty-compatible check at {test}:{n} · "));
        }
        line.push_str(&format!(
            "{} · {} extra run(s), {}ms",
            self.reason, self.replays, self.elapsed_ms
        ));
        if let Some(f) = self.field_reads.iter().max_by_key(|f| f.operands.len()) {
            for op in &f.operands {
                line.push_str(&format!(
                    "\n  field operand · {} → {} · {} retained · {} different outputs",
                    op.source, op.output, op.retained, op.converted
                ));
            }
            line.push_str(&format!("\n  field read · {} → {} · {} reads · {} retained the returned value · {} matched the comparison",f.producer,f.consumer,f.reads,f.same_value,f.matched_literal));
        }
        if let Some(gap) = &self.unobserved {
            line.push_str(&format!(
                "\n  ? {} · both functions ran, but no matching handoff was observed. Test them together.",
                gap.connection
            ));
        }
        line
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Operation {
    EmptyArray,
    EmptyString,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Selection {
    EmptyCompatible,
    NoDirectComparison,
    ObservedFlow,
}

#[derive(Debug, Deserialize)]
struct Edge {
    from: usize,
    to: usize,
    op: Operation,
    distinct: usize,
    changed: usize,
    line: usize,
    weak: usize,
    compared: usize,
    subset: Vec<String>,
    changes: usize,
    calls: usize,
    signature: String,
}
impl Edge {
    fn challengeable(&self) -> bool {
        self.weak > 0 && (self.weak == self.distinct || self.subset.len() == self.weak)
    }
    fn key(&self) -> String {
        let op = match self.op {
            Operation::EmptyArray => "empty_array",
            Operation::EmptyString => "empty_string",
        };
        format!("{}/{}/{op}", self.from, self.to)
    }
}
#[derive(Deserialize)]
struct OperandCount {
    site: usize,
    retained: usize,
    converted: usize,
}
#[derive(Deserialize)]
struct ReadCount {
    path: Vec<OperandCount>,
    from: usize,
    to: usize,
    count: usize,
    same: usize,
    matched: usize,
}

#[derive(Deserialize)]
struct Trace {
    fields: Vec<ReadCount>,
    overflow: bool,
    observed: Vec<Edge>,
    unobserved: Vec<[usize; 3]>,
}

/// Keep a digest of the ordered test labels, never the labels themselves.
/// Refuse empty, partial, skipped and ambiguous TAP transcripts.
#[derive(PartialEq)]
struct Suite {
    labels: blake3::Hash,
    failed: usize,
    assertions: usize,
}
impl Suite {
    fn read(output: &str) -> Option<Self> {
        let mut h = blake3::Hasher::new();
        let mut total = 0;
        let mut failed = 0;
        let mut assertions = 0;
        let mut counts = BTreeMap::new();
        for line in output.lines().map(str::trim) {
            if let Some(label) = line
                .strip_prefix("ok ")
                .or_else(|| line.strip_prefix("not ok "))
            {
                total += 1;
                failed += usize::from(line.starts_with("not ok "));
                h.update(label.as_bytes());
                h.update(b"\n");
            } else if let Some((key, n)) = line.strip_prefix("# ").and_then(|s| s.split_once(' ')) {
                if matches!(
                    key,
                    "pass" | "tests" | "fail" | "todo" | "skipped" | "cancelled" | "suites"
                ) && counts.insert(key, n.parse::<usize>().ok()?).is_some()
                {
                    return None;
                }
            } else if line == "code: 'ERR_ASSERTION'" || line == "code: ERR_ASSERTION" {
                assertions += 1;
            }
        }
        if total == 0
            || counts.get("tests")? != &total
            || counts.get("pass")? != &(total - failed)
            || counts.get("fail")? != &failed
            || ["cancelled", "skipped", "todo"]
                .iter()
                .any(|k| counts.get(k) != Some(&0))
        {
            return None;
        }
        Some(Self {
            labels: h.finalize(),
            failed,
            assertions,
        })
    }
}

pub(super) struct Plan<'a> {
    candidate: Option<&'a AffectedVerifier>,
    baseline: Option<(Suite, Vec<String>)>,
}

impl<'a> Plan<'a> {
    pub fn select(vs: &'a [AffectedVerifier], requested: &BTreeSet<String>) -> Self {
        let mut candidates = vs.iter().filter(|v| {
            if v.kind != VerifierKind::NodeTestFiles
                || v.program != "node"
                || v.is_grouped_node_test()
                || evidence::chain(v).is_some()
            {
                return false;
            }
            let labels = v.display_target_labels();
            labels.len() == 1
                && (requested.is_empty() || requested.contains(&labels[0]))
                && replay::supported(v, &labels[0])
        });
        let candidate = candidates.next().filter(|_| candidates.next().is_none());
        Self {
            candidate,
            baseline: None,
        }
    }
    pub fn selects(&self, v: &AffectedVerifier) -> bool {
        self.candidate.is_some_and(|orig| std::ptr::eq(v, orig))
    }
    pub fn baseline(&mut self, v: &AffectedVerifier, exit: i32, raw: &str, reads: &[String]) {
        if self.selects(v) && exit == 0 {
            self.baseline = Suite::read(raw)
                .filter(|s| s.failed == 0)
                .map(|s| (s, reads.to_vec()));
        }
    }
    pub fn run(self, root: &Path, inspected: &[String], status: Status, timeout: u64) -> Report {
        let start = Instant::now();
        let mut report = Report {
            field_reads: vec![],
            unobserved: None,
            status: Outcome::Skipped,
            reason: String::new(),
            test: None,
            producer: None,
            consumer: None,
            operation: None,
            selection: None,
            candidate_count: 0,
            assertion_line: None,
            distinct_inputs: 0,
            changed_inputs: 0,
            replays: 0,
            elapsed_ms: 0,
        };
        if status != Status::Passed {
            report.finish(Outcome::Skipped, "requires a passing project check");
        } else if let (Some(v), Some(original)) = (self.candidate, self.baseline) {
            if let Err(reason) = diagnose(root, v, inspected, original, timeout, &mut report) {
                report.finish(Outcome::Inconclusive, reason);
            }
        } else if self.candidate.is_none() {
            report.finish(Outcome::Skipped, "select one supported Node test file");
        } else {
            report.finish(
                Outcome::Inconclusive,
                "original test transcript incomplete or unsupported",
            );
        }
        report.elapsed_ms = start.elapsed().as_millis() as u64;
        report
    }
}

fn diagnose(
    root: &Path,
    v: &AffectedVerifier,
    inspected: &[String],
    baseline: (Suite, Vec<String>),
    timeout: u64,
    r: &mut Report,
) -> Result<(), &'static str> {
    let (original, reads) = baseline;
    let snapshot = Snapshot::capture(root, v, &reads)?;
    r.test = Some(v.display_target_labels()[0].clone());
    if snapshot.sites.len() < 2 {
        r.finish(Outcome::NoFlow, "too few supported functions");
        return Ok(());
    }
    let (status, control, trace) = snapshot.run(v, "observe", &[], timeout, r)?;
    if status != 0 || control != original {
        return Err("control did not reproduce the original passing tests");
    }
    for item in &trace.fields {
        let a = snapshot.fields[item.from];
        let b = snapshot.fields[item.to];
        let producer = &snapshot.sites[a.function].0;
        let consumer = &snapshot.sites[b.function].0;
        let at_field = |site: usize| {
            let f = snapshot.fields[site];
            format!("{}:{}", snapshot.sites[f.function].0, f.line)
        };
        if producer != consumer
            || item
                .path
                .iter()
                .any(|r| snapshot.sites[snapshot.fields[r.site].function].0 != *producer)
        {
            let operands = item
                .path
                .iter()
                .enumerate()
                .map(|(i, v)| Operand {
                    source: at_field(v.site),
                    output: at_field(item.path.get(i + 1).map_or(item.from, |next| next.site)),
                    retained: v.retained,
                    converted: v.converted,
                })
                .collect();
            r.field_reads.push(FieldRead {
                operands,
                producer: format!("{producer}:{}", a.line),
                consumer: format!("{consumer}:{}", b.line),
                reads: item.count,
                same_value: item.same,
                matched_literal: item.matched,
            });
        }
    }
    let focus = |site: usize| inspected.contains(&snapshot.sites[site].0);
    let at = |i: usize| {
        let (path, line) = &snapshot.sites[i];
        format!("{path}:{line}")
    };
    if let Some(&[from, to, site]) = trace
        .unobserved
        .iter()
        .max_by_key(|[a, b, c]| focus(*a) || focus(*b) || focus(*c))
    {
        r.unobserved = Some(Unobserved {
            producer: at(from),
            consumer: at(to),
            connection: at(site),
        });
    }
    let mut candidates = trace
        .observed
        .iter()
        .filter(|e| e.distinct >= 2 && e.changes == 0)
        .collect::<Vec<_>>();
    r.candidate_count = candidates.len();
    // A known weak operand can outrank a popular path. An unrecognized
    // assertion can only break a tie, or incidental helpers win by default.
    candidates.sort_by_key(|e| {
        std::cmp::Reverse((
            e.challengeable(),
            focus(e.from) || focus(e.to),
            if e.challengeable() { e.weak } else { 0 },
            e.distinct,
            e.compared == 0,
        ))
    });
    let Some(target) = candidates.first() else {
        r.finish(Outcome::NoFlow, "no matching flow with two distinct inputs");
        return Ok(());
    };
    r.producer = Some(at(target.from));
    r.consumer = Some(at(target.to));
    r.distinct_inputs = target.distinct;
    r.operation = Some(target.op);
    r.selection = Some(if target.challengeable() {
        r.assertion_line = Some(target.line);
        Selection::EmptyCompatible
    } else if target.compared == 0 {
        Selection::NoDirectComparison
    } else {
        Selection::ObservedFlow
    });
    let key = target.key();
    let (exit, run, trial) = snapshot.run(v, &key, &target.subset, timeout, r)?;
    let changed = trial
        .observed
        .iter()
        .find(|e| e.key() == key && e.changes > 0 && e.distinct > 0)
        .ok_or("mutation did not activate")?;
    r.changed_inputs = changed.changed;
    let expected = if target.subset.is_empty() {
        target.distinct
    } else {
        target.weak
    };
    if run.labels != original.labels {
        return Err("different tests ran in the replay");
    }
    if exit == 0
        && run.failed == 0
        && changed.distinct == target.distinct
        && changed.changed == expected
        && (!target.subset.is_empty() || changed.calls == changed.changes)
        && changed.calls == target.calls
        && changed.signature == target.signature
    {
        r.finish(
            Outcome::Survived,
            "tests still passed, check the expected result",
        );
    } else if exit == 1 && run.failed > 0 && run.assertions == run.failed {
        r.finish(Outcome::Caught, "an assertion failed");
    } else {
        return Err("unstable observations or non-assertion failure");
    }
    Ok(())
}
