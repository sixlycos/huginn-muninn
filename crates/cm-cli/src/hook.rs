#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use cm_polyglot::graph::PolyglotGraph;
use cm_polyglot::languages::BuiltinLang;
use cm_protocol::{
    canon_path, format_post_tool_context, format_pre_invocation_context, format_stop_allow,
    GateAction, GateVerdict, HarnessKind, HookLifecycle,
};
use cm_rules::candidates::{observe_human_edit_for_candidate, record_ai_file_snapshot};
use cm_rules::config::load_effective_rules;
use cm_rules::local_safety::evaluate_local_safety;
use cm_rules::matcher::check_file;
use cm_timeline::checkpoints::{create_checkpoint, resolve_git_toplevel_and_gitdir};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::handoff::read_active_handoff;

/// Decode hook stdin bytes resiliently across UTF-8, UTF-8 with BOM, and PowerShell 5.1 UTF-16LE/BE pipes.
pub fn parse_hook_stdin_bytes(raw: &[u8]) -> Value {
    if raw.is_empty() {
        return json!({});
    }
    let decoded = if raw.starts_with(&[0xEF, 0xBB, 0xBF]) {
        String::from_utf8_lossy(&raw[3..]).into_owned()
    } else if raw.starts_with(&[0xFF, 0xFE]) {
        let u16s: Vec<u16> = raw[2..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&u16s)
    } else if raw.starts_with(&[0xFE, 0xFF]) {
        let u16s: Vec<u16> = raw[2..]
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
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

fn extract_tool_name(payload: &Value) -> &str {
    payload
        .get("tool_name")
        .or_else(|| payload.get("toolName"))
        .and_then(Value::as_str)
        .unwrap_or("")
}

fn is_file_mutation_tool(tool_name: &str) -> bool {
    let low = tool_name.to_ascii_lowercase();
    matches!(
        low.as_str(),
        "write_file"
            | "edit_file"
            | "multi_edit"
            | "write"
            | "edit"
            | "multiedit"
            | "replace_in_file"
            | "create_file"
            | "apply_patch"
    )
}

fn extract_edited_file_path(payload: &Value, cwd: &Path) -> Option<PathBuf> {
    let input = payload
        .get("tool_input")
        .or_else(|| payload.get("toolInput"))
        .unwrap_or(payload);
    for key in ["Path", "file_path", "path", "target_file", "TargetFile"] {
        if let Some(s) = input.get(key).and_then(Value::as_str) {
            let p = PathBuf::from(s.trim());
            return Some(if p.is_absolute() { p } else { cwd.join(p) });
        }
    }
    None
}

#[derive(Deserialize)]
struct LedgerProbe {
    entries: HashMap<String, (String, String, i64)>,
}

pub fn handle_hook_command(
    harness_str: &str,
    explicit_event: &str,
    raw_stdin: &[u8],
    fallback_cwd: &Path,
    cm_home: &Path,
) -> Value {
    let harness = HarnessKind::parse(harness_str).unwrap_or(HarnessKind::Claude);
    let payload = parse_hook_stdin_bytes(raw_stdin);
    let event = HookLifecycle::from_payload_or_arg(explicit_event, &payload);

    let cwd = payload
        .get("cwd")
        .or_else(|| payload.get("workspacePath"))
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .filter(|p| p.exists())
        .unwrap_or_else(|| fallback_cwd.to_path_buf());

    match event {
        HookLifecycle::PreToolUse => {
            // 1. Strictly local safety evaluation (NEVER touches git push / ssh / deploy!)
            let verdict = evaluate_local_safety(&payload);
            if verdict.action == GateAction::Deny {
                return verdict.format_pre_tool_response(harness);
            }

            // 2. Auto-snapshot working tree BEFORE any AI file edit so `cm undo` works in <5ms!
            let tool = extract_tool_name(&payload);
            if is_file_mutation_tool(tool) {
                let snap_dir = extract_edited_file_path(&payload, &cwd)
                    .and_then(|p| p.parent().map(Path::to_path_buf))
                    .filter(|d| d.exists())
                    .unwrap_or_else(|| cwd.clone());
                let _ = create_checkpoint(&snap_dir, "pre-ai-edit", tool);
            }

            GateVerdict::allow().format_pre_tool_response(harness)
        }

        HookLifecycle::PostToolUse => {
            let tool = extract_tool_name(&payload);
            if !is_file_mutation_tool(tool) {
                return format_post_tool_context(harness, None);
            }
            let Some(file_path) = extract_edited_file_path(&payload, &cwd) else {
                return format_post_tool_context(harness, None);
            };
            let Ok(meta) = fs::metadata(&file_path) else {
                return format_post_tool_context(harness, None);
            };
            if !meta.is_file() || meta.len() > 300 * 1024 {
                return format_post_tool_context(harness, None);
            }
            let Ok(content) = fs::read_to_string(&file_path) else {
                return format_post_tool_context(harness, None);
            };

            let canon = canon_path(&file_path);
            let _ = record_ai_file_snapshot(cm_home, &canon, &content);

            let ws_root = file_path
                .parent()
                .and_then(|d| resolve_git_toplevel_and_gitdir(d).map(|(top, _)| top))
                .unwrap_or_else(|| cwd.clone());

            let rel_path = file_path
                .strip_prefix(&ws_root)
                .unwrap_or(&file_path)
                .to_string_lossy()
                .replace('\\', "/");

            let rules = load_effective_rules(cm_home, Some(&ws_root));
            let diags = check_file(&file_path, &rel_path, &content, &rules);

            let breaks = if BuiltinLang::from_path(&file_path).is_some() {
                let mut g = PolyglotGraph::new(&ws_root);
                g.update_file_and_check_callers(&ws_root, &rel_path, &content)
            } else {
                Vec::new()
            };

            if diags.is_empty() && breaks.is_empty() {
                return format_post_tool_context(harness, None);
            }

            let mut lines = vec![format!("[cm Instant Check · {rel_path}]")];
            for d in diags.iter().take(4) {
                let fix = d
                    .suggest_fix
                    .as_deref()
                    .map(|f| format!(" (Fix: {f})"))
                    .unwrap_or_default();
                lines.push(format!("  • L{} [{}]: {}{}", d.line, d.code, d.message, fix));
            }
            for b in breaks.iter().take(4) {
                lines.push(format!(
                    "  • Caller break `{}:{}` — {}",
                    b.caller_file, b.caller_line, b.reason
                ));
            }
            let summary = lines.join("\n");

            if harness == HarnessKind::Antigravity {
                let state_dir = cm_home.join("state");
                let _ = fs::create_dir_all(&state_dir);
                let _ = fs::write(state_dir.join("agy_feedback.txt"), &summary);
                return json!({});
            }
            format_post_tool_context(harness, Some(&summary))
        }

        HookLifecycle::PreInvocation | HookLifecycle::SessionStart => {
            let mut blocks = Vec::new();
            let state_dir = cm_home.join("state");

            if harness == HarnessKind::Antigravity {
                let fb_file = state_dir.join("agy_feedback.txt");
                if let Ok(fb) = fs::read_to_string(&fb_file) {
                    let t = fb.trim();
                    if !t.is_empty() {
                        blocks.push(t.to_string());
                    }
                    let _ = fs::remove_file(&fb_file);
                }
            }

            if let Some(note) = read_active_handoff(&cwd) {
                let hash = blake3::hash(note.as_bytes()).to_hex().to_string();
                let seen_file = state_dir.join("last_handoff_hash.txt");
                let prev = fs::read_to_string(&seen_file).unwrap_or_default();
                if prev.trim() != hash {
                    let _ = fs::create_dir_all(&state_dir);
                    let _ = fs::write(&seen_file, &hash);
                    blocks.push(format!("[cm Branch Handoff]\n{note}"));
                }
            }

            if blocks.is_empty() {
                format_pre_invocation_context(harness, None)
            } else {
                let joined = blocks.join("\n\n");
                format_pre_invocation_context(harness, Some(&joined))
            }
        }

        HookLifecycle::Stop => {
            // Passively observe manual developer edits into pending `candidates.toml` (0 Stop nagging!)
            let ledger_path = cm_home.join("state").join("recent_ai_edits.json");
            if let Ok(raw) = fs::read_to_string(&ledger_path) {
                if let Ok(parsed) = serde_json::from_str::<LedgerProbe>(&raw) {
                    for canon_file in parsed.entries.keys().take(25) {
                        let p = PathBuf::from(canon_file);
                        if let Ok(disk) = fs::read_to_string(&p) {
                            let _ = observe_human_edit_for_candidate(
                                cm_home,
                                &p,
                                canon_file,
                                &disk,
                                2,
                            );
                        }
                    }
                }
            }
            format_stop_allow(harness)
        }

        _ => json!({}),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use tempfile::TempDir;

    use super::{handle_hook_command, parse_hook_stdin_bytes};

    #[test]
    fn parses_utf8_bom_and_utf16le_powershell_pipes_and_never_blocks_git_push() {
        let json_str = r#"{"tool_name":"run_command","tool_input":{"CommandLine":"git push origin main"}}"#;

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
}
