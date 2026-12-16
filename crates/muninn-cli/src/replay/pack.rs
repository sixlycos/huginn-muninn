//! Input is self-contained. No checkout paths, commands to launch or executables
//! are resolved from a pack. Reject ambiguous edits before running either arm.
use anyhow::{ensure, Context, Result};
use muninn_rules::local_safety::contains_secret;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::Path;

pub(super) type Files = BTreeMap<String, String>;
const MAX_FILE: usize = 300 * 1024;
const MAX_PACK: u64 = 32 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Pack {
    version: u8,
    pub cases: Vec<Case>,
}

#[derive(Deserialize, Serialize, Clone, Copy, Eq, PartialEq, Ord, PartialOrd, Debug)]
#[serde(rename_all = "snake_case")]
pub(super) enum Source {
    Recorded,
    Reconstructed,
    Simulated,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Case {
    pub id: u32,
    pub repair_of: Option<u32>,
    pub source: Source,
    #[serde(deserialize_with = "snapshot")]
    pub base: Files,
    pub events: Vec<Event>,
}

fn snapshot<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Files, D::Error> {
    struct Snapshot;
    impl<'de> serde::de::Visitor<'de> for Snapshot {
        type Value = Files;
        fn expecting(&self, fmt: &mut std::fmt::Formatter) -> std::fmt::Result {
            fmt.write_str("a snapshot of unique file names")
        }
        fn visit_map<M: serde::de::MapAccess<'de>>(self, mut map: M) -> Result<Files, M::Error> {
            let mut files = Files::new();
            while let Some((name, text)) = map.next_entry()? {
                if files.insert(name, text).is_some() {
                    return Err(serde::de::Error::custom("duplicate path"));
                }
            }
            Ok(files)
        }
    }
    d.deserialize_map(Snapshot)
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Expect {
    Quiet,
    Hint,
    Gap {
        file: String,
        line: usize,
        peer: Option<Peer>,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Peer {
    pub file: String,
    pub line: usize,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Event {
    Edit {
        patch: String,
        #[serde(default)]
        no_newline: Vec<String>,
        expect: Option<Expect>,
    },
    Shell {
        command: String,
        expect: Option<Expect>,
    },
    Stop {},
    Missing {
        count: usize,
    },
}

impl Event {
    pub fn expected(&self) -> Option<&Expect> {
        match self {
            Self::Edit { expect, .. } | Self::Shell { expect, .. } => expect.as_ref(),
            _ => None,
        }
    }
}

fn safe(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 240
        && !contains_secret(name)
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_./[]()@ ".contains(&c))
        && name.split('/').all(|part| {
            let stem = part.split('.').next().unwrap_or("").to_ascii_lowercase();
            !part.is_empty()
                && !part.starts_with('.')
                && !part.ends_with(['.', ' '])
                && !part.starts_with(' ')
                && !crate::hook::eligibility::private(part)
                && !matches!(stem.as_str(), "aux" | "nul" | "con" | "prn")
                && !((stem.starts_with("com") || stem.starts_with("lpt"))
                    && stem.len() == 4
                    && stem.as_bytes()[3].is_ascii_digit())
        })
}
fn validate(files: &Files) -> Result<()> {
    ensure!(files.len() <= 128, "Too many files");
    let mut seen = BTreeSet::new();
    let mut size = 0;
    for (name, s) in files {
        ensure!(
            safe(name) && seen.insert(name.to_ascii_lowercase()),
            "Unsafe or duplicate path"
        );
        size += s.len();
        ensure!(
            s.len() <= MAX_FILE
                && size <= 8 * 1024 * 1024
                && !s.contains('\0')
                && !contains_secret(s),
            "Unsafe or oversized file"
        );
    }
    Ok(())
}

// Match old-side lines in order. Never guess which occurrence was edited.
// Offsets refer to the preimage, so one hunk cannot match text it just added.
fn update(old: &str, lines: &[&str]) -> Result<String> {
    let before: Vec<_> = old.lines().collect();
    let mut cursor = 0;
    let mut result = Vec::new();
    let mut changed = false;
    for hunk in lines
        .split(|l| l.starts_with("@@"))
        .filter(|h| !h.is_empty())
    {
        let mut from = Vec::new();
        let mut to = Vec::new();
        for line in hunk {
            let body = line.get(1..).context("Malformed patch line")?;
            match line.as_bytes()[0] {
                b' ' => {
                    from.push(body);
                    to.push(body);
                }
                b'-' => {
                    from.push(body);
                    changed = true;
                }
                b'+' => {
                    to.push(body);
                    changed = true;
                }
                _ => anyhow::bail!("Unknown patch line"),
            }
        }
        ensure!(!from.is_empty(), "Missing context");
        let mut found = before[cursor..]
            .windows(from.len())
            .enumerate()
            .filter(|(_, w)| *w == from);
        let at = cursor + found.next().context("Patch does not match snapshot")?.0;
        ensure!(found.next().is_none(), "Ambiguous patch context");
        result.extend_from_slice(&before[cursor..at]);
        result.extend(to);
        cursor = at + from.len();
    }
    ensure!(changed, "Empty update");
    result.extend_from_slice(&before[cursor..]);
    Ok(result.join("\n") + if result.is_empty() { "" } else { "\n" })
}

pub(super) fn apply(files: &mut Files, patch: &str, no_newline: &[String]) -> Result<Vec<String>> {
    ensure!(
        patch.len() <= 2 * 1024 * 1024 && !patch.contains('\0') && !contains_secret(patch),
        "Unsafe or oversized edit"
    );
    let lines = patch.lines().collect::<Vec<_>>();
    ensure!(
        lines.first() == Some(&"*** Begin Patch")
            && lines.last() == Some(&"*** End Patch")
            && lines.len() > 3,
        "Invalid patch framing"
    );
    let mut rest = &lines[1..lines.len() - 1];
    let mut targets = BTreeSet::new();
    while let Some((head, tail)) = rest.split_first() {
        let (op, path) = head.split_once(": ").context("Missing file header")?;
        ensure!(
            safe(path) && targets.insert(path.to_owned()) && targets.len() <= 32,
            "Unsafe or repeated edit path"
        );
        let n = tail
            .iter()
            .position(|line| line.starts_with("*** "))
            .unwrap_or(tail.len());
        let body = &tail[..n];
        rest = &tail[n..];
        let mut text = match op {
            "*** Update File" => update(files.get(path).context("Missing edit target")?, body)?,
            "*** Add File" => {
                ensure!(
                    !files.contains_key(path) && !body.is_empty(),
                    "Invalid addition"
                );
                let mut s = String::new();
                for line in body {
                    s.push_str(line.strip_prefix('+').context("Invalid added line")?);
                    s.push('\n');
                }
                s
            }
            _ => anyhow::bail!("Unsupported edit operation"),
        };
        if no_newline.iter().any(|s| s == path) {
            text.strip_suffix('\n').context("Missing final newline")?;
            text.pop();
        }
        files.insert(path.into(), text);
    }
    ensure!(
        no_newline.iter().all(|s| targets.contains(s)),
        "Unexpected newline override"
    );
    Ok(targets.into_iter().collect())
}

pub(super) fn load(path: &Path) -> Result<(Pack, String)> {
    let meta = path.symlink_metadata()?;
    ensure!(
        meta.is_file() && meta.len() <= MAX_PACK,
        "Expected a regular pack up to 32 MiB"
    );
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(MAX_PACK + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= MAX_PACK, "Oversized pack");
    let pack: Pack = serde_json::from_slice(&bytes).map_err(|e| {
        anyhow::anyhow!(
            "Invalid replay pack at line {}, column {}",
            e.line(),
            e.column()
        )
    })?;
    ensure!(
        pack.version == 1 && (1..=256).contains(&pack.cases.len()),
        "Expected replay version 1 with 1–256 cases"
    );
    let mut ids = BTreeSet::new();
    let mut total = 0;
    for case in &pack.cases {
        ensure!(
            ids.insert(case.id)
                && (1..=128).contains(&case.events.len())
                && case
                    .events
                    .iter()
                    .any(|ev| !matches!(ev, Event::Missing { .. })),
            "Invalid case or duplicate ID"
        );
        total += case.events.len();
        ensure!(total <= 4096, "Too many replay events");
        let mut files = case.base.clone();
        validate(&files).with_context(|| format!("Case {} base", case.id))?;
        for (i, event) in case.events.iter().enumerate() {
            let where_ = || format!("Case {} event {}", case.id, i + 1);
            match event {
                Event::Edit {
                    patch, no_newline, ..
                } => {
                    apply(&mut files, patch, no_newline).with_context(where_)?;
                    validate(&files).with_context(where_)?;
                }
                Event::Shell { command, .. } => ensure!(
                    !command.trim().is_empty()
                        && command.len() <= 32768
                        && !command.contains('\0')
                        && !contains_secret(command),
                    "Invalid shell observation in case {}",
                    case.id
                ),
                Event::Missing { count } => ensure!(
                    (1..=100000).contains(count) && case.source != Source::Recorded,
                    "Missing events require a partial reconstruction"
                ),
                Event::Stop {} => (),
            }
            if let Some(Expect::Gap { file, line, peer }) = event.expected() {
                let valid = |name: &str, n: usize| {
                    n > 0 && files.get(name).is_some_and(|s| s.lines().count() >= n)
                };
                ensure!(
                    valid(file, *line)
                        && peer
                            .as_ref()
                            .is_none_or(|p| p.file != *file && valid(&p.file, p.line)),
                    "Invalid expectation in case {}",
                    case.id
                );
            }
        }
    }
    let mut paired = BTreeSet::new();
    for repair in &pack.cases {
        if let Some(id) = repair.repair_of {
            ensure!(paired.insert(id), "Multiple repairs for case {id}");
            let defect = pack
                .cases
                .iter()
                .find(|c| c.id == id)
                .context("Unknown defect case")?;
            validate_pair(defect, repair)
                .with_context(|| format!("Invalid repair case {}", repair.id))?;
        }
    }
    Ok((pack, blake3::hash(&bytes).to_hex().to_string()))
}

// A repair must be tested at the same observation points. Recreate the two
// snapshots here so an unrelated edit cannot be counted as a correction.
fn validate_pair(defect: &Case, repair: &Case) -> Result<()> {
    ensure!(
        defect.repair_of.is_none()
            && defect.source == repair.source
            && defect.base == repair.base
            && defect.events.len() == repair.events.len(),
        "Pair requires matching provenance, base and event count"
    );
    let (mut left, mut right) = (defect.base.clone(), repair.base.clone());
    let mut labelled = false;
    for (a, b) in defect.events.iter().zip(&repair.events) {
        match (a, b) {
            (
                Event::Edit {
                    patch: x,
                    no_newline: n,
                    ..
                },
                Event::Edit {
                    patch: y,
                    no_newline: m,
                    ..
                },
            ) => {
                apply(&mut left, x, n)?;
                apply(&mut right, y, m)?;
            }
            (Event::Shell { command: x, .. }, Event::Shell { command: y, .. }) if x == y => (),
            (Event::Stop {}, Event::Stop {}) => continue,
            _ => anyhow::bail!("Pair requires identical checks and no missing events"),
        }
        ensure!(
            matches!(b.expected(), Some(Expect::Quiet)),
            "Label every repair observation quiet"
        );
        match a.expected() {
            Some(Expect::Gap { file, peer, .. }) => {
                let changed = |name: &str| left.get(name) != right.get(name);
                ensure!(
                    changed(file) || peer.as_ref().is_some_and(|p| changed(&p.file)),
                    "No difference at either labelled file"
                );
                labelled = true;
            }
            Some(Expect::Quiet) => (),
            _ => anyhow::bail!("Label each defect observation with a location or quiet"),
        }
    }
    ensure!(labelled, "Pair requires a located defect");
    Ok(())
}
