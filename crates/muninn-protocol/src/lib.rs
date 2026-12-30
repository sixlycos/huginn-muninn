#![forbid(unsafe_code)]

pub mod cortex;

use std::borrow::Cow;
use std::collections::HashMap;
use std::env;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use serde::de::{DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HarnessKind {
    Antigravity,
    Claude,
    Codex,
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
        let t = s.trim();
        if t.eq_ignore_ascii_case("antigravity") || t.eq_ignore_ascii_case("agy") {
            Some(Self::Antigravity)
        } else if t.eq_ignore_ascii_case("claude") || t.eq_ignore_ascii_case("claude-code") {
            Some(Self::Claude)
        } else if t.eq_ignore_ascii_case("codex") {
            Some(Self::Codex)
        } else {
            None
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Antigravity => "antigravity",
            Self::Claude => "claude",
            Self::Codex => "codex",
        }
    }

    /// Capability matrix for supported harnesses (Claude Code, Codex, Antigravity) per `docs/HOOK_FACTS.md`.
    pub fn capabilities(&self) -> HarnessCapabilities {
        match self {
            Self::Claude => HarnessCapabilities {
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

/// Wire output emitted by a harness adapter.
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
        let trimmed_exp = explicit.trim();
        let raw = if !trimmed_exp.is_empty() {
            trimmed_exp
        } else {
            payload
                .get("hookEventName")
                .or_else(|| payload.get("hook_event_name"))
                .or_else(|| payload.get("event"))
                .and_then(Value::as_str)
                .unwrap_or("")
        };
        Self::parse_raw_str(raw)
    }

    fn parse_raw_str(raw: &str) -> Self {
        let mut stack_buf = [0u8; 128];
        let mut len = 0usize;
        let mut overflow: Option<Vec<u8>> = None;

        for b in raw.bytes() {
            if !b.is_ascii_alphanumeric() {
                continue;
            }
            let low = b.to_ascii_lowercase();
            if let Some(vec) = &mut overflow {
                vec.push(low);
            } else if len < stack_buf.len() {
                stack_buf[len] = low;
                len += 1;
            } else {
                let mut vec = Vec::with_capacity(raw.len());
                vec.extend_from_slice(&stack_buf);
                vec.push(low);
                overflow = Some(vec);
            }
        }

        let norm: &[u8] = match &overflow {
            Some(vec) => vec.as_slice(),
            None => &stack_buf[..len],
        };

        if memchr::memmem::find(norm, b"pretooluse").is_some() {
            Self::PreToolUse
        } else if memchr::memmem::find(norm, b"posttoolusefailure").is_some() {
            Self::PostToolUseFailure
        } else if memchr::memmem::find(norm, b"posttooluse").is_some() {
            Self::PostToolUse
        } else if norm == b"stop" {
            Self::Stop
        } else if memchr::memmem::find(norm, b"sessionstart").is_some() {
            Self::SessionStart
        } else if memchr::memmem::find(norm, b"preinvocation").is_some()
            || memchr::memmem::find(norm, b"userpromptsubmit").is_some()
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

/// Detect the actual harness from payload structure first, treating `hint` as fallback:
/// - `toolCall` / `conversationId` / `workspacePaths` -> Antigravity
/// - Otherwise -> Claude / Codex per CLI `hint`.
pub fn detect_harness_from_payload(hint: HarnessKind, payload: &Value) -> HarnessKind {
    if payload.get("toolCall").is_some()
        || payload.get("conversationId").is_some()
        || payload.get("workspacePaths").is_some()
    {
        return HarnessKind::Antigravity;
    }
    hint
}

/// Single canonical entry point to parse any supported harness hook payload into `NormalizedEvent`.
/// Field mappings follow `docs/HOOK_FACTS.md` (F1–F4, F7):
/// - Claude / Codex: `tool_name`, `tool_input`, `tool_use_id`, `session_id`, `cwd`, `error`
/// - Antigravity: `toolCall.{name,args,id}`, `conversationId`, `cwd` (or `workspacePaths[0]`), `error`
pub fn normalize(
    harness_hint: HarnessKind,
    explicit_event: &str,
    payload: &Value,
) -> NormalizedEvent {
    let harness = detect_harness_from_payload(harness_hint, payload);
    let event = HookLifecycle::from_payload_or_arg(explicit_event, payload);

    let tool_call = payload.get("toolCall").and_then(Value::as_object);
    let is_agy_shape = harness == HarnessKind::Antigravity || tool_call.is_some();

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
    } else {
        let name = non_empty_str(payload.get("tool_name"))
            .or_else(|| non_empty_str(payload.get("toolName")))
            .unwrap_or_default();
        let args = payload
            .get("tool_input")
            .or_else(|| payload.get("toolInput"))
            .cloned()
            .unwrap_or_else(|| Value::Object(Default::default()));
        let id = non_empty_str(payload.get("tool_use_id"))
            .or_else(|| non_empty_str(payload.get("toolUseId")));
        (name, args, id)
    };

    let session_id = if is_agy_shape {
        non_empty_str(payload.get("conversationId"))
            .or_else(|| non_empty_str(payload.get("session_id")))
    } else {
        non_empty_str(payload.get("session_id"))
            .or_else(|| non_empty_str(payload.get("conversationId")))
    };

    let cwd = non_empty_str(payload.get("cwd"))
        .or_else(|| non_empty_str(payload.get("workspacePath")))
        .or_else(|| {
            payload
                .get("workspacePaths")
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

    let error = non_empty_str(payload.get("error"));

    let is_interrupt = payload
        .get("is_interrupt")
        .and_then(Value::as_bool)
        .unwrap_or(false);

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

/// Owned variant of [`normalize`] that moves `tool_args` and `tool_response` out of the
/// top-level JSON `Map` without cloning nested trees.
pub fn normalize_owned(
    harness_hint: HarnessKind,
    explicit_event: &str,
    payload: Value,
) -> NormalizedEvent {
    let Value::Object(mut map) = payload else {
        return normalize(harness_hint, explicit_event, &payload);
    };

    let harness = if map.contains_key("toolCall")
        || map.contains_key("conversationId")
        || map.contains_key("workspacePaths")
    {
        HarnessKind::Antigravity
    } else {
        harness_hint
    };

    let trimmed_exp = explicit_event.trim();
    let event = if !trimmed_exp.is_empty() {
        HookLifecycle::parse_raw_str(trimmed_exp)
    } else {
        let ev_raw = map
            .get("hookEventName")
            .or_else(|| map.get("hook_event_name"))
            .or_else(|| map.get("event"))
            .and_then(Value::as_str)
            .unwrap_or("");
        HookLifecycle::parse_raw_str(ev_raw)
    };

    let mut tool_call = map.remove("toolCall").and_then(|v| match v {
        Value::Object(tc) => Some(tc),
        _ => None,
    });
    let is_agy_shape = harness == HarnessKind::Antigravity || tool_call.is_some();

    let (tool_name, tool_args, tool_use_id) = if is_agy_shape {
        let name = tool_call
            .as_ref()
            .and_then(|tc| non_empty_str(tc.get("name")))
            .or_else(|| non_empty_str(map.get("tool_name")))
            .or_else(|| non_empty_str(map.get("toolName")))
            .unwrap_or_default();
        let id = tool_call
            .as_ref()
            .and_then(|tc| non_empty_str(tc.get("id")))
            .or_else(|| non_empty_str(map.get("tool_use_id")))
            .or_else(|| non_empty_str(map.get("toolUseId")));
        let args = tool_call
            .as_mut()
            .and_then(|tc| tc.remove("args"))
            .or_else(|| map.remove("tool_input"))
            .or_else(|| map.remove("toolInput"))
            .unwrap_or_else(|| Value::Object(Default::default()));
        (name, args, id)
    } else {
        let name = non_empty_str(map.get("tool_name"))
            .or_else(|| non_empty_str(map.get("toolName")))
            .unwrap_or_default();
        let id =
            non_empty_str(map.get("tool_use_id")).or_else(|| non_empty_str(map.get("toolUseId")));
        let args = map
            .remove("tool_input")
            .or_else(|| map.remove("toolInput"))
            .unwrap_or_else(|| Value::Object(Default::default()));
        (name, args, id)
    };

    let session_id = if is_agy_shape {
        non_empty_str(map.get("conversationId")).or_else(|| non_empty_str(map.get("session_id")))
    } else {
        non_empty_str(map.get("session_id")).or_else(|| non_empty_str(map.get("conversationId")))
    };

    let cwd = non_empty_str(map.get("cwd"))
        .or_else(|| non_empty_str(map.get("workspacePath")))
        .or_else(|| {
            map.get("workspacePaths")
                .and_then(Value::as_array)
                .and_then(|arr| non_empty_str(arr.first()))
        })
        .map(PathBuf::from);

    let error = non_empty_str(map.get("error"));
    let is_interrupt = map
        .get("is_interrupt")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let tool_response = if map.contains_key("tool_response") {
        map.remove("tool_response").unwrap_or(Value::Null)
    } else if map.contains_key("tool_output") {
        map.remove("tool_output").unwrap_or(Value::Null)
    } else {
        map.remove("result").unwrap_or(Value::Null)
    };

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

fn normalize_empty(harness_hint: HarnessKind, explicit_event: &str) -> NormalizedEvent {
    let trimmed_exp = explicit_event.trim();
    let event = if !trimmed_exp.is_empty() {
        HookLifecycle::parse_raw_str(trimmed_exp)
    } else {
        HookLifecycle::Unknown
    };
    NormalizedEvent {
        harness: harness_hint,
        event,
        session_id: None,
        cwd: None,
        tool_name: String::new(),
        tool_args: Value::Object(Default::default()),
        tool_use_id: None,
        error: None,
        is_interrupt: false,
        tool_response: Value::Null,
    }
}

#[inline]
fn should_keep_tool_response(harness: HarnessKind, tool_name: &str, raw_len: usize) -> bool {
    raw_len <= 4096
        || is_shell_tool(tool_name)
        || (harness == HarnessKind::Codex && is_file_mutation_tool(tool_name))
}

fn decode_hook_stdin_str(raw: &[u8]) -> Cow<'_, str> {
    if raw.is_empty() {
        return Cow::Borrowed("");
    }
    if raw.starts_with(&[0xEF, 0xBB, 0xBF]) {
        String::from_utf8_lossy(&raw[3..])
    } else if raw.starts_with(&[0xFF, 0xFE]) || raw.starts_with(&[0xFE, 0xFF]) {
        let is_le = raw[0] == 0xFF;
        let u16s: Vec<u16> = raw[2..]
            .chunks_exact(2)
            .map(|c| {
                let pair = [c[0], c[1]];
                if is_le {
                    u16::from_le_bytes(pair)
                } else {
                    u16::from_be_bytes(pair)
                }
            })
            .collect();
        Cow::Owned(String::from_utf16_lossy(&u16s))
    } else {
        String::from_utf8_lossy(raw)
    }
}

struct ForgivingRawString(Option<String>);

impl<'de> Deserialize<'de> for ForgivingRawString {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = ForgivingRawString;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(ForgivingRawString(Some(v.to_string())))
            }
            fn visit_string<E: serde::de::Error>(self, v: String) -> Result<Self::Value, E> {
                Ok(ForgivingRawString(Some(v)))
            }
            fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Self::Value, E> {
                Ok(ForgivingRawString(None))
            }
            fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(ForgivingRawString(None))
            }
            fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(ForgivingRawString(None))
            }
            fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(ForgivingRawString(None))
            }
            fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(ForgivingRawString(None))
            }
            fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(ForgivingRawString(None))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(ForgivingRawString(None))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(ForgivingRawString(None))
            }
        }
        deserializer.deserialize_any(V)
    }
}

