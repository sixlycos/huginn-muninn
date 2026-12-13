use std::fs::{self, File};
use std::io::{self, Write};
use std::path::Path;

use anyhow::{ensure, Context, Result};
use chrono::Utc;
use muninn_recorder::ledger::MAX_LEDGER_BYTES;
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

#[derive(Serialize, Deserialize)]
pub(super) struct Note {
    pub key: String,
    pub text: String,
    pub revision: u64,
    pub at: i64,
}

#[derive(Default, Serialize, Deserialize)]
struct Catalog {
    revision: u64,
    active: Vec<Note>,
}

fn load(dir: &Path) -> Result<Catalog> {
    let path = dir.join("current.json");
    let file = match File::open(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Catalog::default()),
        other => other?,
    };
    ensure!(
        file.metadata()?.len() <= MAX_LEDGER_BYTES as u64,
        "Oversized memory catalog"
    );
    serde_json::from_reader(io::BufReader::new(file))
        .with_context(|| format!("Cannot read {}", path.display()))
}

pub(super) fn publish(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut tmp = NamedTempFile::new_in(path.parent().context("Missing memory directory")?)?;
    tmp.write_all(bytes)?;
    tmp.persist(path)?;
    Ok(())
}

// Replacements and explicit archives have the same commit point: replacing current.json.
// If interrupted beforehand the old note is still active and its archive copy is ignored.
pub(super) fn update(dir: &Path, key: &str, text: Option<String>) -> Result<Option<u64>> {
    if text.is_none() && !dir.try_exists()? {
        return Ok(None);
    }
    fs::create_dir_all(dir)?;
    let writer = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join("writer.lock"))?;
    writer.lock()?;
    let mut catalog = load(dir)?;
    let archive = dir.join("archive");
    ensure!(
        catalog.revision != 0 || !archive.try_exists()?,
        "Missing memory catalog. Restore current.json before writing."
    );
    let old = catalog.active.iter().position(|n| n.key == key);
    if old.map(|i| &catalog.active[i].text) == text.as_ref() {
        return Ok(None);
    }
    let previous = old.map(|i| catalog.active.remove(i));
    catalog.revision = catalog
        .revision
        .checked_add(1)
        .context("Revision overflow")?;
    if let Some(text) = text {
        catalog.active.push(Note {
            key: key.to_owned(),
            text,
            revision: catalog.revision,
            at: Utc::now().timestamp_millis(),
        });
    }
    let bytes = serde_json::to_vec(&catalog)?;
    ensure!(
        bytes.len() <= MAX_LEDGER_BYTES,
        "Memory full. Archive an old topic first."
    );
    if let Some(note) = previous {
        fs::create_dir_all(&archive)?;
        let path = archive.join(format!("{}.json", note.revision));
        let original = serde_json::to_vec(&note)?;
        if path.try_exists()? {
            ensure!(
                fs::read(path)? == original,
                "Conflicting memory archive. Check current.json."
            );
        } else {
            publish(&path, &original)?;
        }
    }
    publish(&dir.join("current.json"), &bytes)?;
    Ok(Some(catalog.revision))
}

pub(super) fn notes(dir: &Path, archived: bool) -> Result<Vec<Note>> {
    let catalog = load(dir)?;
    if !archived {
        return Ok(catalog.active);
    }
    let archive = dir.join("archive");
    if !archive.try_exists()? {
        return Ok(Vec::new());
    }
    let active: std::collections::HashSet<_> = catalog.active.iter().map(|n| n.revision).collect();
    let mut history = Vec::new();
    for entry in fs::read_dir(archive)? {
        let path = entry?.path();
        if path.extension().is_some_and(|s| s == "json") {
            let note: Note = serde_json::from_slice(&fs::read(path)?)?;
            if note.revision < catalog.revision && !active.contains(&note.revision) {
                history.push(note);
            }
        }
    }
    Ok(history)
}
