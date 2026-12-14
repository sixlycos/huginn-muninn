#![forbid(unsafe_code)]

use std::path::Path;
use std::sync::OnceLock;

use muninn_protocol::{
    canon_path, extract_primary_file_path, is_file_mutation_tool, GateVerdict, NormalizedEvent,
};
use regex::Regex;
use serde_json::Value;

struct LocalSafetyPatterns {
    live_secret: Regex,
    pem_block: Regex,
    inline_credential: Regex,
    placeholder: Regex,
    root_wipe: Regex,
    remote_fetch: Regex,
    pipe_exec: Regex,
}

fn safety_patterns() -> &'static LocalSafetyPatterns {
    static PATS: OnceLock<LocalSafetyPatterns> = OnceLock::new();
    PATS.get_or_init(|| {
        let live_expr = concat!(
            r"(?:",
            r"\bsk", "_", r"live_[A-Za-z0-9]{20,}\b",
            r"|\brk", "_", r"live_[A-Za-z0-9]{20,}\b",
            r"|\bwh", "sec_", r"[A-Za-z0-9]{24,}\b",
            r"|\bAK", r"IA[0-9A-Z]{16}\b",
            r"|\bgh", r"p_[A-Za-z0-9]{30,}\b",
            r"|\bgithub_", r"pat_[A-Za-z0-9_]{36,}\b",
            r"|\bsk", "-ant-", r"api03-[A-Za-z0-9\-_]{32,}\b",
            r"|\bxox[baprs]-[A-Za-z0-9\-]{24,}\b",
            r")"
        );
        LocalSafetyPatterns {
            live_secret: Regex::new(live_expr).unwrap(),
            pem_block: Regex::new(concat!("-----BEGIN (?:RSA |EC |OPENSSH |PRIVATE )?PRIVATE", " KEY-----")).unwrap(),
            inline_credential: Regex::new(
                r#"(?i)(?:\b(?:admin|root)/[^\s,\)\]"';]{4,}|\b(?:password|passwd|pwd|api[_-]?key|secret[_-]?key)\s*[:=]\s*[^\s,\)\]"';]{4,})"#,
            )
            .unwrap(),
            placeholder: Regex::new(r"(?i)(example|placeholder|dummy|xxxx|000000|123456|your[_-]|redacted|replace[_-]me)").unwrap(),
            root_wipe: Regex::new(r"(?i)(?:\brm\s+-[^\n]*r[^\n]*f[^\n]*\s+(?:/\s*$|/\*\s*$|[a-z]:[/\\]\s*$)|\bformat\s+[a-z]:|\bdiskpart\b)").unwrap(),
            remote_fetch: Regex::new(r"(?i)\b(curl|wget|irm|iwr|invoke-restmethod|invoke-webrequest)\b[^\n]*https?://").unwrap(),
            pipe_exec: Regex::new(r"(?i)\|\s*(sh|bash|zsh|cmd|pwsh|powershell|iex|invoke-expression|python[0-9.]*|node)\b").unwrap(),
        }
    })
}

pub fn is_env_secret_file(path_str: &str) -> bool {
    let low = path_str.replace('\\', "/").to_ascii_lowercase();
    let fname = low.rsplit('/').next().unwrap_or(&low);
    fname == ".env"
        || fname.starts_with(".env.")
        || fname == ".dev.vars"
        || low.ends_with(".pem")
        || low.ends_with(".key")
}

pub fn find_live_secret_line(text: &str) -> Option<(usize, &'static str)> {
    if text.len() < 20 {
        return None;
    }
    let p = safety_patterns();
    if let Some(m) = p.pem_block.find(text) {
        let ln = text[..m.start()].bytes().filter(|&b| b == b'\n').count() + 1;
        return Some((ln, "PEM private key"));
    }
    for m in p.live_secret.find_iter(text) {
        if !p.placeholder.is_match(m.as_str()) {
            let ln = text[..m.start()].bytes().filter(|&b| b == b'\n').count() + 1;
            return Some((ln, "live API token"));
        }
    }
    None
}

