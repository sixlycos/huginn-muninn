#![forbid(unsafe_code)]

use std::env;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HarnessKind {
    Antigravity,
    Claude,
    Codex,
    Cursor,
    Windsurf,
    Grok,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessCapabilities {
    pub can_block_before_edit: bool,
    pub can_inject_after_edit: bool,
    pub can_inject_session: bool,
    pub can_capture_shell_failure: bool,
}

impl HarnessKind {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "antigravity" | "agy" => Some(Self::Antigravity),
            "claude" | "claude-code" | "devin" => Some(Self::Claude),
            "codex" => Some(Self::Codex),
            "cursor" => Some(Self::Cursor),
            "windsurf" | "cascade" => Some(Self::Windsurf),
            "grok" => Some(Self::Grok),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Antigravity => "antigravity",
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Cursor => "cursor",
            Self::Windsurf => "windsurf",
            Self::Grok => "grok",
        }
    }

    /// Capability matrix per `docs/HOOK_FACTS.md` and S1 resolution.
    pub fn capabilities(&self) -> HarnessCapabilities {
        match self {
            Self::Claude | Self::Grok => HarnessCapabilities {
                can_block_before_edit: true,
                can_inject_after_edit: true,
                can_inject_session: true,
                can_capture_shell_failure: true,
            },
            Self::Codex => HarnessCapabilities {
                can_block_before_edit: true,
                can_inject_after_edit: true,
                can_inject_session: true,
                can_capture_shell_failure: false,
            },
            Self::Antigravity => HarnessCapabilities {
                can_block_before_edit: true,
                can_inject_after_edit: false, // queues into PreInvocation
                can_inject_session: true,
                can_capture_shell_failure: true,
            },
            Self::Cursor => HarnessCapabilities {
                can_block_before_edit: true,
                can_inject_after_edit: true,
                can_inject_session: true,
                can_capture_shell_failure: true,
            },
            Self::Windsurf => HarnessCapabilities {
                can_block_before_edit: true,  // exit 2 + stderr on pre_write_code
                can_inject_after_edit: false, // no stdout injection
                can_inject_session: false,    // relies on --live-rules
                can_capture_shell_failure: false,
            },
        }
    }
}

/// Unified internal hook event representation (Stage 4.0 adapter boundary).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnifiedHookEvent {
    SessionStart,
    BeforeEdit {
        paths: Vec<PathBuf>,
    },
    AfterEdit {
        paths: Vec<PathBuf>,
    },
    AfterShell {
        cmd: String,
        exit_code: Option<i32>,
        stderr_tail: String,
        failed: bool,
    },
    BeforeRead {
        path: PathBuf,
    },
    PromptSubmit,
    Stop,
    Other,
}

/// Wire output emitted by a harness adapter (supports both JSON stdout and exit 2 + stderr).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookResponse {
    pub stdout_json: Value,
    pub stderr: Option<String>,
    pub exit_code: i32,
}

impl HookResponse {
    pub fn ok(stdout_json: Value) -> Self {
        Self {
            stdout_json,
            stderr: None,
            exit_code: 0,
        }
    }