struct ForgivingNonEmptyString(Option<String>);

impl<'de> Deserialize<'de> for ForgivingNonEmptyString {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = ForgivingRawString::deserialize(deserializer)?.0;
        let trimmed = raw.and_then(|s| {
            let t = s.trim();
            if t.is_empty() {
                None
            } else if t.len() == s.len() {
                Some(s)
            } else {
                Some(t.to_string())
            }
        });
        Ok(ForgivingNonEmptyString(trimmed))
    }
}

struct ForgivingBool(bool);

impl<'de> Deserialize<'de> for ForgivingBool {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = ForgivingBool;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_bool<E: serde::de::Error>(self, v: bool) -> Result<Self::Value, E> {
                Ok(ForgivingBool(v))
            }
            fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(ForgivingBool(false))
            }
            fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(ForgivingBool(false))
            }
            fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(ForgivingBool(false))
            }
            fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<Self::Value, E> {
                Ok(ForgivingBool(false))
            }
            fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(ForgivingBool(false))
            }
            fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(ForgivingBool(false))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(ForgivingBool(false))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(ForgivingBool(false))
            }
        }
        deserializer.deserialize_any(V)
    }
}

struct ForgivingFirstElemString(Option<String>);

impl<'de> Deserialize<'de> for ForgivingFirstElemString {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = ForgivingFirstElemString;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let first = seq
                    .next_element::<ForgivingNonEmptyString>()?
                    .and_then(|s| s.0);
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(ForgivingFirstElemString(first))
            }
            fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Self::Value, E> {
                Ok(ForgivingFirstElemString(None))
            }
            fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(ForgivingFirstElemString(None))
            }
            fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(ForgivingFirstElemString(None))
            }
            fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(ForgivingFirstElemString(None))
            }
            fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<Self::Value, E> {
                Ok(ForgivingFirstElemString(None))
            }
            fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(ForgivingFirstElemString(None))
            }
            fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(ForgivingFirstElemString(None))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(ForgivingFirstElemString(None))
            }
        }
        deserializer.deserialize_any(V)
    }
}

