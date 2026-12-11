#![forbid(unsafe_code)]

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use chrono::Utc;
use muninn_recorder::git_store::{discover_git_repo, read_head_and_branch};
use serde::{Deserialize, Serialize};

pub fn current_git_branch(cwd: &Path) -> Option<String> {
    let repo = discover_git_repo(cwd)?;
    let (_, branch) = read_head_and_branch(&repo);
    (!branch.is_empty()).then_some(branch)
}

fn handoff_file_path(cwd: &Path) -> Option<PathBuf> {
    let repo = discover_git_repo(cwd)?;
    Some(repo.git_dir.join("cm").join("handoff.md"))
}

/// Write a `<20 lines` cross-ADE handoff note into `.git/cm/handoff.md`
/// (stored inside `.git/cm/` so it never pollutes `git status` or third-party commits).
pub fn write_handoff_note(cwd: &Path, note: &str) -> Result<PathBuf> {
    let repo = discover_git_repo(cwd).context("Not inside a Git repository")?;
    let branch = current_git_branch(cwd).unwrap_or_else(|| "HEAD".to_string());
    let cm_dir = repo.git_dir.join("cm");
    fs::create_dir_all(&cm_dir)?;
    let p = cm_dir.join("handoff.md");

    let body: Vec<&str> = note
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty())
        .take(18)
        .collect();
    if body.is_empty() {
        bail!("Handoff note cannot be empty (use `cm handoff --clear` to clear).");
    }

    let doc = format!(
        "branch: {branch}\nupdated_at: {}\n---\n{}\n",
        Utc::now().to_rfc3339(),
        body.join("\n")
    );
    fs::write(&p, doc)?;
    Ok(p)
}

/// Read active handoff note ONLY if it matches the current Git branch (auto-invalidates on branch switch!).
pub fn read_active_handoff(cwd: &Path) -> Option<String> {
    let p = handoff_file_path(cwd)?;
    let raw = fs::read_to_string(&p).ok()?;
    let cur_branch = current_git_branch(cwd).unwrap_or_else(|| "HEAD".to_string());

    let (header, body) = raw.split_once("\n---\n")?;
    let recorded_branch = header
        .lines()
        .find_map(|l| l.strip_prefix("branch:"))
        .map(str::trim)?;

    if recorded_branch != cur_branch {
        return None;
    }
    let clean = body.trim().to_string();
    (!clean.is_empty()).then_some(clean)
}

pub fn clear_handoff(cwd: &Path) -> Result<bool> {
    let Some(p) = handoff_file_path(cwd) else {
        return Ok(false);
    };
    if p.is_file() {
        fs::remove_file(&p)?;
        return Ok(true);
    }
    Ok(false)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NoteEntry {
    pub id: String,
    pub title: String,
    pub body: String,
    pub workspace: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct NotesFile {
    #[serde(default)]
    notes: Vec<NoteEntry>,
}

pub fn add_note(cm_home: &Path, cwd: &Path, title: &str, body: &str) -> Result<NoteEntry> {
    fs::create_dir_all(cm_home)?;
    let np = cm_home.join("notes.toml");
    let mut nf: NotesFile = fs::read_to_string(&np)
        .ok()
        .and_then(|s| toml::from_str(&s).ok())
        .unwrap_or_default();

    let now = Utc::now().timestamp();
    let short = &blake3::hash(format!("{title}:{now}").as_bytes()).to_hex()[..8];
    let entry = NoteEntry {
        id: format!("note-{short}"),
        title: title.trim().to_string(),
        body: body.trim().to_string(),
        workspace: cwd.to_string_lossy().replace('\\', "/"),
        created_at: now,
    };
    nf.notes.push(entry.clone());
    fs::write(&np, toml::to_string_pretty(&nf)?)?;
    Ok(entry)
}

pub fn find_notes(cm_home: &Path, query: Option<&str>) -> Vec<NoteEntry> {
    let np = cm_home.join("notes.toml");
    let nf: NotesFile = fs::read_to_string(&np)
        .ok()
        .and_then(|s| toml::from_str(&s).ok())
        .unwrap_or_default();
    let q = query.unwrap_or("").trim().to_ascii_lowercase();
    nf.notes
        .into_iter()
        .filter(|n| {
            q.is_empty()
                || n.title.to_ascii_lowercase().contains(&q)
                || n.body.to_ascii_lowercase().contains(&q)
                || n.workspace.to_ascii_lowercase().contains(&q)
        })
        .collect()
}
