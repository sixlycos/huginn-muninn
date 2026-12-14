use std::collections::{BTreeMap, VecDeque};
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

use anyhow::{ensure, Result};
use muninn_recorder::ledger::MAX_LEDGER_BYTES;
use serde::{Deserialize, Serialize};

use super::recipe::Recipe;
use super::repair::{Attempt, Repair};
use super::store::{self, Note};

pub(super) const DAY: i64 = 86_400_000;
const CAPACITY: usize = 64;
pub(super) const BOOK_FILE: &str = "learned-v2.json";

// Deliberately skip legacy in-flight failures and unconfirmed observations,
// even when the old representation of an attempt is no longer decodable.
#[derive(Deserialize)]
struct LegacyFacts {
    revision: u64,
    active: VecDeque<Fact>,
    archive: VecDeque<Fact>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Evidence {
    Passed,
    Observed,
    Recovery,
    Recheck,
    Cochange,
}

impl Evidence {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Observed => "observed",
            Self::Recovery => "recovery",
            Self::Recheck => "recheck",
            Self::Cochange => "cochange",
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct Fact {
    pub(super) evidence: Evidence,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) repair: Option<Repair>,
    #[serde(flatten)]
    pub(super) note: Note,
}

#[derive(Serialize, Deserialize)]
struct Candidate {
    command: String,
    evidence: Evidence,
    witness: String,
    at: i64,
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Book {
    revision: u64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) attempts: BTreeMap<String, Attempt>,
    pending: BTreeMap<String, Candidate>,
    pub(super) active: VecDeque<Fact>,
    pub(super) archive: VecDeque<Fact>,
}

impl Book {
    pub(super) fn load(dir: &Path) -> Result<Self> {
        Ok(Self::read(dir)?.0)
    }