#[derive(Default)]
struct ForgivingToolCall {
    name: Option<String>,
    args: Option<Value>,
    id: Option<String>,
}

impl<'de> Deserialize<'de> for ForgivingToolCall {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = ForgivingToolCall;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut out = ForgivingToolCall::default();
                while let Some(key) = map.next_key::<Cow<'de, str>>()? {
                    match key.as_ref() {
                        "name" => out.name = map.next_value::<ForgivingNonEmptyString>()?.0,
                        "args" => out.args = Some(map.next_value::<Value>()?),
                        "id" => out.id = map.next_value::<ForgivingNonEmptyString>()?.0,
                        _ => {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(out)
            }
            fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Self::Value, E> {
                Ok(ForgivingToolCall::default())
            }
            fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(ForgivingToolCall::default())
            }
            fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(ForgivingToolCall::default())
            }
            fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(ForgivingToolCall::default())
            }
            fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<Self::Value, E> {
                Ok(ForgivingToolCall::default())
            }
            fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(ForgivingToolCall::default())
            }
            fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(ForgivingToolCall::default())
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(ForgivingToolCall::default())
            }
        }
        deserializer.deserialize_any(V)
    }
}

struct StreamingHookSeed<'a> {
    harness_hint: HarnessKind,
    explicit_event: &'a str,
    raw_len: usize,
}

struct StreamingHookParsed {
    event: NormalizedEvent,
    is_remote: bool,
    needs_response_rescan: bool,
}