/// Storage must reject a whole file even when only one credential would be redacted.
pub fn contains_secret(text: &str) -> bool {
    let p = safety_patterns();
    find_live_secret_line(text).is_some()
        || p.inline_credential
            .find_iter(text)
            .any(|m| !p.placeholder.is_match(m.as_str()))
}

pub fn scrub_secrets(text: &str) -> String {
    let p = safety_patterns();
    let s1 = p.live_secret.replace_all(text, "[REDACTED_SECRET]");
    let s2 = p.pem_block.replace_all(&s1, "[REDACTED_PRIVATE_KEY]");
    p.inline_credential
        .replace_all(&s2, |caps: &regex::Captures<'_>| {
            let matched = caps.get(0).map(|m| m.as_str()).unwrap_or("");
            if p.placeholder.is_match(matched) {
                matched.to_string()
            } else {
                "[REDACTED_CREDENTIAL]".to_string()
            }
        })
        .into_owned()
}

pub fn extract_written_text(args: &Value) -> String {
    let mut parts = Vec::new();
    for k in [
        "Content",
        "content",
        "contents",
        "Replacement",
        "new_string",
        "new_str",
        "command",
    ] {
        if let Some(s) = args.get(k).and_then(Value::as_str) {
            parts.push(s);
        }
    }
    if let Some(edits) = args
        .get("Edits")
        .or_else(|| args.get("edits"))
        .and_then(Value::as_array)
    {
        for it in edits {
            if let Some(s) = it
                .get("Replacement")
                .or_else(|| it.get("new_string"))
                .and_then(Value::as_str)
            {
                parts.push(s);
            }
        }
    }
    parts.join("\n")
}

/// Non-nanny, sovereign local safety check:
/// - **NEVER intercepts `git push`, `ssh`, `gh`, `wrangler`, or any remote user workflow!**
/// - **NEVER nags on local pipes (`| python`, `| node`, `| powershell`).**
/// - Only blocks: 1) live secret written into non-.env source file, 2) root drive wipe, 3) remote `curl/irm https://... | sh/iex`.
pub fn evaluate_local_safety(ev: &NormalizedEvent) -> GateVerdict {
    let tl = ev.tool_name.to_ascii_lowercase();
    let args = &ev.tool_args;

    if is_file_mutation_tool(&ev.tool_name) {
        if let Some(fp) = extract_primary_file_path(args) {
            let cp = canon_path(&fp);
            if !is_env_secret_file(&cp) {
                let text = extract_written_text(args);
                if let Some((_, kind)) = find_live_secret_line(&text) {
                    let fname = Path::new(&fp)
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or(&fp);
                    return GateVerdict::deny(
                        "live_secret_in_source",
                        format!("Blocked writing {kind} directly into `{fname}`. Store secrets in `.env`."),
                    );
                }
            }
        }
        return GateVerdict::allow();
    }

    if matches!(
        tl.as_str(),
        "run_command"
            | "bash"
            | "powershell"
            | "run_terminal_command"
            | "shell"
            | "execute_command"
            | "terminal"
    ) {
        let cmd = ["CommandLine", "command", "cmd", "script"]
            .iter()
            .find_map(|k| args.get(*k).and_then(Value::as_str))
            .unwrap_or("");
        if cmd.is_empty() {
            return GateVerdict::allow();
        }
        let p = safety_patterns();
        if p.root_wipe.is_match(cmd) {
            return GateVerdict::deny(
                "catastrophic_root_wipe",
                "Blocked catastrophic root/drive wipe command.",
            );
        }
        if p.remote_fetch.is_match(cmd) && p.pipe_exec.is_match(cmd) {
            return GateVerdict::deny(
                "remote_pipe_exec",
                "Blocked piping remote URL directly into an interpreter (`curl/irm ... | sh/iex`). Download and inspect first.",
            );
        }
    }

    GateVerdict::allow()
}