    pub fn block_stderr(msg: impl Into<String>) -> Self {
        Self {
            stdout_json: Value::Null,
            stderr: Some(msg.into()),
            exit_code: 2,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookLifecycle {
    SessionStart,
    PreInvocation,
    BeforeRead,
    PreToolUse,
    PostToolUse,
    PostToolUseFailure,
    Stop,
    Unknown,
}

impl HookLifecycle {
    pub fn from_payload_or_arg(explicit: &str, payload: &Value) -> Self {
        let raw = if !explicit.trim().is_empty() {
            explicit.trim().to_string()
        } else {
            payload
                .get("hookEventName")
                .or_else(|| payload.get("hook_event_name"))
                .or_else(|| payload.get("agent_action_name"))
                .or_else(|| payload.get("event"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        };
        let norm: String = raw
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .map(|c| c.to_ascii_lowercase())
            .collect();
        if norm == "beforereadfile" || norm == "prereadcode" {
            Self::BeforeRead
        } else if norm.contains("pretooluse")
            || norm == "beforeshellexecution"
            || norm == "prewritecode"
            || norm == "preruncommand"
        {
            Self::PreToolUse
        } else if norm.contains("posttoolusefailure") {
            Self::PostToolUseFailure
        } else if norm.contains("posttooluse")
            || norm == "postwritecode"
            || norm == "afterfileedit"
            || norm == "postruncommand"
        {
            Self::PostToolUse
        } else if norm == "stop" {
            Self::Stop
        } else if norm.contains("sessionstart") {
            Self::SessionStart
        } else if norm.contains("preinvocation")
            || norm.contains("userpromptsubmit")
            || norm == "beforesubmitprompt"
            || norm == "preuserprompt"
        {
            Self::PreInvocation
        } else {
            Self::Unknown
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NormalizedEvent {
    pub harness: HarnessKind,
    pub event: HookLifecycle,
    pub session_id: Option<String>,
    pub cwd: Option<PathBuf>,
    pub tool_name: String,
    pub tool_args: Value,
    pub tool_use_id: Option<String>,
    pub error: Option<String>,
    #[serde(default)]
    pub is_interrupt: bool,
    #[serde(default)]
    pub tool_response: Value,
}

fn non_empty_str(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Detect the actual harness from payload structure first, treating `hint` as fallback (4.2b).
/// Examples:
/// - `toolCall` / `conversationId` / `workspacePaths` -> Antigravity
/// - `trajectory_id` / `agent_action_name` -> Windsurf (Legacy Cascade)
/// - `cursor_version` / `composer_mode` / (`conversation_id` + `workspace_roots`) -> Cursor
/// - Devin Desktop/CLI (`prompt_id` + `session_id`, unverified on live Devin) reuses Claude wire format
pub fn detect_harness_from_payload(hint: HarnessKind, payload: &Value) -> HarnessKind {
    if payload.get("toolCall").is_some()
        || payload.get("conversationId").is_some()
        || payload.get("workspacePaths").is_some()
    {
        return HarnessKind::Antigravity;
    }
    if payload.get("trajectory_id").is_some() || payload.get("agent_action_name").is_some() {
        return HarnessKind::Windsurf;
    }
    if payload.get("cursor_version").is_some()
        || payload.get("composer_mode").is_some()
        || (payload.get("conversation_id").is_some() && payload.get("workspace_roots").is_some())
    {
        return HarnessKind::Cursor;
    }
    hint
}

/// Single canonical entry point to parse any harness hook payload into `NormalizedEvent`.
/// Field mappings follow `docs/HOOK_FACTS.md` (F3/F4/F5/F6):
/// - Claude / Codex / Devin: `tool_name`, `tool_input`, `tool_use_id`, `session_id`, `cwd`, `error`
/// - Antigravity: `toolCall.{name,args,id}`, `conversationId`, `cwd` (or `workspacePaths[0]`), `error`
/// - Cursor: `tool_name`, `tool_input`, `tool_use_id`, `conversation_id` / `session_id`, `workspace_roots[0]`
/// - Windsurf (Legacy Cascade): `agent_action_name`, `trajectory_id`, `tool_info.{file_path,command_line,cwd}`
pub fn normalize(
    harness_hint: HarnessKind,
    explicit_event: &str,
    payload: &Value,
) -> NormalizedEvent {
    let harness = detect_harness_from_payload(harness_hint, payload);
    let event = HookLifecycle::from_payload_or_arg(explicit_event, payload);

    let tool_call = payload.get("toolCall").and_then(Value::as_object);
    let tool_info = payload.get("tool_info").and_then(Value::as_object);
    let is_agy_shape = harness == HarnessKind::Antigravity || tool_call.is_some();
    let is_windsurf_shape = harness == HarnessKind::Windsurf || tool_info.is_some();

    let (tool_name, tool_args, tool_use_id) = if is_agy_shape {
        let name = tool_call
            .and_then(|tc| non_empty_str(tc.get("name")))
            .or_else(|| non_empty_str(payload.get("tool_name")))
            .or_else(|| non_empty_str(payload.get("toolName")))
            .unwrap_or_default();
        let args = tool_call
            .and_then(|tc| tc.get("args"))
            .or_else(|| payload.get("tool_input"))
            .or_else(|| payload.get("toolInput"))
            .cloned()
            .unwrap_or_else(|| Value::Object(Default::default()));
        let id = tool_call
            .and_then(|tc| non_empty_str(tc.get("id")))
            .or_else(|| non_empty_str(payload.get("tool_use_id")))
            .or_else(|| non_empty_str(payload.get("toolUseId")));
        (name, args, id)
    } else if is_windsurf_shape {
        let action = non_empty_str(payload.get("agent_action_name"))
            .unwrap_or_else(|| explicit_event.to_string());
        let action_low = action.to_ascii_lowercase();
        let name = if action_low.contains("write_code") {
            "write_file".to_string()
        } else if action_low.contains("run_command") {
            "run_command".to_string()
        } else if action_low.contains("read_code") {
            "read_file".to_string()
        } else {
            non_empty_str(payload.get("tool_name")).unwrap_or(action)
        };
        let args = payload
            .get("tool_info")
            .or_else(|| payload.get("tool_input"))
            .cloned()
            .unwrap_or_else(|| Value::Object(Default::default()));
        let id = non_empty_str(payload.get("execution_id"))
            .or_else(|| non_empty_str(payload.get("tool_use_id")));
        (name, args, id)
    } else {
        let mut name = non_empty_str(payload.get("tool_name"))
            .or_else(|| non_empty_str(payload.get("toolName")))
            .unwrap_or_default();
        let mut args = payload
            .get("tool_input")
            .or_else(|| payload.get("toolInput"))
            .cloned()
            .unwrap_or_else(|| Value::Object(Default::default()));
        // Cursor `beforeReadFile` / `afterFileEdit` place `file_path` at top level
        if name.is_empty() && event == HookLifecycle::BeforeRead {
            name = "Read".to_string();
        }
        if args.as_object().is_some_and(|m| m.is_empty()) {
            if let Some(fp) = non_empty_str(payload.get("file_path")) {
                args = json!({ "file_path": fp });
            }
        }
        let id = non_empty_str(payload.get("tool_use_id"))
            .or_else(|| non_empty_str(payload.get("toolUseId")));
        (name, args, id)
    };

    let session_id = if is_agy_shape {
        non_empty_str(payload.get("conversationId"))
            .or_else(|| non_empty_str(payload.get("session_id")))
            .or_else(|| non_empty_str(payload.get("conversation_id")))
    } else if is_windsurf_shape {
        non_empty_str(payload.get("trajectory_id"))
            .or_else(|| non_empty_str(payload.get("session_id")))
    } else if harness == HarnessKind::Cursor {
        non_empty_str(payload.get("conversation_id"))
            .or_else(|| non_empty_str(payload.get("session_id")))
    } else {
        non_empty_str(payload.get("session_id"))
            .or_else(|| non_empty_str(payload.get("conversation_id")))
            .or_else(|| non_empty_str(payload.get("conversationId")))
            .or_else(|| non_empty_str(payload.get("trajectory_id")))
    };

    let cwd = non_empty_str(payload.get("cwd"))
        .or_else(|| tool_info.and_then(|ti| non_empty_str(ti.get("cwd"))))
        .or_else(|| non_empty_str(payload.get("workspacePath")))
        .or_else(|| {
            payload
                .get("workspacePaths")
                .and_then(Value::as_array)
                .and_then(|arr| non_empty_str(arr.first()))
        })
        .or_else(|| {
            payload
                .get("workspace_roots")
                .and_then(Value::as_array)
                .and_then(|arr| non_empty_str(arr.first()))
        })
        .map(PathBuf::from);

    let tool_response = payload
        .get("tool_response")
        .or_else(|| payload.get("tool_output"))
        .or_else(|| payload.get("result"))
        .cloned()
        .unwrap_or(Value::Null);

    let error = non_empty_str(payload.get("error"))
        .or_else(|| non_empty_str(payload.get("error_message")))
        .or_else(|| {
            // Devin `tool_response: { success: false, error: "..." }`
            if tool_response.get("success").and_then(Value::as_bool) == Some(false) {
                non_empty_str(tool_response.get("error"))
            } else {
                None
            }
        });

    let is_interrupt = payload
        .get("is_interrupt")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || non_empty_str(payload.get("failure_type")).is_some_and(|ft| {
            let low = ft.to_ascii_lowercase();
            low.contains("interrupt") || low.contains("permission_denied")
        });

    NormalizedEvent {
        harness,
        event,
        session_id,
        cwd,
        tool_name,
        tool_args,
        tool_use_id,
        error,
        is_interrupt,
        tool_response,
    }
}

pub fn is_read_tool(tool_name: &str) -> bool {
    let low = tool_name.trim().to_ascii_lowercase();
    matches!(
        low.as_str(),
        "read" | "read_file" | "view_file" | "cat_file"
    )
}

pub fn is_shell_tool(tool_name: &str) -> bool {
    let low = tool_name.trim().to_ascii_lowercase();
    matches!(
        low.as_str(),
        "bash" | "powershell" | "pwsh" | "shell" | "run_command" | "execute_command" | "terminal"
    )
}

pub fn extract_shell_command(tool_args: &Value) -> Option<String> {
    if let Some(s) = tool_args.as_str() {
        let t = s.trim();
        if !t.is_empty() {
            return Some(t.to_string());
        }
    }
    for k in [
        "command",
        "CommandLine",
        "command_line",
        "cmd",
        "script",
        "input",
    ] {
        if let Some(s) = non_empty_str(tool_args.get(k)) {
            return Some(s);
        }
    }
    None
}

pub fn is_file_mutation_tool(tool_name: &str) -> bool {
    let low = tool_name.trim().to_ascii_lowercase();
    matches!(
        low.as_str(),
        "write_file"
            | "edit_file"
            | "multi_edit"
            | "write"
            | "edit"
            | "multiedit"
            | "replace_in_file"
            | "replace_file_content"
            | "multi_replace_file_content"
            | "search_replace"
            | "create_file"
            | "write_to_file"
            | "apply_patch"
            | "str_replace_editor"
            | "str_replace_based_edit_tool"
            | "file_edit"
            | "patch_file"
    )
}

pub fn extract_primary_file_path(tool_args: &Value) -> Option<String> {
    for k in [
        "Path",
        "file_path",
        "path",
        "TargetFile",
        "target_file",
        "AbsolutePath",
        "absolute_path",
        "filename",
    ] {
        if let Some(s) = non_empty_str(tool_args.get(k)) {
            return Some(s);
        }
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GateAction {
    Allow,
    Deny,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GateVerdict {
    pub action: GateAction,
    pub rule_id: String,
    pub reason: String,
}

impl GateVerdict {
    pub fn allow() -> Self {
        Self {
            action: GateAction::Allow,
            rule_id: String::new(),
            reason: String::new(),
        }
    }

    pub fn deny(rule_id: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            action: GateAction::Deny,
            rule_id: rule_id.into(),
            reason: reason.into(),
        }
    }

    pub fn format_pre_tool_response(&self, harness: HarnessKind) -> Value {
        if self.action == GateAction::Allow {
            return match harness {
                HarnessKind::Antigravity => json!({ "decision": "allow" }),
                HarnessKind::Cursor => json!({ "permission": "allow" }),
                _ => json!({}),
            };
        }
        let msg = format!("[cm] {}", self.reason);
        match harness {
            HarnessKind::Antigravity => json!({
                "decision": "deny",
                "reason": msg,
            }),
            HarnessKind::Cursor => json!({
                "permission": "deny",
                "agent_message": msg,
            }),
            HarnessKind::Windsurf => json!({
                "error": msg,
            }),
            HarnessKind::Codex => json!({
                "permissionDecision": "deny",
                "permissionDecisionReason": msg,
                "hookSpecificOutput": {
                    "hookEventName": "PreToolUse",
                    "permissionDecision": "deny",
                    "permissionDecisionReason": msg,
                }
            }),
            HarnessKind::Claude | HarnessKind::Grok => json!({
                "hookSpecificOutput": {
                    "hookEventName": "PreToolUse",
                    "permissionDecision": "deny",
                    "permissionDecisionReason": msg,
                }
            }),
        }
    }

    /// Encode into full `HookResponse` (Windsurf pre-hook denials exit 2 + write reason to stderr).
    pub fn into_hook_response(&self, harness: HarnessKind) -> HookResponse {
        if self.action == GateAction::Deny && harness == HarnessKind::Windsurf {
            return HookResponse::block_stderr(format!("[cm] {}", self.reason));
        }
        HookResponse::ok(self.format_pre_tool_response(harness))
    }
}

pub fn format_pre_invocation_context(
    harness: HarnessKind,
    event: HookLifecycle,
    context: Option<&str>,
) -> Value {
    let text = context.unwrap_or("").trim();
    if text.is_empty() {
        return match (harness, event) {
            (HarnessKind::Antigravity, HookLifecycle::SessionStart) => json!({}),
            (HarnessKind::Antigravity, _) => json!({ "terminationBehavior": "" }),
            _ => json!({}),
        };
    }
    let capped: String = text.chars().take(1200).collect();
    match (harness, event) {
        (HarnessKind::Windsurf, _) => json!({}),
        (HarnessKind::Cursor, _) => json!({
            "additional_context": capped
        }),
        (HarnessKind::Antigravity, HookLifecycle::SessionStart) => json!({
            "injectSteps": [{ "systemMessage": { "systemMessage": capped } }]
        }),
        (HarnessKind::Antigravity, _) => json!({
            "injectSteps": [{ "systemMessage": { "systemMessage": capped } }],
            "terminationBehavior": ""
        }),
        (_, HookLifecycle::SessionStart) => json!({
            "hookSpecificOutput": {
                "hookEventName": "SessionStart",
                "additionalContext": capped
            }
        }),
        _ => json!({
            "hookSpecificOutput": {
                "hookEventName": "UserPromptSubmit",
                "additionalContext": capped
            }
        }),
    }
}

pub fn format_pre_tool_allow_with_context(harness: HarnessKind, context: Option<&str>) -> Value {
    let text = context.unwrap_or("").trim();
    if text.is_empty() {
        return GateVerdict::allow().format_pre_tool_response(harness);
    }
    let capped: String = text.chars().take(1200).collect();
    match harness {
        HarnessKind::Antigravity => json!({ "decision": "allow" }),
        HarnessKind::Windsurf => json!({}),
        HarnessKind::Cursor => json!({
            "permission": "allow",
            "agent_message": capped
        }),
        _ => json!({
            "hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "permissionDecision": "allow",
                "additionalContext": capped
            }
        }),
    }
}

pub fn format_post_tool_context(harness: HarnessKind, context: Option<&str>) -> Value {
    let text = context.unwrap_or("").trim();
    if text.is_empty() {
        return json!({});
    }
    let capped: String = text.chars().take(1200).collect();
    match harness {
        HarnessKind::Antigravity | HarnessKind::Windsurf => json!({}),
        HarnessKind::Cursor => json!({
            "additional_context": capped
        }),
        _ => json!({
            "hookSpecificOutput": {
                "hookEventName": "PostToolUse",
                "additionalContext": capped
            }
        }),
    }
}

pub fn format_post_tool_failure_context(harness: HarnessKind, context: Option<&str>) -> Value {
    let text = context.unwrap_or("").trim();
    if text.is_empty() {
        return json!({});
    }
    let capped: String = text.chars().take(1200).collect();
    match harness {
        HarnessKind::Antigravity | HarnessKind::Windsurf => json!({}),
        HarnessKind::Cursor => json!({
            "additional_context": capped
        }),
        _ => json!({
            "hookSpecificOutput": {
                "hookEventName": "PostToolUseFailure",
                "additionalContext": capped
            }
        }),
    }
}

pub fn format_stop_allow(harness: HarnessKind) -> Value {
    match harness {
        HarnessKind::Antigravity => json!({ "decision": "" }),
        _ => json!({}),
    }
}

/// Canonical forward-slash normalized path across Windows / macOS / Linux.
pub fn canon_path(raw: impl AsRef<Path>) -> String {
    let p = raw.as_ref();
    let resolved = std::fs::canonicalize(p).unwrap_or_else(|_| {
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            env::current_dir()
                .unwrap_or_else(|_| PathBuf::from("."))
                .join(p)
        }
    });
    let mut s = resolved.to_string_lossy().replace('\\', "/");
    if let Some(stripped) = s.strip_prefix("//?/") {
        s = stripped.to_string();
    }
    while s.len() > 1 && s.ends_with('/') && !s.ends_with(":/") {
        s.pop();
    }
    let bytes = s.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        let mut chars: Vec<char> = s.chars().collect();
        chars[0] = chars[0].to_ascii_lowercase();
        s = chars.into_iter().collect();
    }
    s
}

pub fn resolve_user_home() -> PathBuf {
    env::var("CM_TEST_HOME")
        .or_else(|_| env::var("USERPROFILE"))
        .or_else(|_| env::var("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."))
}

pub fn resolve_cm_home() -> PathBuf {
    if let Ok(v) = env::var("CM_HOME") {
        let t = v.trim();
        if !t.is_empty() {
            return PathBuf::from(t);
        }
    }
    resolve_user_home().join(".cm")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DiagSeverity {
    Error,
    Warning,
    Info,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticItem {
    pub file: String,
    pub line: usize, // 1-based
    pub col: usize,  // 1-based
    pub end_line: usize,
    pub end_col: usize,
    pub severity: DiagSeverity,
    pub code: String,
    pub message: String,
    pub suggest_fix: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CallerBreak {
    pub exported_symbol: String,
    pub target_file: String,
    pub caller_file: String,
    pub caller_line: usize,
    pub caller_col: usize,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubProjectZone {
    pub rel_root: String,
    pub ecosystem: String,
    pub manifest: String,
    pub check_cmd: Option<String>,
    pub test_cmd: Option<String>,
    pub dev_cmd: Option<String>,
    pub tsconfig_path: Option<String>,
    pub go_module: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PolyglotScanReport {
    pub workspace_root: String,
    pub zones: Vec<SubProjectZone>,
    pub builtin_languages_found: Vec<String>,
    pub extended_languages_found: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckpointEntry {
    pub id: String,
    pub seq: u64,
    pub tree_oid: String,
    pub created_at: i64,
    pub source: String,
    pub label: String,
    pub changed_files: Vec<String>,
    pub untracked_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped_large_untracked: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeliveryReport {
    pub report_id: String,
    pub created_at: i64,
    pub repo_root: String,
    pub git_head_before: String,
    pub git_commit_after: Option<String>,
    pub touched_files: Vec<String>,
    pub diagnostics_count: usize,
    pub caller_breaks: Vec<CallerBreak>,
    pub checks_passed: bool,
    pub check_summary: String,
    pub visual_html: Option<String>,
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use serde_json::json;

    use super::{
        format_post_tool_context, is_file_mutation_tool, normalize, GateVerdict, HarnessKind,
        HookLifecycle,
    };

    #[test]
    fn normalize_maps_claude_codex_and_agy_payload_shapes() {
        let claude = json!({
            "session_id": "sess-c1",
            "cwd": "/repo/app",
            "hook_event_name": "PostToolUseFailure",
            "tool_name": "Bash",
            "tool_use_id": "toolu_01",
            "tool_input": { "command": "npm test" },
            "error": "Exit code 1\nFAIL"
        });
        let ev_c = normalize(HarnessKind::Claude, "", &claude);
        assert_eq!(ev_c.event, HookLifecycle::PostToolUseFailure);
        assert_eq!(ev_c.session_id.as_deref(), Some("sess-c1"));
        assert_eq!(ev_c.cwd, Some(PathBuf::from("/repo/app")));
        assert_eq!(ev_c.tool_name, "Bash");
        assert_eq!(ev_c.tool_use_id.as_deref(), Some("toolu_01"));
        assert_eq!(ev_c.tool_args["command"], "npm test");
        assert_eq!(ev_c.error.as_deref(), Some("Exit code 1\nFAIL"));

        // AGY real capture shape: camelCase `conversationId`, `workspacePaths[0]`, `toolCall`, empty `error: ""`
        let agy = json!({
            "conversationId": "77bba687-8d83-4e34-a13f-772fa53e797b",
            "workspacePaths": ["/repo/agy-ws"],
            "hookEventName": "PostToolUse",
            "error": "",
            "toolCall": {
                "id": "call_5499704324208856926",
                "name": "edit_file",
                "args": { "Path": "/repo/agy-ws/demo.ts", "Target": "foo", "Replacement": "bar" }
            }
        });
        let ev_a = normalize(HarnessKind::Antigravity, "", &agy);
        assert_eq!(ev_a.event, HookLifecycle::PostToolUse);
        assert_eq!(
            ev_a.session_id.as_deref(),
            Some("77bba687-8d83-4e34-a13f-772fa53e797b")
        );
        assert_eq!(ev_a.cwd, Some(PathBuf::from("/repo/agy-ws")));
        assert_eq!(ev_a.tool_name, "edit_file");
        assert_eq!(
            ev_a.tool_use_id.as_deref(),
            Some("call_5499704324208856926")
        );
        assert_eq!(ev_a.tool_args["Path"], "/repo/agy-ws/demo.ts");
        assert_eq!(ev_a.error, None);
    }

    #[test]
    fn detect_harness_by_payload_shape_capabilities_and_devin_doc_fixture() {
        // 1. AGY shape overrides CLI hint `Claude`
        let agy_via_claude = json!({
            "conversationId": "conv-1",
            "workspacePaths": ["/ws"],
            "hookEventName": "PreToolUse",
            "toolCall": { "id": "tc-1", "name": "edit_file", "args": { "Path": "/ws/a.ts" } }
        });
        let ev = normalize(HarnessKind::Claude, "PreToolUse", &agy_via_claude);
        assert_eq!(ev.harness, HarnessKind::Antigravity);

        // 2. Windsurf legacy shape (`trajectory_id` / `agent_action_name`) overrides CLI hint `Claude`
        let windsurf_via_claude = json!({
            "agent_action_name": "pre_write_code",
            "trajectory_id": "traj-001",
            "execution_id": "exec-01",
            "tool_info": { "file_path": "/ws/a.ts", "cwd": "/ws" }
        });
        let ev_ws = normalize(HarnessKind::Claude, "", &windsurf_via_claude);
        assert_eq!(ev_ws.harness, HarnessKind::Windsurf);
        assert_eq!(ev_ws.event, HookLifecycle::PreToolUse);
        assert_eq!(ev_ws.session_id.as_deref(), Some("traj-001"));
        assert!(is_file_mutation_tool(&ev_ws.tool_name));
        let ws_deny =
            GateVerdict::deny("guard", "external change").into_hook_response(HarnessKind::Windsurf);
        assert_eq!(ws_deny.exit_code, 2);
        assert!(ws_deny
            .stderr
            .as_deref()
            .unwrap_or("")
            .contains("external change"));

        // 3. Cursor shape (`conversation_id` + `workspace_roots`) overrides CLI hint `Claude`
        let cursor_via_claude = json!({
            "conversation_id": "cur-1",
            "workspace_roots": ["/ws"],
            "hook_event_name": "preToolUse",
            "tool_name": "Write",
            "tool_input": { "file_path": "/ws/a.ts" }
        });
        let ev_cur = normalize(HarnessKind::Claude, "", &cursor_via_claude);
        assert_eq!(ev_cur.harness, HarnessKind::Cursor);
        assert_eq!(ev_cur.session_id.as_deref(), Some("cur-1"));
        assert_eq!(
            format_post_tool_context(HarnessKind::Cursor, Some("warn")),
            json!({ "additional_context": "warn" })
        );

        // 4. Devin Desktop/CLI doc-derived fixture (UNVERIFIED on live Devin; per HOOK_FACTS.md F4/F6)
        // Devin automatically loads `~/.claude/settings.json` and invokes `cm hook claude`.
        let devin_doc_fixture = json!({
            "session_id": "devin-sess-01",
            "prompt_id": "prompt-42",
            "cwd": "/ws/project",
            "hook_event_name": "PostToolUse",
            "tool_name": "str_replace_editor",
            "tool_use_id": "devin_tu_1",
            "tool_input": { "path": "/ws/project/src/app.ts" },
            "tool_response": { "success": false, "output": "", "error": "edit failed" }
        });
        let ev_devin = normalize(HarnessKind::Claude, "PostToolUse", &devin_doc_fixture);
        assert_eq!(ev_devin.harness, HarnessKind::Claude);
        assert!(is_file_mutation_tool(&ev_devin.tool_name));
        assert_eq!(ev_devin.error.as_deref(), Some("edit failed"));
        let devin_out = format_post_tool_context(ev_devin.harness, Some("check failed"));
        assert_eq!(
            devin_out["hookSpecificOutput"]["hookEventName"],
            "PostToolUse"
        );

        // 5. Capability table invariants (per S1 resolution)
        let ws_caps = HarnessKind::Windsurf.capabilities();
        assert!(ws_caps.can_block_before_edit);
        assert!(!ws_caps.can_inject_after_edit);
        assert!(!ws_caps.can_inject_session);
        assert!(!ws_caps.can_capture_shell_failure);

        let codex_caps = HarnessKind::Codex.capabilities();
        assert!(!codex_caps.can_capture_shell_failure);
        assert!(codex_caps.can_inject_session);

        let agy_caps = HarnessKind::Antigravity.capabilities();
        assert!(!agy_caps.can_inject_after_edit);
        assert!(agy_caps.can_inject_session);
        assert!(agy_caps.can_capture_shell_failure);
    }
}