impl<'de> DeserializeSeed<'de> for StreamingHookSeed<'_> {
    type Value = StreamingHookParsed;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for StreamingHookSeed<'_> {
    type Value = StreamingHookParsed;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a hook JSON payload")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut has_agy_key = false;
        let mut event_rank: u8 = 0;
        let mut event_raw: Option<String> = None;

        let mut tc: Option<ForgivingToolCall> = None;
        let mut tool_name: Option<String> = None;
        let mut tool_name_camel: Option<String> = None;
        let mut tool_input: Option<Value> = None;
        let mut tool_input_camel: Option<Value> = None;
        let mut tool_use_id: Option<String> = None;
        let mut tool_use_id_camel: Option<String> = None;

        let mut conversation_id: Option<String> = None;
        let mut session_id: Option<String> = None;

        let mut cwd: Option<String> = None;
        let mut workspace_path: Option<String> = None;
        let mut workspace_paths_first: Option<String> = None;

        let mut error: Option<String> = None;
        let mut is_interrupt = false;
        let mut is_remote = false;

        let mut seen_resp_rank: u8 = 0;
        let mut mat_resp_rank: u8 = 0;
        let mut tool_response = Value::Null;

        while let Some(key) = map.next_key::<Cow<'de, str>>()? {
            match key.as_ref() {
                "hookEventName" => {
                    event_rank = 3;
                    event_raw = map.next_value::<ForgivingRawString>()?.0;
                }
                "hook_event_name" => {
                    let val = map.next_value::<ForgivingRawString>()?.0;
                    if event_rank <= 2 {
                        event_rank = 2;
                        event_raw = val;
                    }
                }
                "event" => {
                    let val = map.next_value::<ForgivingRawString>()?.0;
                    if event_rank <= 1 {
                        event_rank = 1;
                        event_raw = val;
                    }
                }
                "toolCall" => {
                    has_agy_key = true;
                    tc = Some(map.next_value::<ForgivingToolCall>()?);
                }
                "conversationId" => {
                    has_agy_key = true;
                    conversation_id = map.next_value::<ForgivingNonEmptyString>()?.0;
                }
                "workspacePaths" => {
                    has_agy_key = true;
                    workspace_paths_first = map.next_value::<ForgivingFirstElemString>()?.0;
                }
                "session_id" => {
                    session_id = map.next_value::<ForgivingNonEmptyString>()?.0;
                }
                "cwd" => {
                    cwd = map.next_value::<ForgivingNonEmptyString>()?.0;
                }
                "workspacePath" => {
                    workspace_path = map.next_value::<ForgivingNonEmptyString>()?.0;
                }
                "tool_name" => {
                    tool_name = map.next_value::<ForgivingNonEmptyString>()?.0;
                }
                "toolName" => {
                    tool_name_camel = map.next_value::<ForgivingNonEmptyString>()?.0;
                }
                "tool_input" => {
                    tool_input = Some(map.next_value::<Value>()?);
                }
                "toolInput" => {
                    tool_input_camel = Some(map.next_value::<Value>()?);
                }
                "tool_use_id" => {
                    tool_use_id = map.next_value::<ForgivingNonEmptyString>()?.0;
                }
                "toolUseId" => {
                    tool_use_id_camel = map.next_value::<ForgivingNonEmptyString>()?.0;
                }
                "error" => {
                    error = map.next_value::<ForgivingNonEmptyString>()?.0;
                }
                "is_interrupt" => {
                    is_interrupt = map.next_value::<ForgivingBool>()?.0;
                }
                "tool_target_is_remote" => {
                    is_remote = map.next_value::<ForgivingBool>()?.0;
                }
                "tool_response" | "tool_output" | "result" => {
                    let rank: u8 = match key.as_ref() {
                        "tool_response" => 3,
                        "tool_output" => 2,
                        _ => 1,
                    };
                    if rank < seen_resp_rank {
                        let _ = map.next_value::<IgnoredAny>()?;
                    } else {
                        seen_resp_rank = rank;
                        let cur_harness = if has_agy_key {
                            HarnessKind::Antigravity
                        } else {
                            self.harness_hint
                        };
                        let cur_name = if cur_harness == HarnessKind::Antigravity {
                            tc.as_ref()
                                .and_then(|c| c.name.as_deref())
                                .or(tool_name.as_deref())
                                .or(tool_name_camel.as_deref())
                        } else {
                            tool_name.as_deref().or(tool_name_camel.as_deref())
                        };
                        let materialize_now = self.raw_len <= 4096
                            || cur_name.is_some_and(|n| {
                                should_keep_tool_response(cur_harness, n, self.raw_len)
                            });
                        if materialize_now {
                            tool_response = map.next_value::<Value>()?;
                            mat_resp_rank = rank;
                        } else {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                _ => {
                    let _ = map.next_value::<IgnoredAny>()?;
                }
            }
        }

        let harness = if has_agy_key {
            HarnessKind::Antigravity
        } else {
            self.harness_hint
        };
        let is_agy_shape = harness == HarnessKind::Antigravity;

        let trimmed_exp = self.explicit_event.trim();
        let event = if !trimmed_exp.is_empty() {
            HookLifecycle::parse_raw_str(trimmed_exp)
        } else {
            HookLifecycle::parse_raw_str(event_raw.as_deref().unwrap_or(""))
        };

        let (final_tool_name, final_tool_args, final_tool_use_id) = if is_agy_shape {
            let (tc_name, tc_args, tc_id) = match tc {
                Some(c) => (c.name, c.args, c.id),
                None => (None, None, None),
            };
            let name = tc_name
                .or(tool_name)
                .or(tool_name_camel)
                .unwrap_or_default();
            let args = tc_args
                .or(tool_input)
                .or(tool_input_camel)
                .unwrap_or_else(|| Value::Object(Default::default()));
            let id = tc_id.or(tool_use_id).or(tool_use_id_camel);
            (name, args, id)
        } else {
            let name = tool_name.or(tool_name_camel).unwrap_or_default();
            let args = tool_input
                .or(tool_input_camel)
                .unwrap_or_else(|| Value::Object(Default::default()));
            let id = tool_use_id.or(tool_use_id_camel);
            (name, args, id)
        };

        let final_session_id = if is_agy_shape {
            conversation_id.or(session_id)
        } else {
            session_id.or(conversation_id)
        };

        let final_cwd = cwd
            .or(workspace_path)
            .or(workspace_paths_first)
            .map(PathBuf::from);

        let keep_resp = should_keep_tool_response(harness, &final_tool_name, self.raw_len);
        let mut needs_response_rescan = false;
        if !keep_resp {
            tool_response = Value::Null;
        } else if seen_resp_rank > mat_resp_rank {
            needs_response_rescan = true;
        }

        Ok(StreamingHookParsed {
            event: NormalizedEvent {
                harness,
                event,
                session_id: final_session_id,
                cwd: final_cwd,
                tool_name: final_tool_name,
                tool_args: final_tool_args,
                tool_use_id: final_tool_use_id,
                error,
                is_interrupt,
                tool_response,
            },
            is_remote,
            needs_response_rescan,
        })
    }

    fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Self::Value, E> {
        Ok(StreamingHookParsed {
            event: normalize_empty(self.harness_hint, self.explicit_event),
            is_remote: false,
            needs_response_rescan: false,
        })
    }
    fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<Self::Value, E> {
        Ok(StreamingHookParsed {
            event: normalize_empty(self.harness_hint, self.explicit_event),
            is_remote: false,
            needs_response_rescan: false,
        })
    }
    fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<Self::Value, E> {
        Ok(StreamingHookParsed {
            event: normalize_empty(self.harness_hint, self.explicit_event),
            is_remote: false,
            needs_response_rescan: false,
        })
    }
    fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Self::Value, E> {
        Ok(StreamingHookParsed {
            event: normalize_empty(self.harness_hint, self.explicit_event),
            is_remote: false,
            needs_response_rescan: false,
        })
    }
    fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<Self::Value, E> {
        Ok(StreamingHookParsed {
            event: normalize_empty(self.harness_hint, self.explicit_event),
            is_remote: false,
            needs_response_rescan: false,
        })
    }
    fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
        Ok(StreamingHookParsed {
            event: normalize_empty(self.harness_hint, self.explicit_event),
            is_remote: false,
            needs_response_rescan: false,
        })
    }
    fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
        Ok(StreamingHookParsed {
            event: normalize_empty(self.harness_hint, self.explicit_event),
            is_remote: false,
            needs_response_rescan: false,
        })
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(StreamingHookParsed {
            event: normalize_empty(self.harness_hint, self.explicit_event),
            is_remote: false,
            needs_response_rescan: false,
        })
    }
}

