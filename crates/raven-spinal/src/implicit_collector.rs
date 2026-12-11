#![forbid(unsafe_code)]

use std::collections::HashSet;
use std::path::Path;

use anyhow::Result;
use chrono::Utc;
use raven_protocol::{SpinalMatcherKind, SpinalRule};
use raven_sandbox::secrets::scrub_secrets;
use regex::Regex;
use rusqlite::{params, OptionalExtension};

use crate::ast_engine::{parse_and_mask, symbol_at_offset, validate_rule_separates_bad_from_good, SourceLang};
use crate::db::SpinalDb;

/// Record an AI file modification so we can detect 0-token implicit Human Overrides later.
pub fn record_ai_edit(
    db: &SpinalDb,
    repo_root: &str,
    rel_path: &str,
    session_id: &str,
    harness: &str,
    content: &str,
) -> Result<()> {
    let now = Utc::now().timestamp();
    let hash = blake3::hash(content.as_bytes()).to_hex().to_string();
    let analysis = parse_and_mask(Path::new(rel_path), content);
    let primary_sym = analysis
        .enclosing_symbols
        .first()
        .map(|(_, s)| s.clone())
        .unwrap_or_default();
    let capped_content: String = content.chars().take(32_000).collect();

    db.conn.execute(
        "INSERT INTO ai_edit_ledger (
            repo_root, rel_path, symbol_name, session_id, harness, ai_blake3, ai_content, edited_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
        ON CONFLICT(repo_root, rel_path) DO UPDATE SET
            symbol_name = excluded.symbol_name,
            session_id = excluded.session_id,
            harness = excluded.harness,
            ai_blake3 = excluded.ai_blake3,
            ai_content = excluded.ai_content,
            edited_at = excluded.edited_at",
        params![
            repo_root,
            rel_path.replace('\\', "/"),
            primary_sym,
            session_id,
            harness,
            hash,
            capped_content,
            now
        ],
    )?;
    Ok(())
}

