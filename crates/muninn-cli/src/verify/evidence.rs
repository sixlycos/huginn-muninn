//! Keep intent separate from the command plan. A successful type check or a
//! neighbouring test cannot discharge a request to run a particular file.
use super::*;
use crate::trace_audit::is_typecheck_verifier;
use muninn_polyglot::causal::is_test_rel_path;
use muninn_polyglot::observation::{observations, Observation, Question, Subject};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Passed,
    Failed,
    Incomplete,
    PreflightOnly,
    NoTests,
    ChecksOnly,
    NotApplicable,
}
impl Status {
    pub fn exit(self) -> i32 {
        match self {
            Self::Failed => 1,
            Self::Incomplete => muninn_recorder::signals::VERIFY_INCOMPLETE,
            _ => 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MissingTest {
    pub path: String,
    pub reason: String,
}

// Each state describes the linked target, never coverage of every branch.
// When a target appears in overlapping runners retain the least certain result.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Receipt {
    Planned,
    Cached,
    Passed,
    GroupOnly,
    NotRun,
    Failed,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Evidence {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mutation: Option<mutation::Report>,
    /// An execution plan, never a result. Counts and proofs stay untouched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<PreflightPreview>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub locale_reviews: Vec<locales::LocaleReview>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub transition_reviews: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub observations: Vec<AssertionSite>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub change_points: Vec<muninn_polyglot::observation::discovery::ChangePoint>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub discoveries: Vec<muninn_polyglot::observation::discovery::Finding>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub static_links: Vec<muninn_polyglot::observation::links::Link>,
    #[serde(skip)]
    pub(crate) observation_inputs: BTreeMap<String, u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub questions: Vec<ReviewPoint>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub test_evidence: BTreeMap<String, Receipt>,
    pub requested_tests: BTreeSet<String>,
    pub incomplete_tests: Vec<MissingTest>,
    pub unmapped_files: Vec<String>,
    pub project_gaps: Vec<String>,
    pub test_targets: usize,
    pub typecheck_targets: usize,
    pub other_checks: usize,
    pub test_links: BTreeMap<String, BTreeSet<String>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PreflightPreview {
    pub tests: Vec<String>,
    pub typechecks: Vec<String>,
    pub other_checks: Vec<String>,
    #[serde(skip)]
    direct: BTreeSet<String>,
}

impl PreflightPreview {
    pub fn from_plan(
        graph: &CausalWorkspaceGraph,
        verifiers: &[AffectedVerifier],
        inspected: &[String],
    ) -> Self {
        let mut plan = Self::default();
        for v in verifiers {
            if v.kind == VerifierKind::GoPackages {
                plan.tests.extend(
                    v.args
                        .iter()
                        .skip(1)
                        .map(|pkg| format!("go.test:{}:{pkg}", v.cwd_rel)),
                );
            } else if test_kind(v) {
                let paths = targets(v, graph);
                if paths.is_empty() {
                    plan.tests.extend(v.display_target_labels());
                } else {
                    plan.tests.extend(paths);
                }
            } else if is_typecheck_verifier(v) {
                plan.typechecks.push(v.id.clone());
            } else {
                plan.other_checks.push(v.id.clone());
            }
        }
        // The terminal has room for three tests. Keep direct importers visible
        // without reordering the project command or serializing extra paths.
        if plan.tests.len() > 3 {
            let tests: BTreeSet<_> = plan.tests.iter().collect();
            for path in inspected {
                if let Some(importers) = graph.reverse_importers.get(path) {
                    plan.direct
                        .extend(importers.iter().filter(|f| tests.contains(f)).cloned());
                }
            }
        }
        plan
    }

    pub fn summary(&self, inspected: &[String]) -> String {
        if self.tests.is_empty() && self.typechecks.is_empty() && self.other_checks.is_empty() {
            return "no matching checks in the plan".into();
        }
        let mut summary = format!(
            "planned: {} test target(s), {} typecheck(s), {} other check(s)",
            self.tests.len(),
            self.typechecks.len(),
            self.other_checks.len()
        );
        // Prefer the matching basename for display without disturbing project order.
        let mut names = self.tests.iter().collect::<Vec<_>>();
        if names.len() > 3 {
            let stems: BTreeSet<_> = inspected
                .iter()
                .filter_map(|s| Path::new(s).file_stem())
                .collect();
            names.sort_by_key(|s| {
                let stem = Path::new(s).file_stem().unwrap_or_default();
                let bare = Path::new(stem).file_stem().unwrap_or_default();
                (
                    !self.direct.contains(*s),
                    !stems.contains(stem) && !stems.contains(bare),
                )
            });
        }
        for name in names.iter().take(3) {
            let mut text: String = name
                .chars()
                .filter(|ch| !ch.is_control())
                .take(100)
                .collect();
            if text.len() < name.len() {
                text.push('…');
            }
            summary.push_str(&format!(" · {text}"));
        }
        if names.len() > 3 {
            summary.push_str(" · more in --json");
        }
        summary
    }
}

pub fn named_test(path: &str) -> bool {
    let p = Path::new(path);
    (is_test_rel_path(path)
        || matches!(
            p.file_stem().and_then(|s| s.to_str()),
            Some("test" | "spec")
        ))
        && BuiltinLang::from_path(p).is_some()
}

pub(super) fn test_kind(v: &AffectedVerifier) -> bool {
    match v.kind {
        VerifierKind::CargoCheckPackage => false,
        VerifierKind::ZoneCommand => {
            v.id.contains(".test:") || v.args.first().is_some_and(|a| a == "test")
        }
        _ => true,
    }
}

/// Keep ordered Node groups sequential, including a short circuit after the
/// first failed or unexecuted group. Only unpack the internally generated
/// argument list when individual results were explicitly requested.
fn named_groups(v: &AffectedVerifier, labels: &[String]) -> Option<Vec<AffectedVerifier>> {
    let runs: Vec<(String, Vec<String>)> = serde_json::from_str(v.args.get(2)?).ok()?;
    let mut pending = labels.iter().peekable();
    let mut result = Vec::new();
    let prefix = if v.cwd_rel == "." {
        String::new()
    } else {
        format!("{}/", v.cwd_rel)
    };
    let key = blake3::hash(v.id.as_bytes()).to_hex();
    for (program, args) in runs {
        let target = pending.peek()?;
        let start = args
            .iter()
            .position(|a| format!("{prefix}{}", a.trim_start_matches("./")) == **target)?;
        for arg in &args[start..] {
            let file = pending.next()?;
            if format!("{prefix}{}", arg.trim_start_matches("./")) != *file {
                return None;
            }
            let mut one = args[..start].to_vec();
            one.push(arg.clone());
            result.push(AffectedVerifier {
                id: format!(
                    "node.ordered.{}.{}:{}:{file}",
                    &key[..16],
                    result.len(),
                    v.cwd_rel
                ),
                program: program.clone(),
                args: one,
                kind: v.kind.clone(),
                cwd_rel: v.cwd_rel.clone(),
                reason: v.reason.clone(),
                cone_files: v.cone_files.clone(),
            });
        }
    }
    pending.next().is_none().then_some(result)
}

pub(super) fn chain(v: &AffectedVerifier) -> Option<&str> {
    v.id.strip_prefix("node.ordered.")?
        .split_once('.')
        .map(|(k, _)| k)
}

// Only split already file-addressable runners. Preserve loader/order/flags and
// keep the full dependency set. Never infer success for one file from a batch.
pub fn isolate_named(
    verifiers: Vec<AffectedVerifier>,
    named: &BTreeSet<String>,
) -> Vec<AffectedVerifier> {
    if named.is_empty() {
        return verifiers;
    }
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for mut v in verifiers {
        let labels = v.display_target_labels();
        if v.is_grouped_node_test() && labels.iter().any(|f| named.contains(f)) {
            if let Some(chain) = named_groups(&v, &labels) {
                out.extend(chain);
                continue;
            }
        }
        let n = labels.len();
        let split = matches!(
            v.kind,
            VerifierKind::NodeTestFiles | VerifierKind::PytestFiles
        ) && n > 1
            && labels.iter().any(|f| named.contains(f))
            && n <= v.args.len()
            && labels
                .iter()
                .zip(&v.args[v.args.len() - n..])
                .all(|(path, arg)| {
                    let file = arg.strip_prefix("./").unwrap_or(arg);
                    path == file || path == &format!("{}/{file}", v.cwd_rel)
                });
        if split {
            let batch_id = std::mem::take(&mut v.id);
            let prefix = batch_id.rsplit_once(':').unwrap().0;
            let files = v.args.split_off(v.args.len() - n);
            for (path, arg) in labels.iter().zip(files) {
                let mut single = v.clone();
                single.id = format!("{prefix}:{path}");
                single.args.push(arg);
                if seen.insert(single.id.clone()) {
                    out.push(single);
                }
            }
        } else if seen.insert(v.id.clone()) {
            out.push(v);
        }
    }
    out
}

fn targets(v: &AffectedVerifier, graph: &CausalWorkspaceGraph) -> Vec<String> {
    match v.kind {
        VerifierKind::StandaloneScript => {
            v.id.split_once(':')
                .map(|(_, f)| vec![f.to_owned()])
                .unwrap_or_default()
        }
        VerifierKind::NodeTestFiles | VerifierKind::PytestFiles => v.display_target_labels(),
        // An opaque package script cannot prove individual files. A direct
        // node entry point names exactly one file, even when invoked via npm.
        VerifierKind::ZoneCommand if test_kind(v) => {
            let wd = if v.cwd_rel == "." { "" } else { &v.cwd_rel };
            let manifest = Path::new(&graph.report.workspace_root)
                .join(wd)
                .join("package.json");
            let Some(json) = fs::read(manifest)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
            else {
                return Vec::new();
            };
            let parts = json["scripts"]["test"]
                .as_str()
                .unwrap_or("")
                .split_whitespace()
                .collect::<Vec<_>>();
            match parts.as_slice() {
                ["node", file]
                    if !file.starts_with('-')
                        && file
                            .chars()
                            .all(|c| c.is_alphanumeric() || "./_-".contains(c)) =>
                {
                    vec![Path::new(wd)
                        .join(file.trim_start_matches("./"))
                        .to_string_lossy()
                        .replace('\\', "/")]
                }
                _ => Vec::new(),
            }
        }
        VerifierKind::CargoIntegrationTest => graph
            .rust_packages
            .iter()
            .flat_map(|p| {
                p.integration_tests.iter().filter_map(|(n, f)| {
                    (v.id == format!("rust.test:{}:{n}", p.name)).then_some(f.clone())
                })
            })
            .collect(),
        VerifierKind::GoPackages => graph
            .files
            .keys()
            .filter(|f| {
                f.ends_with("_test.go")
                    && v.args.iter().skip(1).any(|arg| {
                        let wd = Path::new(v.cwd_rel.trim_start_matches("./"));
                        Path::new(f).parent()
                            == Some(
                                wd.join(arg.trim_start_matches("./").trim_end_matches('.'))
                                    .as_path(),
                            )
                    })
            })
            .cloned()
            .collect(),
        _ => Vec::new(),
    }
}

struct IndexedTestVerifier<'a> {
    verifier: &'a AffectedVerifier,
    paths: Vec<String>,
    cone_set: std::collections::HashSet<&'a str>,
    named_tests_in_cone: Vec<&'a str>,
}

pub(crate) struct VerifierLinkIndex<'a> {
    entries: Vec<IndexedTestVerifier<'a>>,
}

impl<'a> VerifierLinkIndex<'a> {
    pub(crate) fn build(graph: &CausalWorkspaceGraph, verifiers: &'a [AffectedVerifier]) -> Self {
        let mut pkg_test_script_cache: std::collections::HashMap<String, Option<String>> =
            std::collections::HashMap::new();
        let mut entries = Vec::new();

        for v in verifiers.iter().filter(|v| test_kind(v)) {
            let paths = if v.kind == VerifierKind::ZoneCommand {
                let wd = if v.cwd_rel == "." { "" } else { &v.cwd_rel };
                let direct_entry =
                    pkg_test_script_cache
                        .entry(wd.to_string())
                        .or_insert_with(|| {
                            let manifest = Path::new(&graph.report.workspace_root)
                                .join(wd)
                                .join("package.json");
                            let json = fs::read(manifest).ok().and_then(|b| {
                                serde_json::from_slice::<serde_json::Value>(&b).ok()
                            })?;
                            let parts = json["scripts"]["test"]
                                .as_str()
                                .unwrap_or("")
                                .split_whitespace()
                                .collect::<Vec<_>>();
                            match parts.as_slice() {
                                ["node", file]
                                    if !file.starts_with('-')
                                        && file
                                            .chars()
                                            .all(|c| c.is_alphanumeric() || "./_-".contains(c)) =>
                                {
                                    Some(
                                        Path::new(wd)
                                            .join(file.trim_start_matches("./"))
                                            .to_string_lossy()
                                            .replace('\\', "/"),
                                    )
                                }
                                _ => None,
                            }
                        });
                direct_entry.iter().cloned().collect()
            } else {
                targets(v, graph)
            };

            let mut cone_set = std::collections::HashSet::new();
            let mut named_tests_in_cone = Vec::new();
            if paths.is_empty() {
                if v.kind == VerifierKind::CargoLibUnit {
                    cone_set = v.cone_files.iter().map(String::as_str).collect();
                } else if v.kind == VerifierKind::ZoneCommand {
                    named_tests_in_cone = v
                        .cone_files
                        .iter()
                        .map(String::as_str)
                        .filter(|f| named_test(f))
                        .collect();
                }
            }

            entries.push(IndexedTestVerifier {
                verifier: v,
                paths,
                cone_set,
                named_tests_in_cone,
            });
        }

        Self { entries }
    }
}

impl Evidence {
    pub fn status(&self, failed: bool, fast: bool) -> Status {
        if failed {
            Status::Failed
        } else if !self.incomplete_tests.is_empty() {
            Status::Incomplete
        } else if fast {
            Status::PreflightOnly
        } else if self.test_targets > 0 {
            Status::Passed
        } else if self.typecheck_targets + self.other_checks > 0 {
            Status::ChecksOnly
        } else if self.unmapped_files.is_empty() && self.project_gaps.is_empty() {
            Status::NotApplicable
        } else {
            Status::NoTests
        }
    }

    pub fn finish(
        &mut self,
        graph: &CausalWorkspaceGraph,
        verifiers: &[AffectedVerifier],
        outcomes: &[VerifierOutcome],
        fast: bool,
    ) {
        for link in self
            .test_links
            .values()
            .flatten()
            .chain(self.requested_tests.iter())
        {
            self.test_evidence.insert(link.clone(), Receipt::Planned);
        }
        let mut accounted = BTreeSet::new();
        let mut missing = BTreeMap::new();
        for (v, o) in verifiers.iter().zip(outcomes) {
            if !test_kind(v) {
                if is_typecheck_verifier(v) {
                    self.typecheck_targets += 1;
                } else {
                    self.other_checks += 1;
                }
                continue;
            }
            let paths = targets(v, graph);
            let receipt = if o.not_run.is_some() {
                Receipt::NotRun
            } else if paths.len() > 1 || (paths.is_empty() && v.kind == VerifierKind::ZoneCommand) {
                Receipt::GroupOnly
            } else if !o.passed {
                Receipt::Failed
            } else if o.cached {
                Receipt::Cached
            } else {
                Receipt::Passed
            };
            for name in paths.iter().chain(std::iter::once(&v.id)) {
                if let Some(state) = self.test_evidence.get_mut(name) {
                    *state = (*state).max(receipt);
                }
            }
            if o.not_run.is_none() {
                self.test_targets += v.target_unit_count();
            }
            for path in &paths {
                if !self.requested_tests.contains(path) {
                    continue;
                }
                if let Some(reason) = &o.not_run {
                    missing.insert(path.clone(), reason.clone());
                } else if paths.len() == 1 || v.kind == VerifierKind::GoPackages {
                    accounted.insert(path.clone());
                }
            }
        }
        if !fast {
            for state in self.test_evidence.values_mut() {
                if *state == Receipt::Planned {
                    *state = Receipt::NotRun;
                }
            }
        }
        for site in &mut self.observations {
            site.target = self
                .test_evidence
                .get(&site.test)
                .copied()
                .unwrap_or(Receipt::NotRun);
        }
        for path in self.requested_tests.difference(&accounted) {
            let reason = missing.remove(path).unwrap_or_else(|| {
                if fast {
                    "preflight only (--fast)".into()
                } else {
                    "no file-specific result or valid proof; check the project test entry point"
                        .into()
                }
            });
            self.incomplete_tests.push(MissingTest {
                path: path.clone(),
                reason,
            });
        }
    }

    pub(crate) fn link_indexed(
        &mut self,
        graph: &CausalWorkspaceGraph,
        origin: &str,
        traced: Vec<String>,
        index: &VerifierLinkIndex<'_>,
        declared: &BTreeSet<String>,
    ) {
        let cone = graph.extend_affected_files(&[origin.to_owned()], traced.into_iter().collect());
        let mut links = BTreeSet::new();
        for entry in &index.entries {
            let v = entry.verifier;
            let is_declared = declared.contains(&v.id);
            for p in &entry.paths {
                if is_declared || cone.contains(p) {
                    links.insert(p.clone());
                }
            }
            if entry.paths.is_empty()
                && (is_declared
                    || (v.kind == VerifierKind::CargoLibUnit && entry.cone_set.contains(origin))
                    || (v.kind == VerifierKind::ZoneCommand
                        && entry.named_tests_in_cone.iter().any(|f| cone.contains(*f))))
            {
                links.insert(v.id.clone());
            }
        }
        if !links.is_empty() {
            self.test_links.insert(origin.to_owned(), links);
        } else if BuiltinLang::from_path(Path::new(origin)).is_some()
            && !self.requested_tests.contains(origin)
        {
            self.unmapped_files.push(origin.to_owned());
        }
    }

    #[allow(dead_code)]
    pub fn link(
        &mut self,
        graph: &CausalWorkspaceGraph,
        origin: &str,
        traced: Vec<String>,
        verifiers: &[AffectedVerifier],
        declared: &BTreeSet<String>,
    ) {
        let index = VerifierLinkIndex::build(graph, verifiers);
        self.link_indexed(graph, origin, traced, &index, declared);
    }
}

// Only use runner summaries. A standalone assertion script may pass silently.
pub fn not_run(root: &Path, v: &AffectedVerifier, exit: i32, raw: &str) -> Option<String> {
    if raw.starts_with("[spawn-error]") || raw.starts_with("[timeout]") {
        return Some(raw.lines().next().unwrap_or_default().to_owned());
    }
    if !test_kind(v) {
        return None;
    }
    let pytest = v.program.ends_with("pytest") || v.args.iter().any(|a| a == "pytest");
    if exit != 0 && !(pytest && exit == 5) {
        return None;
    }
    let clean = strip_ansi(raw).to_ascii_lowercase();
    let lines = || clean.lines().map(str::trim);
    // Node --test may report one passing *file* for an empty suite.
    // A plain assertion script has no registered cases and may still be valid.
    let file_only = v.kind == VerifierKind::NodeTestFiles
        && v.target_unit_count() == 1
        && lines().any(|l| l == "# tests 1")
        && v.args.last().is_some_and(|arg| {
            let name = arg.trim_start_matches("./").to_ascii_lowercase();
            lines().any(|l| l == format!("# subtest: {name}"))
        })
        && v.display_target_labels()
            .first()
            .and_then(|rel| resolve_confined_workspace_file(root, rel))
            .is_some_and(|(_, p)| {
                fs::read_to_string(&p)
                    .is_ok_and(|src| muninn_polyglot::causal::inert_node_test_module(&p, &src))
            });
    let empty = file_only
        || (pytest && exit == 5)
        || lines().any(|s| {
            s.starts_with("no tests found")
                || s.starts_with("ran 0 tests")
                || s == "# tests 0"
                || s == "# pass 0"
                || s == "ℹ pass 0"
                || s.starts_with("no tests ran")
                || s == "1..0"
                || s.starts_with("tests  no tests")
                || s.starts_with("tests:       0 total")
        });
    static SKIP: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?m)^(?:=+ )?\d+ skipped(?:, \d+ (?:deselected|warnings?))* in [\d.]+s(?: =+)?\s*$",
        )
        .unwrap()
    });
    let skipped = (pytest && SKIP.is_match(&clean))
        || lines().any(|s| {
            s.strip_prefix("ok (skipped=")
                .and_then(|t| t.strip_suffix(')'))
                .is_some_and(|n| lines().any(|l| l.starts_with(&format!("ran {n} test"))))
        });
    let empty_rust = matches!(
        v.kind,
        VerifierKind::CargoIntegrationTest | VerifierKind::CargoLibUnit
    ) && lines().any(|s| s.starts_with("test result: ok. 0 passed"))
        && !lines().any(|s| {
            s.starts_with("test result: ok.") && !s.starts_with("test result: ok. 0 passed")
        });
    (empty || skipped || empty_rust)
        .then(|| "runner reported zero active tests (empty, skipped or pending)".to_owned())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewPoint {
    pub source: String,
    pub line: usize,
    pub slot: usize,
    pub subject: Subject,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssertionSite {
    pub source: String,
    pub line: usize,
    pub subject: Subject,
    pub test: String,
    pub assertion_line: usize,
    pub observes: Observation,
    pub target: Receipt,
    // Two changed keys may occupy the same source line.
    pub slot: usize,
}

pub(crate) fn observe(
    sites: &mut Vec<AssertionSite>,
    source: &str,
    questions: &[Question],
    test: &str,
    raw: &str,
) {
    if sites.len() >= 64 {
        return;
    }
    for (slot, hit) in observations(Path::new(source), questions, Path::new(test), raw)
        .into_iter()
        .enumerate()
    {
        if sites.len() >= 64 {
            break;
        }
        if let Some((observes, assertion_line)) = hit {
            let q = &questions[slot];
            sites.push(AssertionSite {
                source: source.into(),
                line: q.line,
                subject: q.subject,
                test: test.into(),
                assertion_line,
                observes,
                target: Receipt::Planned,
                slot,
            });
        }
    }
}

impl AssertionSite {
    pub fn gap(&self) -> Option<&'static str> {
        match self.observes {
            Observation::OtherField => {
                Some("assertion compares another field. Check the changed return field.")
            }
            Observation::OtherCase => Some(
                "assertion supplies a different case. Check the changed branch with real input.",
            ),
            Observation::Fixture => {
                Some("assertion supplies this case itself. Check whether the producer emits it.")
            }
            Observation::CallInput | Observation::FieldComparison => None,
        }
    }
    pub fn strongest(&self, sites: &[Self]) -> bool {
        !sites.iter().any(|s| {
            s.source == self.source
                && s.slot == self.slot
                && s.target == self.target
                && s.observes > self.observes
        })
    }
}
impl Evidence {
    pub(super) fn observation_gap(&self) -> Option<String> {
        if let Some(discovery) = self.discoveries.first() {
            return Some(discovery.note());
        }
        if let Some(link) = self
            .static_links
            .iter()
            .find(|link| link.needs_review(&self.static_links))
        {
            if let Some(step) = link
                .through
                .iter()
                .find(|s| s.file == link.changed)
                .or_else(|| link.through.first())
            {
                return Some(format!("? verification gap · {}:{} → {}:{} → {}:{} · final value differs from the branch comparison. Check the composed result.",
                    link.producer,link.produced_at,step.file,step.line,link.consumer,link.compared_at));
            }
            return Some(format!("? verification gap · {}:{} → {}:{} · returned literal differs from the branch comparison. Check them together.",
                link.producer,link.produced_at,link.consumer,link.compared_at));
        }
        self.observations
            .iter()
            .filter(|s| s.target == Receipt::Passed && s.strongest(&self.observations))
            .find_map(|s| {
                Some(format!(
                    "? verification gap · {}:{} · {}:{} target passed · {}",
                    s.source,
                    s.line,
                    s.test,
                    s.assertion_line,
                    s.gap()?
                ))
            })
    }
}
