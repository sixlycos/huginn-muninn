//! A disposable worktree index and a separate, path-free count of repairs.
//! Records are suggestions only. No learned text can become a rule or command.
use super::{
    auto,
    learned::{mode, Mode},
    store,
};
use chrono::Utc;
use muninn_recorder::git_store::GitRepoPaths;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
};

const MAX: u64 = 512 * 1024;
const WINDOW: i64 = 30 * super::book::DAY;

pub(crate) fn digest(value: &str) -> u64 {
    u64::from_le_bytes(
        blake3::hash(value.as_bytes()).as_bytes()[..8]
            .try_into()
            .unwrap(),
    )
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    Reference,
    Link,
    Escape,
    Value,
}

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Key(pub Kind, pub u64);

#[derive(Default, Clone, Serialize, Deserialize)]
pub(crate) struct Entry {
    pub path: String,
    pub hash: u64,
    pub values: BTreeMap<u64, u64>,
    pub tests: BTreeMap<String, u64>,
    pending: Vec<Key>,
}

#[derive(Serialize, Deserialize)]
struct Repair {
    kind: Kind,
    witness: u64,
    at: i64,
}

pub(crate) struct Observation<'a> {
    pub entry: Entry,
    pub prior: u64,
    pub broken: Vec<Key>,
    pub ok: &'a BTreeSet<Key>,
}

#[derive(Default, Serialize, Deserialize)]
struct Local {
    files: VecDeque<Entry>,
    repairs: VecDeque<Repair>,
}

#[derive(Default)]
pub(crate) struct Index {
    dir: Option<PathBuf>,
    shared: Option<PathBuf>,
    local: Local,
    known: BTreeSet<Kind>,
}
pub(crate) fn load<T: Default + DeserializeOwned>(dir: &Path, name: &str) -> Option<T> {
    let p = dir.join(name);
    match p.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(T::default()),
        Ok(meta) if meta.is_file() && meta.len() <= MAX => (),
        _ => return None,
    }
    serde_json::from_reader(File::open(p).ok()?.take(MAX)).ok()
}

// On contention, corruption or an unavailable directory, skip the optional update.
pub(crate) fn update<T: Default + DeserializeOwned + Serialize>(
    dir: &Path,
    name: &str,
    f: impl FnOnce(&mut T),
) -> Option<()> {
    fs::create_dir_all(dir).ok()?;
    if !dir.symlink_metadata().ok()?.is_dir() {
        return None;
    }
    let path = dir.join("patterns.lock");
    if path.symlink_metadata().is_ok_and(|m| !m.is_file()) {
        return None;
    }
    let lock = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .ok()?;
    lock.try_lock().ok()?;
    let mut data: T = load(dir, name)?;
    let before = serde_json::to_vec(&data).ok()?;
    f(&mut data);
    let bytes = serde_json::to_vec(&data).ok()?;
    if bytes.len() > MAX as usize {
        return None;
    }
    if before != bytes {
        store::publish(&dir.join(name), &bytes).ok()?;
    }
    Some(())
}

fn record(items: &mut VecDeque<Repair>, r: Repair) {
    items.retain(|old| (0..WINDOW).contains(&(r.at.saturating_sub(old.at))));
    if !items
        .iter()
        .any(|old| old.kind == r.kind && old.witness == r.witness)
    {
        items.push_back(r);
    }
    while items.len() > 64 {
        items.pop_front();
    }
}