    fn read(dir: &Path) -> Result<(Self, Vec<u8>)> {
        let (file, legacy) = match File::open(dir.join(BOOK_FILE)) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                match File::open(dir.join("learned.json")) {
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        return Ok((Self::default(), Vec::new()))
                    }
                    result => (result?, true),
                }
            }
            result => (result?, false),
        };
        let mut bytes = Vec::new();
        file.take(MAX_LEDGER_BYTES as u64 + 1)
            .read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= MAX_LEDGER_BYTES, "Oversized learning data");
        if legacy {
            let facts: LegacyFacts = serde_json::from_slice(&bytes)?;
            let book = Self {
                revision: facts.revision,
                active: facts.active,
                archive: facts.archive,
                ..Self::default()
            };
            let before = serde_json::to_vec(&book)?;
            return Ok((book, before));
        }
        Ok((serde_json::from_slice(&bytes)?, bytes))
    }

    // Learning is best effort. A busy or damaged store must never stall an IDE hook.
    pub(super) fn edit(dir: &Path, change: impl FnOnce(&mut Self)) -> Result<()> {
        fs::create_dir_all(dir)?;
        let lock = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join("learned-v2.lock"))?;
        lock.try_lock()?;
        let (mut book, before) = Self::read(dir)?;
        change(&mut book);
        let after = serde_json::to_vec(&book)?;
        ensure!(after.len() <= MAX_LEDGER_BYTES, "Oversized learning data");
        if before != after {
            store::publish(&dir.join(BOOK_FILE), &after)?;
        }
        Ok(())
    }

    pub(super) fn reject(&mut self, recipe: &Recipe) {
        if self
            .pending
            .get(&recipe.key)
            .is_some_and(|p| p.command == recipe.command)
        {
            self.pending.remove(&recipe.key);
        }
    }

    fn position(&self, key: &str, text: Option<&str>, types: Option<&str>) -> Option<usize> {
        self.active.iter().position(|f| {
            f.note.key == key
                && f.repair.as_ref().and_then(|r| r.types.as_deref()) == types
                && (!key.starts_with("node.")
                    || text.is_none_or(|s| {
                        s.split_once(' ').map(|p| p.0) == f.note.text.split_once(' ').map(|p| p.0)
                    }))
        })
    }

    pub(super) fn replace(&mut self, key: &str, text: Option<&str>, proof: Evidence, now: i64) {
        self.replace_with(key, text, proof, now, None)
    }

    pub(super) fn replace_with(
        &mut self,
        key: &str,
        text: Option<&str>,
        proof: Evidence,
        now: i64,
        repair: Option<Repair>,
    ) {
        if let Some(i) = self.position(key, text, repair.as_ref().and_then(|r| r.types.as_deref()))
        {
            let old = &mut self.active[i];
            let same_repair =
                old.repair.as_ref().map(Repair::pattern) == repair.as_ref().map(Repair::pattern);
            if Some(old.note.text.as_str()) == text && old.evidence == proof && same_repair {
                if repair.as_ref().is_some_and(|r| r.site.is_some()) {
                    old.repair = repair;
                    old.note.at = now;
                }
                if now.saturating_sub(old.note.at) >= 30 * DAY {
                    old.note.at = now;
                }
                return;
            }
            self.archive.push_front(self.active.remove(i).unwrap());
        }
        if let Some(text) = text {
            self.revision = self.revision.saturating_add(1);
            self.active.push_front(Fact {
                evidence: proof,
                repair,
                note: Note {
                    key: key.into(),
                    text: text.into(),
                    revision: self.revision,
                    at: now,
                },
            });
            if self.active.len() > CAPACITY {
                self.archive.push_front(self.active.pop_back().unwrap());
            }
        }
        self.archive.truncate(CAPACITY);
    }

    // Two different sessions (or direct runner invocations) must agree on a replacement.
    pub(super) fn observe(
        &mut self,
        recipe: &Recipe,
        proof: Evidence,
        witness: &str,
        now: i64,
    ) -> bool {
        let key = recipe.key.as_str();
        let command = recipe.command.as_str();
        if proof == Evidence::Observed
            && self.pending.get(key).is_some_and(|p| {
                p.evidence == Evidence::Passed && now.saturating_sub(p.at) < 30 * DAY
            })
        {
            return false;
        }
        if let Some(old) = self
            .position(key, Some(command), None)
            .map(|i| &self.active[i])
            .filter(|f| now.saturating_sub(f.note.at) < 90 * DAY)
        {
            if proof == Evidence::Observed && old.evidence == Evidence::Passed {
                return false;
            }
            if old.note.text == command && old.evidence == proof {
                self.pending.remove(key);
                let refresh = now.saturating_sub(old.note.at) >= 30 * DAY;
                self.replace(key, Some(command), proof, now);
                return refresh;
            }
        }
        if !self.confirm(key, command, proof, witness, now) {
            return false;
        }
        self.replace(key, Some(command), proof, now);
        true
    }

    pub(super) fn confirm(
        &mut self,
        key: &str,
        command: &str,
        proof: Evidence,
        witness: &str,
        now: i64,
    ) -> bool {
        let digest = blake3::hash(witness.as_bytes()).to_hex();
        if let Some(p) = self
            .pending
            .get(key)
            .filter(|p| now.saturating_sub(p.at) < 30 * DAY)
        {
            if p.command == command && p.evidence == proof {
                if p.witness == digest.as_str() {
                    return false;
                }
                self.pending.remove(key);
                return true;
            }
        }
        if self.pending.len() >= CAPACITY && !self.pending.contains_key(key) {
            if let Some((oldest, _)) = self.pending.iter().min_by_key(|(_, p)| p.at) {
                self.pending.remove(&oldest.clone());
            }
        }
        self.pending.insert(
            key.into(),
            Candidate {
                command: command.into(),
                evidence: proof,
                witness: digest.to_string(),
                at: now,
            },
        );
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_evidence_cannot_promote_or_block_a_new_observation() {
        let recipe = Recipe {
            key: "rust.test".into(),
            command: "cargo test".into(),
        };
        let mut book = Book::default();
        assert!(!book.observe(&recipe, Evidence::Passed, "1", 0));
        assert!(!book.observe(&recipe, Evidence::Passed, "2", 31 * DAY));
        assert!(book.observe(&recipe, Evidence::Passed, "3", 32 * DAY));
        assert!(!book.observe(&recipe, Evidence::Observed, "4", 33 * DAY));
        assert!(!book.observe(&recipe, Evidence::Observed, "5", 123 * DAY));
        assert!(book.observe(&recipe, Evidence::Observed, "6", 124 * DAY));
        assert_eq!(book.archive.len(), 1);
        assert!(book.archive[0].evidence == Evidence::Passed);
    }

    #[test]
    fn all_three_collections_are_bounded_and_repetition_does_not_bump_revision() {
        let mut book = Book::default();
        for n in 0..(3 * CAPACITY) {
            let key = format!("source{n}.rs");
            book.confirm(&key, "cargo test", Evidence::Recheck, "s", n as i64);
            for _ in 0..2 {
                book.replace(&key, Some("tests/all.rs"), Evidence::Cochange, n as i64);
            }
        }
        assert_eq!(book.revision, 3 * CAPACITY as u64);
        assert_eq!(book.pending.len(), CAPACITY);
        assert_eq!(book.active.len(), CAPACITY);
        assert_eq!(book.archive.len(), CAPACITY);
        assert!(serde_json::to_vec(&book).unwrap().len() < MAX_LEDGER_BYTES);
    }
}
