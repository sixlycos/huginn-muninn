#![forbid(unsafe_code)]

pub(crate) mod advice;
pub(crate) mod codex;
pub(crate) mod eligibility;

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use chrono::Utc;
use muninn_polyglot::graph::{
    exports_signatures_unchanged, imports_lines_unchanged, EditCallerGraph,
};
use muninn_polyglot::index_cache::check_callers_using_index;
use muninn_polyglot::languages::BuiltinLang;
use muninn_protocol::{
    canon_path, extract_primary_file_path, extract_shell_command, format_post_tool_context,
    format_post_tool_failure_context, format_pre_invocation_context,
    format_pre_tool_allow_with_context, format_stop_allow, is_file_mutation_tool, is_read_tool,
    is_shell_tool, normalize, GateAction, GateVerdict, HarnessKind, HookLifecycle, HookResponse,
    NormalizedEvent,
};
use muninn_recorder::cochange::{cochange_reminder_from_cache, load_or_update_cochange};
use muninn_recorder::drift::Hunk;
use muninn_recorder::git_store::{discover_git_repo, GitRepoPaths};
use muninn_recorder::ledger::{
    check_and_record_dedupe, record_after_edit, record_before_edit_with_external,
    repo_relative_path,
};
use muninn_recorder::signals::{
    build_session_blackbox, check_sibling_worktree_reminder, clear_shell_failure_on_success,
    detect_post_edit_overwrites, evaluate_pre_edit_guard, parse_agy_command_result,
    parse_claude_exit_code, record_shell_failure, PreEditGuardOutcome, BLACKBOX_MAX_CHARS,
};
use muninn_rules::config::load_effective_rules;
use muninn_rules::contract::{evaluate_edit_contracts, AntibodyCategory, PrivateImmunityStore};
use muninn_rules::local_safety::evaluate_local_safety;
use muninn_rules::matcher::check_file;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::handoff::read_active_pin_note;
use crate::memory::{self, Memory};

/// Decode hook stdin bytes resiliently across UTF-8, UTF-8 with BOM, and PowerShell 5.1 UTF-16LE/BE pipes.
pub fn parse_hook_stdin_bytes(raw: &[u8]) -> Value {
    if raw.is_empty() {
        return json!({});
    }
    if !raw.starts_with(&[0xFF, 0xFE]) && !raw.starts_with(&[0xFE, 0xFF]) {
        let without_bom = raw.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(raw);
        if let Ok(utf8_str) = std::str::from_utf8(without_bom) {
            let trimmed = utf8_str.trim_matches('\u{feff}').trim();
            if trimmed.is_empty() {
                return json!({});
            }
            return serde_json::from_str(trimmed).unwrap_or_else(|_| json!({}));
        }
    }

    let decoded = if raw.starts_with(&[0xEF, 0xBB, 0xBF]) {
        String::from_utf8_lossy(&raw[3..]).into_owned()
    } else if raw.starts_with(&[0xFF, 0xFE]) || raw.starts_with(&[0xFE, 0xFF]) {
        let decode = if raw[0] == 0xFF {
            u16::from_le_bytes
        } else {
            u16::from_be_bytes
        };
        let (pairs, _) = raw[2..].as_chunks::<2>();
        let u16s: Vec<_> = pairs.iter().copied().map(decode).collect();
        String::from_utf16_lossy(&u16s)
    } else {
        String::from_utf8_lossy(raw).into_owned()
    };

    let trimmed = decoded.trim_matches('\u{feff}').trim();
    if trimmed.is_empty() {
        return json!({});
    }
    serde_json::from_str(trimmed).unwrap_or_else(|_| json!({}))
}

#[derive(Default, Deserialize)]
struct QuickToolCallHeader {
    #[serde(default)]
    name: Option<String>,
}

#[derive(Default, Deserialize)]
struct QuickHookHeader {
    #[serde(default, rename = "hookEventName")]
    hook_event_name_camel: Option<String>,
    #[serde(default)]
    hook_event_name: Option<String>,
    #[serde(default)]
    event: Option<String>,
    #[serde(default)]
    tool_name: Option<String>,
    #[serde(default, rename = "toolName")]
    tool_name_camel: Option<String>,
    #[serde(default, rename = "toolCall")]
    tool_call: Option<QuickToolCallHeader>,
    #[serde(default, rename = "conversationId")]
    conversation_id: Option<serde::de::IgnoredAny>,
    #[serde(default, rename = "workspacePaths")]
    workspace_paths: Option<serde::de::IgnoredAny>,
}

struct SlimToolResponse(Value);

impl<'de> Deserialize<'de> for SlimToolResponse {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct SlimVisitor;
        impl<'de> serde::de::Visitor<'de> for SlimVisitor {
            type Value = SlimToolResponse;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("any JSON tool response value")
            }

            fn visit_bool<E: serde::de::Error>(self, v: bool) -> Result<Self::Value, E> {
                Ok(SlimToolResponse(Value::Bool(v)))
            }

            fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(SlimToolResponse(Value::Null))
            }

            fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(SlimToolResponse(Value::Null))
            }

            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
                if v.len() <= 256 {
                    Ok(SlimToolResponse(Value::String(v.to_string())))
                } else {
                    let first_line = v.lines().next().unwrap_or("");
                    let end = first_line.floor_char_boundary(first_line.len().min(256));
                    Ok(SlimToolResponse(Value::String(
                        first_line[..end].to_string(),
                    )))
                }
            }

            fn visit_string<E: serde::de::Error>(self, v: String) -> Result<Self::Value, E> {
                self.visit_str(&v)
            }

            fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
            where
                A: serde::de::SeqAccess<'de>,
            {
                while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                Ok(SlimToolResponse(Value::Array(Vec::new())))
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: serde::de::MapAccess<'de>,
            {
                let mut slim = serde_json::Map::new();
                while let Some(key) = map.next_key::<std::borrow::Cow<'de, str>>()? {
                    match key.as_ref() {
                        "success" | "is_error" | "exit_code" => {
                            let val = map.next_value::<Value>()?;
                            slim.insert(key.into_owned(), val);
                        }
                        _ => {
                            let _ = map.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(SlimToolResponse(Value::Object(slim)))
            }

            fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<Self::Value, E> {
                Ok(SlimToolResponse(json!(v)))
            }

            fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<Self::Value, E> {
                Ok(SlimToolResponse(json!(v)))
            }

            fn visit_f64<E: serde::de::Error>(self, v: f64) -> Result<Self::Value, E> {
                Ok(SlimToolResponse(json!(v)))
            }
        }

        deserializer.deserialize_any(SlimVisitor)
    }
}

struct SlimPostToolPayload(Value);

impl<'de> Deserialize<'de> for SlimPostToolPayload {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct TopMapVisitor;
        impl<'de> serde::de::Visitor<'de> for TopMapVisitor {
            type Value = SlimPostToolPayload;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a JSON hook object")
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: serde::de::MapAccess<'de>,
            {
                let mut out = serde_json::Map::new();
                while let Some(key) = map.next_key::<String>()? {
                    if matches!(key.as_str(), "tool_response" | "tool_output" | "result") {
                        let slim = map.next_value::<SlimToolResponse>()?;
                        out.insert(key, slim.0);
                    } else {
                        let val = map.next_value::<Value>()?;
                        out.insert(key, val);
                    }
                }
                Ok(SlimPostToolPayload(Value::Object(out)))
            }
        }

        deserializer.deserialize_map(TopMapVisitor)
    }
}

enum FastHookStdinParse {
    ShortCircuitNoopPostTool(HarnessKind),
    Payload(Value),
}

fn parse_hook_stdin_for_dispatch(
    harness_hint: HarnessKind,
    explicit_event: &str,
    raw: &[u8],
) -> FastHookStdinParse {
    if raw.len() > 8192 && !raw.starts_with(&[0xFF, 0xFE]) && !raw.starts_with(&[0xFE, 0xFF]) {
        let without_bom = raw.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(raw);
        if let Ok(utf8_str) = std::str::from_utf8(without_bom) {
            let trimmed = utf8_str.trim_matches('\u{feff}').trim();
            if trimmed.starts_with('{') {
                if let Ok(hdr) = serde_json::from_str::<QuickHookHeader>(trimmed) {
                    let is_agy = hdr.tool_call.is_some()
                        || hdr.conversation_id.is_some()
                        || hdr.workspace_paths.is_some();
                    let harness = if is_agy {
                        HarnessKind::Antigravity
                    } else {
                        harness_hint
                    };
                    let raw_ev = if !explicit_event.trim().is_empty() {
                        explicit_event.trim()
                    } else {
                        hdr.hook_event_name_camel
                            .as_deref()
                            .or(hdr.hook_event_name.as_deref())
                            .or(hdr.event.as_deref())
                            .unwrap_or("")
                    };
                    let norm_ev: String = raw_ev
                        .chars()
                        .filter(|c| c.is_ascii_alphanumeric())
                        .map(|c| c.to_ascii_lowercase())
                        .collect();
                    let is_post_tool =
                        norm_ev.contains("posttooluse") && !norm_ev.contains("posttoolusefailure");
                    if is_post_tool {
                        let tool_name = if is_agy {
                            hdr.tool_call
                                .as_ref()
                                .and_then(|tc| tc.name.as_deref())
                                .or(hdr.tool_name.as_deref())
                                .or(hdr.tool_name_camel.as_deref())
                                .unwrap_or("")
                        } else {
                            hdr.tool_name
                                .as_deref()
                                .or(hdr.tool_name_camel.as_deref())
                                .unwrap_or("")
                        }
                        .trim();
                        if !is_shell_tool(tool_name) {
                            if !is_file_mutation_tool(tool_name) {
                                return FastHookStdinParse::ShortCircuitNoopPostTool(harness);
                            }
                            if let Ok(slim) = serde_json::from_str::<SlimPostToolPayload>(trimmed) {
                                return FastHookStdinParse::Payload(slim.0);
                            }
                        }
                    }
                    return FastHookStdinParse::Payload(
                        serde_json::from_str(trimmed).unwrap_or_else(|_| json!({})),
                    );
                }
            }
        }
    }
    FastHookStdinParse::Payload(parse_hook_stdin_bytes(raw))
}

fn push_unique_path(
    paths: &mut Vec<PathBuf>,
    seen: &mut std::collections::HashSet<PathBuf>,
    raw: &str,
    cwd: &Path,
    harness: HarnessKind,
) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return;
    }
    let p = PathBuf::from(trimmed);
    let resolved = if p.is_absolute() { p } else { cwd.join(p) };
    // Do not resolve links or probe network paths before checking Codex targets.
    let key = if harness == HarnessKind::Codex {
        resolved.clone()
    } else {
        PathBuf::from(canon_path(&resolved))
    };
    if seen.insert(key) {
        paths.push(resolved);
    }
}

/// Extract all edited/added/moved/deleted target file paths from a normalized hook event.
/// Supports single-file tools (`Path`, `file_path`, `TargetFile`, `AbsolutePath`, ...) as well as
/// Codex `apply_patch` multi-file patches (`tool_input.command` per HOOK_FACTS.md F3).
fn edit_paths(ev: &NormalizedEvent, cwd: &Path) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let mut seen = std::collections::HashSet::new();

    if let Some(raw) = extract_primary_file_path(&ev.tool_args) {
        push_unique_path(&mut paths, &mut seen, &raw, cwd, ev.harness);
    }

    let patch_text = ["command", "patch", "input"]
        .iter()
        .find_map(|k| ev.tool_args.get(*k).and_then(Value::as_str))
        .or_else(|| ev.tool_args.as_str());

    if let Some(patch) = patch_text {
        let looks_like_patch = ev.tool_name.eq_ignore_ascii_case("apply_patch")
            || patch.contains("*** Begin Patch")
            || patch.contains("*** Update File:")
            || patch.contains("*** Add File:")
            || patch.contains("*** Delete File:");
        if looks_like_patch {
            for line in patch.lines() {
                let l = line.trim_end_matches('\r');
                for prefix in [
                    "*** Update File:",
                    "*** Add File:",
                    "*** Move to:",
                    "*** Delete File:",
                ] {
                    if let Some(rest) = l.strip_prefix(prefix) {
                        push_unique_path(&mut paths, &mut seen, rest, cwd, ev.harness);
                        break;
                    }
                }
            }
        }
    }

    paths
}

fn extract_edited_file_paths(ev: &NormalizedEvent, cwd: &Path) -> Vec<PathBuf> {
    let paths = edit_paths(ev, cwd);
    if ev.harness == HarnessKind::Codex {
        return discover_git_repo(cwd)
            .map(|repo| eligibility::eligible(&repo, paths))
            .unwrap_or_default();
    }
    paths
}

const MAX_DELIVERED_SESSIONS: usize = 64;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DeliveredEntry {
    hash: String,
    at: i64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct DeliveredState {
    #[serde(default)]
    sessions: HashMap<String, DeliveredEntry>,
}

fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp_name = format!(
        ".{}.tmp.{}",
        path.file_name().and_then(|s| s.to_str()).unwrap_or("state"),
        std::process::id()
    );
    let tmp = path.with_file_name(tmp_name);
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, path)
}

/// Resolve per-session key for handoff delivery deduplication.
/// Uses the harness payload's `session_id` / `conversationId` (F4).
/// Limitation: when a harness omits session_id, falls back to `harness:ppid:<PPID>` (or current
/// process ID on platforms like Windows where `$PPID` is not exported without unsafe Win32 FFI),
/// meaning invocations without a session ID may re-deliver handoff notes rather than silently
/// swallowing them for other sessions.
fn resolve_session_key(ev: &NormalizedEvent) -> String {
    if let Some(sid) = &ev.session_id {
        return sid.clone();
    }
    let ppid = std::env::var("PPID")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| std::process::id().to_string());
    format!("{}:ppid:{ppid}", ev.harness.as_str())
}

