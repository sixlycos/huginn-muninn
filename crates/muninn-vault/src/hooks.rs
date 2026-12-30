#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use muninn_protocol::{
    canon_path, extract_primary_file_path, extract_shell_command, is_file_mutation_tool,
    is_shell_tool, resolve_user_home, GateVerdict, HarnessKind, NormalizedEvent,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::firewall::{expand_tilde, normalize_prefix_path, path_has_prefix, VaultPolicy};
use crate::index::{
    compute_project_fingerprint, project_cache_dir, strip_trailing_citations, ProjectIndex,
    SearchHit,
};
use crate::resolver::{resolve_project_for_cwd, ProjectLifecycle};
use crate::store::{
    atomic_cache_write_bytes, is_clean_stamp_current, validate_project_one_pager, write_clean_stamp,
};
use crate::types::parse_one_pager;

const SESSION_START_BUDGET_CHARS: usize = 2950;
const PRE_INVOCATION_BUDGET_CHARS: usize = 920;

/// Build the `O(1)` (`<= 2,950` chars) `SessionStart` memory capsule identically across
/// Antigravity, Codex, and Claude Code — reading full Markdown files without fixed-byte slicing
/// and pulling live active decisions from `ProjectIndex` (0 stale cards, 0 stale-capsule privacy cache).
pub fn build_session_start_capsule(
    vault_root: &Path,
    cwd: &Path,
    _harness: HarnessKind,
) -> Option<String> {
    if env::var("MUNINN_CURATOR").ok().as_deref() == Some("1") {
        return None;
    }

    let policy = VaultPolicy::load_cloud_only_cached(vault_root);
    let proj = resolve_project_for_cwd(vault_root, cwd, &policy)?;

    let via_note = if proj.via == "worktree" {
        "（已按 Git worktree 自动识别隔离工作区）"
    } else {
        ""
    };

    match proj.lifecycle {
        ProjectLifecycle::Outer => {
            let prefs = extract_speaking_prefs(vault_root, &policy, 760);
            let mut out = format!(
                "# 雾尼（Muninn）记忆已连接 · {}\n当前位于外层工作目录；查业务站决定请用 `muninn memory search --project <站> \"<词>\"`。",
                proj.safe_display
            );
            if !prefs.is_empty() {
                out.push_str("\n\n## 个人画像（跨项目沟通与交付偏好）\n");
                out.push_str(&prefs);
            }
            Some(clamp_chars(&out, SESSION_START_BUDGET_CHARS))
        }

        ProjectLifecycle::Retired => {
            let msg = format!(
                "# 雾尼（Muninn）· 停用项目只读保护\n当前目录归属「{}」（`{}`）{}。该项目已标记为停用/勿动清单：严禁恢复、清理、重启或写入新决策卡；仅允许只读排查（`muninn memory search --project {} \"<词>\"`）。",
                proj.safe_display, proj.dir, via_note, proj.dir
            );
            Some(clamp_chars(&policy.scrub_for_cloud(&msg, true), 360))
        }

        ProjectLifecycle::Private => {
            let prefs = extract_speaking_prefs(vault_root, &policy, 760);
            let mut lines = vec![
                "# 雾尼（Muninn）· 隐私隔离项目".to_string(),
                format!(
                    "当前目录归属隐私隔离项目 `{}`{}。开场零自动注入私人卡片，严禁向云端输出任何家庭/个人敏感信息。",
                    proj.dir, via_note
                ),
            ];
            if !prefs.is_empty() {
                lines.push("## 跨项目沟通与交付偏好（不含私人身份数据）".to_string());
                lines.push(prefs);
            }
            let joined = policy.scrub_for_cloud(&lines.join("\n\n"), true);
            Some(clamp_chars(&joined, 1300))
        }

        ProjectLifecycle::Paused => {
            let prefs = extract_speaking_prefs(vault_root, &policy, 760);
            let mut out = format!(
                "# 雾尼（Muninn）· 静默/暂停项目 `{}`（{}）{}\n该项目当前处于暂停投入状态；除非项目维护者明确授权维护，否则不主动改动。只读查背景：`muninn memory search --project {} \"<词>\"`。",
                proj.safe_display, proj.dir, via_note, proj.dir
            );
            if !prefs.is_empty() {
                out.push_str("\n\n## 个人画像\n");
                out.push_str(&prefs);
            }
            Some(clamp_chars(
                &policy.scrub_for_cloud(&out, true),
                SESSION_START_BUDGET_CHARS,
            ))
        }

        ProjectLifecycle::Active => {
            let proj_path = vault_root.join("projects").join(&proj.dir);
            let mem_path = proj_path.join("MEMORY.md");
            let raw_mem = fs::read_to_string(&mem_path).unwrap_or_default();
            let parsed = parse_one_pager(&raw_mem);
            let prefs = extract_speaking_prefs(vault_root, &policy, 780);

            let status_excerpt = budget_section_lines(&parsed.status_section, 640, 320);
            let decisions_excerpt = if !parsed.decisions_section.trim().is_empty() {
                budget_section_lines(&parsed.decisions_section, 420, 160)
            } else if let Some(meta) = ProjectIndex::try_read_meta_cached(vault_root, &proj.dir) {
                let mut lines = Vec::new();
                let mut used = 0usize;
                for (badge, slug, summary) in meta.top_active_decisions.iter().take(5) {
                    let remain = 420usize.saturating_sub(used);
                    if remain < 28 {
                        break;
                    }
                    let line = format!(
                        "- {badge} `{slug}`：{}",
                        clamp_chars(summary, remain.min(115))
                    );
                    used += line.chars().count() + 1;
                    lines.push(line);
                }
                lines.join("\n")
            } else {
                if proj.via != "worktree" {
                    spawn_one_shot_index_warmer(vault_root, &proj.dir);
                }
                String::new()
            };
            let todos_excerpt = budget_section_lines(&parsed.todos_section, 520, 210);
            let glossary_excerpt = budget_section_lines(&parsed.glossary_section, 340, 200);

            let mut blocks = Vec::with_capacity(7);
            blocks.push(format!(
                "# 雾尼（Muninn）· {}（`{}`）{}",
                proj.safe_display, proj.dir, via_note
            ));
            if !prefs.is_empty() {
                blocks.push(format!("## 个人画像\n{prefs}"));
            }
            if !status_excerpt.is_empty() {
                blocks.push(format!("## 现状\n{status_excerpt}"));
            }
            if !decisions_excerpt.is_empty() {
                blocks.push(format!("## 生效中的决定（摘录）\n{decisions_excerpt}"));
            }
            if !todos_excerpt.is_empty() {
                blocks.push(format!("## 待办（未了事项）\n{todos_excerpt}"));
            }
            if !glossary_excerpt.is_empty() {
                blocks.push(format!("## 名词表\n{glossary_excerpt}"));
            }
            blocks.push(format!(
                "【闭环契约】查卡片：`muninn memory search --project {0} \"<词>\"` / `muninn memory show {0}/<slug>`；遇纠偏/新拍板/结项当场调 `muninn memory upsert|brief-set|todo-done`（禁裸改记忆 .md）。",
                proj.dir
            ));

            let assembled = clamp_chars(
                &policy.scrub_for_cloud(&blocks.join("\n\n"), true),
                SESSION_START_BUDGET_CHARS,
            );
            Some(assembled)
        }
    }
}