fn extract_response_only(trimmed: &str) -> Value {
    struct ResponseOnly;
    impl<'de> Deserialize<'de> for ResponseOnly {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            let _ = IgnoredAny::deserialize(deserializer)?;
            Ok(ResponseOnly)
        }
    }
    struct RespVisitor;
    impl<'de> Visitor<'de> for RespVisitor {
        type Value = Value;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a JSON map")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut rank: u8 = 0;
            let mut val = Value::Null;
            while let Some(key) = map.next_key::<Cow<'de, str>>()? {
                let r = match key.as_ref() {
                    "tool_response" => 3,
                    "tool_output" => 2,
                    "result" => 1,
                    _ => 0,
                };
                if r > 0 && r >= rank {
                    rank = r;
                    val = map.next_value::<Value>()?;
                } else {
                    let _ = map.next_value::<ResponseOnly>()?;
                }
            }
            Ok(val)
        }
    }
    let mut de = serde_json::Deserializer::from_str(trimmed);
    de.deserialize_map(RespVisitor).unwrap_or(Value::Null)
}

/// Zero-DOM streaming hook deserializer that ALSO extracts `tool_target_is_remote == Some(true)`.
/// Skips materializing multi-megabyte `tool_response` DOMs when downstream hooks never inspect them.
pub fn normalize_hook_bytes_with_codex_check(
    harness_hint: HarnessKind,
    explicit_event: &str,
    raw_stdin: &[u8],
) -> (NormalizedEvent, bool) {
    let decoded = decode_hook_stdin_str(raw_stdin);
    let trimmed = decoded.trim_matches('\u{feff}').trim();
    if trimmed.is_empty() {
        return (normalize_empty(harness_hint, explicit_event), false);
    }

    let mut de = serde_json::Deserializer::from_str(trimmed);
    let seed = StreamingHookSeed {
        harness_hint,
        explicit_event,
        raw_len: raw_stdin.len(),
    };
    match seed.deserialize(&mut de) {
        Ok(mut parsed) if de.end().is_ok() => {
            if parsed.needs_response_rescan {
                parsed.event.tool_response = extract_response_only(trimmed);
            }
            (parsed.event, parsed.is_remote)
        }
        _ => (normalize_empty(harness_hint, explicit_event), false),
    }
}

/// Zero-DOM streaming hook deserializer from raw stdin bytes (UTF-8, UTF-8 BOM, UTF-16LE/BE).
pub fn normalize_hook_bytes(
    harness_hint: HarnessKind,
    explicit_event: &str,
    raw_stdin: &[u8],
) -> NormalizedEvent {
    normalize_hook_bytes_with_codex_check(harness_hint, explicit_event, raw_stdin).0
}

pub fn is_read_tool(tool_name: &str) -> bool {
    let t = tool_name.trim();
    ["read", "read_file", "view_file", "cat_file"]
        .iter()
        .any(|cand| cand.len() == t.len() && t.eq_ignore_ascii_case(cand))
}

pub fn is_shell_tool(tool_name: &str) -> bool {
    let t = tool_name.trim();
    [
        "bash",
        "powershell",
        "pwsh",
        "shell",
        "run_command",
        "execute_command",
        "terminal",
    ]
    .iter()
    .any(|cand| cand.len() == t.len() && t.eq_ignore_ascii_case(cand))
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
    let t = tool_name.trim();
    [
        "write_file",
        "edit_file",
        "multi_edit",
        "write",
        "edit",
        "multiedit",
        "replace_in_file",
        "replace_file_content",
        "multi_replace_file_content",
        "search_replace",
        "create_file",
        "write_to_file",
        "apply_patch",
        "str_replace_editor",
        "str_replace_based_edit_tool",
        "file_edit",
        "patch_file",
    ]
    .iter()
    .any(|cand| cand.len() == t.len() && t.eq_ignore_ascii_case(cand))
}

