#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use muninn_recorder::git_store::{discover_git_repo, read_head_and_branch};
use muninn_recorder::signals::{clear_branch_pin, read_active_pin, write_branch_pin};

pub fn current_git_branch(cwd: &Path) -> Option<String> {
    let repo = discover_git_repo(cwd)?;
    let (_, branch) = read_head_and_branch(&repo);
    (!branch.is_empty()).then_some(branch)
}

/// Write a branch-scoped one-liner pin (<= 120 chars) pinned at the top of the session blackbox.
pub fn write_pin_note(cwd: &Path, note: &str) -> Result<(PathBuf, String)> {
    let repo = discover_git_repo(cwd).context("Not inside a Git repository")?;
    write_branch_pin(&repo, note)
}

/// Read active branch pin ONLY if it matches the current Git branch.
pub fn read_active_pin_note(cwd: &Path) -> Option<String> {
    let repo = discover_git_repo(cwd)?;
    read_active_pin(&repo)
}

pub fn clear_pin_note(cwd: &Path) -> Result<bool> {
    let Some(repo) = discover_git_repo(cwd) else {
        return Ok(false);
    };
    clear_branch_pin(&repo)
}