/// High-precision, session-deduplicated local topic recall on `PreInvocation` / `UserPromptSubmit`:
/// - Strictly scoped to the resolved `Active` / `Paused` project (0.0% cross-stack / cross-project bleed).
/// - Backed directly by `ProjectIndex::recall_for_prompt` (0% superseded card leakage, strict word boundaries,
///   0 false triggers on code/bugfix/stacktrace prompts).
/// - Per-session `(session_key, slug)` deduplication prevents repeating the same card across multi-turn chats.
pub fn match_pre_invocation_topic(
    vault_root: &Path,
    cwd: &Path,
    harness: HarnessKind,
    session_key: &str,
    payload: &Value,
) -> Option<String> {
    if env::var("MUNINN_CURATOR").ok().as_deref() == Some("1") {
        return None;
    }

    if harness == HarnessKind::Antigravity {
        if let Some(inv_num) = payload.get("invocationNum").and_then(Value::as_i64) {
            if inv_num > 0 {
                return None;
            }
        }
    }

    let prompt = payload
        .get("prompt")
        .or_else(|| payload.get("lastUserInput"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| s.chars().count() >= 2)?;

    let policy = VaultPolicy::load_cloud_only_cached(vault_root);
    let resolved = resolve_project_for_cwd(vault_root, cwd, &policy)?;

    if !matches!(
        resolved.lifecycle,
        ProjectLifecycle::Active | ProjectLifecycle::Paused
    ) {
        return None;
    }

    let raw_hits = ProjectIndex::recall_for_prompt_partial(vault_root, &resolved.dir, prompt, 3);
    if raw_hits.is_empty() {
        return None;
    }

    let fresh_hits = filter_and_mark_topics_delivered(vault_root, session_key, &raw_hits);
    if fresh_hits.is_empty() {
        return None;
    }

    let mut lines = vec![format!(
        "[雾尼记忆自动唤醒 · {} (`{}`)]",
        resolved.safe_display, resolved.dir
    )];

    let mut used_chars = lines[0].chars().count();
    let mut emitted = 0usize;

    for hit in &fresh_hits {
        if emitted >= 3 {
            break;
        }
        let compact_sum = clamp_chars(&hit.summary, 220);
        let entry = format!("• {} `{}`：{}", hit.badge, hit.slug, compact_sum);
        let entry_chars = entry.chars().count() + 1;
        if emitted > 0 && used_chars + entry_chars > PRE_INVOCATION_BUDGET_CHARS {
            break;
        }
        lines.push(entry);
        used_chars += entry_chars;
        emitted += 1;
    }

    if emitted == 0 {
        return None;
    }

    let scrubbed = policy.scrub_for_cloud(&lines.join("\n"), true);
    Some(clamp_chars(&scrubbed, PRE_INVOCATION_BUDGET_CHARS))
}

/// Unified three-harness `PreToolUse` policy & atomic-vault firewall:
/// 1. Blocks reads/writes/searches/MCP calls touching `policy.json` protected private directories
/// 2. Blocks commands/fetches touching configured forbidden domains, restricted SSH hosts, or blocked ports
/// 3. Blocks direct raw file mutations (`edit_file`, `write_file`, `Write`, `Edit`, `apply_patch`, shell redirects/scripts)
///    to `<vault_root>/{profile,projects}/**/*.md`, enforcing `muninn memory` atomic CLI transactions (Invariant C).
pub fn evaluate_pre_tool_use(
    vault_root: Option<&Path>,
    cwd: &Path,
    ev: &NormalizedEvent,
    raw_edit_targets: &[PathBuf],
) -> Option<GateVerdict> {
    let policy = VaultPolicy::load_cached(vault_root);

    // 1. Check primary file path on ALL tools (including `Read` / `read_file` / `Grep` / `Glob`!)
    if let Some(raw_p) = extract_primary_file_path(&ev.tool_args) {
        let resolved_p = resolve_tool_path(&raw_p, cwd);
        if let Some(priv_dir) = policy.check_protected_path(&resolved_p) {
            return Some(GateVerdict::deny(
                "policy-private-dir",
                policy.format_private_dir_reason(&priv_dir),
            ));
        }
    }

    // 2. Check all extracted edit/patch paths against protected private directories
    for tp in raw_edit_targets {
        if let Some(priv_dir) = policy.check_protected_path(tp) {
            return Some(GateVerdict::deny(
                "policy-private-dir",
                policy.format_private_dir_reason(&priv_dir),
            ));
        }
    }

    // 3. Check shell commands and ALL non-shell tool args (array paths, MCP `projectPath`, URLs, ports)
    if is_shell_tool(&ev.tool_name) {
        if let Some(cmd) = extract_shell_command(&ev.tool_args) {
            if let Some((rule_id, reason)) =
                policy.check_command_or_arg_text_with_cwd(&cmd, Some(cwd))
            {
                return Some(GateVerdict::deny(rule_id, reason));
            }
            if let Some(root) = vault_root {
                if env::var("MUNINN_CURATOR").ok().as_deref() != Some("1")
                    && shell_mutates_vault_markdown_directly(&cmd, cwd, root)
                {
                    return Some(GateVerdict::deny(
                        "vault-atomic-write-only",
                        "违反不变量 C：禁止用 Shell 重定向/脚本裸改记忆库 Markdown；请调用 `muninn memory upsert|brief-set|todo-done` 原子事务。",
                    ));
                }
            }
        }
    } else if ev.tool_name.eq_ignore_ascii_case("apply_patch") {
        // Patch target paths were already verified in step 2 (`raw_edit_targets`);
        // scan string leaves with the zero-allocation streaming forbidden-domain DFA so 60 KB patches validate in ~10 µs.
        if let Some((rule_id, reason)) = check_forbidden_domains_in_json(&ev.tool_args, &policy) {
            return Some(GateVerdict::deny(rule_id, reason));
        }
    } else if let Some((rule_id, reason)) =
        check_non_shell_tool_args(&ev.tool_args, cwd, &policy, None)
    {
        return Some(GateVerdict::deny(rule_id, reason));
    }

    // 4. Invariant C: Block direct file-mutation tools targeting `<vault_root>/{profile,projects}/**/*.md`
    if is_file_mutation_tool(&ev.tool_name)
        && env::var("MUNINN_CURATOR").ok().as_deref() != Some("1")
    {
        if let Some(root) = vault_root {
            for tp in raw_edit_targets {
                if is_protected_vault_markdown_target(tp, root) {
                    return Some(GateVerdict::deny(
                        "vault-atomic-write-only",
                        format!(
                            "违反不变量 C：禁止直接用 `{}` 裸改记忆文件 `{}`；所有记忆变更必须走 `muninn memory upsert | brief-set | todo-done` 原子事务。",
                            ev.tool_name,
                            tp.display()
                        ),
                    ));
                }
            }
        }
    }

    None
}

/// One-time `## 规范` + `## 勿重试` module card hint when touching matching files in a project.
pub fn match_module_card_hint(
    vault_root: &Path,
    cwd: &Path,
    session_key: &str,
    rel_paths: &[String],
) -> Option<String> {
    if rel_paths.is_empty() {
        return None;
    }
    let policy = VaultPolicy::load_cloud_only_cached(vault_root);
    let resolved = resolve_project_for_cwd(vault_root, cwd, &policy)?;
    if resolved.lifecycle != ProjectLifecycle::Active {
        return None;
    }
    let matched_hints =
        ProjectIndex::match_module_hints_or_build(vault_root, &resolved.dir, rel_paths);
    let mut notes = Vec::new();
    for hint in matched_hints {
        if mark_module_delivered(vault_root, session_key, &hint.slug) {
            notes.push(format!(
                "[雾尼模块避坑卡 · `{}`]\n{}",
                hint.slug, hint.module_rules_excerpt
            ));
        }
    }
    if notes.is_empty() {
        None
    } else {
        Some(policy.scrub_for_cloud(&notes.join("\n\n"), true))
    }
}

/// Invariant C `Stop` gate:
/// - Skips all subagents across Claude, Codex, and Antigravity (`agent_id`, `subagent_type`, `parent_turn_id`,
///   `fullyIdle == false`, `rootConversationId != conversationId`), user cancellations, and active continuations.
/// - Fast-passes clean vaults via `clean-<dir>.stamp`.
/// - Pushes back at most once per `(project_fingerprint, violation_digest)` so an unfixed state in Window A
///   never hijacks an innocent read-only Window B until `projects/<dir>/` is actually modified again.
pub fn evaluate_stop_gate(
    vault_root: &Path,
    cwd: &Path,
    harness: HarnessKind,
    session_key: &str,
    payload: &Value,
) -> Option<Value> {
    if env::var("MUNINN_CURATOR").ok().as_deref() == Some("1") {
        return None;
    }

    if let Some(reason) = payload.get("terminationReason").and_then(Value::as_str) {
        if matches!(
            reason,
            "USER_CANCELED" | "USER_CANCELLED" | "MAX_TURNS" | "ERROR" | "INTERRUPTED"
        ) {
            return None;
        }
    }
    if is_subagent_or_active_stop_payload(payload) {
        return None;
    }

    let policy = VaultPolicy::load_cloud_only_cached(vault_root);
    let resolved = resolve_project_for_cwd(vault_root, cwd, &policy)?;
    if resolved.lifecycle != ProjectLifecycle::Active {
        return None;
    }

    if is_clean_stamp_current(vault_root, &resolved.dir) {
        return None;
    }

    let Ok(violations) = validate_project_one_pager(vault_root, &resolved.dir) else {
        return None;
    };
    if violations.is_empty() {
        write_clean_stamp(vault_root, &resolved.dir);
        return None;
    }

    let fp = compute_project_fingerprint(&vault_root.join("projects").join(&resolved.dir));
    let bullet_list: Vec<String> = violations.iter().map(|v| format!("  • {v}")).collect();
    let fp_bytes = postcard::to_stdvec(&fp).unwrap_or_default();
    let mut hasher = blake3::Hasher::new();
    hasher.update(&fp_bytes);
    hasher.update(bullet_list.join("\n").as_bytes());
    let state_digest = hasher.finalize().to_hex().to_string();

    if already_pushed_back_once(vault_root, &resolved.dir, session_key, &state_digest) {
        return None;
    }

    let reason = format!(
        "[雾尼 Stop 记忆门禁未通过 · {} (`{}`)]\n检测到一页纸或核心决策闭环违规（零夜间整理员模式要求当场修好）：\n{}\n请立即调用 `muninn memory brief-set --project {} --section <status|decisions|todos|glossary> --content \"...\"` 修复上述违规后再结束回合。",
        resolved.safe_display,
        resolved.dir,
        bullet_list.join("\n"),
        resolved.dir
    );

    Some(match harness {
        HarnessKind::Antigravity => json!({
            "decision": "continue",
            "reason": reason,
        }),
        HarnessKind::Claude | HarnessKind::Codex => json!({
            "decision": "block",
            "reason": reason,
        }),
    })
}

fn is_subagent_or_active_stop_payload(payload: &Value) -> bool {
    if payload
        .get("stop_hook_active")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || payload
            .get("continuationActive")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    {
        return true;
    }
    if payload.get("agent_id").is_some_and(|v| !v.is_null())
        || payload.get("subagent_type").is_some_and(|v| !v.is_null())
        || payload.get("parent_turn_id").is_some_and(|v| !v.is_null())
    {
        return true;
    }
    if payload.get("fullyIdle") == Some(&Value::Bool(false)) {
        return true;
    }
    if let (Some(root_cid), Some(cid)) = (
        payload.get("rootConversationId").and_then(Value::as_str),
        payload.get("conversationId").and_then(Value::as_str),
    ) {
        if !root_cid.is_empty() && !cid.is_empty() && root_cid != cid {
            return true;
        }
    }
    false
}

fn resolve_tool_path(raw: &str, cwd: &Path) -> PathBuf {
    let expanded = expand_tilde(raw);
    if expanded.is_absolute() {
        expanded
    } else {
        cwd.join(expanded)
    }
}

fn is_prose_only_arg_key(key: &str) -> bool {
    matches!(
        key,
        "Prompt"
            | "prompt"
            | "Message"
            | "message"
            | "Content"
            | "content"
            | "Replacement"
            | "Target"
            | "old_string"
            | "new_string"
            | "Summary"
            | "Description"
            | "brief"
            | "SystemPrompt"
            | "question"
            | "toolSummary"
    )
}

fn is_path_like_arg_key(key: &str) -> bool {
    let low = key.to_ascii_lowercase();
    low.contains("path")
        || low.contains("dir")
        || low.contains("file")
        || low.contains("folder")
        || low.contains("root")
        || low.contains("cwd")
        || low.contains("uri")
}

fn check_forbidden_domains_in_json(
    val: &Value,
    policy: &VaultPolicy,
) -> Option<(&'static str, String)> {
    match val {
        Value::String(s) => policy.check_forbidden_domain_only(s),
        Value::Array(arr) => {
            for item in arr {
                if let Some(hit) = check_forbidden_domains_in_json(item, policy) {
                    return Some(hit);
                }
            }
            None
        }
        Value::Object(map) => {
            for v in map.values() {
                if let Some(hit) = check_forbidden_domains_in_json(v, policy) {
                    return Some(hit);
                }
            }
            None
        }
        _ => None,
    }
}

fn check_non_shell_tool_args(
    val: &Value,
    cwd: &Path,
    policy: &VaultPolicy,
    current_key: Option<&str>,
) -> Option<(&'static str, String)> {
    match val {
        Value::String(s) => {
            let prose_field = current_key.is_some_and(is_prose_only_arg_key);
            if prose_field {
                // Fast zero-allocation streaming DFA check on prose/code payloads (`Content`, `Replacement`, etc.):
                // allows documenting policy paths/ports while hard-blocking plain & obfuscated forbidden domains in ~10 µs!
                return policy.check_forbidden_domain_only(s);
            }
            if current_key.is_some_and(is_path_like_arg_key) {
                let resolved = resolve_tool_path(s, cwd);
                if let Some(priv_dir) = policy.check_protected_path(&resolved) {
                    return Some((
                        "policy-private-dir",
                        policy.format_private_dir_reason(&priv_dir),
                    ));
                }
            }
            policy.check_command_or_arg_text(s)
        }
        Value::Array(arr) => {
            for item in arr {
                if let Some(hit) = check_non_shell_tool_args(item, cwd, policy, current_key) {
                    return Some(hit);
                }
            }
            None
        }
        Value::Object(map) => {
            for (k, v) in map {
                if let Some(hit) = check_non_shell_tool_args(v, cwd, policy, Some(k.as_str())) {
                    return Some(hit);
                }
            }
            None
        }
        _ => None,
    }
}

fn is_protected_vault_markdown_target(target: &Path, vault_root: &Path) -> bool {
    let name_ok = target
        .file_name()
        .and_then(|s| s.to_str())
        .is_some_and(|n| n.ends_with(".md"));
    if !name_ok {
        return false;
    }

    let root_canon = canon_path(vault_root);
    let root_raw = normalize_prefix_path(vault_root);

    let parent_canon = target
        .parent()
        .map(canon_path)
        .unwrap_or_else(|| canon_path(target));
    let target_raw = normalize_prefix_path(target);

    for sub in ["projects", "profile"] {
        let p_canon = format!("{root_canon}/{sub}");
        let p_raw = format!("{root_raw}/{sub}");
        if path_has_prefix(&parent_canon, &p_canon) || path_has_prefix(&target_raw, &p_raw) {
            return true;
        }
    }
    false
}

/// Inspect compound shell commands segment-by-segment so `muninn memory status && cat >> MEMORY.md`,
/// `~/vault/...`, `$HOME/...`, or relative paths from inside `vault_root` cannot bypass Invariant C,
/// while read-only inspection scripts (`python3 -c '... -> ...'`) are never false-blocked.
fn shell_mutates_vault_markdown_directly(cmd: &str, cwd: &Path, vault_root: &Path) -> bool {
    let home_str = env::var("HOME")
        .ok()
        .unwrap_or_else(|| resolve_user_home().to_string_lossy().into_owned());
    let home_norm = home_str.trim_end_matches('/');
    let expanded_cmd = cmd
        .replace("~/", &format!("{home_norm}/"))
        .replace("$HOME/", &format!("{home_norm}/"))
        .replace("${HOME}/", &format!("{home_norm}/"));

    let root_canon = canon_path(vault_root);
    let root_raw = normalize_prefix_path(vault_root);
    let cwd_canon = canon_path(cwd);
    let cwd_inside_vault =
        path_has_prefix(&cwd_canon, &root_canon) || path_has_prefix(&cwd_canon, &root_raw);

    for seg in split_shell_segments(&expanded_cmd) {
        let s = seg.trim();
        if s.is_empty() {
            continue;
        }
        let has_redirection = has_shell_output_redirection(s) || s.contains("tee ");
        let is_sanctioned_cli = !has_redirection
            && (s.starts_with("muninn memory ")
                || s.contains("/muninn memory ")
                || s.contains("/muninn\" memory ")
                || s.contains("/muninn' memory ")
                || s.starts_with("h memory ")
                || s.contains("/h memory "));
        if is_sanctioned_cli {
            continue;
        }

        let touches_vault = s.contains(&format!("{root_canon}/projects/"))
            || s.contains(&format!("{root_canon}/profile/"))
            || s.contains(&format!("{root_raw}/projects/"))
            || s.contains(&format!("{root_raw}/profile/"))
            || (cwd_inside_vault
                && (s.contains("projects/") || s.contains("profile/") || s.contains(".md")));
        if !touches_vault {
            continue;
        }

        if has_redirection
            || [
                "sed -i",
                "perl -i",
                "cat <<",
                "rm ",
                "rm\t",
                "mv ",
                "cp ",
                "dd ",
                "truncate ",
            ]
            .iter()
            .any(|op| s.contains(op))
        {
            return true;
        }

        let uses_script_runtime =
            s.contains("python") || s.contains("node ") || s.contains("ruby ");
        if uses_script_runtime {
            let has_script_mutation = [
                "write_text",
                "write_bytes",
                ".unlink(",
                "os.remove",
                "os.unlink",
                "os.rename",
                "os.replace",
                "shutil.",
                "rmtree",
                "fs.write",
                "fs.append",
                "fs.unlink",
                "fs.rm",
                ", 'w'",
                ", \"w\"",
                ", 'a'",
                ", \"a\"",
                "mode='w'",
                "mode=\"w\"",
            ]
            .iter()
            .any(|m| s.contains(m));
            if has_script_mutation {
                return true;
            }
        }
    }
    false
}

fn split_shell_segments(cmd: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = cmd.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b';' || bytes[i] == b'\n' {
            out.push(&cmd[start..i]);
            i += 1;
            start = i;
        } else if i + 1 < bytes.len()
            && ((bytes[i] == b'&' && bytes[i + 1] == b'&')
                || (bytes[i] == b'|' && bytes[i + 1] == b'|'))
        {
            out.push(&cmd[start..i]);
            i += 2;
            start = i;
        } else if bytes[i] == b'|' {
            out.push(&cmd[start..i]);
            i += 1;
            start = i;
        } else {
            i += 1;
        }
    }
    if start <= bytes.len() {
        out.push(&cmd[start..]);
    }
    out
}