fn extract_first_apply_patch_target(patch_text: &str) -> Option<String> {
    for line in patch_text.lines() {
        let l = line.trim_end_matches('\r');
        for prefix in ["*** Update File:", "*** Add File:", "*** Delete File:"] {
            if let Some(rest) = l.strip_prefix(prefix) {
                let target = rest.trim();
                if !target.is_empty() {
                    return Some(target.to_string());
                }
            }
        }
    }
    None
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
    for k in ["command", "patch", "input"] {
        if let Some(raw) = tool_args.get(k).and_then(Value::as_str) {
            if let Some(target) = extract_first_apply_patch_target(raw) {
                return Some(target);
            }
        }
    }
    if let Some(raw) = tool_args.as_str() {
        if let Some(target) = extract_first_apply_patch_target(raw) {
            return Some(target);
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
                HarnessKind::Claude | HarnessKind::Codex => json!({}),
            };
        }
        let msg = format!("[muninn] {}", self.reason);
        match harness {
            HarnessKind::Antigravity => json!({
                "decision": "deny",
                "reason": msg,
            }),
            // Codex ignores the entire verdict if duplicate top-level fields are present.
            HarnessKind::Claude | HarnessKind::Codex => json!({
                "hookSpecificOutput": {
                    "hookEventName": "PreToolUse",
                    "permissionDecision": "deny",
                    "permissionDecisionReason": msg,
                }
            }),
        }
    }

    pub fn into_hook_response(&self, harness: HarnessKind) -> HookResponse {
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
    let cap = match event {
        HookLifecycle::SessionStart => 3200,
        _ => 1200,
    };
    let capped: String = text.chars().take(cap).collect();
    match (harness, event) {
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
        HarnessKind::Claude | HarnessKind::Codex => json!({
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
        HarnessKind::Antigravity => json!({}),
        HarnessKind::Claude | HarnessKind::Codex => json!({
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
        HarnessKind::Antigravity => json!({}),
        HarnessKind::Claude | HarnessKind::Codex => json!({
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

const CANON_PATH_CACHE_CAP: usize = 4096;

#[cfg(unix)]
type CanonCacheKey = (PathBuf, u64, u64);

#[cfg(unix)]
static CANON_PATH_CACHE: LazyLock<Mutex<HashMap<CanonCacheKey, String>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn normalize_resolved_path_string(resolved: PathBuf) -> String {
    let lossy = resolved.to_string_lossy();
    let mut s = if lossy.contains('\\') {
        lossy.replace('\\', "/")
    } else {
        lossy.into_owned()
    };
    if s.starts_with("//?/") {
        s.drain(..4);
    }
    while s.len() > 1 && s.ends_with('/') && !s.ends_with(":/") {
        s.pop();
    }
    let bytes = s.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_uppercase() {
        s[..1].make_ascii_lowercase();
    }
    s
}

/// Canonical forward-slash normalized path across Windows / macOS / Linux.
pub fn canon_path(raw: impl AsRef<Path>) -> String {
    let p = raw.as_ref();

    #[cfg(unix)]
    let cache_key = {
        use std::os::unix::fs::MetadataExt;
        std::fs::symlink_metadata(p).ok().and_then(|meta| {
            (!meta.file_type().is_symlink()).then(|| (p.to_path_buf(), meta.dev(), meta.ino()))
        })
    };

    #[cfg(unix)]
    if let Some(ref key) = cache_key {
        if let Ok(guard) = CANON_PATH_CACHE.lock() {
            if let Some(cached) = guard.get(key) {
                return cached.clone();
            }
        }
    }

    let resolved = std::fs::canonicalize(p).unwrap_or_else(|_| {
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            env::current_dir()
                .unwrap_or_else(|_| PathBuf::from("."))
                .join(p)
        }
    });
    let normalized = normalize_resolved_path_string(resolved);

    #[cfg(unix)]
    if let Some(key) = cache_key {
        if let Ok(mut guard) = CANON_PATH_CACHE.lock() {
            if guard.len() >= CANON_PATH_CACHE_CAP {
                guard.clear();
            }
            guard.insert(key, normalized.clone());
        }
    }

    normalized
}

pub fn resolve_user_home() -> PathBuf {
    env::var("MUNINN_TEST_HOME")
        .or_else(|_| env::var("CM_TEST_HOME"))
        .or_else(|_| env::var("USERPROFILE"))
        .or_else(|_| env::var("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."))
}

pub fn resolve_muninn_home() -> PathBuf {
    for var in ["MUNINN_HOME", "CM_HOME"] {
        if let Ok(v) = env::var(var) {
            let t = v.trim();
            if !t.is_empty() {
                return PathBuf::from(t);
            }
        }
    }
    resolve_user_home().join(".muninn")
}

pub fn resolve_legacy_cm_home() -> PathBuf {
    resolve_user_home().join(".cm")
}

pub fn resolve_cm_home() -> PathBuf {
    resolve_muninn_home()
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use serde_json::json;

    use super::{normalize, HarnessKind, HookLifecycle};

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
    fn detect_harness_by_payload_shape_and_three_harness_capabilities() {
        // 1. AGY shape overrides CLI hint `Claude`
        let agy_via_claude = json!({
            "conversationId": "conv-1",
            "workspacePaths": ["/ws"],
            "hookEventName": "PreToolUse",
            "toolCall": { "id": "tc-1", "name": "edit_file", "args": { "Path": "/ws/a.ts" } }
        });
        let ev = normalize(HarnessKind::Claude, "PreToolUse", &agy_via_claude);
        assert_eq!(ev.harness, HarnessKind::Antigravity);

        // 2. Claude / Codex shapes respect CLI hint
        let codex_payload = json!({
            "session_id": "thr-1",
            "cwd": "/ws",
            "hook_event_name": "PostToolUse",
            "tool_name": "apply_patch",
            "tool_input": { "command": "*** Begin Patch\n*** End Patch" }
        });
        let ev_cx = normalize(HarnessKind::Codex, "", &codex_payload);
        assert_eq!(ev_cx.harness, HarnessKind::Codex);
        assert_eq!(ev_cx.session_id.as_deref(), Some("thr-1"));

        // 3. Dropped harnesses no longer parse
        assert_eq!(HarnessKind::parse("cursor"), None);
        assert_eq!(HarnessKind::parse("windsurf"), None);
        assert_eq!(HarnessKind::parse("grok"), None);
        assert_eq!(HarnessKind::parse("devin"), None);

        // 4. Capability table invariants for the 3 supported harnesses
        let claude_caps = HarnessKind::Claude.capabilities();
        assert!(claude_caps.can_block_before_edit);
        assert!(claude_caps.can_inject_after_edit);
        assert!(claude_caps.can_inject_session);
        assert!(claude_caps.can_capture_shell_failure);

        let codex_caps = HarnessKind::Codex.capabilities();
        assert!(codex_caps.can_block_before_edit);
        assert!(codex_caps.can_inject_after_edit);
        assert!(codex_caps.can_inject_session);
        assert!(!codex_caps.can_capture_shell_failure);

        let agy_caps = HarnessKind::Antigravity.capabilities();
        assert!(agy_caps.can_block_before_edit);
        assert!(!agy_caps.can_inject_after_edit);
        assert!(agy_caps.can_inject_session);
        assert!(agy_caps.can_capture_shell_failure);
    }

    #[test]
    fn extract_primary_file_path_supports_scalar_keys_and_apply_patch_headers() {
        use super::extract_primary_file_path;

        assert_eq!(
            extract_primary_file_path(&json!({ "file_path": "src/lib.rs" })),
            Some("src/lib.rs".to_string())
        );

        let update_patch = json!({
            "command": "*** Begin Patch\n*** Update File: src/app/page.tsx\n@@\n-old\n+new\n*** End Patch"
        });
        assert_eq!(
            extract_primary_file_path(&update_patch),
            Some("src/app/page.tsx".to_string())
        );

        let add_patch = json!({
            "patch": "*** Begin Patch\r\n*** Add File: crates/foo/src/main.rs\r\n+fn main() {}\r\n*** End Patch"
        });
        assert_eq!(
            extract_primary_file_path(&add_patch),
            Some("crates/foo/src/main.rs".to_string())
        );

        let delete_patch = json!({
            "input": "*** Begin Patch\n*** Delete File: obsolete/old.py\n*** End Patch"
        });
        assert_eq!(
            extract_primary_file_path(&delete_patch),
            Some("obsolete/old.py".to_string())
        );

        assert_eq!(
            extract_primary_file_path(&json!({ "command": "cargo test" })),
            None
        );
    }

    #[test]
    fn normalize_hook_bytes_matches_normalize_and_skips_2mb_non_shell_responses() {
        use super::{normalize_hook_bytes, normalize_hook_bytes_with_codex_check, normalize_owned};
        use serde_json::Value;

        // 1. Exact equivalence across Claude, Codex, and Antigravity small payloads + BOM + UTF-16LE/BE
        let samples = [
            (
                HarnessKind::Claude,
                "",
                json!({
                    "session_id": "sess-claude-1",
                    "cwd": "/repo/app",
                    "hook_event_name": "PostToolUse",
                    "tool_name": "Bash",
                    "tool_use_id": "toolu_01",
                    "tool_input": { "command": "cargo test" },
                    "tool_response": { "stdout": "ok", "stderr": "" },
                    "unknown_huge_extra": [1, 2, 3, { "nested": true }]
                }),
            ),
            (
                HarnessKind::Codex,
                "PostToolUse",
                json!({
                    "session_id": "sess-codex-1",
                    "cwd": "/repo/codex",
                    "tool_name": "apply_patch",
                    "tool_use_id": "call_cx_1",
                    "tool_target_is_remote": true,
                    "tool_input": { "command": "*** Begin Patch\n*** Update File: src/lib.rs\n*** End Patch" },
                    "tool_response": "Exit code: 0\nOutput:\nSuccess."
                }),
            ),
            (
                HarnessKind::Antigravity,
                "",
                json!({
                    "conversationId": "conv-agy-99",
                    "workspacePaths": ["/repo/agy", "/repo/secondary"],
                    "hookEventName": "PreToolUse",
                    "error": "",
                    "is_interrupt": false,
                    "toolCall": {
                        "id": "call_agy_99",
                        "name": "edit_file",
                        "args": { "Path": "/repo/agy/a.ts", "Target": "x", "Replacement": "y" }
                    },
                    "result": "edited ok"
                }),
            ),
        ];

        for (hint, explicit, val) in &samples {
            let expected = normalize(*hint, explicit, val);
            let raw = serde_json::to_vec(val).unwrap();
            let (actual, is_remote) = normalize_hook_bytes_with_codex_check(*hint, explicit, &raw);
            assert_eq!(actual, expected);
            assert_eq!(
                is_remote,
                val.get("tool_target_is_remote").and_then(Value::as_bool) == Some(true)
            );
            assert_eq!(normalize_owned(*hint, explicit, val.clone()), expected);

            // UTF-8 with BOM
            let mut bom = vec![0xEF, 0xBB, 0xBF];
            bom.extend_from_slice(&raw);
            assert_eq!(normalize_hook_bytes(*hint, explicit, &bom), expected);

            // UTF-16LE and UTF-16BE
            let text = String::from_utf8(raw).unwrap();
            let mut u16le = vec![0xFF, 0xFE];
            let mut u16be = vec![0xFE, 0xFF];
            for u in text.encode_utf16() {
                u16le.extend_from_slice(&u.to_le_bytes());
                u16be.extend_from_slice(&u.to_be_bytes());
            }
            assert_eq!(normalize_hook_bytes(*hint, explicit, &u16le), expected);
            assert_eq!(normalize_hook_bytes(*hint, explicit, &u16be), expected);
        }

        // 2. 2 MB PostToolUse Read / Edit payload on Claude & Antigravity skips 2 MB tool_response DOM!
        let big_body = "x".repeat(2 * 1024 * 1024);
        let claude_2mb = json!({
            "session_id": "s-big",
            "cwd": "/repo",
            "hook_event_name": "PostToolUse",
            "tool_name": "Read",
            "tool_input": { "file_path": "/repo/big.txt" },
            "tool_response": { "content": big_body }
        });
        let claude_bytes = serde_json::to_vec(&claude_2mb).unwrap();
        let ev_claude_big = normalize_hook_bytes(HarnessKind::Claude, "", &claude_bytes);
        assert_eq!(ev_claude_big.tool_name, "Read");
        assert_eq!(ev_claude_big.tool_args["file_path"], "/repo/big.txt");
        assert_eq!(
            ev_claude_big.tool_response,
            Value::Null,
            "2 MB Claude Read tool_response must not be materialized"
        );

        // Antigravity (`"result"` precedes `"toolCall"` alphabetically in serde_json!)
        let agy_2mb = json!({
            "conversationId": "c-big",
            "workspacePaths": ["/repo"],
            "hookEventName": "PostToolUse",
            "result": big_body,
            "toolCall": { "id": "tc-big", "name": "read_file", "args": { "Path": "/repo/big.txt" } }
        });
        let agy_bytes = serde_json::to_vec(&agy_2mb).unwrap();
        let ev_agy_big = normalize_hook_bytes(HarnessKind::Antigravity, "", &agy_bytes);
        assert_eq!(ev_agy_big.tool_name, "read_file");
        assert_eq!(
            ev_agy_big.tool_response,
            Value::Null,
            "2 MB Antigravity read_file result must not be materialized even when result precedes toolCall"
        );

        // 3. Large shell output (> 4 KB) on Antigravity (`"result"` precedes `"toolCall"`) IS preserved!
        let shell_out = format!("Command exited with code 1.\n\n{}", "e".repeat(8192));
        let agy_shell = json!({
            "conversationId": "c-sh",
            "workspacePaths": ["/repo"],
            "hookEventName": "PostToolUse",
            "result": shell_out,
            "toolCall": { "id": "tc-sh", "name": "run_command", "args": { "CommandLine": "cargo test" } }
        });
        let agy_sh_bytes = serde_json::to_vec(&agy_shell).unwrap();
        let ev_agy_sh = normalize_hook_bytes(HarnessKind::Antigravity, "", &agy_sh_bytes);
        assert_eq!(ev_agy_sh.tool_response.as_str(), Some(shell_out.as_str()));

        // 4. Large Codex `apply_patch` (> 4 KB) tool_response IS preserved!
        let codex_patch_resp = format!("Exit code: 0\nOutput:\n{}", "M a.rs\n".repeat(1000));
        let codex_big = json!({
            "session_id": "cx-big",
            "cwd": "/repo",
            "hook_event_name": "PostToolUse",
            "tool_name": "apply_patch",
            "tool_input": { "command": "*** Begin Patch\n*** Update File: a.rs\n*** End Patch" },
            "tool_response": codex_patch_resp
        });
        let ev_codex_big = normalize_hook_bytes(
            HarnessKind::Codex,
            "",
            &serde_json::to_vec(&codex_big).unwrap(),
        );
        assert_eq!(
            ev_codex_big.tool_response.as_str(),
            Some(codex_patch_resp.as_str())
        );
    }

    #[test]
    fn canon_path_metadata_cache_never_returns_stale_paths_on_recreate_or_symlink_swap() {
        use super::{canon_path, normalize_resolved_path_string};

        assert_eq!(
            normalize_resolved_path_string(PathBuf::from(r"\\?\C:\Repo\Sub\")),
            "c:/Repo/Sub"
        );
        assert_eq!(normalize_resolved_path_string(PathBuf::from(r"D:\")), "d:/");

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let base = std::env::temp_dir().join(format!(
                "muninn_canon_test_{}_{}",
                std::process::id(),
                1
            ));
            let _ = std::fs::remove_dir_all(&base);
            std::fs::create_dir_all(base.join("a")).unwrap();
            std::fs::create_dir_all(base.join("b")).unwrap();
            let fa = base.join("a/target.txt");
            let fb = base.join("b/target.txt");
            std::fs::write(&fa, "a").unwrap();
            std::fs::write(&fb, "b").unwrap();

            let ca1 = canon_path(&fa);
            let ca2 = canon_path(&fa);
            assert_eq!(ca1, ca2);
            assert!(ca1.ends_with("/a/target.txt"));

            // Replace regular file `fa` with a symlink pointing to `fb`: cache must NOT serve stale `a/target.txt`!
            std::fs::remove_file(&fa).unwrap();
            symlink(&fb, &fa).unwrap();
            let ca_sym = canon_path(&fa);
            assert!(
                ca_sym.ends_with("/b/target.txt"),
                "symlink swap must resolve to target: {ca_sym}"
            );

            let _ = std::fs::remove_dir_all(&base);
        }
    }
}