/// Fast zero-`realpath` probe (`~6 µs`): returns `false` immediately when the enclosing Git worktree
/// has no `.git/muninn` state directory yet, avoiding unnecessary `canonicalize()` syscalls on clean startups.
fn may_have_git_muninn_state(start: &Path) -> bool {
    let mut cur = Some(start);
    while let Some(dir) = cur {
        let dot_git = dir.join(".git");
        if dot_git.is_dir() {
            return dot_git.join("muninn").is_dir();
        }
        if dot_git.is_file() {
            if let Ok(raw) = fs::read_to_string(&dot_git) {
                if let Some(rest) = raw.trim().strip_prefix("gitdir:") {
                    let p = PathBuf::from(rest.trim());
                    let gdir = if p.is_absolute() { p } else { dir.join(p) };
                    return gdir.join("muninn").is_dir();
                }
            }
            return false;
        }
        cur = dir.parent();
    }
    // Non-git directory: fall back to checking `cm_home/state` feedback files
    true
}

fn agy_feedback_path_with_repo(
    dir: &Path,
    repo_opt: Option<&GitRepoPaths>,
    cm_home: &Path,
) -> PathBuf {
    if let Some(repo) = repo_opt {
        return repo.git_dir.join("muninn").join("agy_feedback-v1.txt");
    }
    let tag = &blake3::hash(canon_path(dir).as_bytes()).to_hex()[..16];
    cm_home
        .join("state")
        .join(format!("agy_feedback-v1_{tag}.txt"))
}

fn agy_feedback_path(dir: &Path, cm_home: &Path) -> PathBuf {
    let repo = discover_git_repo(dir);
    agy_feedback_path_with_repo(dir, repo.as_ref(), cm_home)
}