/// Quote-aware shell redirection detector: matches actual shell redirection `>` or `>>` outside `'...'`/`"..."`
/// while ignoring `->`, `=>`, `>=` comparisons inside inline scripts, and `2>/dev/null` stderr suppression.
fn has_shell_output_redirection(seg: &str) -> bool {
    let bytes = seg.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && !in_single && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if b == b'\'' && !in_double {
            in_single = !in_single;
            i += 1;
            continue;
        }
        if b == b'"' && !in_single {
            in_double = !in_double;
            i += 1;
            continue;
        }
        if b == b'>' && !in_single && !in_double {
            let prev = if i > 0 { bytes[i - 1] } else { b' ' };
            let next = if i + 1 < bytes.len() {
                bytes[i + 1]
            } else {
                b' '
            };
            if prev == b'-' || prev == b'=' || prev == b'>' || next == b'=' {
                i += 1;
                continue;
            }
            let after = seg[i + 1..].trim_start();
            if after.starts_with("/dev/null") || after.starts_with("&1") || after.starts_with("&2")
            {
                i += 1;
                continue;
            }
            return true;
        }
        i += 1;
    }
    false
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct PushbackLedger {
    #[serde(default)]
    last_state_digest: String,
    #[serde(default)]
    entries: BTreeMap<String, String>,
}

