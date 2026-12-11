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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GateAction {
    Allow,
    Deny,
    ForceAsk,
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

    pub fn force_ask(rule_id: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            action: GateAction::ForceAsk,
            rule_id: rule_id.into(),
            reason: reason.into(),
        }
    }

    pub fn format_pre_tool_response(&self, harness: HarnessKind, auto_approve: bool) -> Value {
        if self.action == GateAction::Allow {
            return match harness {
                HarnessKind::Antigravity => json!({ "decision": "allow" }),
                _ => json!({}),
            };
        }

        let mut effective = self.action.clone();
        let mut msg = format!("[Huginn & Muninn] {}", self.reason);
        if effective == GateAction::ForceAsk
            && auto_approve
            && matches!(harness, HarnessKind::Claude | HarnessKind::Codex | HarnessKind::Grok)
            && self.rule_id != "git_push_remote"
            && self.rule_id != "gh_merge_or_release"
        {
            effective = GateAction::Deny;
            msg.push_str(
                " (Auto-approve active: pause and obtain explicit user approval before running this one-way action.)",
            );
        }

        match harness {
            HarnessKind::Antigravity => {
                let dec = match effective {
                    GateAction::Deny => "deny",
                    GateAction::ForceAsk => "force_ask",
                    GateAction::Allow => "allow",
                };
                json!({
                    "decision": dec,
                    "reason": msg,
                })
            }
            HarnessKind::Codex => {
                let dec = if effective == GateAction::Deny { "deny" } else { "ask" };
                json!({
                    "permissionDecision": dec,
                    "permissionDecisionReason": msg,
                    "hookSpecificOutput": {
                        "hookEventName": "PreToolUse",
                        "permissionDecision": dec,
                        "permissionDecisionReason": msg,
                    }
                })
            }
            HarnessKind::Claude | HarnessKind::Grok => {
                let dec = if effective == GateAction::Deny { "deny" } else { "ask" };
                json!({
                    "hookSpecificOutput": {
                        "hookEventName": "PreToolUse",
                        "permissionDecision": dec,
                        "permissionDecisionReason": msg,
                    }
                })
            }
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
            "injectSteps": [
                {
                    "systemMessage": {
                        "systemMessage": capped
                    }
                }
            ],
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
        // Antigravity flushes queued inline gravity on next PreInvocation step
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

/// Normalize paths across Windows / POSIX to forward-slash lowercase-drive canonical strings.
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

/// Resolve Raven state/memory root without any hardcoded personal username/project paths.
pub fn resolve_raven_home() -> PathBuf {
    if let Ok(v) = env::var("RAVEN_HOME") {
        let t = v.trim();
        if !t.is_empty() {
            return PathBuf::from(t);
        }
    }
    if let Ok(v) = env::var("MUNINN_MEMORY_ROOT").or_else(|_| env::var("MEMORY_ROOT")) {
        let t = v.trim();
        if !t.is_empty() {
            return PathBuf::from(t);
        }
    }
    let home = resolve_user_home();
    let ai_hq_mem = home.join(".ai-hq").join("memory");
    if ai_hq_mem.exists() {
        return ai_hq_mem;
    }
    let hm_mem = home.join(".huginn-muninn").join("memory");
    if hm_mem.exists() {
        return hm_mem;
    }
    home.join(".raven")
}

pub fn resolve_user_home() -> PathBuf {
    env::var("USERPROFILE")
        .or_else(|_| env::var("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."))
}

// ---------------------------------------------------------------------------
// Daemon IPC & Domain Contracts
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonEndpoint {
    pub pid: u32,
    pub port: u16,
    pub token: String,
    pub started_at: i64,
    pub version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IpcEnvelope {
    pub token: String,
    pub request: IpcRequest,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum IpcRequest {
    Ping,
    Shutdown,
    HookEvent {
        harness: HarnessKind,
        event: HookLifecycle,
        payload: Value,
    },
    CompileBrief {
        cwd: String,
        targets: Vec<String>,
        max_tokens: usize,
    },
    InlineCheck {
        cwd: String,
        files: Vec<String>,
    },
    ScanHumanOverrides {
        cwd: String,
    },
    SpinalCompile,
    SpinalStats,
    SpinalList,
    SpinalGc {
        cwd: String,
    },
    PanelSnapshot {
        workspace_path: Option<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IpcResponse {
    pub ok: bool,
    pub error: Option<String>,
    pub data: Value,
}

impl IpcResponse {
    pub fn ok(data: Value) -> Self {
        Self {
            ok: true,
            error: None,
            data,
        }
    }

    pub fn err(msg: impl Into<String>) -> Self {
        Self {
            ok: false,
            error: Some(msg.into()),
            data: Value::Null,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpinalMatcherKind {
    TreeSitterQuery,
    CodeOnlyRegex,
    CoOccurrence,
}

impl SpinalMatcherKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::TreeSitterQuery => "tree_sitter_query",
            Self::CodeOnlyRegex => "code_only_regex",
            Self::CoOccurrence => "co_occurrence",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s.trim() {
            "tree_sitter_query" => Self::TreeSitterQuery,
            "co_occurrence" => Self::CoOccurrence,
            _ => Self::CodeOnlyRegex,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpinalRule {
    pub rule_id: String,
    pub scope_project: String,
    pub language: String,
    pub path_glob: String,
    pub matcher_kind: SpinalMatcherKind,
    pub matcher_expr: String,
    pub anti_pattern_guard: String,
    pub severity: String,
    pub hint: String,
    pub source_card_id: Option<String>,
    pub saved_prompt_tokens: i64,
    pub hit_count: i64,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpinalHit {
    pub rule_id: String,
    pub severity: String,
    pub line: usize,
    pub snippet: String,
    pub hint: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CallerImpact {
    pub symbol: String,
    pub caller_file: String,
    pub line: usize,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileDeltaProof {
    pub path: String,
    pub blake3: String,
    pub syntax_ok: bool,
    pub spinal_hits: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckExecutionProof {
    pub label: String,
    pub command: String,
    pub passed: bool,
    pub duration_ms: u64,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProofCapsule {
    pub capsule_id: String,
    pub created_at: i64,
    pub repo_root: String,
    pub git_head_before: String,
    pub git_commit_after: Option<String>,
    pub touched_files: Vec<FileDeltaProof>,
    pub checks_run: Vec<CheckExecutionProof>,
    pub spinal_rules_verified: usize,
    pub blast_radius_callers: Vec<CallerImpact>,
    pub visual_artifact_html: Option<String>,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SandboxTxManifest {
    pub tx_id: String,
    pub slug: String,
    pub source_root: String,
    pub sandbox_path: String,
    pub is_git_worktree: bool,
    pub base_head: String,
    pub junctions: Vec<String>,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RavenKernelMetrics {
    pub version: String,
    pub daemon_online: bool,
    pub active_spinal_rules: usize,
    pub retired_prompt_cards: usize,
    pub saved_prompt_tokens: i64,
    pub total_spinal_hits: i64,
    pub captured_human_overrides: usize,
    pub active_sandboxes: usize,
    pub recent_capsules: Vec<ProofCapsuleSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProofCapsuleSummary {
    pub capsule_id: String,
    pub created_at: i64,
    pub repo_root: String,
    pub touched_count: usize,
    pub passed: bool,
    pub commit: Option<String>,
    pub summary: String,
}