fn should_deliver(state_path: &Path, session_key: &str, content_hash: &str) -> bool {
    let mut state: DeliveredState = fs::read_to_string(state_path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();

    if state
        .sessions
        .get(session_key)
        .is_some_and(|entry| entry.hash == content_hash)
    {
        return false;
    }

    state.sessions.insert(
        session_key.to_string(),
        DeliveredEntry {
            hash: content_hash.to_string(),
            at: Utc::now().timestamp_millis(),
        },
    );

    if state.sessions.len() > MAX_DELIVERED_SESSIONS {
        let mut by_age: Vec<(String, i64)> = state
            .sessions
            .iter()
            .map(|(k, v)| (k.clone(), v.at))
            .collect();
        by_age.sort_by_key(|(_, at)| *at);
        let to_drop = state.sessions.len().saturating_sub(MAX_DELIVERED_SESSIONS);
        for (k, _) in by_age.into_iter().take(to_drop) {
            state.sessions.remove(&k);
        }
    }

    if let Ok(json_bytes) = serde_json::to_vec_pretty(&state) {
        let _ = atomic_write(state_path, &json_bytes);
    }
    true
}

fn fresh_hint(repo: &GitRepoPaths, session: &str, hint: &str) -> bool {
    let path = repo.git_dir.join("muninn/memory_delivered.json");
    let hash = blake3::hash(hint.as_bytes()).to_hex();
    should_deliver(&path, &format!("{session}:{hash}"), &hash)
}

fn group_targets_by_repo(
    targets: &[PathBuf],
    fallback_cwd: &Path,
) -> (Vec<(GitRepoPaths, Vec<PathBuf>)>, Vec<PathBuf>) {
    let mut by_git_dir: HashMap<PathBuf, (GitRepoPaths, Vec<PathBuf>)> = HashMap::new();
    let mut order: Vec<PathBuf> = Vec::new();
    let mut non_git: Vec<PathBuf> = Vec::new();

    for p in targets {
        let lookup = p.parent().filter(|d| d.exists()).unwrap_or(fallback_cwd);
        if let Some(repo) = discover_git_repo(lookup) {
            let key = repo.git_dir.clone();
            if !by_git_dir.contains_key(&key) {
                order.push(key.clone());
                by_git_dir.insert(key.clone(), (repo, Vec::new()));
            }
            if let Some((_, list)) = by_git_dir.get_mut(&key) {
                list.push(p.clone());
            }
        } else {
            non_git.push(p.clone());
        }
    }

    let grouped = order
        .into_iter()
        .filter_map(|k| by_git_dir.remove(&k))
        .collect();
    (grouped, non_git)
}

fn event_args_hash(ev: &NormalizedEvent) -> String {
    let raw = format!("{}|{}", ev.tool_name, ev.tool_args);
    blake3::hash(raw.as_bytes()).to_hex().to_string()
}

fn is_duplicate_shell_failure(
    repo: &GitRepoPaths,
    ev: &NormalizedEvent,
    session_key: &str,
    command: &str,
    exit: i32,
) -> bool {
    let id = ev
        .tool_use_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(|id| blake3::hash(id.as_bytes()).to_hex());
    // ID-less deliveries get the short dedupe window. Use only the check
    // category and exit status, never a fingerprint of the raw arguments.
    let kind = muninn_recorder::signals::classify_check(command);
    let fallback = format!("{}|{}|{exit}", ev.harness.as_str(), kind.label());
    let session = blake3::hash(session_key.as_bytes()).to_hex();
    check_and_record_dedupe(
        repo,
        ev.harness.as_str(),
        session.as_str(),
        "StructuredShellFailure",
        id.as_ref().map(|id| id.as_str()),
        &fallback,
        Utc::now().timestamp_millis(),
    )
    .unwrap_or(false)
}

fn shell_command_in_worktree_root(ev: &NormalizedEvent, cwd: &Path, repo: &GitRepoPaths) -> bool {
    cwd == repo.repo_top
        && [
            "cwd",
            "Cwd",
            "workdir",
            "working_directory",
            "WorkingDirectory",
        ]
        .iter()
        .all(|key| {
            ev.tool_args
                .get(*key)
                .and_then(Value::as_str)
                .is_none_or(|dir| dir == "." || Path::new(dir) == repo.repo_top)
        })
}

fn shell_failure_warning(
    repo: &GitRepoPaths,
    ev: &NormalizedEvent,
    session_key: &str,
    whole_worktree_command: &str,
    exit_code: i32,
    output: &str,
) -> Option<String> {
    let mut scan = crate::diagnostic::Scan::default();
    scan.push(output.as_bytes());
    let report = scan.finish();
    let evidence = report
        .issue
        .as_ref()
        .filter(|_| report.error_count() == 1)
        .map(|issue| {
            (
                issue.code.as_str(),
                if whole_worktree_command.is_empty() {
                    ""
                } else {
                    issue.path.as_str()
                },
                issue.line,
                issue.column,
            )
        });
    record_shell_failure(
        repo,
        ev.harness.as_str(),
        session_key,
        whole_worktree_command,
        exit_code,
        evidence,
        Utc::now().timestamp(),
    )
}

/// Full adapter entry point returning JSON stdout + optional stderr + exit code.
pub fn handle_hook_command_full(
    harness_str: &str,
    explicit_event: &str,
    raw_stdin: &[u8],
    fallback_cwd: &Path,
    cm_home: &Path,
) -> HookResponse {
    let harness_hint = HarnessKind::parse(harness_str).unwrap_or(HarnessKind::Claude);
    let payload = match parse_hook_stdin_for_dispatch(harness_hint, explicit_event, raw_stdin) {
        FastHookStdinParse::ShortCircuitNoopPostTool(harness) => {
            return HookResponse::ok(format_post_tool_context(harness, None));
        }
        FastHookStdinParse::Payload(p) => p,
    };
    let ev = normalize(harness_hint, explicit_event, &payload);
    let caps = ev.harness.capabilities();

    let cwd = ev
        .cwd
        .clone()
        .filter(|p| p.exists())
        .unwrap_or_else(|| fallback_cwd.to_path_buf());
    let vault_root = muninn_vault::resolve_vault_root();

    if ev.event == HookLifecycle::PreToolUse {
        let raw_targets = edit_paths(&ev, &cwd);
        if let Some(verdict) = muninn_vault::hooks::evaluate_pre_tool_use(
            vault_root.as_deref(),
            &cwd,
            &ev,
            &raw_targets,
        ) {
            if verdict.action == GateAction::Deny {
                return verdict.into_hook_response(ev.harness);
            }
        }
    }

    if ev.harness == HarnessKind::Codex
        && is_file_mutation_tool(&ev.tool_name)
        && !eligibility::local_edit(&payload, &ev)
    {
        return HookResponse::ok(json!({}));
    }

    match ev.event {
        HookLifecycle::PreToolUse => {
            if is_read_tool(&ev.tool_name) {
                return GateVerdict::allow().into_hook_response(ev.harness);
            }

            // 1. Strictly local safety evaluation (NEVER touches git push / ssh / deploy!)
            let verdict = evaluate_local_safety(&ev);
            if verdict.action == GateAction::Deny {
                return verdict.into_hook_response(ev.harness);
            }

            if is_shell_tool(&ev.tool_name)
                && ev.tool_args["run_in_background"].as_bool() != Some(true)
            {
                if let (Some(repo), Some(cmd)) = (
                    discover_git_repo(&cwd).filter(|r| r.repo_top == cwd),
                    extract_shell_command(&ev.tool_args),
                ) {
                    if matches!(ev.harness, HarnessKind::Claude | HarnessKind::Codex)
                        && ev.tool_name == "Bash"
                        && ev.cwd.as_deref() == Some(cwd.as_path())
                        && ev.session_id.is_some()
                        && ev.tool_use_id.is_some()
                        && ev.tool_args.as_object().is_some_and(|a| a.len() == 1)
                        && eligibility::local_edit(&payload, &ev)
                        && advice::main_agent(&payload)
                    {
                        let scope = codex::full_turn(&payload, ev.harness)
                            .unwrap_or_else(|| resolve_session_key(&ev));
                        if let Some(note) =
                            advice::diff_hint(&repo, cm_home, &ev, &scope, &cmd, true)
                        {
                            // Never override a harness permission decision for a read.
                            return HookResponse::ok(json!({"hookSpecificOutput":{
                               "hookEventName":"PreToolUse","additionalContext":note
                            }}));
                        }
                    }
                }
            }

            // 2. External drift guard (deny once) + per-file pure-Rust Git loose blob snapshot
            let mut pre_edit_note: Option<String> = None;
            if is_file_mutation_tool(&ev.tool_name) {
                let targets = extract_edited_file_paths(&ev, &cwd);
                if !targets.is_empty() {
                    let session_key = resolve_session_key(&ev);
                    let args_hash = event_args_hash(&ev);
                    let now_ms = Utc::now().timestamp_millis();
                    let (grouped, _) = group_targets_by_repo(&targets, &cwd);
                    for (repo, repo_targets) in grouped {
                        let is_dup = check_and_record_dedupe(
                            &repo,
                            ev.harness.as_str(),
                            &session_key,
                            "PreToolUse",
                            ev.tool_use_id.as_deref(),
                            &args_hash,
                            now_ms,
                        )
                        .unwrap_or(false);
                        if is_dup {
                            continue;
                        }
                        match evaluate_pre_edit_guard(
                            &repo,
                            &session_key,
                            &repo_targets,
                            caps.can_block_before_edit,
                        ) {
                            PreEditGuardOutcome::Deny { reason } => {
                                return GateVerdict::deny("external-drift-guard", reason)
                                    .into_hook_response(ev.harness);
                            }
                            PreEditGuardOutcome::Allow {
                                external_by_rel,
                                revert_hint,
                            } => {
                                let _ = record_before_edit_with_external(
                                    &repo,
                                    &repo_targets,
                                    "pre-ai-edit",
                                    &ev.tool_name,
                                    &external_by_rel,
                                );
                                let mut notices = Vec::new();
                                if let Some(hint) = revert_hint {
                                    notices.push(hint);
                                }
                                if let Some(sib_note) = check_sibling_worktree_reminder(
                                    &repo,
                                    &session_key,
                                    &repo_targets,
                                    Utc::now().timestamp(),
                                ) {
                                    notices.push(sib_note);
                                }
                                if !notices.is_empty() {
                                    let joined_note = notices.join("\n");
                                    if !caps.can_inject_after_edit && caps.can_inject_session {
                                        let fb_path = agy_feedback_path(&repo.repo_top, cm_home);
                                        let _ = atomic_write(&fb_path, joined_note.as_bytes());
                                    } else if caps.can_inject_after_edit && pre_edit_note.is_none()
                                    {
                                        pre_edit_note = Some(joined_note);
                                    }
                                }
                            }
                        }
                    }
                }
            }

            HookResponse::ok(format_pre_tool_allow_with_context(
                ev.harness,
                pre_edit_note.as_deref(),
            ))
        }

        HookLifecycle::PostToolUse => {
            // A. Shell command outcomes (strictly driven by capability table `can_capture_shell_failure`)
            if is_shell_tool(&ev.tool_name) {
                if ev.is_interrupt || ev.tool_args["run_in_background"].as_bool() == Some(true) {
                    return HookResponse::ok(format_post_tool_context(ev.harness, None));
                }
                if let (Some(repo), Some(cmd)) = (
                    discover_git_repo(&cwd),
                    extract_shell_command(&ev.tool_args),
                ) {
                    let session_key = resolve_session_key(&ev);
                    if !caps.can_capture_shell_failure {
                        return HookResponse::ok(format_post_tool_context(ev.harness, None));
                    }
                    let at_worktree_root = shell_command_in_worktree_root(&ev, &cwd, &repo);
                    match ev.harness {
                        HarnessKind::Claude => {
                            if at_worktree_root && ev.error.is_none() {
                                clear_shell_failure_on_success(&repo, &cmd);
                                crate::shell_hook::resolve_pending_failure_on_success(
                                    &repo, cm_home, &cmd,
                                );
                            }
                        }
                        HarnessKind::Antigravity => {
                            let outcome =
                                ev.tool_response.as_str().and_then(parse_agy_command_result);
                            let failure = ev
                                .error
                                .as_deref()
                                .map(|err| {
                                    (
                                        outcome
                                            .filter(|(code, _)| *code != 0)
                                            .map_or(1, |(code, _)| code),
                                        err,
                                    )
                                })
                                .or_else(|| outcome.filter(|(code, _)| *code != 0));
                            if let Some((exit_code, output)) = failure {
                                let command = if at_worktree_root { &cmd } else { "" };
                                if !is_duplicate_shell_failure(
                                    &repo,
                                    &ev,
                                    &session_key,
                                    command,
                                    exit_code,
                                ) {
                                    if at_worktree_root {
                                        crate::shell_hook::record_pending_failure(
                                            &repo, &cmd, output,
                                        );
                                    }
                                    let cortex_hint = at_worktree_root
                                        .then(|| {
                                            crate::shell_hook::recall_cortex_hint(
                                                &repo.repo_top,
                                                cm_home,
                                                &cmd,
                                                output,
                                            )
                                        })
                                        .flatten()
                                        .filter(|hint| fresh_hint(&repo, &session_key, hint));
                                    if let Some(warn) = shell_failure_warning(
                                        &repo,
                                        &ev,
                                        &session_key,
                                        command,
                                        exit_code,
                                        output,
                                    )
                                    .or(cortex_hint)
                                    {
                                        let fb_path = agy_feedback_path(&repo.repo_top, cm_home);
                                        let _ = atomic_write(&fb_path, warn.as_bytes());
                                    }
                                }
                            } else if at_worktree_root && outcome.is_some() {
                                clear_shell_failure_on_success(&repo, &cmd);
                                crate::shell_hook::resolve_pending_failure_on_success(
                                    &repo, cm_home, &cmd,
                                );
                            }
                        }
                        HarnessKind::Codex => {}
                    }
                }
                return HookResponse::ok(format_post_tool_context(ev.harness, None));
            }

            if !is_file_mutation_tool(&ev.tool_name) {
                return HookResponse::ok(format_post_tool_context(ev.harness, None));
            }
            let file_paths = extract_edited_file_paths(&ev, &cwd);
            if file_paths.is_empty() {
                return HookResponse::ok(format_post_tool_context(ev.harness, None));
            }

            let session_key = resolve_session_key(&ev);
            let args_hash = event_args_hash(&ev);
            let now_ms = Utc::now().timestamp_millis();
            let (grouped, non_git) = group_targets_by_repo(&file_paths, &cwd);

            let mut old_sources: HashMap<String, String> = HashMap::new();
            let mut pre_externals: HashMap<String, (GitRepoPaths, Vec<Hunk>)> = HashMap::new();
            let mut active_files: Vec<(PathBuf, PathBuf, String, Option<GitRepoPaths>)> =
                Vec::new();
            let mut all_deduped = !grouped.is_empty();

            for (repo, repo_targets) in grouped {
                let is_dup = check_and_record_dedupe(
                    &repo,
                    ev.harness.as_str(),
                    &session_key,
                    "PostToolUse",
                    ev.tool_use_id.as_deref(),
                    &args_hash,
                    now_ms,
                )
                .unwrap_or(false);
                if is_dup {
                    continue;
                }
                all_deduped = false;
                if !ev.is_interrupt
                    && ev.error.as_deref().is_none_or(|e| e.trim().is_empty())
                    && ev.tool_response["success"] != false
                    && ev.tool_response["is_error"] != true
                {
                    crate::autopilot::record_session_write_activity(
                        &repo,
                        cm_home,
                        crate::autopilot::AutopilotStorage::RepoGitDir,
                        &session_key,
                        &repo_targets,
                    );
                }
                if let Ok(recorded) =
                    record_after_edit(&repo, &repo_targets, ev.harness.as_str(), &session_key)
                {
                    for (path, rec) in repo_targets.iter().zip(recorded) {
                        let key = canon_path(path);
                        if let Some(prev_bytes) = rec.old_bytes {
                            if let Ok(prev_str) = String::from_utf8(prev_bytes) {
                                old_sources.insert(key.clone(), prev_str);
                            }
                        }
                        if !rec.pre_external_hunks.is_empty() {
                            pre_externals.insert(key, (repo.clone(), rec.pre_external_hunks));
                        }
                        active_files.push((
                            path.clone(),
                            repo.repo_top.clone(),
                            rec.rel_path,
                            Some(repo.clone()),
                        ));
                    }
                } else {
                    for path in repo_targets {
                        let rel = repo_relative_path(&repo, &path);
                        active_files.push((path, repo.repo_top.clone(), rel, Some(repo.clone())));
                    }
                }
            }

            if all_deduped && non_git.is_empty() {
                return HookResponse::ok(format_post_tool_context(ev.harness, None));
            }

            for path in non_git {
                let rel = path
                    .strip_prefix(&cwd)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .replace('\\', "/");
                active_files.push((path, cwd.clone(), rel, None));
            }

            struct WsPostEditCtx {
                rules: Vec<muninn_rules::config::RuleSpec>,
                manifest_err: Option<muninn_rules::contract::ContractFinding>,
                private_immunity: PrivateImmunityStore,
                contract_findings: Vec<muninn_rules::contract::ContractFinding>,
            }

            let mut all_diags = Vec::new();
            let mut all_breaks = Vec::new();
            let mut contract_notes = Vec::new();
            let mut overwrite_warnings = Vec::new();
            let mut cochange_notes = Vec::new();
            let mut history = HashMap::new();
            let mut checked_rels = Vec::new();
            let mut primary_ws_root = cwd.clone();
            let mut ws_contexts: HashMap<&Path, WsPostEditCtx> = HashMap::new();
            let mut graphs: HashMap<PathBuf, EditCallerGraph> = HashMap::new();

            for (file_path, ws_root, rel_path, repo_opt) in &active_files {
                let canon = canon_path(file_path);
                let old_source = old_sources.get(&canon);
                let Ok(meta) = fs::metadata(file_path) else {
                    continue;
                };
                if !meta.is_file() || meta.len() > 2 * 1024 * 1024 {
                    continue;
                }
                let Ok(content) = fs::read_to_string(file_path) else {
                    continue;
                };

                if checked_rels.is_empty() {
                    primary_ws_root = ws_root.clone();
                }

                if let Some((repo, hunks)) = pre_externals.get(&canon) {
                    let warns = detect_post_edit_overwrites(repo, rel_path, &content, hunks);
                    overwrite_warnings.extend(warns);
                }

                if let Some(repo) = repo_opt {
                    let (_, _, edits) = history
                        .entry(ws_root)
                        .or_insert_with(|| (load_or_update_cochange(repo), repo, Vec::new()));
                    edits.push(rel_path.as_str());
                }

                let ws_ctx = ws_contexts.entry(ws_root.as_path()).or_insert_with(|| {
                    let rules = load_effective_rules(cm_home, Some(ws_root));
                    let (shared_contracts, manifest_err) =
                        muninn_rules::contract::load_shared_contracts_checked(ws_root);
                    let private_immunity = repo_opt
                        .as_ref()
                        .map(|r| PrivateImmunityStore::load_shared(&r.common_git_dir, &r.git_dir))
                        .unwrap_or_default();
                    let batch_dirty: Vec<String> = active_files
                        .iter()
                        .filter(|(_, root, _, _)| root == ws_root)
                        .map(|(_, _, rel, _)| rel.clone())
                        .collect();
                    let mut all_touched = batch_dirty.clone();
                    if repo_opt.is_some() {
                        if let Some(others) = advice::partners(
                            ws_root,
                            &shared_contracts,
                            &private_immunity,
                            &batch_dirty,
                        ) {
                            all_touched.extend(others);
                        }
                    }
                    let contract_findings = evaluate_edit_contracts(
                        ws_root,
                        &shared_contracts,
                        &private_immunity,
                        &batch_dirty,
                        &all_touched,
                    );
                    WsPostEditCtx {
                        rules,
                        manifest_err,
                        private_immunity,
                        contract_findings,
                    }
                });

                let file_diags = check_file(file_path, rel_path, &content, &ws_ctx.rules);

                let mut file_contract_notes = Vec::new();
                if let Some(merr) = &ws_ctx.manifest_err {
                    let line = format!("  • Contract [ERROR · {}]: {}", merr.id, merr.message);
                    if !contract_notes.contains(&line) {
                        file_contract_notes.push(line);
                    }
                }
                for cf in &ws_ctx.contract_findings {
                    if &cf.file == rel_path {
                        let line = format!(
                            "  • Contract [{} · {}]: {}",
                            cf.severity.to_uppercase(),
                            cf.id,
                            cf.message
                        );
                        if !contract_notes.contains(&line) {
                            file_contract_notes.push(line);
                        }
                    }
                }
                for ab in &ws_ctx.private_immunity.antibodies {
                    if !ab.retired
                        && &ab.anchor_file == rel_path
                        && ab.category != AntibodyCategory::ForgottenTwin
                    {
                        let line =
                            format!("  • Antibody [{}]: {}", ab.category.as_str(), ab.summary);
                        if !contract_notes.contains(&line) {
                            file_contract_notes.push(line);
                        }
                    }
                }

                let file_breaks = if BuiltinLang::from_path(file_path).is_some() {
                    let skip_graph = old_source.is_some_and(|prev| {
                        exports_signatures_unchanged(file_path, prev, &content)
                            && imports_lines_unchanged(prev, &content)
                    });
                    if skip_graph {
                        Vec::new()
                    } else if let Some(cached_breaks) = repo_opt.as_ref().and_then(|repo| {
                        check_callers_using_index(
                            ws_root,
                            &repo.git_dir,
                            rel_path,
                            &content,
                            old_source.map(String::as_str),
                        )
                    }) {
                        cached_breaks
                    } else {
                        let g = graphs.entry(ws_root.clone()).or_insert_with(|| {
                            let edits = active_files
                                .iter()
                                .filter(|(_, root, _, _)| root == ws_root)
                                .map(|(_, _, rel, _)| rel.as_str());
                            EditCallerGraph::new(ws_root, edits)
                        });
                        g.check(ws_root, rel_path, &content, old_source.map(String::as_str))
                    }
                } else {
                    Vec::new()
                };

                if !file_diags.is_empty()
                    || !file_breaks.is_empty()
                    || !file_contract_notes.is_empty()
                {
                    checked_rels.push(rel_path.clone());
                }
                all_diags.extend(file_diags);
                all_breaks.extend(file_breaks);
                contract_notes.extend(file_contract_notes);
            }
            for (cache, repo, paths) in history.into_values() {
                let handled = if !ev.is_interrupt
                    && ev.error.is_none()
                    && ev.tool_response["success"] != false
                    && ev.tool_response["is_error"] != true
                    && discover_git_repo(&cwd).as_ref() == Some(repo)
                {
                    memory::auto::after_edit(repo, cm_home, &paths, None).unwrap_or_else(|_| {
                        cochange_notes
                            .push("Auto test unavailable. Check muninn auto status.".into());
                        Vec::new()
                    })
                } else {
                    Vec::new()
                };
                if cochange_notes.is_empty() && eligibility::local_edit(&payload, &ev) {
                    let turn = codex::full_turn(&payload, ev.harness);
                    let scope = turn.as_deref().unwrap_or(&session_key);
                    if let Some(note) =
                        advice::edit_hint(repo, cm_home, &ev, scope, &paths, Some(&old_sources))
                    {
                        cochange_notes.push(note);
                    }
                }
                for &rel in &paths {
                    if cochange_notes.is_empty() {
                        if let Some(note) =
                            cochange_reminder_from_cache(repo, &session_key, rel, &cache)
                        {
                            if !handled.iter().any(|s| s == rel) {
                                cochange_notes.push(note);
                            }
                        }
                    }
                }
            }

            let mut module_vault_note: Option<String> = None;
            if let Some(root) = vault_root.as_deref() {
                let touched_rels: Vec<String> = active_files
                    .iter()
                    .map(|(_, _, rel, _)| rel.clone())
                    .collect();
                module_vault_note = muninn_vault::hooks::match_module_card_hint(
                    root,
                    &cwd,
                    &session_key,
                    &touched_rels,
                );
            }

            if all_diags.is_empty()
                && all_breaks.is_empty()
                && contract_notes.is_empty()
                && overwrite_warnings.is_empty()
                && cochange_notes.is_empty()
                && module_vault_note.is_none()
            {
                return HookResponse::ok(format_post_tool_context(ev.harness, None));
            }

            let mut lines = Vec::new();
            if let Some(mod_note) = module_vault_note {
                lines.push(mod_note);
            }
            if !all_diags.is_empty() || !all_breaks.is_empty() || !contract_notes.is_empty() {
                let header_target = if checked_rels.len() == 1 {
                    checked_rels[0].clone()
                } else {
                    checked_rels.join(", ")
                };
                let multi_file = checked_rels.len() > 1;
                lines.push(format!("[muninn Instant Check · {header_target}]"));
                for cn in contract_notes.iter().take(4) {
                    lines.push(cn.clone());
                }
                for d in all_diags.iter().take(4) {
                    let fix = d
                        .suggest_fix
                        .as_deref()
                        .map(|f| format!(" (Fix: {f})"))
                        .unwrap_or_default();
                    if multi_file {
                        lines.push(format!(
                            "  • {}:L{} [{}]: {}{}",
                            d.file, d.line, d.code, d.message, fix
                        ));
                    } else {
                        lines.push(format!(
                            "  • L{} [{}]: {}{}",
                            d.line, d.code, d.message, fix
                        ));
                    }
                }
                for b in all_breaks.iter().take(4) {
                    lines.push(format!(
                        "  • Caller break `{}:{}` — {}",
                        b.caller_file, b.caller_line, b.reason
                    ));
                }
                if all_breaks.len() > 4 {
                    lines.push(format!(
                        "  • ... and {} more caller break(s)",
                        all_breaks.len() - 4
                    ));
                }
            }
            for w in overwrite_warnings.iter().take(2) {
                lines.push(w.clone());
            }
            for c in cochange_notes.iter().take(1) {
                lines.push(c.clone());
            }
            let summary = lines.join("\n");

            if !caps.can_inject_after_edit {
                if caps.can_inject_session {
                    let fb_path = agy_feedback_path(&primary_ws_root, cm_home);
                    let _ = atomic_write(&fb_path, summary.as_bytes());
                }
                return HookResponse::ok(json!({}));
            }
            HookResponse::ok(format_post_tool_context(ev.harness, Some(&summary)))
        }

        HookLifecycle::PostToolUseFailure => {
            if !caps.can_capture_shell_failure || ev.is_interrupt || !is_shell_tool(&ev.tool_name) {
                return HookResponse::ok(format_post_tool_failure_context(ev.harness, None));
            }
            let (Some(repo), Some(cmd)) = (
                discover_git_repo(&cwd),
                extract_shell_command(&ev.tool_args),
            ) else {
                return HookResponse::ok(format_post_tool_failure_context(ev.harness, None));
            };

            let session_key = resolve_session_key(&ev);
            let err_text = ev.error.as_deref().unwrap_or("");
            let exit_code = parse_claude_exit_code(err_text).unwrap_or(1);
            let at_worktree_root = shell_command_in_worktree_root(&ev, &cwd, &repo);
            let command = if at_worktree_root { &cmd } else { "" };
            if is_duplicate_shell_failure(&repo, &ev, &session_key, command, exit_code) {
                return HookResponse::ok(format_post_tool_failure_context(ev.harness, None));
            }
            if at_worktree_root {
                crate::shell_hook::record_pending_failure(&repo, &cmd, err_text);
            }
            let remembered = at_worktree_root
                .then(|| {
                    crate::shell_hook::recall_cortex_hint(&repo.repo_top, cm_home, &cmd, err_text)
                })
                .flatten();
            let warning =
                shell_failure_warning(&repo, &ev, &session_key, command, exit_code, err_text);
            HookResponse::ok(format_post_tool_failure_context(
                ev.harness,
                warning.as_deref().or_else(|| {
                    remembered
                        .as_deref()
                        .filter(|hint| fresh_hint(&repo, &session_key, hint))
                }),
            ))
        }

        HookLifecycle::PreInvocation | HookLifecycle::SessionStart => {
            let mut blocks = Vec::new();
            let session_key = resolve_session_key(&ev);

            if ev.event == HookLifecycle::SessionStart && caps.can_inject_session {
                if let Some(root) = vault_root.as_deref() {
                    if let Some(capsule) =
                        muninn_vault::hooks::build_session_start_capsule(root, &cwd, ev.harness)
                    {
                        blocks.push(capsule);
                    }
                }
            }

            let mut vault_topic_matched = false;
            if ev.event == HookLifecycle::PreInvocation && caps.can_inject_session {
                if let Some(root) = vault_root.as_deref() {
                    if let Some(topic_hint) = muninn_vault::hooks::match_pre_invocation_topic(
                        root,
                        &cwd,
                        ev.harness,
                        &session_key,
                        &payload,
                    ) {
                        blocks.push(topic_hint);
                        vault_topic_matched = true;
                    }
                }
            }

            let cli_vault_root = memory::resolve_cli_vault_root(cm_home);
            let has_cli_vault_memory = ev.event == HookLifecycle::PreInvocation
                && !vault_topic_matched
                && cli_vault_root.join("projects").is_dir();
            let has_local_state = may_have_git_muninn_state(&cwd)
                || cm_home.join("auto").is_dir()
                || has_cli_vault_memory;
            let repo_opt = if has_local_state {
                discover_git_repo(&cwd)
            } else {
                None
            };
            let repo_has_muninn_dir = repo_opt
                .as_ref()
                .is_some_and(|r| r.git_dir.join("muninn").is_dir());

            if !caps.can_inject_after_edit
                && caps.can_inject_session
                && has_local_state
                && (repo_opt.is_none() || repo_has_muninn_dir)
            {
                let fb_file = agy_feedback_path_with_repo(&cwd, repo_opt.as_ref(), cm_home);
                if let Ok(fb) = fs::read_to_string(&fb_file) {
                    let t = fb.trim();
                    if !t.is_empty() {
                        blocks.push(t.to_string());
                    }
                    let _ = fs::remove_file(&fb_file);
                }
            }

            if let Some(repo) = repo_opt.as_ref() {
                if repo_has_muninn_dir {
                    let active_pin = read_active_pin_note(&cwd);
                    let pin_hash = active_pin
                        .as_deref()
                        .map(|p| blake3::hash(p.as_bytes()).to_hex().to_string());

                    let mut pin_included_in_blackbox = false;
                    if let Some(bb) =
                        build_session_blackbox(repo, &session_key, Utc::now().timestamp())
                    {
                        pin_included_in_blackbox = active_pin.is_some();
                        blocks.push(bb);
                    }

                    if let (Some(note), Some(hash)) = (active_pin.as_deref(), pin_hash.as_deref()) {
                        let path = repo.git_dir.join("muninn/pin_delivered.json");
                        let should_send = should_deliver(&path, &session_key, hash);
                        if should_send && !pin_included_in_blackbox {
                            blocks.push(format!("[Muninn Workspace State]\n- Pin: {note}"));
                        }
                    }
                }

                if caps.can_inject_session && (repo_has_muninn_dir || cm_home.join("auto").is_dir())
                {
                    if let Some(hint) = memory::auto::warning(repo, cm_home) {
                        let used: usize = blocks.iter().map(|b| b.chars().count() + 2).sum();
                        if used + hint.chars().count() <= BLACKBOX_MAX_CHARS
                            && fresh_hint(repo, &session_key, &hint)
                        {
                            blocks.push(hint);
                        }
                    }
                }
                if caps.can_inject_session && has_cli_vault_memory {
                    let hint = payload
                        .get("prompt")
                        .or_else(|| payload.get("lastUserInput"))
                        .and_then(Value::as_str)
                        .filter(|p| !p.trim().is_empty())
                        .and_then(|p| Memory::new(Some(repo), cm_home).prompt_hint(p));
                    if let Some(hint) = hint {
                        let used: usize = blocks.iter().map(|b| b.chars().count() + 2).sum();
                        if used + hint.chars().count() <= BLACKBOX_MAX_CHARS
                            && fresh_hint(repo, &session_key, &hint)
                        {
                            blocks.push(hint);
                        }
                    }
                }
            }

            let joined = if blocks.is_empty() {
                None
            } else {
                Some(blocks.join("\n\n"))
            };

            if !caps.can_inject_session {
                return HookResponse::ok(json!({}));
            }

            HookResponse::ok(format_pre_invocation_context(
                ev.harness,
                ev.event,
                joined.as_deref(),
            ))
        }

        HookLifecycle::Stop => {
            if let Some(root) = vault_root.as_deref() {
                let session_key = resolve_session_key(&ev);
                if let Some(vault_block) = muninn_vault::hooks::evaluate_stop_gate(
                    root,
                    &cwd,
                    ev.harness,
                    &session_key,
                    &payload,
                ) {
                    return HookResponse::ok(vault_block);
                }
            }
            let force_autopilot = std::env::var("MUNINN_AUTOPILOT")
                .ok()
                .is_some_and(|v| v.eq_ignore_ascii_case("force"));
            if force_autopilot || may_have_git_muninn_state(&cwd) {
                if let Some(block_json) = crate::autopilot::evaluate_silent_stop_gate(
                    &cwd,
                    cm_home,
                    crate::autopilot::AutopilotStorage::RepoGitDir,
                    ev.harness,
                    &payload,
                ) {
                    return HookResponse::ok(block_json);
                }
            }
            HookResponse::ok(format_stop_allow(ev.harness))
        }

        _ => HookResponse::ok(json!({})),
    }
}

#[cfg(test)]
pub fn handle_hook_command(
    harness_str: &str,
    explicit_event: &str,
    raw_stdin: &[u8],
    fallback_cwd: &Path,
    cm_home: &Path,
) -> Value {
    handle_hook_command_full(
        harness_str,
        explicit_event,
        raw_stdin,
        fallback_cwd,
        cm_home,
    )
    .stdout_json
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::process::Command;

    use serde_json::json;
    use tempfile::TempDir;

    use super::{discover_git_repo, handle_hook_command, parse_hook_stdin_bytes, Utc};

    fn init_git_repo(dir: &Path) {
        let run = |args: &[&str]| {
            let st = Command::new("git")
                .args(args)
                .current_dir(dir)
                .status()
                .expect("git command should run");
            assert!(st.success(), "git {:?} failed", args);
        };
        run(&["init", "-q"]);
        run(&["config", "core.autocrlf", "false"]);
        run(&["config", "user.email", "test@example.com"]);
        run(&["config", "user.name", "Test User"]);
        fs::write(dir.join("README.md"), "# test\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "init"]);
    }

    #[test]
    fn utf16_hook_input_uses_the_bom_and_only_complete_code_units() {
        let payload = r#"{"text":"双鸦 🐦"}"#;
        for little in [true, false] {
            let mut bytes = if little {
                vec![0xff, 0xfe]
            } else {
                vec![0xfe, 0xff]
            };
            for unit in payload.encode_utf16() {
                bytes.extend(if little {
                    unit.to_le_bytes()
                } else {
                    unit.to_be_bytes()
                });
            }
            assert_eq!(parse_hook_stdin_bytes(&bytes), json!({"text":"双鸦 🐦"}));
            bytes.push(0);
            assert_eq!(parse_hook_stdin_bytes(&bytes), json!({"text":"双鸦 🐦"}));
        }
    }

    #[test]
    fn parses_utf8_bom_and_utf16le_powershell_pipes_and_never_blocks_git_push() {
        let json_str =
            r#"{"tool_name":"run_command","tool_input":{"CommandLine":"git push origin main"}}"#;

        // 1. UTF-8 BOM
        let mut bom_bytes = vec![0xEF, 0xBB, 0xBF];
        bom_bytes.extend_from_slice(json_str.as_bytes());
        let parsed = parse_hook_stdin_bytes(&bom_bytes);
        assert_eq!(parsed["tool_name"], "run_command");

        // 2. UTF-16LE BOM
        let mut u16_bytes = vec![0xFF, 0xFE];
        for code in json_str.encode_utf16() {
            u16_bytes.extend_from_slice(&code.to_le_bytes());
        }
        let cm_home = TempDir::new().unwrap();
        let ws = TempDir::new().unwrap();
        let resp = handle_hook_command(
            "antigravity",
            "PreToolUse",
            &u16_bytes,
            ws.path(),
            cm_home.path(),
        );
        assert_eq!(resp, json!({ "decision": "allow" }));
    }

    #[test]
    fn agy_real_capture_and_doc_sample_create_checkpoint_record_ledger_and_run_checks() {
        let cm_home = TempDir::new().unwrap();
        let ws = TempDir::new().unwrap();
        let fallback = TempDir::new().unwrap();
        init_git_repo(ws.path());

        let db_path = ws.path().join("db.py");
        fs::write(&db_path, "import os\nx = 1\n").unwrap();

        // 1. AGY official doc shape: omits `cwd`, uses `workspacePaths[0]` and `toolCall.{id,name,args}`
        let doc_pre = json!({
            "conversationId": "ec33ebf9-0cba-4100-8142-c61503f6c587",
            "workspacePaths": [ws.path().to_string_lossy()],
            "hookEventName": "PreToolUse",
            "stepIdx": 19,
            "toolCall": {
                "id": "toolu_01",
                "name": "edit_file",
                "args": {
                    "TargetFile": db_path.to_string_lossy(),
                    "Replacement": "import os\nx = 2\n"
                }
            }
        });
        let resp_doc_pre = handle_hook_command(
            "antigravity",
            "PreToolUse",
            doc_pre.to_string().as_bytes(),
            fallback.path(),
            cm_home.path(),
        );
        assert_eq!(resp_doc_pre, json!({ "decision": "allow" }));
        assert!(
            ws.path().join(".git/muninn/undo.json").is_file(),
            "AGY PreToolUse(edit_file) must record per-file undo snapshot in `.git/muninn/undo.json`"
        );

        // 2. Desensitized real capture from local `agy` CLI (2026-12-11)
        let bad_py = "import os\nos.replace('a.tmp', 'index.sqlite')\n";
        let real_pre = json!({
            "artifactDirectoryPath": "/tmp/agy/brain/conv-001",
            "conversationId": "conv-001",
            "rootConversationId": "conv-001",
            "cwd": ws.path().to_string_lossy(),
            "hookEventName": "PreToolUse",
            "lastUserInput": "Edit db.py",
            "modelName": "gemini-4-neon-medium",
            "stepIdx": 4,
            "toolCall": {
                "args": {
                    "Path": db_path.to_string_lossy(),
                    "Replacement": bad_py,
                    "Target": "import os\nx = 1\n"
                },
                "id": "call_5499704324208856926",
                "name": "edit_file"
            },
            "transcriptPath": "/tmp/agy/brain/conv-001/transcript.jsonl",
            "workspacePaths": [ws.path().to_string_lossy()]
        });
        let _ = handle_hook_command(
            "antigravity",
            "PreToolUse",
            real_pre.to_string().as_bytes(),
            fallback.path(),
            cm_home.path(),
        );

        fs::write(&db_path, bad_py).unwrap();

        let real_post = json!({
            "artifactDirectoryPath": "/tmp/agy/brain/conv-001",
            "conversationId": "conv-001",
            "rootConversationId": "conv-001",
            "cwd": ws.path().to_string_lossy(),
            "error": "",
            "hookEventName": "PostToolUse",
            "lastUserInput": "Edit db.py",
            "modelName": "gemini-4-neon-medium",
            "result": "Made 1 replacement in db.py starting at line 1 (+1/-1 lines).",
            "stepIdx": 4,
            "toolCall": {
                "args": {
                    "Path": db_path.to_string_lossy(),
                    "Replacement": bad_py,
                    "Target": "import os\nx = 1\n"
                },
                "id": "call_5499704324208856926",
                "name": "edit_file"
            },
            "transcriptPath": "/tmp/agy/brain/conv-001/transcript.jsonl",
            "workspacePaths": [ws.path().to_string_lossy()]
        });
        let resp_post = handle_hook_command(
            "antigravity",
            "PostToolUse",
            real_post.to_string().as_bytes(),
            fallback.path(),
            cm_home.path(),
        );
        assert_eq!(resp_post, json!({}));

        // Ledger recorded in worktree-scoped `.git/muninn/writes.json` (deprecated global file not created)
        let ledger = ws.path().join(".git/muninn/writes.json");
        assert!(
            ledger.is_file(),
            "AGY PostToolUse must record AI write entry in `.git/muninn/writes.json`"
        );
        let ledger_text = fs::read_to_string(&ledger).unwrap();
        assert!(
            ledger_text.contains("db.py"),
            "writes.json should contain db.py: {ledger_text}"
        );
        assert!(
            !cm_home.path().join("state/recent_ai_edits.json").exists(),
            "deprecated global recent_ai_edits.json must no longer be written"
        );

        // Instant rule check ran and queued feedback for next PreInvocation
        let pre_inv = json!({
            "conversationId": "conv-001",
            "cwd": ws.path().to_string_lossy(),
            "hookEventName": "PreInvocation",
            "invocationNum": 1,
            "workspacePaths": [ws.path().to_string_lossy()]
        });
        let inv_resp = handle_hook_command(
            "antigravity",
            "PreInvocation",
            pre_inv.to_string().as_bytes(),
            fallback.path(),
            cm_home.path(),
        );
        let msg = inv_resp["injectSteps"][0]["systemMessage"]["systemMessage"]
            .as_str()
            .unwrap_or("");
        assert!(
            msg.contains("win-sqlite-no-os-replace"),
            "AGY PreInvocation must surface rule check from PostToolUse, got: {inv_resp}"
        );
    }

    #[test]
    fn claude_and_codex_hook_behavior_snapshot_locked() {
        let cm_home = TempDir::new().unwrap();
        let ws = TempDir::new().unwrap();
        init_git_repo(ws.path());

        let db_path = ws.path().join("db.py");
        let bad_py = "import os\nos.replace('a.tmp', 'index.sqlite')\n";
        fs::write(&db_path, bad_py).unwrap();

        // Claude PreToolUse (Bash git push -> allow {})
        let claude_push = json!({
            "session_id": "sess-claude-1",
            "cwd": ws.path().to_string_lossy(),
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "tool_use_id": "toolu_push",
            "tool_input": { "command": "git push origin main" }
        });
        let r_push = handle_hook_command(
            "claude",
            "PreToolUse",
            claude_push.to_string().as_bytes(),
            ws.path(),
            cm_home.path(),
        );
        assert_eq!(r_push, json!({}));

        // Claude PostToolUse (Edit db.py -> additionalContext with rule violation)
        let claude_post = json!({
            "session_id": "sess-claude-1",
            "cwd": ws.path().to_string_lossy(),
            "hook_event_name": "PostToolUse",
            "tool_name": "Edit",
            "tool_use_id": "toolu_edit",
            "tool_input": { "file_path": db_path.to_string_lossy() }
        });
        let r_post = handle_hook_command(
            "claude",
            "PostToolUse",
            claude_post.to_string().as_bytes(),
            ws.path(),
            cm_home.path(),
        );
        assert_eq!(r_post["hookSpecificOutput"]["hookEventName"], "PostToolUse");
        assert!(
            r_post["hookSpecificOutput"]["additionalContext"]
                .as_str()
                .unwrap_or("")
                .contains("win-sqlite-no-os-replace"),
            "got: {r_post}"
        );

        // Codex rejects duplicate top-level permission fields.
        let codex_wipe = json!({
            "session_id": "thr-codex-1",
            "cwd": ws.path().to_string_lossy(),
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "tool_use_id": "call_wipe",
            "tool_input": { "command": "rm -rf /" }
        });
        let r_codex = handle_hook_command(
            "codex",
            "PreToolUse",
            codex_wipe.to_string().as_bytes(),
            ws.path(),
            cm_home.path(),
        );
        assert_eq!(r_codex.as_object().unwrap().len(), 1);
        assert_eq!(r_codex["hookSpecificOutput"]["hookEventName"], "PreToolUse");
        assert_eq!(r_codex["hookSpecificOutput"]["permissionDecision"], "deny");
    }

    #[test]
    fn pin_delivery_is_isolated_per_session_and_per_repo_and_capped_at_120_chars() {
        use crate::handoff::write_pin_note;

        let cm_home = TempDir::new().unwrap();
        let repo_x = TempDir::new().unwrap();
        let repo_y = TempDir::new().unwrap();
        init_git_repo(repo_x.path());
        init_git_repo(repo_y.path());

        let long_text = "x".repeat(200);
        let (_, capped) = write_pin_note(repo_x.path(), &long_text).unwrap();
        assert!(
            capped.chars().count() <= 120,
            "pin must be capped at <= 120 chars"
        );

        write_pin_note(repo_x.path(), "Pin v1: finish auth refactor").unwrap();
        write_pin_note(repo_y.path(), "Pin v1: finish auth refactor").unwrap();

        let claude_a_start = json!({
            "session_id": "session-A",
            "cwd": repo_x.path().to_string_lossy(),
            "hook_event_name": "SessionStart",
            "source": "startup"
        });
        let r1 = handle_hook_command(
            "claude",
            "SessionStart",
            claude_a_start.to_string().as_bytes(),
            repo_x.path(),
            cm_home.path(),
        );
        assert!(
            r1["hookSpecificOutput"]["additionalContext"]
                .as_str()
                .unwrap_or("")
                .contains("- Pin: Pin v1: finish auth refactor"),
            "Claude session A first SessionStart must receive pin, got: {r1}"
        );

        // Codex session B in the SAME repo MUST also receive the pin!
        let codex_b_start = json!({
            "session_id": "session-B",
            "cwd": repo_x.path().to_string_lossy(),
            "hook_event_name": "SessionStart",
            "source": "startup"
        });
        let r2 = handle_hook_command(
            "codex",
            "SessionStart",
            codex_b_start.to_string().as_bytes(),
            repo_x.path(),
            cm_home.path(),
        );
        assert!(
            r2["hookSpecificOutput"]["additionalContext"]
                .as_str()
                .unwrap_or("")
                .contains("- Pin: Pin v1: finish auth refactor"),
            "Codex session B must also receive pin (session-isolated), got: {r2}"
        );

        // Claude session A again on UserPromptSubmit MUST be silent (already delivered)
        let claude_a_prompt = json!({
            "session_id": "session-A",
            "cwd": repo_x.path().to_string_lossy(),
            "hook_event_name": "UserPromptSubmit",
            "prompt": "continue"
        });
        let r3 = handle_hook_command(
            "claude",
            "UserPromptSubmit",
            claude_a_prompt.to_string().as_bytes(),
            repo_x.path(),
            cm_home.path(),
        );
        assert_eq!(r3, json!({}), "Same session must not receive duplicate pin");

        // Update pin -> Claude session A receives updated pin
        write_pin_note(repo_x.path(), "Pin v2: wire retry queue").unwrap();
        let r4 = handle_hook_command(
            "claude",
            "UserPromptSubmit",
            claude_a_prompt.to_string().as_bytes(),
            repo_x.path(),
            cm_home.path(),
        );
        assert!(
            r4["hookSpecificOutput"]["additionalContext"]
                .as_str()
                .unwrap_or("")
                .contains("- Pin: Pin v2: wire retry queue"),
            "Updated pin must re-deliver to session A, got: {r4}"
        );

        // Repo Y with identical session_id ("session-A") MUST NOT be affected by repo X
        let claude_a_repo_y = json!({
            "session_id": "session-A",
            "cwd": repo_y.path().to_string_lossy(),
            "hook_event_name": "SessionStart",
            "source": "startup"
        });
        let r_y = handle_hook_command(
            "claude",
            "SessionStart",
            claude_a_repo_y.to_string().as_bytes(),
            repo_y.path(),
            cm_home.path(),
        );
        assert!(
            r_y["hookSpecificOutput"]["additionalContext"]
                .as_str()
                .unwrap_or("")
                .contains("- Pin: Pin v1: finish auth refactor"),
            "Repo X state must not suppress Repo Y pin, got: {r_y}"
        );

        assert!(repo_x
            .path()
            .join(".git/muninn/pin_delivered.json")
            .is_file());
        assert!(!cm_home.path().join("state/last_handoff_hash.txt").exists());
    }

    #[test]
    fn agy_feedback_is_isolated_per_repository() {
        let cm_home = TempDir::new().unwrap();
        let repo_x = TempDir::new().unwrap();
        let repo_y = TempDir::new().unwrap();
        init_git_repo(repo_x.path());
        init_git_repo(repo_y.path());

        let old_feedback = repo_x.path().join(".git/muninn/agy_feedback.txt");
        fs::create_dir_all(old_feedback.parent().unwrap()).unwrap();
        let old_reminder = b"OLD_FEEDBACK_SENTINEL";
        fs::write(&old_feedback, old_reminder).unwrap();

        let db_x = repo_x.path().join("db.py");
        let bad_py = "import os\nos.replace('a.tmp', 'index.sqlite')\n";
        fs::write(&db_x, bad_py).unwrap();

        // Trigger AGY PostToolUse in repo X
        let post_x = json!({
            "conversationId": "conv-x",
            "cwd": repo_x.path().to_string_lossy(),
            "hookEventName": "PostToolUse",
            "error": "",
            "toolCall": {
                "id": "call_1",
                "name": "edit_file",
                "args": { "Path": db_x.to_string_lossy(), "Replacement": bad_py }
            }
        });
        let _ = handle_hook_command(
            "antigravity",
            "PostToolUse",
            post_x.to_string().as_bytes(),
            repo_x.path(),
            cm_home.path(),
        );

        assert_eq!(fs::read(&old_feedback).unwrap(), old_reminder);

        // PreInvocation in repo Y MUST NOT receive repo X's feedback!
        let pre_inv_y = json!({
            "conversationId": "conv-y",
            "cwd": repo_y.path().to_string_lossy(),
            "hookEventName": "PreInvocation",
            "invocationNum": 0
        });
        let resp_y = handle_hook_command(
            "antigravity",
            "PreInvocation",
            pre_inv_y.to_string().as_bytes(),
            repo_y.path(),
            cm_home.path(),
        );
        assert_eq!(
            resp_y,
            json!({ "terminationBehavior": "" }),
            "Repo Y must not receive repo X's AGY feedback, got: {resp_y}"
        );

        // PreInvocation in repo X MUST still receive its own feedback
        let pre_inv_x = json!({
            "conversationId": "conv-x",
            "cwd": repo_x.path().to_string_lossy(),
            "hookEventName": "PreInvocation",
            "invocationNum": 1
        });
        let resp_x = handle_hook_command(
            "antigravity",
            "PreInvocation",
            pre_inv_x.to_string().as_bytes(),
            repo_x.path(),
            cm_home.path(),
        );
        assert!(
            resp_x["injectSteps"][0]["systemMessage"]["systemMessage"]
                .as_str()
                .unwrap_or("")
                .contains("win-sqlite-no-os-replace"),
            "Repo X must receive its own AGY feedback, got: {resp_x}"
        );
        assert!(!resp_x.to_string().contains("OLD_FEEDBACK_SENTINEL"));
        assert_eq!(fs::read(&old_feedback).unwrap(), old_reminder);
    }

    #[test]
    fn post_tool_use_detects_removed_or_renamed_exports_across_ts_py_go_rust() {
        let cm_home = TempDir::new().unwrap();
        let ws = TempDir::new().unwrap();
        init_git_repo(ws.path());

        // --- 1. TypeScript ---
        let ts_a = ws.path().join("a.ts");
        let ts_b = ws.path().join("b.ts");
        fs::write(&ts_a, "export function foo(x: number) { return x + 1; }\n").unwrap();
        fs::write(
            &ts_b,
            "import { foo } from './a';\nexport const v = foo(1);\n",
        )
        .unwrap();

        let mut call_seq = 0u32;
        let mut run_edit = |file: &Path, new_src: &str| {
            call_seq += 1;
            let tid = format!("toolu_rename_{call_seq}");
            let pre = json!({
                "session_id": "sess-rename",
                "cwd": ws.path().to_string_lossy(),
                "hook_event_name": "PreToolUse",
                "tool_name": "Edit",
                "tool_use_id": tid,
                "tool_input": { "file_path": file.to_string_lossy() }
            });
            let _ = handle_hook_command(
                "claude",
                "PreToolUse",
                pre.to_string().as_bytes(),
                ws.path(),
                cm_home.path(),
            );
            fs::write(file, new_src).unwrap();
            let post = json!({
                "session_id": "sess-rename",
                "cwd": ws.path().to_string_lossy(),
                "hook_event_name": "PostToolUse",
                "tool_name": "Edit",
                "tool_use_id": tid,
                "tool_input": { "file_path": file.to_string_lossy() }
            });
            handle_hook_command(
                "claude",
                "PostToolUse",
                post.to_string().as_bytes(),
                ws.path(),
                cm_home.path(),
            )
        };

        let ts_resp = run_edit(&ts_a, "export function bar(x: number) { return x + 1; }\n");
        let ts_ctx = ts_resp["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap_or("");
        assert!(
            ts_ctx.contains("imported export `foo` was removed/renamed"),
            "TS PostToolUse must detect renamed export `foo`, got: {ts_resp}"
        );

        // --- 2. Python ---
        fs::create_dir_all(ws.path().join("pypkg")).unwrap();
        let py_a = ws.path().join("pypkg/a.py");
        let py_b = ws.path().join("pypkg/b.py");
        fs::write(&py_a, "def foo(x):\n    return x + 1\n").unwrap();
        fs::write(&py_b, "from .a import foo\nres = foo(1)\n").unwrap();

        let py_resp = run_edit(&py_a, "def bar(x):\n    return x + 1\n");
        let py_ctx = py_resp["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap_or("");
        assert!(
            py_ctx.contains("imported export `foo` was removed/renamed"),
            "Python PostToolUse must detect renamed export `foo`, got: {py_resp}"
        );

        // --- 3. Go ---
        fs::create_dir_all(ws.path().join("goapp/pkg")).unwrap();
        fs::write(
            ws.path().join("goapp/go.mod"),
            "module example.com/demo\n\ngo 1.22\n",
        )
        .unwrap();
        let go_a = ws.path().join("goapp/pkg/a.go");
        let go_b = ws.path().join("goapp/main.go");
        fs::write(
            &go_a,
            "package pkg\n\nfunc Foo(x int) int { return x + 1 }\n",
        )
        .unwrap();
        fs::write(
            &go_b,
            "package main\n\nimport \"example.com/demo/pkg\"\n\nfunc main() { _ = pkg.Foo(1) }\n",
        )
        .unwrap();

        let go_resp = run_edit(
            &go_a,
            "package pkg\n\nfunc Bar(x int) int { return x + 1 }\n",
        );
        let go_ctx = go_resp["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap_or("");
        assert!(
            go_ctx.contains("imported export `Foo` was removed/renamed"),
            "Go PostToolUse must detect renamed export `Foo`, got: {go_resp}"
        );

        // --- 4. Rust ---
        fs::create_dir_all(ws.path().join("rsapp/src")).unwrap();
        fs::write(
            ws.path().join("rsapp/Cargo.toml"),
            "[package]\nname = \"rsapp\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        let rs_a = ws.path().join("rsapp/src/a.rs");
        let rs_b = ws.path().join("rsapp/src/b.rs");
        fs::write(&rs_a, "pub fn foo(x: i32) -> i32 { x + 1 }\n").unwrap();
        fs::write(
            &rs_b,
            "use crate::a::foo;\npub fn run() -> i32 { foo(1) }\n",
        )
        .unwrap();

        let rs_resp = run_edit(&rs_a, "pub fn bar(x: i32) -> i32 { x + 1 }\n");
        let rs_ctx = rs_resp["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap_or("");
        assert!(
            rs_ctx.contains("imported export `foo` was removed/renamed"),
            "Rust PostToolUse must detect renamed export `foo`, got: {rs_resp}"
        );

        // --- 5. Brand-new file (no pre-edit snapshot) skips removal check cleanly ---
        let new_file = ws.path().join("brand_new.ts");
        let new_resp = run_edit(&new_file, "export function fresh() { return 42; }\n");
        assert_eq!(new_resp, json!({}));

        // Verify all consumed pre-edit snapshots were cleaned up
        let pre_dir = ws.path().join(".git/cm/pre");
        if pre_dir.is_dir() {
            assert_eq!(
                fs::read_dir(&pre_dir).unwrap().count(),
                0,
                "PostToolUse must delete consumed pre-edit snapshots"
            );
        }
    }

    #[test]
    fn session_start_returns_exact_event_name_and_agy_omits_termination_behavior() {
        use std::collections::BTreeSet;

        use crate::handoff::write_pin_note;

        let cm_home = TempDir::new().unwrap();
        let ws = TempDir::new().unwrap();
        init_git_repo(ws.path());

        // 1. AGY SessionStart with NO content -> exact `{}` (no `terminationBehavior`)
        let agy_empty = json!({
            "conversationId": "agy-empty-1",
            "cwd": ws.path().to_string_lossy(),
            "hookEventName": "SessionStart",
            "workspacePaths": [ws.path().to_string_lossy()]
        });
        let r_agy_empty = handle_hook_command(
            "antigravity",
            "SessionStart",
            agy_empty.to_string().as_bytes(),
            ws.path(),
            cm_home.path(),
        );
        assert_eq!(
            r_agy_empty,
            json!({}),
            "AGY SessionStart with no content must be exact `{{}}`, got: {r_agy_empty}"
        );

        // 2. Write branch pin so all SessionStart calls return context
        write_pin_note(ws.path(), "SessionStart context note").unwrap();

        // Claude SessionStart -> hookEventName == "SessionStart"
        let claude_start = json!({
            "session_id": "claude-ss-1",
            "cwd": ws.path().to_string_lossy(),
            "hook_event_name": "SessionStart",
            "source": "startup"
        });
        let r_claude = handle_hook_command(
            "claude",
            "SessionStart",
            claude_start.to_string().as_bytes(),
            ws.path(),
            cm_home.path(),
        );
        assert_eq!(
            r_claude["hookSpecificOutput"]["hookEventName"], "SessionStart",
            "Claude SessionStart must set hookEventName == SessionStart, got: {r_claude}"
        );
        assert!(r_claude["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap_or("")
            .contains("SessionStart context note"));

        // Codex SessionStart -> hookEventName == "SessionStart"
        let codex_start = json!({
            "session_id": "codex-ss-1",
            "cwd": ws.path().to_string_lossy(),
            "hook_event_name": "SessionStart",
            "source": "startup"
        });
        let r_codex = handle_hook_command(
            "codex",
            "SessionStart",
            codex_start.to_string().as_bytes(),
            ws.path(),
            cm_home.path(),
        );
        assert_eq!(
            r_codex["hookSpecificOutput"]["hookEventName"], "SessionStart",
            "Codex SessionStart must set hookEventName == SessionStart, got: {r_codex}"
        );

        // AGY SessionStart with content -> key set MUST be exactly {"injectSteps"}
        let agy_start = json!({
            "conversationId": "agy-ss-1",
            "cwd": ws.path().to_string_lossy(),
            "hookEventName": "SessionStart",
            "workspacePaths": [ws.path().to_string_lossy()]
        });
        let r_agy_start = handle_hook_command(
            "antigravity",
            "SessionStart",
            agy_start.to_string().as_bytes(),
            ws.path(),
            cm_home.path(),
        );
        let agy_keys: BTreeSet<&str> = r_agy_start
            .as_object()
            .expect("AGY SessionStart must return JSON object")
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            agy_keys,
            BTreeSet::from(["injectSteps"]),
            "AGY SessionStart output keys must be strictly {{injectSteps}}, got: {r_agy_start}"
        );

        // AGY PreInvocation MUST remain unaffected (still emits `terminationBehavior`)
        let agy_pre_inv = json!({
            "conversationId": "agy-preinv-1",
            "cwd": ws.path().to_string_lossy(),
            "hookEventName": "PreInvocation",
            "invocationNum": 0,
            "workspacePaths": [ws.path().to_string_lossy()]
        });
        let r_agy_pre_inv = handle_hook_command(
            "antigravity",
            "PreInvocation",
            agy_pre_inv.to_string().as_bytes(),
            ws.path(),
            cm_home.path(),
        );
        assert_eq!(r_agy_pre_inv["terminationBehavior"], "");
        assert!(
            r_agy_pre_inv["injectSteps"][0]["systemMessage"]["systemMessage"]
                .as_str()
                .unwrap_or("")
                .contains("SessionStart context note")
        );

        // AGY PreInvocation with no new content -> {"terminationBehavior": ""}
        let r_agy_pre_inv_empty = handle_hook_command(
            "antigravity",
            "PreInvocation",
            agy_pre_inv.to_string().as_bytes(),
            ws.path(),
            cm_home.path(),
        );
        assert_eq!(r_agy_pre_inv_empty, json!({ "terminationBehavior": "" }));
    }

    #[test]
    fn post_only_batch_checks_both_targets_and_picks_up_new_callers() {
        let home = TempDir::new().unwrap();
        let ws = TempDir::new().unwrap();
        let root = ws.path();
        init_git_repo(root);
        fs::write(root.join("a.ts"), "export function first(x: number) {}").unwrap();
        fs::write(root.join("b.ts"), "export function second(y: number) {}").unwrap();
        fs::write(
            root.join("client.ts"),
            "import { first } from './a';\nfirst();",
        )
        .unwrap();
        let post = |id: &str| {
            let payload = json!({
                "session_id": "batch",
                "cwd": root,
                "hook_event_name": "PostToolUse",
                "tool_name": "apply_patch",
                "tool_use_id": id,
                "tool_input": {"command": "*** Begin Patch\n*** Update File: a.ts\n*** Update File: b.ts\n*** End Patch"}
            });
            let resp = handle_hook_command(
                "codex",
                "PostToolUse",
                payload.to_string().as_bytes(),
                root,
                home.path(),
            );
            resp["hookSpecificOutput"]["additionalContext"]
                .as_str()
                .unwrap_or_default()
                .to_owned()
        };
        let initial = post("one");
        assert!(initial.contains("client.ts"), "{initial}");
        fs::write(
            root.join("new.ts"),
            "import * as api from './b';\napi.second();",
        )
        .unwrap();
        let next = post("two");
        assert!(
            next.contains("client.ts") && next.contains("new.ts"),
            "{next}"
        );
        assert!(!root.join(".git/muninn/index.bin").exists());
    }

    #[test]
    fn codex_apply_patch_parses_multi_file_paths_and_reports_caller_break() {
        let cm_home = TempDir::new().unwrap();
        let ws = TempDir::new().unwrap();
        init_git_repo(ws.path());

        fs::create_dir_all(ws.path().join("src")).unwrap();
        let a_ts = ws.path().join("src/a.ts");
        let b_ts = ws.path().join("src/b.ts");
        let dead_ts = ws.path().join("src/dead.ts");
        let old_ts = ws.path().join("src/old.ts");
        fs::write(&a_ts, "export function foo(x: number) { return x + 1; }\n").unwrap();
        fs::write(
            &b_ts,
            "import { foo } from './a';\nexport const out = foo(1);\n",
        )
        .unwrap();
        fs::write(&dead_ts, "export const obsolete = true;\n").unwrap();
        fs::write(&old_ts, "export const moved = 1;\n").unwrap();

        // Desensitized real Codex `apply_patch` payload shape per HOOK_FACTS.md F3
        // (`openai/codex` `codex-rs/core/src/tools/handlers/apply_patch.rs`)
        let patch_text = concat!(
            "*** Begin Patch\n",
            "*** Update File: src/a.ts\n",
            "@@\n",
            "-export function foo(x: number) { return x + 1; }\n",
            "+export function bar(x: number) { return x + 1; }\n",
            "*** Add File: src/new_db.py\n",
            "+import os\n",
            "+os.replace('a.tmp', 'index.sqlite')\n",
            "*** Update File: src/old.ts\n",
            "*** Move to: src/moved.ts\n",
            "@@\n",
            "-export const moved = 1;\n",
            "+export const moved = 2;\n",
            "*** Delete File: src/dead.ts\n",
            "*** End Patch"
        );

        let pre_payload = json!({
            "session_id": "thr_codex_patch_01",
            "turn_id": "turn_01",
            "transcript_path": "/tmp/codex/rollout.jsonl",
            "cwd": ws.path().to_string_lossy(),
            "hook_event_name": "PreToolUse",
            "model": "gpt-5.4",
            "permission_mode": "default",
            "tool_name": "apply_patch",
            "tool_use_id": "call_patch_01",
            "tool_input": { "command": patch_text }
        });

        let r_pre = handle_hook_command(
            "codex",
            "PreToolUse",
            pre_payload.to_string().as_bytes(),
            ws.path(),
            cm_home.path(),
        );
        assert_eq!(r_pre, json!({}));

        // Simulate Codex applying the multi-file patch to disk
        fs::write(&a_ts, "export function bar(x: number) { return x + 1; }\n").unwrap();
        fs::write(
            ws.path().join("src/new_db.py"),
            "import os\nos.replace('a.tmp', 'index.sqlite')\n",
        )
        .unwrap();
        fs::remove_file(&old_ts).unwrap();
        fs::write(ws.path().join("src/moved.ts"), "export const moved = 2;\n").unwrap();
        fs::remove_file(&dead_ts).unwrap();

        let post_payload = json!({
            "session_id": "thr_codex_patch_01",
            "turn_id": "turn_01",
            "transcript_path": "/tmp/codex/rollout.jsonl",
            "cwd": ws.path().to_string_lossy(),
            "hook_event_name": "PostToolUse",
            "model": "gpt-5.4",
            "permission_mode": "default",
            "tool_name": "apply_patch",
            "tool_use_id": "call_patch_01",
            "tool_input": { "command": patch_text },
            "tool_response": "Exit code: 0\nWall time: 0.01 seconds\nOutput:\nSuccess. Updated the following files:\nM src/a.ts\nA src/new_db.py\nM src/moved.ts\nD src/dead.ts\n"
        });

        let r_post = handle_hook_command(
            "codex",
            "PostToolUse",
            post_payload.to_string().as_bytes(),
            ws.path(),
            cm_home.path(),
        );
        let ctx = r_post["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap_or("");
        assert!(
            ctx.contains("imported export `foo` was removed/renamed"),
            "Codex apply_patch PostToolUse must detect caller break in src/b.ts, got: {r_post}"
        );
        assert!(
            ctx.contains("win-sqlite-no-os-replace"),
            "Codex apply_patch PostToolUse must also check added file src/new_db.py, got: {r_post}"
        );

        // Verify all existing modified/added/moved files were recorded into worktree ledger
        let ledger = fs::read_to_string(ws.path().join(".git/muninn/writes.json")).unwrap();
        assert!(ledger.contains("src/a.ts"), "writes.json missing src/a.ts");
        assert!(
            ledger.contains("src/new_db.py"),
            "writes.json missing src/new_db.py"
        );
        assert!(
            ledger.contains("src/moved.ts"),
            "writes.json missing src/moved.ts"
        );
    }

    #[test]
    fn pre_tool_use_only_stores_target_file_blob_and_ignores_large_untracked_files() {
        let cm_home = TempDir::new().unwrap();
        let ws = TempDir::new().unwrap();
        init_git_repo(ws.path());

        let app_path = ws.path().join("app.ts");
        fs::write(&app_path, "export const x = 1;\n").unwrap();
        Command::new("git")
            .args(["add", "app.ts"])
            .current_dir(ws.path())
            .output()
            .unwrap();
        Command::new("git")
            .args(["commit", "-m", "add app"])
            .current_dir(ws.path())
            .output()
            .unwrap();

        // Write >1 MB untracked dump + 10 KB untracked note
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut big = Vec::with_capacity(1_500_000);
        for _ in 0..1_500_000 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            big.push((seed & 0xff) as u8);
        }
        fs::write(ws.path().join("untracked_dump.bin"), &big).unwrap();
        fs::write(ws.path().join("small.txt"), "a".repeat(10 * 1024)).unwrap();

        let obj_bytes = |dir: &Path| -> u64 {
            fn walk(p: &Path) -> u64 {
                let mut sum = 0u64;
                if let Ok(rd) = fs::read_dir(p) {
                    for e in rd.flatten() {
                        let ep = e.path();
                        if ep.is_dir() {
                            sum += walk(&ep);
                        } else if let Ok(m) = e.metadata() {
                            sum += m.len();
                        }
                    }
                }
                sum
            }
            walk(dir)
        };
        let before_objs = obj_bytes(&ws.path().join(".git/objects"));

        let pre = json!({
            "conversationId": "conv-large-skip",
            "workspacePaths": [ws.path().to_string_lossy()],
            "hookEventName": "PreToolUse",
            "toolCall": {
                "id": "tc-1",
                "name": "edit_file",
                "args": { "Path": app_path.to_string_lossy() }
            }
        });
        let resp = handle_hook_command(
            "antigravity",
            "PreToolUse",
            pre.to_string().as_bytes(),
            ws.path(),
            cm_home.path(),
        );
        assert_eq!(resp, json!({ "decision": "allow" }));

        let after_objs = obj_bytes(&ws.path().join(".git/objects"));
        assert!(
            after_objs.saturating_sub(before_objs) < 10 * 1024,
            "per-file PreToolUse must store only target file blob, not 1.5MB untracked file"
        );
        let undo_raw = fs::read_to_string(ws.path().join(".git/muninn/undo.json")).unwrap();
        assert!(undo_raw.contains("app.ts"));
        assert!(!undo_raw.contains("untracked_dump.bin"));
    }

    #[test]
    fn duplicate_hook_payloads_are_idempotent_across_writes_and_undo() {
        let cm_home = TempDir::new().unwrap();
        let ws = TempDir::new().unwrap();
        init_git_repo(ws.path());

        let file_p = ws.path().join("mod.ts");
        fs::write(&file_p, "export const a = 1;\n").unwrap();

        let pre = json!({
            "session_id": "sess-dedupe",
            "cwd": ws.path().to_string_lossy(),
            "hook_event_name": "PreToolUse",
            "tool_name": "Edit",
            "tool_use_id": "toolu_dup_01",
            "tool_input": { "file_path": file_p.to_string_lossy() }
        });
        // Feed identical PreToolUse twice (e.g. duplicate hook firing on same tool call)
        let _ = handle_hook_command(
            "claude",
            "PreToolUse",
            pre.to_string().as_bytes(),
            ws.path(),
            cm_home.path(),
        );
        let _ = handle_hook_command(
            "claude",
            "PreToolUse",
            pre.to_string().as_bytes(),
            ws.path(),
            cm_home.path(),
        );

        fs::write(&file_p, "export const a = 2;\n").unwrap();
        let post = json!({
            "session_id": "sess-dedupe",
            "cwd": ws.path().to_string_lossy(),
            "hook_event_name": "PostToolUse",
            "tool_name": "Edit",
            "tool_use_id": "toolu_dup_01",
            "tool_input": { "file_path": file_p.to_string_lossy() }
        });
        let _ = handle_hook_command(
            "claude",
            "PostToolUse",
            post.to_string().as_bytes(),
            ws.path(),
            cm_home.path(),
        );
        let _ = handle_hook_command(
            "claude",
            "PostToolUse",
            post.to_string().as_bytes(),
            ws.path(),
            cm_home.path(),
        );

        let repo = muninn_recorder::git_store::discover_git_repo(ws.path()).unwrap();
        let undo_ledger = muninn_recorder::ledger::UndoLedger::load(&repo);
        let writes_ledger = muninn_recorder::ledger::WritesLedger::load(&repo);
        assert_eq!(
            undo_ledger.undo_stack.len(),
            1,
            "duplicate PreToolUse payload must push only 1 undo batch"
        );
        assert_eq!(
            writes_ledger.write_count, 1,
            "duplicate PostToolUse payload must increment write_count only once"
        );
    }

    #[test]
    fn phase3_e2e_claude_write_human_edit_codex_blackbox_deny_once_and_overwrite_check() {
        let cm_home = TempDir::new().unwrap();
        let ws = TempDir::new().unwrap();
        init_git_repo(ws.path());

        let svc = ws.path().join("src/service.ts");
        fs::create_dir_all(svc.parent().unwrap()).unwrap();
        fs::write(&svc, "export function bill(n: number) {\n  return n;\n}\n").unwrap();
        Command::new("git")
            .args(["add", "-A"])
            .current_dir(ws.path())
            .output()
            .unwrap();
        Command::new("git")
            .args(["commit", "-m", "add service"])
            .current_dir(ws.path())
            .output()
            .unwrap();

        // 1. Claude writes `src/service.ts`
        let claude_pre = json!({
            "session_id": "claude-s1",
            "cwd": ws.path().to_string_lossy(),
            "hook_event_name": "PreToolUse",
            "tool_name": "Edit",
            "tool_use_id": "c_edit_1",
            "tool_input": { "file_path": svc.to_string_lossy() }
        });
        assert_eq!(
            handle_hook_command(
                "claude",
                "PreToolUse",
                claude_pre.to_string().as_bytes(),
                ws.path(),
                cm_home.path()
            ),
            json!({})
        );
        fs::write(
            &svc,
            "export function bill(n: number) {\n  return n * 100;\n}\n",
        )
        .unwrap();
        let claude_post = json!({
            "session_id": "claude-s1",
            "cwd": ws.path().to_string_lossy(),
            "hook_event_name": "PostToolUse",
            "tool_name": "Edit",
            "tool_use_id": "c_edit_1",
            "tool_input": { "file_path": svc.to_string_lossy() }
        });
        assert_eq!(
            handle_hook_command(
                "claude",
                "PostToolUse",
                claude_post.to_string().as_bytes(),
                ws.path(),
                cm_home.path()
            ),
            json!({})
        );

        // 2. External user modifies 3 lines in `src/service.ts`
        let with_human = "export function bill(n: number) {\n  if (!Number.isFinite(n)) throw new Error('nan');\n  if (n < 0) throw new Error('neg');\n  const cents = Math.round(n * 100);\n  return cents;\n}\n";
        fs::write(&svc, with_human).unwrap();

        // 3. Switch to Codex new session -> receives blackbox mentioning external change
        let codex_start = json!({
            "session_id": "codex-s2",
            "cwd": ws.path().to_string_lossy(),
            "hook_event_name": "SessionStart"
        });
        let bb_resp = handle_hook_command(
            "codex",
            "SessionStart",
            codex_start.to_string().as_bytes(),
            ws.path(),
            cm_home.path(),
        );
        let bb_ctx = bb_resp["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap_or("");
        assert_eq!(
            bb_resp["hookSpecificOutput"]["hookEventName"],
            "SessionStart"
        );
        assert!(
            bb_ctx.contains("[Muninn Workspace State]") && bb_ctx.contains("src/service.ts"),
            "Codex SessionStart must receive blackbox, got: {bb_resp}"
        );

        // 4. Codex tries to edit `src/service.ts` -> DENIED once!
        let codex_pre_1 = json!({
            "session_id": "codex-s2",
            "cwd": ws.path().to_string_lossy(),
            "hook_event_name": "PreToolUse",
            "tool_name": "apply_patch",
            "tool_use_id": "x_edit_1",
            "tool_input": { "command": "*** Begin Patch\n*** Update File: src/service.ts\n*** End Patch\n" }
        });
        let deny_resp = handle_hook_command(
            "codex",
            "PreToolUse",
            codex_pre_1.to_string().as_bytes(),
            ws.path(),
            cm_home.path(),
        );
        let verdict = &deny_resp["hookSpecificOutput"];
        assert_eq!(verdict["permissionDecision"], "deny");
        let deny_reason = verdict["permissionDecisionReason"].as_str().unwrap_or("");
        assert!(deny_reason.contains("File changed outside any agent since the last AI write:"));
        assert!(deny_reason.contains("Retry the edit to proceed."));

        // 5. Codex retries with new tool_use_id -> ALLOWED!
        let codex_pre_2 = json!({
            "session_id": "codex-s2",
            "cwd": ws.path().to_string_lossy(),
            "hook_event_name": "PreToolUse",
            "tool_name": "apply_patch",
            "tool_use_id": "x_edit_2",
            "tool_input": { "command": "*** Begin Patch\n*** Update File: src/service.ts\n*** End Patch\n" }
        });
        assert_eq!(
            handle_hook_command(
                "codex",
                "PreToolUse",
                codex_pre_2.to_string().as_bytes(),
                ws.path(),
                cm_home.path()
            ),
            json!({})
        );

        // 6. Codex clobbers the human lines -> PostToolUse warns!
        fs::write(
            &svc,
            "export function bill(n: number) {\n  return n * 100 + 5;\n}\n",
        )
        .unwrap();
        let codex_post = json!({
            "session_id": "codex-s2",
            "cwd": ws.path().to_string_lossy(),
            "hook_event_name": "PostToolUse",
            "tool_name": "apply_patch",
            "tool_use_id": "x_edit_2",
            "tool_input": { "command": "*** Begin Patch\n*** Update File: src/service.ts\n*** End Patch\n" }
        });
        let warn_resp = handle_hook_command(
            "codex",
            "PostToolUse",
            codex_post.to_string().as_bytes(),
            ws.path(),
            cm_home.path(),
        );
        let warn_ctx = warn_resp["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap_or("");
        assert!(
            warn_ctx.contains("You just removed externally-written lines"),
            "PostToolUse must warn when external lines were clobbered, got: {warn_resp}"
        );
    }

    #[test]
    fn idless_repeated_delivery_does_not_trigger_a_retry_warning() {
        let home = TempDir::new().unwrap();
        let ws = TempDir::new().unwrap();
        init_git_repo(ws.path());
        let msg = json!({"session_id":"idless", "cwd":ws.path(),
            "hook_event_name":"PostToolUseFailure","tool_name":"Bash",
            "tool_input":{"command":"cargo test"}, "error":"Exit code 101\nnot logged"})
        .to_string();
        for _ in 0..3 {
            assert_eq!(
                handle_hook_command(
                    "claude",
                    "PostToolUseFailure",
                    msg.as_bytes(),
                    ws.path(),
                    home.path()
                ),
                json!({})
            );
        }
        let repo = muninn_recorder::git_store::discover_git_repo(ws.path()).unwrap();
        let ledger = muninn_recorder::ledger::FailuresLedger::load(&repo);
        assert_eq!(ledger.entries.values().next().unwrap().occurrences, 1);
    }

    #[test]
    fn phase3_e2e_shell_failures_respect_harness_scope_and_interrupt_filter() {
        let cm_home = TempDir::new().unwrap();
        let ws = TempDir::new().unwrap();
        init_git_repo(ws.path());

        // 1. Claude PostToolUseFailure(PowerShell) with is_interrupt=true -> ignored
        let intr = json!({
            "session_id": "c-shell",
            "cwd": ws.path().to_string_lossy(),
            "hook_event_name": "PostToolUseFailure",
            "tool_name": "PowerShell",
            "tool_use_id": "ps_0",
            "tool_input": { "command": "cargo test" },
            "error": "Exit code 130\nInterrupted",
            "is_interrupt": true
        });
        let _ = handle_hook_command(
            "claude",
            "PostToolUseFailure",
            intr.to_string().as_bytes(),
            ws.path(),
            cm_home.path(),
        );
        let repo = muninn_recorder::git_store::discover_git_repo(ws.path()).unwrap();
        assert!(muninn_recorder::ledger::FailuresLedger::load(&repo)
            .entries
            .is_empty());

        // 2. Claude PostToolUseFailure(PowerShell) 3x -> wall-hit warning with exact hookEventName
        let mut last = json!({});
        for i in 1..=3 {
            let fail = json!({
                "session_id": "c-shell",
                "cwd": ws.path().to_string_lossy(),
                "hook_event_name": "PostToolUseFailure",
                "tool_name": "PowerShell",
                "tool_use_id": format!("ps_{i}"),
                "tool_input": { "command": "cargo test" },
                "error": "Exit code 101\nerror[E0425]: cannot find value `x`",
                "is_interrupt": false
            });
            last = handle_hook_command(
                "claude",
                "PostToolUseFailure",
                fail.to_string().as_bytes(),
                ws.path(),
                cm_home.path(),
            );
        }
        assert_eq!(
            last["hookSpecificOutput"]["hookEventName"],
            "PostToolUseFailure"
        );
        assert!(last["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap_or("")
            .contains("Same failure 3x in 20 min:"));

        // 3. Codex PostToolUse(Bash) MUST NOT clear Claude's recorded failure (per S1 decision)
        let codex_bash = json!({
            "session_id": "x-shell",
            "cwd": ws.path().to_string_lossy(),
            "hook_event_name": "PostToolUse",
            "tool_name": "Bash",
            "tool_use_id": "xb_1",
            "tool_input": { "command": "cargo test" },
            "tool_response": "ok"
        });
        let _ = handle_hook_command(
            "codex",
            "PostToolUse",
            codex_bash.to_string().as_bytes(),
            ws.path(),
            cm_home.path(),
        );
        assert_eq!(
            muninn_recorder::ledger::FailuresLedger::load(&repo)
                .entries
                .len(),
            1,
            "Codex must neither capture nor clear shell failures"
        );
        assert_eq!(
            muninn_recorder::ledger::FailuresLedger::load(&repo)
                .entries
                .values()
                .next()
                .unwrap()
                .diagnostic_code
                .as_deref(),
            Some("E0425")
        );

        // 4. Claude PostToolUse(PowerShell) success DOES clear the failure
        let claude_ok = json!({
            "session_id": "c-shell",
            "cwd": ws.path().to_string_lossy(),
            "hook_event_name": "PostToolUse",
            "tool_name": "PowerShell",
            "tool_use_id": "ps_ok",
            "tool_input": { "command": "cargo test" }
        });
        let _ = handle_hook_command(
            "claude",
            "PostToolUse",
            claude_ok.to_string().as_bytes(),
            ws.path(),
            cm_home.path(),
        );
        assert!(muninn_recorder::ledger::FailuresLedger::load(&repo)
            .entries
            .is_empty());
    }

    #[test]
    fn shell_failures_isolate_legacy_and_keep_only_structured_evidence_across_sessions() {
        use muninn_recorder::ledger::FailuresLedger;
        use muninn_recorder::signals::collect_worktree_status;

        let cm_home = TempDir::new().unwrap();
        let ws = TempDir::new().unwrap();
        init_git_repo(ws.path());
        let repo = discover_git_repo(ws.path()).unwrap();
        let dir = repo.git_dir.join("muninn");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            ws.path().join("test.rs"),
            "fn fixture() {}
",
        )
        .unwrap();
        assert!(Command::new("git")
            .args(["add", "--", "test.rs"])
            .current_dir(ws.path())
            .status()
            .unwrap()
            .success());
        assert!(Command::new("git")
            .args(["commit", "-qm", "track test source"])
            .current_dir(ws.path())
            .status()
            .unwrap()
            .success());
        let old_path = dir.join("failures.json");
        let old = json!({"entries": {
            "LEGACY_SENTINEL": {
                "command": "LEGACY_SENTINEL",
                "exit_code": 101,
                "signature_hash": "legacy",
                "stderr_tail": ["LEGACY_SENTINEL"],
                "occurrences": 9,
                "session_id": "old-session",
                "first_at": Utc::now().timestamp(),
                "at": Utc::now().timestamp()
            }
        }})
        .to_string();
        fs::write(&old_path, &old).unwrap();

        let failure = json!({
            "session_id": "first-session-marker",
            "cwd": ws.path(),
            "hook_event_name": "PostToolUseFailure",
            "tool_name": "Bash",
            "tool_use_id": "tool-id-fixture",
            "tool_input": {"command": "cargo test -- COMMAND_SENTINEL"},
            "error": "Exit code 101
error[E0308]: OUTPUT_SENTINEL
 --> test.rs:1:4
 left: ASSERTION_SENTINEL
 right: BUSINESS_SENTINEL"
        });
        let raw = failure.to_string();
        for _ in 0..2 {
            let response = handle_hook_command(
                "claude",
                "PostToolUseFailure",
                raw.as_bytes(),
                ws.path(),
                cm_home.path(),
            );
            assert_eq!(response, json!({}));
        }
        let ledger = FailuresLedger::load(&repo);
        let [rec] = ledger.entries.values().collect::<Vec<_>>()[..] else {
            panic!("expected one new failure");
        };
        assert_eq!(rec.occurrences, 1);
        assert_eq!(rec.diagnostic_code.as_deref(), Some("E0308"));
        assert_eq!(rec.location.as_ref().unwrap().path, "test.rs");

        let next = json!({
            "session_id": "second-session",
            "cwd": ws.path(),
            "hook_event_name": "SessionStart"
        });
        let handoff = handle_hook_command(
            "claude",
            "SessionStart",
            next.to_string().as_bytes(),
            ws.path(),
            cm_home.path(),
        )
        .to_string();
        assert!(handoff.contains("Fail(1x) Shell failure (exit 101) E0308 test.rs:1:4"));
        let status = collect_worktree_status(&repo, "test", Utc::now().timestamp());
        assert_eq!(status.open_failures.len(), 1);
        let persisted = fs::read_to_string(FailuresLedger::path(&repo)).unwrap();
        let status = serde_json::to_string(&status).unwrap();
        for text in [&persisted, &handoff, &status] {
            for marker in [
                "LEGACY_SENTINEL",
                "COMMAND_SENTINEL",
                "OUTPUT_SENTINEL",
                "ASSERTION_SENTINEL",
                "BUSINESS_SENTINEL",
                "first-session-marker",
            ] {
                assert!(!text.contains(marker), "{marker} leaked");
            }
        }
        assert_eq!(fs::read_to_string(&old_path).unwrap(), old);
    }

    #[test]
    fn phase3_6_index_cache_reports_first_4_and_more_count_in_post_tool_use() {
        let ws = TempDir::new().unwrap();
        init_git_repo(ws.path());
        let cm_home = TempDir::new().unwrap();
        fs::create_dir_all(ws.path().join("src")).unwrap();
        let target = ws.path().join("src/f1.ts");
        fs::write(&target, "export function greet(a: string) { return a; }\n").unwrap();
        for i in 0..10 {
            fs::write(
                ws.path().join(format!("src/c{i:02}.ts")),
                "import { greet } from './f1';\nexport const x = greet('hi');\n",
            )
            .unwrap();
        }
        let repo = muninn_recorder::git_store::discover_git_repo(ws.path()).unwrap();
        muninn_polyglot::index_cache::build_or_refresh_full_index(ws.path(), &repo.git_dir)
            .unwrap();

        let pre = json!({
            "session_id": "s-idx",
            "cwd": ws.path().to_string_lossy(),
            "hook_event_name": "PreToolUse",
            "tool_name": "Edit",
            "tool_use_id": "tu-pre-1",
            "tool_input": { "file_path": target.to_string_lossy() }
        });
        let _ = handle_hook_command(
            "claude",
            "PreToolUse",
            pre.to_string().as_bytes(),
            ws.path(),
            cm_home.path(),
        );

        fs::write(
            &target,
            "export function greet(a: string, b: number) { return a + b; }\n",
        )
        .unwrap();
        let post = json!({
            "session_id": "s-idx",
            "cwd": ws.path().to_string_lossy(),
            "hook_event_name": "PostToolUse",
            "tool_name": "Edit",
            "tool_use_id": "tu-post-1",
            "tool_input": { "file_path": target.to_string_lossy() }
        });
        let resp = handle_hook_command(
            "claude",
            "PostToolUse",
            post.to_string().as_bytes(),
            ws.path(),
            cm_home.path(),
        );
        let ctx = resp["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap_or("");
        assert!(
            ctx.contains("Caller break"),
            "expected caller break in: {ctx}"
        );
        assert!(
            ctx.contains("and 6 more caller break(s)"),
            "expected 'and 6 more caller break(s)' for 10 total callers, got: {ctx}"
        );
    }

    #[test]
    fn phase4_1_agy_real_capture_fixtures_and_run_command_result_exit_code() {
        let ws = TempDir::new().unwrap();
        init_git_repo(ws.path());
        let cm_home = TempDir::new().unwrap();
        fs::create_dir_all(ws.path().join("src")).unwrap();
        let hello = ws.path().join("src/hello.ts");
        fs::write(
            &hello,
            "export function greet(name: string): string {\n  return `hello ${name}`;\n}\n",
        )
        .unwrap();

        let ws_str = ws.path().to_string_lossy().replace('\\', "/");
        let load_fixture = |raw: &str| raw.replace("/workspace/demo-repo", &ws_str);

        // Verify real captured SessionStart fixtures for AGY, Claude, Codex
        let agy_ss = load_fixture(include_str!("../tests/fixtures/agy/session_start.json"));
        let r_agy_ss = handle_hook_command(
            "antigravity",
            "SessionStart",
            agy_ss.as_bytes(),
            ws.path(),
            cm_home.path(),
        );
        assert_eq!(r_agy_ss, json!({}));

        let claude_ss = load_fixture(include_str!("../tests/fixtures/claude/session_start.json"));
        let claude_ups = load_fixture(include_str!(
            "../tests/fixtures/claude/user_prompt_submit.json"
        ));
        assert_eq!(
            handle_hook_command(
                "claude",
                "SessionStart",
                claude_ss.as_bytes(),
                ws.path(),
                cm_home.path()
            ),
            json!({})
        );
        assert_eq!(
            handle_hook_command(
                "claude",
                "UserPromptSubmit",
                claude_ups.as_bytes(),
                ws.path(),
                cm_home.path()
            ),
            json!({})
        );

        let codex_ss = load_fixture(include_str!("../tests/fixtures/codex/session_start.json"));
        let codex_ups = load_fixture(include_str!(
            "../tests/fixtures/codex/user_prompt_submit.json"
        ));
        assert_eq!(
            handle_hook_command(
                "codex",
                "SessionStart",
                codex_ss.as_bytes(),
                ws.path(),
                cm_home.path()
            ),
            json!({})
        );
        assert_eq!(
            handle_hook_command(
                "codex",
                "UserPromptSubmit",
                codex_ups.as_bytes(),
                ws.path(),
                cm_home.path()
            ),
            json!({})
        );

        // Real AGY PreToolUse + PostToolUse edit fixtures record write in muninn ledger
        let agy_pre = load_fixture(include_str!("../tests/fixtures/agy/pre_tool_use_edit.json"));
        let agy_post = load_fixture(include_str!(
            "../tests/fixtures/agy/post_tool_use_edit.json"
        ));
        let r_pre = handle_hook_command(
            "antigravity",
            "PreToolUse",
            agy_pre.as_bytes(),
            ws.path(),
            cm_home.path(),
        );
        assert_eq!(r_pre, json!({ "decision": "allow" }));
        let _ = handle_hook_command(
            "antigravity",
            "PostToolUse",
            agy_post.as_bytes(),
            ws.path(),
            cm_home.path(),
        );
        let repo = muninn_recorder::git_store::discover_git_repo(ws.path()).unwrap();
        let writes = muninn_recorder::ledger::WritesLedger::load(&repo);
        assert!(
            writes.entries.contains_key("src/hello.ts"),
            "real AGY edit fixture must record src/hello.ts in writes.json"
        );

        // Real AGY PostToolUse(run_command) non-zero exit has `error: ""` and `result: "Command exited with code 1..."`!
        let agy_cmd_fail = load_fixture(include_str!(
            "../tests/fixtures/agy/post_tool_use_run_command_fail.json"
        ));
        let _ = handle_hook_command(
            "antigravity",
            "PostToolUse",
            agy_cmd_fail.as_bytes(),
            ws.path(),
            cm_home.path(),
        );
        let failures = muninn_recorder::ledger::FailuresLedger::load(&repo);
        assert_eq!(
            failures.entries.len(),
            1,
            "AGY PostToolUse(run_command) with empty error and `Command exited with code 1.` in result must record shell failure"
        );
        let rec = failures.entries.values().next().unwrap();
        assert_eq!(rec.exit_code, 1);

        // A generic command has no safe identity for clearing a failure.
        let agy_cmd_ok = agy_cmd_fail
            .replace("Command exited with code 1.", "Command exited with code 0.")
            .replace("call_10569081333276831954", "call_10569081333276831955");
        let _ = handle_hook_command(
            "antigravity",
            "PostToolUse",
            agy_cmd_ok.as_bytes(),
            ws.path(),
            cm_home.path(),
        );
        assert_eq!(
            muninn_recorder::ledger::FailuresLedger::load(&repo)
                .entries
                .len(),
            1,
            "a generic success must not clear unrelated failures"
        );
    }

    #[test]
    fn phase4_2b_pre_tool_use_reminds_without_denying_on_sibling_worktree_edit() {
        let base = TempDir::new().unwrap();
        let wt_main = base.path().join("repo-main");
        let wt_b = base.path().join("wt-parallel");
        fs::create_dir_all(&wt_main).unwrap();
        init_git_repo(&wt_main);
        fs::create_dir_all(wt_main.join("src")).unwrap();
        fs::write(wt_main.join("src/api.ts"), "export const v = 1;\n").unwrap();
        Command::new("git")
            .args(["add", "."])
            .current_dir(&wt_main)
            .output()
            .unwrap();
        Command::new("git")
            .args(["commit", "-m", "add api"])
            .current_dir(&wt_main)
            .output()
            .unwrap();
        let wt_out = Command::new("git")
            .args([
                "worktree",
                "add",
                "-b",
                "feat/parallel",
                &wt_b.to_string_lossy(),
            ])
            .current_dir(&wt_main)
            .output()
            .unwrap();
        assert!(wt_out.status.success());

        let cm_home = TempDir::new().unwrap();
        let b_api = wt_b.join("src/api.ts");
        let b_pre = json!({
            "session_id": "s-b",
            "cwd": wt_b.to_string_lossy(),
            "hook_event_name": "PreToolUse",
            "tool_name": "Edit",
            "tool_use_id": "tu-b-pre",
            "tool_input": { "file_path": b_api.to_string_lossy() }
        });
        let _ = handle_hook_command(
            "claude",
            "PreToolUse",
            b_pre.to_string().as_bytes(),
            &wt_b,
            cm_home.path(),
        );
        fs::write(&b_api, "export const v = 99;\n").unwrap();
        let b_post = json!({
            "session_id": "s-b",
            "cwd": wt_b.to_string_lossy(),
            "hook_event_name": "PostToolUse",
            "tool_name": "Edit",
            "tool_use_id": "tu-b-post",
            "tool_input": { "file_path": b_api.to_string_lossy() }
        });
        let _ = handle_hook_command(
            "claude",
            "PostToolUse",
            b_post.to_string().as_bytes(),
            &wt_b,
            cm_home.path(),
        );

        // Agent in `wt_main` attempts to edit `src/api.ts` -> ALLOWED with sibling merge-conflict reminder!
        let m_api = wt_main.join("src/api.ts");
        let m_pre = json!({
            "session_id": "s-main",
            "cwd": wt_main.to_string_lossy(),
            "hook_event_name": "PreToolUse",
            "tool_name": "Edit",
            "tool_use_id": "tu-m-pre-1",
            "tool_input": { "file_path": m_api.to_string_lossy() }
        });
        let resp = handle_hook_command(
            "claude",
            "PreToolUse",
            m_pre.to_string().as_bytes(),
            &wt_main,
            cm_home.path(),
        );
        assert_eq!(resp["hookSpecificOutput"]["permissionDecision"], "allow");
        let ctx = resp["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap_or("");
        assert!(
            ctx.contains("Another agent (worktree wt-parallel, branch feat/parallel) has uncommitted edits to this file; expect a merge conflict."),
            "expected sibling worktree reminder in PreToolUse allow context, got: {ctx}"
        );
    }

    #[test]
    fn large_post_tool_use_read_and_edit_payloads_skip_materializing_huge_tool_responses() {
        let cm_home = TempDir::new().unwrap();
        let ws = TempDir::new().unwrap();
        init_git_repo(ws.path());
        fs::write(ws.path().join("note.ts"), "export const x = 1;\n").unwrap();

        let huge_blob = "x".repeat(32_768);
        let read_payload = json!({
            "hook_event_name": "PostToolUse",
            "cwd": ws.path(),
            "session_id": "s-fast",
            "tool_name": "Read",
            "tool_input": { "file_path": "note.ts" },
            "tool_response": { "file": { "content": huge_blob } }
        });
        let read_resp = handle_hook_command(
            "claude",
            "PostToolUse",
            read_payload.to_string().as_bytes(),
            ws.path(),
            cm_home.path(),
        );
        assert_eq!(read_resp, json!({}));

        let edit_payload = json!({
            "hook_event_name": "PostToolUse",
            "cwd": ws.path(),
            "session_id": "s-fast",
            "tool_name": "Edit",
            "tool_input": { "file_path": "note.ts" },
            "tool_response": {
                "success": true,
                "is_error": false,
                "originalFile": "y".repeat(32_768)
            }
        });
        fs::write(ws.path().join("note.ts"), "export const x = 2;\n").unwrap();
        let edit_resp = handle_hook_command(
            "claude",
            "PostToolUse",
            edit_payload.to_string().as_bytes(),
            ws.path(),
            cm_home.path(),
        );
        assert_eq!(edit_resp, json!({}));
    }
}
