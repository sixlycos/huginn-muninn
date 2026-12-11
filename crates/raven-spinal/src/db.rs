#![forbid(unsafe_code)]

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::Utc;
use raven_protocol::{SpinalMatcherKind, SpinalRule};
use rusqlite::{params, Connection, OptionalExtension};

use crate::seed_rules::builtin_seed_rules;

const SCHEMA_SQL: &str = include_str!("schema.sql");

pub struct SpinalDb {
    pub conn: Connection,
    pub db_path: PathBuf,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct CorticalCard {
    pub card_id: String,
    pub project: String,
    pub group_kind: String,
    pub bound_path_prefix: String,
    pub bound_symbol: String,
    pub keywords: String,
    pub title: String,
    pub body: String,
    pub retired_from_prompt: bool,
    pub retired_reason: String,
    pub updated_at: i64,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct SpinalStatsSummary {
    pub active_spinal_rules: usize,
    pub retired_prompt_cards: usize,
    pub active_cortical_cards: usize,
    pub saved_prompt_tokens: i64,
    pub total_spinal_hits: i64,
    pub captured_human_overrides: usize,
}

impl SpinalDb {
    pub fn open(raven_home: &Path) -> Result<Self> {
        let cfg_dir = raven_home.join(".config");
        fs::create_dir_all(&cfg_dir)?;
        let db_path = cfg_dir.join("raven.db");
        let conn = Connection::open(&db_path)
            .with_context(|| format!("failed opening Raven SQLite DB at {}", db_path.display()))?;
        conn.execute_batch(SCHEMA_SQL)?;
        let mut db = Self { conn, db_path };
        db.ensure_seed_rules()?;
        Ok(db)
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch(SCHEMA_SQL)?;
        let mut db = Self {
            conn,
            db_path: PathBuf::from(":memory:"),
        };
        db.ensure_seed_rules()?;
        Ok(db)
    }

    pub fn ensure_seed_rules(&mut self) -> Result<()> {
        let now = Utc::now().timestamp();
        let tx = self.conn.transaction()?;
        for r in builtin_seed_rules() {
            tx.execute(
                "INSERT OR IGNORE INTO spinal_rules (
                    rule_id, scope_project, language, path_glob, matcher_kind,
                    matcher_expr, anti_pattern_guard, severity, hint, source_card_id,
                    saved_prompt_tokens, hit_count, enabled, created_at
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                params![
                    r.rule_id,
                    r.scope_project,
                    r.language,
                    r.path_glob,
                    r.matcher_kind.as_str(),
                    r.matcher_expr,
                    r.anti_pattern_guard,
                    r.severity,
                    r.hint,
                    r.source_card_id,
                    r.saved_prompt_tokens,
                    r.hit_count,
                    if r.enabled { 1 } else { 0 },
                    now,
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn list_active_rules(&self) -> Result<Vec<SpinalRule>> {
        let mut stmt = self.conn.prepare(
            "SELECT rule_id, scope_project, language, path_glob, matcher_kind,
                    matcher_expr, anti_pattern_guard, severity, hint, source_card_id,
                    saved_prompt_tokens, hit_count, enabled
             FROM spinal_rules
             WHERE enabled = 1
             ORDER BY rule_id ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            let mk_str: String = row.get(4)?;
            let en_int: i64 = row.get(12)?;
            Ok(SpinalRule {
                rule_id: row.get(0)?,
                scope_project: row.get(1)?,
                language: row.get(2)?,
                path_glob: row.get(3)?,
                matcher_kind: SpinalMatcherKind::parse(&mk_str),
                matcher_expr: row.get(5)?,
                anti_pattern_guard: row.get(6)?,
                severity: row.get(7)?,
                hint: row.get(8)?,
                source_card_id: row.get(9)?,
                saved_prompt_tokens: row.get(10)?,
                hit_count: row.get(11)?,
                enabled: en_int != 0,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn increment_rule_hits(&self, rule_ids: &[String]) -> Result<()> {
        for id in rule_ids {
            self.conn.execute(
                "UPDATE spinal_rules SET hit_count = hit_count + 1 WHERE rule_id = ?1",
                params![id],
            )?;
        }
        Ok(())
    }

    pub fn upsert_cortical_card(&mut self, card: &CorticalCard) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO cortical_memories (
                card_id, project, group_kind, bound_path_prefix, bound_symbol,
                keywords, title, body, retired_from_prompt, retired_reason, updated_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
            ON CONFLICT(card_id) DO UPDATE SET
                project = excluded.project,
                group_kind = excluded.group_kind,
                bound_path_prefix = excluded.bound_path_prefix,
                bound_symbol = excluded.bound_symbol,
                keywords = excluded.keywords,
                title = excluded.title,
                body = excluded.body,
                retired_from_prompt = CASE
                    WHEN cortical_memories.retired_from_prompt = 1 THEN 1
                    ELSE excluded.retired_from_prompt
                END,
                retired_reason = CASE
                    WHEN cortical_memories.retired_from_prompt = 1 THEN cortical_memories.retired_reason
                    ELSE excluded.retired_reason
                END,
                updated_at = excluded.updated_at",
            params![
                card.card_id,
                card.project,
                card.group_kind,
                card.bound_path_prefix,
                card.bound_symbol,
                card.keywords,
                card.title,
                card.body,
                if card.retired_from_prompt { 1 } else { 0 },
                card.retired_reason,
                card.updated_at,
            ],
        )?;
        tx.execute(
            "DELETE FROM cortical_fts WHERE card_id = ?1",
            params![card.card_id],
        )?;
        tx.execute(
            "INSERT INTO cortical_fts (card_id, project, title, keywords, body, bound_path_prefix)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                card.card_id,
                card.project,
                card.title,
                card.keywords,
                card.body,
                card.bound_path_prefix,
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Retire any cortical prompt cards whose source_card_id is already enforced by an active SpinalRule.
    pub fn retire_cards_covered_by_spinal(&mut self) -> Result<usize> {
        let changed = self.conn.execute(
            "UPDATE cortical_memories
             SET retired_from_prompt = 1,
                 retired_reason = 'compiled_to_spinal_ast_rule'
             WHERE retired_from_prompt = 0
               AND card_id IN (
                   SELECT DISTINCT source_card_id
                   FROM spinal_rules
                   WHERE enabled = 1 AND source_card_id IS NOT NULL
               )",
            [],
        )?;
        Ok(changed)
    }

    /// Search ONLY non-retired cortical cards for prompt whispering (Reverse-Entropy invariant!).
    pub fn query_active_cortical(&self, query: &str, project: Option<&str>, limit: usize) -> Result<Vec<CorticalCard>> {
        let tokens: Vec<String> = query
            .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-')
            .filter(|s| s.chars().count() >= 2)
            .take(8)
            .map(|s| format!("\"{}\"", s.replace('"', "")))
            .collect();
        if tokens.is_empty() {
            return Ok(Vec::new());
        }
        let fts_expr = tokens.join(" OR ");

        let sql = "SELECT c.card_id, c.project, c.group_kind, c.bound_path_prefix, c.bound_symbol,
                          c.keywords, c.title, c.body, c.retired_from_prompt, c.retired_reason, c.updated_at
                   FROM cortical_fts f
                   JOIN cortical_memories c ON c.card_id = f.card_id
                   WHERE cortical_fts MATCH ?1
                     AND c.retired_from_prompt = 0
                     AND (?2 IS NULL OR c.project = ?2 OR c.project = '_global')
                   ORDER BY bm25(cortical_fts)
                   LIMIT ?3";
        let mut stmt = self.conn.prepare(sql)?;
        let rows = stmt.query_map(params![fts_expr, project, limit as i64], |r| {
            let ret: i64 = r.get(8)?;
            Ok(CorticalCard {
                card_id: r.get(0)?,
                project: r.get(1)?,
                group_kind: r.get(2)?,
                bound_path_prefix: r.get(3)?,
                bound_symbol: r.get(4)?,
                keywords: r.get(5)?,
                title: r.get(6)?,
                body: r.get(7)?,
                retired_from_prompt: ret != 0,
                retired_reason: r.get(9)?,
                updated_at: r.get(10)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows.flatten() {
            out.push(row);
        }
        Ok(out)
    }

    pub fn queue_session_gravity(&self, session_id: &str, msg: &str) -> Result<()> {
        if session_id.is_empty() || msg.trim().is_empty() {
            return Ok(());
        }
        let now = Utc::now().timestamp();
        let existing: Option<String> = self
            .conn
            .query_row(
                "SELECT pending_gravity FROM session_queue WHERE session_id = ?1",
                params![session_id],
                |r| r.get(0),
            )
            .optional()?;
        let merged = match existing {
            Some(prev) if !prev.trim().is_empty() => format!("{prev}\n{msg}"),
            _ => msg.to_string(),
        };
        let capped: String = merged.chars().rev().take(1100).collect::<String>().chars().rev().collect();
        self.conn.execute(
            "INSERT INTO session_queue (session_id, pending_gravity, updated_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(session_id) DO UPDATE SET
                 pending_gravity = excluded.pending_gravity,
                 updated_at = excluded.updated_at",
            params![session_id, capped, now],
        )?;
        Ok(())
    }

    pub fn flush_session_gravity(&self, session_id: &str) -> Result<Option<String>> {
        if session_id.is_empty() {
            return Ok(None);
        }
        let pending: Option<String> = self
            .conn
            .query_row(
                "SELECT pending_gravity FROM session_queue WHERE session_id = ?1",
                params![session_id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(txt) = pending {
            if !txt.trim().is_empty() {
                self.conn.execute(
                    "UPDATE session_queue SET pending_gravity = '' WHERE session_id = ?1",
                    params![session_id],
                )?;
                return Ok(Some(txt));
            }
        }
        Ok(None)
    }

    pub fn stats(&self) -> Result<SpinalStatsSummary> {
        let active_spinal_rules: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM spinal_rules WHERE enabled = 1",
            [],
            |r| r.get(0),
        )?;
        let retired_prompt_cards: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM cortical_memories WHERE retired_from_prompt = 1",
            [],
            |r| r.get(0),
        )?;
        let active_cortical_cards: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM cortical_memories WHERE retired_from_prompt = 0",
            [],
            |r| r.get(0),
        )?;
        let saved_from_rules: i64 = self.conn.query_row(
            "SELECT COALESCE(SUM(saved_prompt_tokens), 0) FROM spinal_rules WHERE enabled = 1",
            [],
            |r| r.get(0),
        )?;
        let total_spinal_hits: i64 = self.conn.query_row(
            "SELECT COALESCE(SUM(hit_count), 0) FROM spinal_rules",
            [],
            |r| r.get(0),
        )?;
        let captured_human_overrides: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM causal_episodes",
            [],
            |r| r.get(0),
        )?;
        Ok(SpinalStatsSummary {
            active_spinal_rules: active_spinal_rules as usize,
            retired_prompt_cards: retired_prompt_cards as usize,
            active_cortical_cards: active_cortical_cards as usize,
            saved_prompt_tokens: saved_from_rules,
            total_spinal_hits,
            captured_human_overrides: captured_human_overrides as usize,
        })
    }

    /// Import existing Markdown cards from `<raven_home>/projects/*` into `cortical_memories` without modifying markdown files.
    pub fn sync_from_markdown_projects(&mut self, raven_home: &Path) -> Result<usize> {
        let proj_root = raven_home.join("projects");
        if !proj_root.is_dir() {
            return Ok(0);
        }
        let mut count = 0usize;
        let now = Utc::now().timestamp();
        for pentry in fs::read_dir(&proj_root)? {
            let pentry = pentry?;
            if !pentry.file_type()?.is_dir() {
                continue;
            }
            let pdir = pentry.file_name().to_string_lossy().to_string();
            count += self.import_cards_in_dir(&pdir, &pentry.path(), "", now)?;
            let mod_dir = pentry.path().join("modules");
            if mod_dir.is_dir() {
                count += self.import_cards_in_dir(&pdir, &mod_dir, "modules/", now)?;
            }
        }
        let _ = self.retire_cards_covered_by_spinal()?;
        Ok(count)
    }

    fn import_cards_in_dir(
        &mut self,
        project: &str,
        dir: &Path,
        sub_prefix: &str,
        now: i64,
    ) -> Result<usize> {
        let mut imported = 0usize;
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let p = entry.path();
            if p.extension().and_then(|s| s.to_str()) != Some("md") {
                continue;
            }
            let fname = entry.file_name().to_string_lossy().to_string();
            if matches!(fname.as_str(), "MEMORY.md" | "journal.md") {
                continue;
            }
            let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            if stem.is_empty() {
                continue;
            }
            let Ok(raw) = fs::read_to_string(&p) else {
                continue;
            };
            let (title, group, module_pref, keywords, body) = parse_simple_frontmatter(&raw, stem);
            let card_id = format!("{project}/{sub_prefix}{stem}");
            let card = CorticalCard {
                card_id,
                project: project.to_string(),
                group_kind: group,
                bound_path_prefix: module_pref,
                bound_symbol: String::new(),
                keywords,
                title,
                body,
                retired_from_prompt: false,
                retired_reason: String::new(),
                updated_at: now,
            };
            self.upsert_cortical_card(&card)?;
            imported += 1;
        }
        Ok(imported)
    }
}

fn parse_simple_frontmatter(raw: &str, fallback_title: &str) -> (String, String, String, String, String) {
    let trimmed = raw.trim_start();
    if !trimmed.starts_with("---") {
        return (
            fallback_title.to_string(),
            "决策".to_string(),
            String::new(),
            String::new(),
            raw.trim().to_string(),
        );
    }
    let after_open = &trimmed[3..];
    let Some(end_idx) = after_open.find("\n---") else {
        return (
            fallback_title.to_string(),
            "决策".to_string(),
            String::new(),
            String::new(),
            raw.trim().to_string(),
        );
    };
    let fm = &after_open[..end_idx];
    let body = after_open[end_idx + 4..].trim().to_string();

    let mut title = fallback_title.to_string();
    let mut group = "决策".to_string();
    let mut module_pref = String::new();
    let mut keywords = String::new();

    for line in fm.lines() {
        let l = line.trim();
        if let Some(v) = l.strip_prefix("title:") {
            let t = v.trim().trim_matches('"').trim_matches('\'');
            if !t.is_empty() {
                title = t.to_string();
            }
        } else if let Some(v) = l.strip_prefix("group:") {
            group = v.trim().trim_matches('"').trim_matches('\'').to_string();
        } else if let Some(v) = l.strip_prefix("module:") {
            module_pref = v.trim().trim_matches('"').trim_matches('\'').to_string();
        } else if let Some(v) = l.strip_prefix("keywords:") {
            keywords = v.trim().trim_matches('[').trim_matches(']').to_string();
        }
    }
    (title, group, module_pref, keywords, body)
}