/// Compare current disk file against the last AI edit; if changed outside an AI tool call,
/// extract the exact `(ai_bad -> human_good)` causal episode at 0 LLM tokens!
pub fn observe_disk_file_for_human_override(
    db: &SpinalDb,
    repo_root: &str,
    rel_path: &str,
    disk_content: &str,
    min_elapsed_sec: i64,
) -> Result<Option<String>> {
    let norm_rel = rel_path.replace('\\', "/");
    let row: Option<(String, String, i64)> = db
        .conn
        .query_row(
            "SELECT ai_blake3, ai_content, edited_at
             FROM ai_edit_ledger
             WHERE repo_root = ?1 AND rel_path = ?2",
            params![repo_root, norm_rel],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;

    let Some((ai_hash, ai_content, edited_at)) = row else {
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

    let removed_bad: Vec<&str> = ai_lines.difference(&disk_lines).copied().take(4).collect();
    let added_good: Vec<&str> = disk_lines.difference(&ai_lines).copied().take(4).collect();

    if removed_bad.is_empty() {
        return Ok(None);
    }

    let bad_snip = scrub_secrets(&removed_bad.join("\n"));
    let good_snip = scrub_secrets(&added_good.join("\n"));
    let lang = SourceLang::from_path(Path::new(&norm_rel)).as_str().to_string();

    // Locate enclosing AST symbol in the human's updated file
    let analysis = parse_and_mask(Path::new(&norm_rel), disk_content);
    let first_good_offset = added_good
        .first()
        .and_then(|g| disk_content.find(g))
        .unwrap_or(0);
    let sym = symbol_at_offset(&analysis, first_good_offset).unwrap_or_default();

    // Canonicalize fingerprint across different files hitting the same bad API call
    let canonical_call = extract_distinctive_call(&bad_snip, &good_snip)
        .unwrap_or_else(|| bad_snip.lines().next().unwrap_or("").to_string());
    let fp_seed = format!("{lang}:{canonical_call}");
    let fp = blake3::hash(fp_seed.as_bytes()).to_hex()[..16].to_string();

    db.conn.execute(
        "INSERT INTO causal_episodes (
            repo_root, rel_path, language, symbol_name, kind, fingerprint,
            bad_pattern, good_pattern, occurrences, first_seen_at, last_seen_at
        ) VALUES (?1, ?2, ?3, ?4, 'human_override', ?5, ?6, ?7, 1, ?8, ?8)
        ON CONFLICT(fingerprint) DO UPDATE SET
            occurrences = causal_episodes.occurrences + 1,
            good_pattern = CASE WHEN excluded.good_pattern != '' THEN excluded.good_pattern ELSE causal_episodes.good_pattern END,
            last_seen_at = excluded.last_seen_at",
        params![repo_root, norm_rel, lang, sym, fp, bad_snip, good_snip, now],
    )?;

    // Advance ledger hash so we don't double-count the same edit
    db.conn.execute(
        "UPDATE ai_edit_ledger SET ai_blake3 = ?1, ai_content = ?2, edited_at = ?3
         WHERE repo_root = ?4 AND rel_path = ?5",
        params![disk_hash, disk_content, now, repo_root, norm_rel],
    )?;

    Ok(Some(fp))
}

/// Extract a distinctive function/method/property call present in `bad_code` and absent from `good_code`.
pub fn extract_distinctive_call(bad_code: &str, good_code: &str) -> Option<String> {
    let call_re = Regex::new(r"\b([A-Za-z_][A-Za-z0-9_]*(?:\.[A-Za-z_][A-Za-z0-9_]*)+)\s*\(").ok()?;
    for cap in call_re.captures_iter(bad_code) {
        let callee = cap.get(1)?.as_str();
        if callee.len() >= 6 && !good_code.contains(callee) {
            return Some(callee.to_string());
        }
    }
    let fn_re = Regex::new(r"\b([A-Za-z_][A-Za-z0-9_]{5,})\s*\(").ok()?;
    for cap in fn_re.captures_iter(bad_code) {
        let fn_name = cap.get(1)?.as_str();
        if !good_code.contains(fn_name) {
            return Some(fn_name.to_string());
        }
    }
    None
}

/// Compile recurring causal episodes (`occurrences >= 2`) into verified `<0.5ms` SpinalRules
/// and retire superseded cortical prompt cards!
pub fn compile_recurring_episodes(db: &mut SpinalDb, min_occurrences: i64) -> Result<Vec<SpinalRule>> {
    let mut candidates = Vec::new();
    {
        let mut stmt = db.conn.prepare(
            "SELECT id, rel_path, language, bad_pattern, good_pattern
             FROM causal_episodes
             WHERE occurrences >= ?1 AND compiled_rule_id IS NULL",
        )?;
        let rows = stmt.query_map(params![min_occurrences], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
            ))
        })?;
        for row in rows {
            candidates.push(row?);
        }
    }

    let now = Utc::now().timestamp();
    let mut compiled = Vec::new();

    for (ep_id, rel_path, lang, bad_pat, good_pat) in candidates {
        let Some(distinctive_call) = extract_distinctive_call(&bad_pat, &good_pat) else {
            continue;
        };
        let escaped = regex::escape(&distinctive_call);
        let expr = format!(r"\b{escaped}\s*\(");
        let short_hash = &blake3::hash(expr.as_bytes()).to_hex()[..8];
        let rule_id = format!("auto-rule-{short_hash}");
        let replacement_hint = good_pat
            .lines()
            .next()
            .unwrap_or("preferred pattern")
            .trim()
            .chars()
            .take(80)
            .collect::<String>();

        let candidate_rule = SpinalRule {
            rule_id: rule_id.clone(),
            scope_project: "*".to_string(),
            language: lang.clone(),
            path_glob: "**".to_string(),
            matcher_kind: SpinalMatcherKind::CodeOnlyRegex,
            matcher_expr: expr,
            anti_pattern_guard: String::new(),
            severity: "warn".to_string(),
            hint: format!(
                "Learned from your edits: avoid `{distinctive_call}(...)`; use `{replacement_hint}` instead."
            ),
            source_card_id: None,
            saved_prompt_tokens: 120,
            hit_count: 0,
            enabled: true,
        };

        // Mandatory deterministic self-test: MUST hit `bad_pat` and MUST NOT hit `good_pat`!
        if validate_rule_separates_bad_from_good(
            &candidate_rule,
            Path::new(&rel_path),
            &bad_pat,
            &good_pat,
        )
        .is_err()
        {
            continue;
        }

        db.conn.execute(
            "INSERT OR REPLACE INTO spinal_rules (
                rule_id, scope_project, language, path_glob, matcher_kind,
                matcher_expr, anti_pattern_guard, severity, hint, source_card_id,
                saved_prompt_tokens, hit_count, enabled, created_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, NULL, ?10, 0, 1, ?11)",
            params![
                candidate_rule.rule_id,
                candidate_rule.scope_project,
                candidate_rule.language,
                candidate_rule.path_glob,
                candidate_rule.matcher_kind.as_str(),
                candidate_rule.matcher_expr,
                candidate_rule.anti_pattern_guard,
                candidate_rule.severity,
                candidate_rule.hint,
                candidate_rule.saved_prompt_tokens,
                now,
            ],
        )?;
        db.conn.execute(
            "UPDATE causal_episodes SET compiled_rule_id = ?1 WHERE id = ?2",
            params![rule_id, ep_id],
        )?;

        // Retire any cortical observation card mentioning the exact distinctive call
        db.conn.execute(
            "UPDATE cortical_memories
             SET retired_from_prompt = 1,
                 retired_reason = ?1
             WHERE retired_from_prompt = 0 AND body LIKE ?2",
            params![
                format!("auto_compiled:{rule_id}"),
                format!("%{distinctive_call}%")
            ],
        )?;

        compiled.push(candidate_rule);
    }

    Ok(compiled)
}

/// Garbage-collect cortical memories bound to file paths that were deleted from the repository.
pub fn gc_deleted_path_memories(db: &SpinalDb, project: &str, repo_root: &Path) -> Result<usize> {
    let mut stmt = db.conn.prepare(
        "SELECT card_id, bound_path_prefix
         FROM cortical_memories
         WHERE project = ?1 AND retired_from_prompt = 0 AND bound_path_prefix != ''",
    )?;
    let rows = stmt.query_map(params![project], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })?;
    let mut retired = 0usize;
    for row in rows {
        let (cid, pref) = row?;
        if !repo_root.join(&pref).exists() {
            db.conn.execute(
                "UPDATE cortical_memories
                 SET retired_from_prompt = 1, retired_reason = 'symbol_or_path_deleted_gc'
                 WHERE card_id = ?1",
                params![cid],
            )?;
            retired += 1;
        }
    }
    Ok(retired)
}