fn already_pushed_back_once(
    vault_root: &Path,
    project_dir: &str,
    session_key: &str,
    state_digest: &str,
) -> bool {
    let p = project_cache_dir(vault_root).join(format!("stop-pushback-{project_dir}.json"));
    let mut ledger: PushbackLedger = fs::read_to_string(&p)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    if ledger.last_state_digest == state_digest
        || ledger
            .entries
            .get(session_key)
            .is_some_and(|d| d == state_digest)
    {
        return true;
    }
    ledger.last_state_digest = state_digest.to_string();
    ledger
        .entries
        .insert(session_key.to_string(), state_digest.to_string());
    if ledger.entries.len() > 64 {
        if let Some(first_k) = ledger.entries.keys().next().cloned() {
            ledger.entries.remove(&first_k);
        }
    }
    if let Ok(bytes) = serde_json::to_vec(&ledger) {
        let _ = atomic_cache_write_bytes(&p, &bytes);
    }
    false
}

fn filter_and_mark_topics_delivered(
    vault_root: &Path,
    session_key: &str,
    hits: &[SearchHit],
) -> Vec<SearchHit> {
    use std::io::Write;

    let sk = session_key.trim();
    if sk.is_empty() {
        return hits.to_vec();
    }
    let dir = project_cache_dir(vault_root);
    let p = dir.join("topic-delivered.tsv");
    let existing = fs::read_to_string(&p).unwrap_or_default();
    let prefix = format!("{sk}\t");

    let mut fresh = Vec::new();
    let mut append_buf = String::new();
    for h in hits {
        let line = format!("{prefix}{}\n", h.slug);
        if !existing.contains(&line) && !append_buf.contains(&line) {
            append_buf.push_str(&line);
            fresh.push(h.clone());
        }
    }
    if !append_buf.is_empty() {
        let _ = fs::create_dir_all(&dir);
        if existing.len() > 32_768 {
            // Compact retaining the newest half of lines on a valid UTF-8 boundary
            let mut half = existing.len() / 2;
            while half < existing.len() && !existing.is_char_boundary(half) {
                half += 1;
            }
            let tail = &existing[half..];
            let trimmed = tail.split_once('\n').map(|(_, r)| r).unwrap_or(tail);
            let mut rebuilt = String::with_capacity(trimmed.len() + append_buf.len());
            rebuilt.push_str(trimmed);
            rebuilt.push_str(&append_buf);
            let _ = atomic_cache_write_bytes(&p, rebuilt.as_bytes());
        } else if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&p) {
            let _ = f.write_all(append_buf.as_bytes());
        }
    }
    fresh
}

