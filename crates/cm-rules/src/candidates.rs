#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

use anyhow::{bail, Context, Result};
use chrono::Utc;
use cm_polyglot::languages::BuiltinLang;
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::config::{append_rule_to_toml, RuleSpec};
use crate::local_safety::scrub_secrets;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CandidateRule {
    pub id: String,
    pub language: String,
    pub bad_call: String,
    pub suggested_pattern: String,
    pub replacement_hint: String,
    pub occurrences: usize,
    pub status: String, // "pending" | "approved" | "dismissed"
    pub last_seen_at: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CandidatesFile {
    #[serde(default)]
    pub candidates: Vec<CandidateRule>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct RecentAiEdits {
    /// Key = canonical file path -> `(blake3, content, timestamp)`
    entries: HashMap<String, (String, String, i64)>,
}

pub fn record_ai_file_snapshot(cm_home: &Path, canon_file: &str, content: &str) -> Result<()> {
    let state_dir = cm_home.join("state");
    fs::create_dir_all(&state_dir)?;
    let ledger_path = state_dir.join("recent_ai_edits.json");
    let mut data: RecentAiEdits = fs::read_to_string(&ledger_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();

    // Keep ring bounded to 100 recent files
    if data.entries.len() > 100 {
        data.entries.clear();
    }
    let hash = blake3::hash(content.as_bytes()).to_hex().to_string();
    let capped: String = content.chars().take(24_000).collect();
    data.entries.insert(
        canon_file.to_string(),
        (hash, capped, Utc::now().timestamp()),
    );
    fs::write(&ledger_path, serde_json::to_string(&data)?)?;
    Ok(())
}

/// Observe a human edit after AI; NEVER activates a rule automatically!
/// Instead, once the same manual fix occurs twice, stages a pending candidate in `~/.cm/candidates.toml`.
pub fn observe_human_edit_for_candidate(
    cm_home: &Path,
    file_path: &Path,
    canon_file: &str,
    disk_content: &str,
    min_elapsed_sec: i64,
) -> Result<Option<String>> {
    let ledger_path = cm_home.join("state").join("recent_ai_edits.json");
    let Ok(raw) = fs::read_to_string(&ledger_path) else {
        return Ok(None);
    };
    let mut data: RecentAiEdits = serde_json::from_str(&raw).unwrap_or_default();
    let Some((ai_hash, ai_content, edited_at)) = data.entries.get(canon_file).cloned() else {
        return Ok(None);
    };

    let now = Utc::now().timestamp();
    if now - edited_at < min_elapsed_sec || now - edited_at > 7200 {
        return Ok(None);
    }
    let disk_hash = blake3::hash(disk_content.as_bytes()).to_hex().to_string();
    if disk_hash == ai_hash {
        return Ok(None);
    }

    let ai_lines: HashSet<&str> = ai_content
        .lines()
        .map(str::trim)
        .filter(|l| l.len() >= 6 && !l.starts_with("//") && !l.starts_with('#'))
        .collect();
    let disk_lines: HashSet<&str> = disk_content
        .lines()
        .map(str::trim)
        .filter(|l| l.len() >= 6 && !l.starts_with("//") && !l.starts_with('#'))
        .collect();

    let removed_bad: Vec<&str> = ai_lines.difference(&disk_lines).copied().take(3).collect();
    let added_good: Vec<&str> = disk_lines.difference(&ai_lines).copied().take(3).collect();

    // Update stored hash so we don't double-count
    data.entries.insert(
        canon_file.to_string(),
        (disk_hash, disk_content.chars().take(24_000).collect(), now),
    );
    let _ = fs::write(&ledger_path, serde_json::to_string(&data)?);

    if removed_bad.is_empty() || added_good.is_empty() {
        return Ok(None);
    }

    let bad_snip = scrub_secrets(&removed_bad.join("\n"));
    let good_snip = scrub_secrets(&added_good.join("\n"));
    let Some(bad_call) = extract_distinctive_call(&bad_snip, &good_snip) else {
        return Ok(None);
    };

    let lang = BuiltinLang::from_path(file_path)
        .map(|l| l.as_str().to_string())
        .unwrap_or_else(|| "any".to_string());
    let cand_id = format!(
        "cand-{}",
        &blake3::hash(format!("{lang}:{bad_call}").as_bytes()).to_hex()[..8]
    );

    let cpath = cm_home.join("candidates.toml");
    let mut cfile: CandidatesFile = fs::read_to_string(&cpath)
        .ok()
        .and_then(|s| toml::from_str(&s).ok())
        .unwrap_or_default();

    let replacement_hint = good_snip
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .chars()
        .take(90)
        .collect::<String>();

    if let Some(existing) = cfile.candidates.iter_mut().find(|c| c.id == cand_id) {
        if existing.status != "dismissed" {
            existing.occurrences += 1;
            existing.last_seen_at = now;
            if !replacement_hint.is_empty() {
                existing.replacement_hint = replacement_hint;
            }
        }
    } else {
        cfile.candidates.push(CandidateRule {
            id: cand_id.clone(),
            language: lang,
            bad_call: bad_call.clone(),
            suggested_pattern: format!("{bad_call}($$$)"),
            replacement_hint,
            occurrences: 1,
            status: "pending".to_string(),
            last_seen_at: now,
        });
    }

    fs::create_dir_all(cm_home)?;
    fs::write(&cpath, toml::to_string_pretty(&cfile)?)?;
    Ok(Some(cand_id))
}

fn extract_distinctive_call(bad_code: &str, good_code: &str) -> Option<String> {
    let dotted_re =
        Regex::new(r"\b([A-Za-z_][A-Za-z0-9_]*(?:\.[A-Za-z_][A-Za-z0-9_]*)+)\s*\(").ok()?;
    for cap in dotted_re.captures_iter(bad_code) {
        let callee = cap.get(1)?.as_str();
        if callee.len() >= 6 && !good_code.contains(callee) {
            return Some(callee.to_string());
        }
    }
    None
}

pub fn list_pending_candidates(cm_home: &Path, min_occurrences: usize) -> Vec<CandidateRule> {
    let cpath = cm_home.join("candidates.toml");
    let cfile: CandidatesFile = fs::read_to_string(&cpath)
        .ok()
        .and_then(|s| toml::from_str(&s).ok())
        .unwrap_or_default();
    cfile
        .candidates
        .into_iter()
        .filter(|c| c.status == "pending" && c.occurrences >= min_occurrences)
        .collect()
}

pub fn approve_candidate(
    cm_home: &Path,
    repo_root: Option<&Path>,
    cand_id: &str,
    save_to_project: bool,
) -> Result<RuleSpec> {
    let cpath = cm_home.join("candidates.toml");
    let raw = fs::read_to_string(&cpath).context("No candidates.toml found")?;
    let mut cfile: CandidatesFile = toml::from_str(&raw)?;

    let cand = cfile
        .candidates
        .iter_mut()
        .find(|c| c.id == cand_id)
        .with_context(|| format!("Candidate `{cand_id}` not found"))?;

    let rule = RuleSpec {
        id: cand.id.replacen("cand-", "rule-", 1),
        languages: if cand.language == "any" {
            Vec::new()
        } else {
            vec![cand.language.clone()]
        },
        paths: Vec::new(),
        pattern: Some(cand.suggested_pattern.clone()),
        pattern_any: Vec::new(),
        regex: None,
        when_file_mentions: Vec::new(),
        unless_file_contains: Vec::new(),
        severity: "warning".to_string(),
        message: format!(
            "Avoid `{}` (approved from your manual edits).",
            cand.bad_call
        ),
        suggest_fix: (!cand.replacement_hint.is_empty()).then(|| cand.replacement_hint.clone()),
        enabled: true,
    };

    let target_toml = if save_to_project {
        let root = repo_root.context("--project requires a workspace directory")?;
        root.join(".cm").join("rules.toml")
    } else {
        cm_home.join("rules.toml")
    };

    append_rule_to_toml(&target_toml, &rule)?;
    cand.status = "approved".to_string();
    fs::write(&cpath, toml::to_string_pretty(&cfile)?)?;
    Ok(rule)
}

pub fn dismiss_candidate(cm_home: &Path, cand_id: &str) -> Result<()> {
    let cpath = cm_home.join("candidates.toml");
    if !cpath.is_file() {
        bail!("Candidate `{cand_id}` not found");
    }
    let mut cfile: CandidatesFile = toml::from_str(&fs::read_to_string(&cpath)?)?;
    let cand = cfile
        .candidates
        .iter_mut()
        .find(|c| c.id == cand_id)
        .with_context(|| format!("Candidate `{cand_id}` not found"))?;
    cand.status = "dismissed".to_string();
    fs::write(&cpath, toml::to_string_pretty(&cfile)?)?;
    Ok(())
}
