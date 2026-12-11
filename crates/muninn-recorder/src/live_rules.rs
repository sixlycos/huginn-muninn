#![forbid(unsafe_code)]

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::git_store::GitRepoPaths;
use crate::ledger::{atomic_write_bytes, muninn_dir};

pub const CURSOR_LIVE_RULE_REL: &str = ".cursor/rules/muninn-live.mdc";
pub const WINDSURF_LIVE_RULE_REL: &str = ".windsurf/rules/muninn-live.md";
const EXCLUDE_MARKER_START: &str = "# BEGIN muninn-live-rules";
const EXCLUDE_MARKER_END: &str = "# END muninn-live-rules";

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct LiveRulesConfig {
    pub enabled: bool,
    #[serde(default)]
    pub targets: Vec<String>,
}

impl LiveRulesConfig {
    pub fn path(repo: &GitRepoPaths) -> PathBuf {
        muninn_dir(repo).join("live_rules.json")
    }

    pub fn load(repo: &GitRepoPaths) -> Option<Self> {
        let raw = fs::read_to_string(Self::path(repo)).ok()?;
        serde_json::from_str(&raw).ok()
    }

    pub fn save(&self, repo: &GitRepoPaths) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(self)?;
        atomic_write_bytes(&Self::path(repo), &bytes)
    }
}

fn git_info_exclude_path(repo: &GitRepoPaths) -> PathBuf {
    repo.common_git_dir.join("info").join("exclude")
}

/// Append live-rule target paths to `.git/info/exclude` (idempotent; NEVER modifies `.gitignore`).
pub fn ensure_git_info_exclude(repo: &GitRepoPaths, targets: &[String]) -> Result<()> {
    let exclude_path = git_info_exclude_path(repo);
    if let Some(parent) = exclude_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let existing = fs::read_to_string(&exclude_path).unwrap_or_default();
    let cleaned = strip_exclude_block(&existing);

    let mut out = cleaned;
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(EXCLUDE_MARKER_START);
    out.push('\n');
    for t in targets {
        out.push_str(t);
        out.push('\n');
    }
    out.push_str(EXCLUDE_MARKER_END);
    out.push('\n');

    atomic_write_bytes(&exclude_path, out.as_bytes())
}

fn strip_exclude_block(raw: &str) -> String {
    let mut lines = Vec::new();
    let mut inside = false;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed == EXCLUDE_MARKER_START {
            inside = true;
            continue;
        }
        if trimmed == EXCLUDE_MARKER_END {
            inside = false;
            continue;
        }
        if !inside {
            lines.push(line);
        }
    }
    if lines.is_empty() {
        String::new()
    } else {
        format!("{}\n", lines.join("\n"))
    }
}

/// Enable opt-in live-rules fallback for IDEs without session injection (`muninn init --live-rules`).
pub fn enable_live_rules(repo: &GitRepoPaths, include_cursor: bool) -> Result<LiveRulesConfig> {
    let mut targets = vec![WINDSURF_LIVE_RULE_REL.to_string()];
    if include_cursor
        || repo.repo_top.join(".cursor").exists()
        || Path::new(&repo.repo_top).join(".cursor/rules").exists()
    {
        targets.push(CURSOR_LIVE_RULE_REL.to_string());
    }
    ensure_git_info_exclude(repo, &targets)?;
    let cfg = LiveRulesConfig {
        enabled: true,
        targets,
    };
    cfg.save(repo)?;
    Ok(cfg)
}

/// Synchronize blackbox text into configured live-rules file(s).
/// - No-op when `--live-rules` has not been enabled (default OFF).
/// - When `content` is `None` or empty, deletes existing live-rules file(s).
/// - Ensures `.git/info/exclude` contains the rule paths so `git status --porcelain` remains clean.
pub fn sync_live_rules(repo: &GitRepoPaths, content: Option<&str>) -> Result<()> {
    let Some(cfg) = LiveRulesConfig::load(repo) else {
        return Ok(());
    };
    if !cfg.enabled || cfg.targets.is_empty() {
        return Ok(());
    }

    let trimmed = content.map(str::trim).filter(|s| !s.is_empty());
    match trimmed {
        Some(text) => {
            ensure_git_info_exclude(repo, &cfg.targets)?;
            for rel in &cfg.targets {
                let full = repo.repo_top.join(rel);
                if let Some(parent) = full.parent() {
                    fs::create_dir_all(parent)?;
                }
                let rendered = if rel.ends_with(".mdc") {
                    format!(
                        "---\ndescription: Muninn live workspace state (auto-managed)\nalwaysApply: true\n---\n\n{text}\n"
                    )
                } else {
                    format!("<!-- Auto-managed by Muninn; do not commit -->\n\n{text}\n")
                };
                atomic_write_bytes(&full, rendered.as_bytes())?;
            }
        }
        None => {
            for rel in &cfg.targets {
                let full = repo.repo_top.join(rel);
                if full.is_file() {
                    let _ = fs::remove_file(&full);
                }
            }
        }
    }
    Ok(())
}

/// Uninstall live-rules files, `.git/info/exclude` block, and `<git-dir>/muninn/live_rules.json`.
pub fn disable_live_rules(repo: &GitRepoPaths) -> Result<bool> {
    let mut changed = false;
    let mut targets = vec![
        WINDSURF_LIVE_RULE_REL.to_string(),
        CURSOR_LIVE_RULE_REL.to_string(),
    ];
    if let Some(cfg) = LiveRulesConfig::load(repo) {
        for t in cfg.targets {
            if !targets.contains(&t) {
                targets.push(t);
            }
        }
    }

    for rel in &targets {
        let full = repo.repo_top.join(rel);
        if full.is_file() {
            let _ = fs::remove_file(&full);
            changed = true;
        }
    }

    let cfg_path = LiveRulesConfig::path(repo);
    if cfg_path.is_file() {
        let _ = fs::remove_file(&cfg_path);
        changed = true;
    }

    let exclude_path = git_info_exclude_path(repo);
    if let Ok(raw) = fs::read_to_string(&exclude_path) {
        if raw.contains(EXCLUDE_MARKER_START) {
            let cleaned = strip_exclude_block(&raw);
            atomic_write_bytes(&exclude_path, cleaned.as_bytes())?;
            changed = true;
        }
    }

    Ok(changed)
}