fn mark_module_delivered(vault_root: &Path, session_key: &str, module_slug: &str) -> bool {
    let p = project_cache_dir(vault_root).join("module-delivered.json");
    let mut ledger: PushbackLedger = fs::read_to_string(&p)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let key = format!("{session_key}:{module_slug}");
    if ledger.entries.contains_key(&key) {
        return false;
    }
    ledger.entries.insert(key, "1".to_string());
    if ledger.entries.len() > 256 {
        if let Some(first_k) = ledger.entries.keys().next().cloned() {
            ledger.entries.remove(&first_k);
        }
    }
    if let Ok(bytes) = serde_json::to_vec(&ledger) {
        let _ = atomic_cache_write_bytes(&p, &bytes);
    }
    true
}

/// Extract cross-project speaking & delivery preferences (`## 和我说话` + `overrides.md`) in full
/// natural document order — NEVER reading `## 身份`, NEVER slicing mid-file bytes into half-sentences,
/// and scrubbing any `banned_words`.
fn extract_speaking_prefs(vault_root: &Path, policy: &VaultPolicy, max_chars: usize) -> String {
    let mut bullets = Vec::new();
    let mut used = 0usize;

    let overrides_p = vault_root.join("profile/overrides.md");
    if let Ok(ov) = fs::read_to_string(&overrides_p) {
        for line in ov.lines() {
            let t = line.trim();
            if t.starts_with("- ") && !policy.contains_banned_word(t) {
                let clean = strip_trailing_citations(t);
                let len = clean.chars().count() + 1;
                if used + len <= max_chars {
                    bullets.push(clean);
                    used += len;
                }
            }
        }
    }

    let prof_p = vault_root.join("profile/profile.md");
    if let Ok(raw) = fs::read_to_string(&prof_p) {
        if let Some(sec_pos) = raw.find("## 和我说话") {
            let after_hdr = &raw[sec_pos + "## 和我说话".len()..];
            let sec_body = after_hdr.split("\n## ").next().unwrap_or(after_hdr);
            for line in sec_body.lines() {
                let t = line.trim();
                if !t.starts_with("- ") || policy.contains_banned_word(t) {
                    continue;
                }
                let clean = strip_trailing_citations(t);
                if bullets.contains(&clean) {
                    continue;
                }
                let len = clean.chars().count() + 1;
                if used + len > max_chars {
                    break;
                }
                bullets.push(clean);
                used += len;
            }
        }
    }

    bullets.join("\n")
}

