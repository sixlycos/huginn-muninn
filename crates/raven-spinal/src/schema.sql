PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
PRAGMA busy_timeout = 5000;

CREATE TABLE IF NOT EXISTS ai_edit_ledger (
    repo_root TEXT NOT NULL,
    rel_path TEXT NOT NULL,
    symbol_name TEXT NOT NULL DEFAULT '',
    session_id TEXT NOT NULL,
    harness TEXT NOT NULL,
    ai_blake3 TEXT NOT NULL,
    ai_content TEXT NOT NULL,
    edited_at INTEGER NOT NULL,
    PRIMARY KEY (repo_root, rel_path)
);

CREATE TABLE IF NOT EXISTS causal_episodes (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    repo_root TEXT NOT NULL,
    rel_path TEXT NOT NULL,
    language TEXT NOT NULL DEFAULT 'any',
    symbol_name TEXT NOT NULL DEFAULT '',
    kind TEXT NOT NULL,
    fingerprint TEXT NOT NULL UNIQUE,
    bad_pattern TEXT NOT NULL,
    good_pattern TEXT NOT NULL,
    occurrences INTEGER NOT NULL DEFAULT 1,
    compiled_rule_id TEXT DEFAULT NULL,
    first_seen_at INTEGER NOT NULL,
    last_seen_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS spinal_rules (
    rule_id TEXT PRIMARY KEY,
    scope_project TEXT NOT NULL DEFAULT '*',
    language TEXT NOT NULL,
    path_glob TEXT NOT NULL DEFAULT '**',
    matcher_kind TEXT NOT NULL,
    matcher_expr TEXT NOT NULL,
    anti_pattern_guard TEXT NOT NULL DEFAULT '',
    severity TEXT NOT NULL DEFAULT 'warn',
    hint TEXT NOT NULL,
    source_card_id TEXT DEFAULT NULL,
    saved_prompt_tokens INTEGER NOT NULL DEFAULT 0,
    hit_count INTEGER NOT NULL DEFAULT 0,
    enabled INTEGER NOT NULL DEFAULT 1,
    created_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS cortical_memories (
    card_id TEXT PRIMARY KEY,
    project TEXT NOT NULL,
    group_kind TEXT NOT NULL,
    bound_path_prefix TEXT NOT NULL DEFAULT '',
    bound_symbol TEXT NOT NULL DEFAULT '',
    keywords TEXT NOT NULL DEFAULT '',
    title TEXT NOT NULL,
    body TEXT NOT NULL,
    retired_from_prompt INTEGER NOT NULL DEFAULT 0,
    retired_reason TEXT NOT NULL DEFAULT '',
    updated_at INTEGER NOT NULL
);

CREATE VIRTUAL TABLE IF NOT EXISTS cortical_fts USING fts5(
    card_id UNINDEXED,
    project UNINDEXED,
    title,
    keywords,
    body,
    bound_path_prefix
);

CREATE TABLE IF NOT EXISTS session_queue (
    session_id TEXT PRIMARY KEY,
    pending_gravity TEXT NOT NULL DEFAULT '',
    hinted_cards_json TEXT NOT NULL DEFAULT '[]',
    failure_counts_json TEXT NOT NULL DEFAULT '{}',
    updated_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS friction_flywheel (
    fingerprint TEXT PRIMARY KEY,
    rule_id TEXT NOT NULL,
    decision TEXT NOT NULL,
    count INTEGER NOT NULL DEFAULT 1,
    last_seen_at INTEGER NOT NULL
);
