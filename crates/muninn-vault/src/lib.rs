#![forbid(unsafe_code)]

pub mod cli;
pub mod eval;
pub mod firewall;
pub mod hooks;
pub mod index;
pub mod resolver;
pub mod store;
pub mod types;

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use chrono::Local;
use muninn_protocol::resolve_user_home;

fn expand_vault_path(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed == "~" {
        return Some(resolve_user_home());
    }
    if let Some(rest) = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix("~\\"))
    {
        return Some(resolve_user_home().join(rest));
    }
    Some(PathBuf::from(trimmed))
}

fn has_vault_layout(p: &Path) -> bool {
    p.join("projects").is_dir() || p.join(".config").is_dir()
}

/// Read an optional single-line vault root path from `<muninn_home>/vault.path` (with `~` expansion).
pub fn read_vault_path_pointer(muninn_home: &Path) -> Option<PathBuf> {
    let pointer = muninn_home.join("vault.path");
    let raw = fs::read_to_string(pointer).ok()?;
    let line = raw
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('#'))?;
    expand_vault_path(line)
}

/// Resolve the active Markdown memory vault root directory:
/// 1. Explicit env var: `MUNINN_MEMORY_ROOT` (or legacy `MEMORY_ROOT` / `MEMORY_SYNC_TARGET_ROOT`)
/// 2. `<active_muninn_home>/vault.path` (single-line path with `~` expansion)
/// 3. `<active_muninn_home>/vault` (when `projects/` or `.config/` exists)
pub fn resolve_vault_root() -> Option<PathBuf> {
    for var in [
        "MUNINN_MEMORY_ROOT",
        "MEMORY_ROOT",
        "MEMORY_SYNC_TARGET_ROOT",
    ] {
        if let Ok(val) = env::var(var) {
            if let Some(p) = expand_vault_path(&val) {
                if has_vault_layout(&p) {
                    return Some(p);
                }
            }
        }
    }

    let default_muninn_home = resolve_user_home().join(".muninn");
    let active_home = ["MUNINN_HOME", "CM_HOME"]
        .into_iter()
        .find_map(|var| env::var(var).ok())
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or(default_muninn_home);

    if let Some(pointed) = read_vault_path_pointer(&active_home) {
        if has_vault_layout(&pointed) {
            return Some(pointed);
        }
    }

    let fallback = active_home.join("vault");
    if has_vault_layout(&fallback) {
        return Some(fallback);
    }

    None
}

/// Current local date (`YYYY-MM-DD`).
pub fn today_local_ymd() -> String {
    Local::now().format("%Y-%m-%d").to_string()
}