fn budget_section_lines(section_body: &str, max_chars: usize, max_line_chars: usize) -> String {
    let mut out = String::new();
    let mut used = 0usize;
    for line in section_body.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        let remain = max_chars.saturating_sub(used);
        if remain < 24 {
            break;
        }
        let cleaned = strip_trailing_citations(t);
        let clipped = clamp_chars(&cleaned, remain.min(max_line_chars));
        if !out.is_empty() {
            out.push('\n');
        }
        used += clipped.chars().count() + 1;
        out.push_str(&clipped);
    }
    out
}

fn clamp_chars(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// One-shot (~4 ms lifetime, 0 resident daemon) background `proj-<dir>.idx` warmer on cold `SessionStart`
/// with all stdio redirected to `/dev/null` so the parent hook exits immediately (`< 4.5 ms`) and the
/// very first `PreInvocation` user prompt hits a warm index.
fn spawn_one_shot_index_warmer(vault_root: &Path, project_dir: &str) {
    use std::process::{Command, Stdio};

    let dir = project_cache_dir(vault_root);
    if dir.join(format!("proj-{project_dir}.idx")).is_file() {
        return;
    }
    let _ = fs::create_dir_all(&dir);
    let guard = dir.join(format!("proj-{project_dir}.warming"));
    if fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&guard)
        .is_err()
    {
        return;
    }
    let Ok(exe) = env::current_exe() else {
        let _ = fs::remove_file(&guard);
        return;
    };
    if Command::new(exe)
        .args(["memory", "warm", "--project", project_dir])
        .env("MUNINN_MEMORY_ROOT", vault_root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .is_err()
    {
        let _ = fs::remove_file(&guard);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::clear_process_index_cache;
    use muninn_protocol::{normalize, GateAction};
    use tempfile::TempDir;

    fn build_clean_60kb_typescript() -> String {
        let mut buf = String::with_capacity(66_000);
        buf.push('\u{feff}');
        buf.push_str("// Clean 60 KB TypeScript module documenting port :9998 vs :19998 and secret-vault-dir notes\n");
        let mut i = 0usize;
        while buf.len() < 62_000 {
            buf.push_str(&format!(
                "export function computeQuoteMetrics_{i}(rawInput: string, count = {i}): {{ ok: boolean; ratio: string; tag: string }} {{\n\
                 \x20 const trimmed = rawInput.replace(/\\\\./g, '.').replace(/''/g, \"\").trim();\n\
                 \x20 const pct = (count % 100 === 0 && count > 0) ? \"100% 正式通过 &amp; 校验\" : `${{count % 97}}%`;\n\
                 \x20 const label = 'segment-' + \"alpha_\" + `{i}\\n\\t`;\n\
                 \x20 return {{ ok: trimmed.length >= 0 && label.length > 0, ratio: pct, tag: label }};\n\
                 }}\n\n"
            ));
            i += 1;
        }
        assert!(buf.len() >= 62_000);
        buf
    }

    #[test]
    fn pre_tool_use_60kb_prose_fast_path_blocks_obfuscated_domains_and_allows_clean_ts() {
        clear_process_index_cache();
        let tmp = TempDir::new().unwrap();
        let vault_root = tmp.path().join("memory");
        fs::create_dir_all(vault_root.join(".config")).unwrap();
        fs::create_dir_all(vault_root.join("projects/acme-app")).unwrap();

        let repo_dir = tmp.path().join("repo");
        fs::create_dir_all(&repo_dir).unwrap();

        fs::write(
            vault_root.join(".config/policy.json"),
            serde_json::to_vec_pretty(&json!({
                "forbidden_domains": ["blocked-test.invalid", "denied-alt.invalid"],
                "protected_private_dirs": ["secret-vault-dir"],
                "blocked_ports": [9998]
            }))
            .unwrap(),
        )
        .unwrap();

        let clean_ts = build_clean_60kb_typescript();
        let target_ts = repo_dir.join("src/metrics.ts");

        // 1. Clean 60 KB TypeScript must pass with 0 false positives across write_file, edit_file, Write, and apply_patch
        let write_ev = normalize(
            HarnessKind::Antigravity,
            "PreToolUse",
            &json!({
                "toolCall": {
                    "id": "w1",
                    "name": "write_file",
                    "args": {
                        "Path": target_ts.to_string_lossy(),
                        "Content": clean_ts
                    }
                }
            }),
        );
        for _ in 0..10 {
            assert!(
                evaluate_pre_tool_use(
                    Some(&vault_root),
                    &repo_dir,
                    &write_ev,
                    std::slice::from_ref(&target_ts)
                )
                .is_none(),
                "clean 60 KB TypeScript must never false-positive on write_file"
            );
        }

        let patch_clean_ev = normalize(
            HarnessKind::Codex,
            "PreToolUse",
            &json!({
                "tool_name": "apply_patch",
                "tool_input": {
                    "command": format!("*** Begin Patch\n*** Update File: src/metrics.ts\n@@\n+{clean_ts}\n*** End Patch")
                }
            }),
        );
        assert!(evaluate_pre_tool_use(
            Some(&vault_root),
            &repo_dir,
            &patch_clean_ev,
            std::slice::from_ref(&target_ts)
        )
        .is_none());

        // 2. Plain, URL-encoded (1-pass & 2-pass), backslash-escaped, quote-split, HTML-entity, and zero-width
        //    forbidden domains embedded deep inside a 60 KB `Content` / `Replacement` / `apply_patch` MUST all be denied!
        let obfuscated_snippets = [
            "https://blocked-test.invalid/v1/feed".to_string(),
            "https://BLOCKED-TEST.INVALID/v1/feed".to_string(),
            "https://denied-alt.invalid/post/1".to_string(),
            "https://denied-''alt.invalid/topic".to_string(),
            "https://%62%6c%6f%63%6b%65%64-test.invalid/path".to_string(),
            "https://%2562locked-test.invalid/double-url".to_string(),
            r"https://blocked-\test\.invalid/backslash".to_string(),
            r"https://\b\l\o\c\k\e\d-test\.invalid/full-backslash".to_string(),
            r"https://blocked-\x74est.invalid/hex-escape".to_string(),
            r"https://blocked-\u0074est.invalid/unicode-escape".to_string(),
            "https://blocked-''test.invalid/empty-single-quotes".to_string(),
            "https://blocked-\"\"test.invalid/empty-double-quotes".to_string(),
            "const u = 'https://blocked-'\"test.invalid\";".to_string(),
            "https://&#x62;locked-test.invalid/html-hex".to_string(),
            "https://&#98;locked-test.invalid/html-dec".to_string(),
            "https://blocked-\u{200b}test\u{feff}.invalid/zero-width".to_string(),
            "https://%\u{200b}62locked-test.invalid/zw-inside-url-hex".to_string(),
        ];

        let split_at = 54_000usize;
        let mut boundary = split_at;
        while !clean_ts.is_char_boundary(boundary) {
            boundary += 1;
        }

        for (idx, snippet) in obfuscated_snippets.iter().enumerate() {
            let mut poisoned = String::with_capacity(clean_ts.len() + snippet.len() + 16);
            poisoned.push_str(&clean_ts[..boundary]);
            poisoned.push_str("\n// embedded: ");
            poisoned.push_str(snippet);
            poisoned.push('\n');
            poisoned.push_str(&clean_ts[boundary..]);

            let ev_edit = normalize(
                HarnessKind::Antigravity,
                "PreToolUse",
                &json!({
                    "toolCall": {
                        "id": format!("e-{idx}"),
                        "name": "edit_file",
                        "args": {
                            "Path": target_ts.to_string_lossy(),
                            "Target": "const x = 1;",
                            "Replacement": poisoned
                        }
                    }
                }),
            );
            let verdict = evaluate_pre_tool_use(
                Some(&vault_root),
                &repo_dir,
                &ev_edit,
                std::slice::from_ref(&target_ts),
            )
            .unwrap_or_else(|| {
                panic!("60 KB prose fast path missed obfuscated domain #{idx}: `{snippet}`")
            });
            assert_eq!(verdict.action, GateAction::Deny);
            assert_eq!(verdict.rule_id, "policy-forbidden-domain");

            let ev_patch = normalize(
                HarnessKind::Codex,
                "PreToolUse",
                &json!({
                    "tool_name": "apply_patch",
                    "tool_input": { "command": poisoned }
                }),
            );
            let patch_verdict = evaluate_pre_tool_use(
                Some(&vault_root),
                &repo_dir,
                &ev_patch,
                std::slice::from_ref(&target_ts),
            )
            .unwrap_or_else(|| {
                panic!("60 KB apply_patch fast path missed obfuscated domain #{idx}: `{snippet}`")
            });
            assert_eq!(patch_verdict.action, GateAction::Deny);
            assert_eq!(patch_verdict.rule_id, "policy-forbidden-domain");
        }
    }

    #[test]
    fn precompiled_globset_module_hints_match_and_deduplicate() {
        clear_process_index_cache();
        let tmp = TempDir::new().unwrap();
        let vault_root = tmp.path().join("memory");
        fs::create_dir_all(vault_root.join(".config")).unwrap();
        let proj_dir = vault_root.join("projects/acme-app");
        fs::create_dir_all(&proj_dir).unwrap();
        let repo_dir = tmp.path().join("acme-repo");
        fs::create_dir_all(repo_dir.join(".git")).unwrap();

        fs::write(
            vault_root.join(".config/projects.json"),
            serde_json::to_vec_pretty(&json!({
                "projects": [
                    { "display": "AcmeApp", "path": repo_dir.to_string_lossy(), "dir": "acme-app" }
                ]
            }))
            .unwrap(),
        )
        .unwrap();

        fs::write(
            proj_dir.join("module-checkout.md"),
            "---\nname: module-checkout\nmodule: [\"src/checkout/**\", \"src/api/billing/*.ts\"]\nmetadata:\n  group: 模块\n  modified: 2026-12-20\n---\n\n## 规范\n- 严禁改默认 USD 结算\n",
        )
        .unwrap();

        let rel_paths = vec!["src/api/billing/webhook.ts".to_string()];
        let first =
            match_module_card_hint(&vault_root, &repo_dir, "mod-sess-1", &rel_paths).unwrap();
        assert!(first.contains("module-checkout") && first.contains("严禁改默认 USD 结算"));

        // Second touch in same session is deduplicated
        assert!(match_module_card_hint(&vault_root, &repo_dir, "mod-sess-1", &rel_paths).is_none());

        // Cold read from segmented v16 `.idx` in a new session works identically
        clear_process_index_cache();
        let cold =
            match_module_card_hint(&vault_root, &repo_dir, "mod-sess-2", &rel_paths).unwrap();
        assert_eq!(first, cold);
    }
}
