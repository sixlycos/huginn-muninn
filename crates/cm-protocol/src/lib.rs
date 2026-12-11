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
    Grok,
}

impl HarnessKind {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "antigravity" | "agy" => Some(Self::Antigravity),
            "claude" | "claude-code" => Some(Self::Claude),
            "codex" => Some(Self::Codex),
            "grok" => Some(Self::Grok),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Antigravity => "antigravity",
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Grok => "grok",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookLifecycle {
    SessionStart,
    PreInvocation,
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
        if norm.contains("pretooluse") || norm == "beforeshellexecution" {
            Self::PreToolUse
        } else if norm.contains("posttoolusefailure") {
            Self::PostToolUseFailure
        } else if norm.contains("posttooluse") {
            Self::PostToolUse
        } else if norm == "stop" {
            Self::Stop
        } else if norm.contains("sessionstart") {
            Self::SessionStart
        } else if norm.contains("preinvocation") || norm.contains("userpromptsubmit") {
            Self::PreInvocation
        } else {
            Self::Unknown
        }
    }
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
                _ => json!({}),
            };
        }
        let msg = format!("[cm] {}", self.reason);
        match harness {
            HarnessKind::Antigravity => json!({
                "decision": "deny",
                "reason": msg,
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
}

pub fn format_pre_invocation_context(harness: HarnessKind, context: Option<&str>) -> Value {
    let text = context.unwrap_or("").trim();
    if text.is_empty() {
        return match harness {
            HarnessKind::Antigravity => json!({ "terminationBehavior": "" }),
            _ => json!({}),
        };
    }
    let capped: String = text.chars().take(1200).collect();
    match harness {
        HarnessKind::Antigravity => json!({
            "injectSteps": [{ "systemMessage": { "systemMessage": capped } }],
            "terminationBehavior": ""
        }),
        _ => json!({
            "hookSpecificOutput": {
                "hookEventName": "UserPromptSubmit",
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
        HarnessKind::Antigravity => json!({}),
        _ => json!({
            "hookSpecificOutput": {
                "hookEventName": "PostToolUse",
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