const PROJECT_FILE: &str = "project-relations-v1.json";
const FILE: &str = "relations-v1.json";
const REPAIRS: &str = "repairs-v1.json";
impl Index {
    pub fn open(repo: &GitRepoPaths, home: &Path) -> Self {
        let scope = mode();
        if scope == Mode::Off {
            return Self::default();
        }
        let Ok(dir) = auto::directory(repo, home) else {
            return Self::default();
        };
        if [&dir, &home.join("auto-v2")]
            .iter()
            .any(|p| p.symlink_metadata().is_ok_and(|m| !m.is_dir()))
        {
            return Self::default();
        }
        let file = if scope == Mode::Shared {
            FILE
        } else {
            PROJECT_FILE
        };
        let Some(local) = load::<Local>(&dir, file) else {
            return Self::default();
        };
        // Only a thresholded category travels to another project. No paths,
        // project IDs, content hashes or assertion values leave the worktree index.
        let shared = (scope == Mode::Shared).then(|| home.join("auto-v2"));
        let now = Utc::now().timestamp_millis();
        let known = shared
            .as_ref()
            .and_then(|d| load::<BTreeMap<Kind, i64>>(d, REPAIRS))
            .unwrap_or_default()
            .into_iter()
            .filter_map(|(k, t)| (0..WINDOW).contains(&now.saturating_sub(t)).then_some(k))
            .collect();
        Self {
            dir: Some(dir),
            shared,
            local,
            known,
        }
    }
    pub fn enabled(&self) -> bool {
        self.dir.is_some()
    }
    pub fn files(&self) -> impl Iterator<Item = &Entry> {
        self.local.files.iter().rev()
    }
    pub fn known(&self, kind: Kind) -> bool {
        let now = Utc::now().timestamp_millis();
        self.known.contains(&kind)
            || self
                .local
                .repairs
                .iter()
                .filter(|r| r.kind == kind && (0..WINDOW).contains(&now.saturating_sub(r.at)))
                .map(|r| r.witness)
                .collect::<BTreeSet<_>>()
                .len()
                >= 2
    }
    pub fn observe<'a>(&self, observations: impl Iterator<Item = Observation<'a>>) {
        let Some(dir) = &self.dir else { return };
        let changed: Vec<_> = observations
            .filter(|o| {
                !o.entry.values.is_empty()
                    || !o.entry.tests.is_empty()
                    || !o.broken.is_empty()
                    || self.files().any(|e| e.path == o.entry.path)
            })
            .collect();
        if changed.is_empty() {
            return;
        }
        let now = Utc::now().timestamp_millis();
        let mut promoted = BTreeSet::new();
        let file = if self.shared.is_some() {
            FILE
        } else {
            PROJECT_FILE
        };
        if update(dir, file, |state: &mut Local| {
            for Observation {
                mut entry,
                prior,
                broken,
                ok,
            } in changed
            {
                if let Some(i) = state.files.iter().position(|e| e.path == entry.path) {
                    let prev = state.files.remove(i).unwrap();
                    if prev.hash == entry.hash {
                        entry.pending = prev.pending;
                        if entry.tests.is_empty() {
                            entry.tests = prev.tests;
                        }
                    } else if prev.hash == prior {
                        for key in prev.pending {
                            if ok.contains(&key) {
                                let witness = digest(&format!("{}:{}", entry.path, key.1));
                                record(
                                    &mut state.repairs,
                                    Repair {
                                        kind: key.0,
                                        witness,
                                        at: now,
                                    },
                                );
                                if state
                                    .repairs
                                    .iter()
                                    .filter(|r| r.kind == key.0)
                                    .map(|r| r.witness)
                                    .collect::<BTreeSet<_>>()
                                    .len()
                                    >= 2
                                {
                                    promoted.insert(key.0);
                                }
                            }
                        }
                    }
                }
                for key in &broken {
                    if !entry.pending.contains(key) && entry.pending.len() < 8 {
                        entry.pending.push(*key);
                    }
                }
                if !entry.pending.is_empty() || !entry.values.is_empty() || !entry.tests.is_empty()
                {
                    state.files.push_back(entry);
                }
            }
            while state.files.len() > 128 {
                state.files.pop_front();
            }
        })
        .is_none()
        {
            return;
        }
        if let Some(shared) = self.shared.as_ref().filter(|_| !promoted.is_empty()) {
            update(shared, REPAIRS, |items: &mut BTreeMap<Kind, i64>| {
                for k in promoted {
                    items.insert(k, now);
                }
            });
        }
    }
}
impl Entry {
    pub fn new(path: &str, text: &str) -> Self {
        Self {
            path: path.into(),
            hash: digest(text),
            ..Self::default()
        }
    }
}
