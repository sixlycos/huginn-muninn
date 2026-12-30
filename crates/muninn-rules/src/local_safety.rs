#![forbid(unsafe_code)]

use std::path::Path;
use std::sync::{LazyLock, OnceLock};

use aho_corasick::AhoCorasick;
use muninn_protocol::{
    canon_path, cortex::shell_words_split, extract_primary_file_path, is_file_mutation_tool,
    GateVerdict, NormalizedEvent,
};
use regex::Regex;
use serde_json::Value;

/// Fast SIMD literal prefilter covering 100% of `pem_block` and `live_secret` branches.
static LIVE_SECRET_PREFILTER: LazyLock<AhoCorasick> = LazyLock::new(|| {
    let prefixes = [
        concat!("-----", "BEGIN "),
        concat!("sk", "_live_"),
        concat!("rk", "_live_"),
        concat!("wh", "sec_"),
        concat!("AK", "IA"),
        concat!("gh", "p_"),
        concat!("github_", "pat_"),
        concat!("sk", "-ant-", "api03-"),
        "xoxb-",
        "xoxa-",
        "xoxp-",
        "xoxr-",
        "xoxs-",
    ];
    AhoCorasick::new(prefixes).expect("valid live secret AhoCorasick patterns")
});

/// Case-insensitive SIMD prefilter covering 100% of `pem_block`, `live_secret`, AND `inline_credential`.
static ALL_SECRET_PREFILTER: LazyLock<AhoCorasick> = LazyLock::new(|| {
    let prefixes = [
        concat!("-----", "BEGIN "),
        concat!("sk", "_live_"),
        concat!("rk", "_live_"),
        concat!("wh", "sec_"),
        concat!("AK", "IA"),
        concat!("gh", "p_"),
        concat!("github_", "pat_"),
        concat!("sk", "-ant-", "api03-"),
        "xoxb-",
        "xoxa-",
        "xoxp-",
        "xoxr-",
        "xoxs-",
        "://admin:",
        "://root:",
        "password",
        "passwd",
        "pwd",
        "apikey",
        "api_key",
        "api-key",
        "secretkey",
        "secret_key",
        "secret-key",
    ];
    AhoCorasick::builder()
        .ascii_case_insensitive(true)
        .build(prefixes)
        .expect("valid all-secret AhoCorasick patterns")
});

struct LocalSafetyPatterns {
    live_secret: Regex,
    pem_block: Regex,
    inline_credential: Regex,
    placeholder: Regex,
    drive_format: Regex,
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
                r#"(?i)(?:://(?:admin|root):[^\s/@,\)\]"';]{4,}@|\b(?:password|passwd|pwd|api[_-]?key|secret[_-]?key)\s*[:=]\s*[^\s,\)\]"';]{4,})"#,
            )
            .unwrap(),
            placeholder: Regex::new(r"(?i)(example|placeholder|dummy|xxxx|000000|123456|your[_-]|redacted|replace[_-]me)").unwrap(),
            drive_format: Regex::new(r"(?i)(?:\bformat\s+[a-z]:|\bdiskpart\b)").unwrap(),
            remote_fetch: Regex::new(r"(?i)\b(curl|wget|irm|iwr|invoke-restmethod|invoke-webrequest)\b[^\n]*https?://").unwrap(),
            pipe_exec: Regex::new(r"(?i)\|\s*(sh|bash|zsh|cmd|pwsh|powershell|iex|invoke-expression|python[0-9.]*|node)\b").unwrap(),
        }
    })
}

fn is_root_target(arg: &str) -> bool {
    let t = arg.trim();
    if t.is_empty() {
        return false;
    }
    if t.bytes().all(|b| b == b'/') {
        return true;
    }
    if t.starts_with('/') && t.trim_start_matches('/') == "*" {
        return true;
    }
    let bytes = t.as_bytes();
    if bytes.len() == 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\')
    {
        return true;
    }
    if bytes.len() == 4
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\')
        && bytes[3] == b'*'
    {
        return true;
    }
    false
}

fn is_catastrophic_root_wipe(cmd: &str) -> bool {
    let p = safety_patterns();
    if p.drive_format.is_match(cmd) {
        return true;
    }
    for seg in cmd.split([';', '|', '&', '\n', '\r', '(', ')', '`']) {
        let words = shell_words_split(seg.trim());
        if words.is_empty() {
            continue;
        }
        let mut idx = 0;
        while idx < words.len() {
            let w = words[idx].as_str();
            if matches!(w, "sudo" | "env" | "command" | "nohup") {
                idx += 1;
                continue;
            }
            if w.starts_with('-') && idx > 0 {
                // e.g. `sudo -n rm -rf /`
                idx += 1;
                continue;
            }
            if let Some((k, _)) = w.split_once('=') {
                if !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                    idx += 1;
                    continue;
                }
            }
            break;
        }
        let Some(prog) = words.get(idx) else {
            continue;
        };
        let base = prog.rsplit(['/', '\\']).next().unwrap_or(prog.as_str());
        if !base.eq_ignore_ascii_case("rm") && !base.eq_ignore_ascii_case("rm.exe") {
            continue;
        }
        let mut has_recursive = false;
        let mut end_of_flags = false;
        let mut targets_root = false;
        for arg in &words[idx + 1..] {
            if !end_of_flags {
                if arg == "--" {
                    end_of_flags = true;
                    continue;
                }
                if arg.starts_with("--") {
                    if arg.eq_ignore_ascii_case("--recursive") {
                        has_recursive = true;
                    }
                    continue;
                }
                if arg.starts_with('-') && arg.len() > 1 {
                    if arg[1..].chars().any(|c| matches!(c, 'r' | 'R')) {
                        has_recursive = true;
                    }
                    continue;
                }
            }
            if is_root_target(arg) {
                targets_root = true;
            }
        }
        if has_recursive && targets_root {
            return true;
        }
    }
    false
}

pub fn is_env_secret_file(path_str: &str) -> bool {
    let low = path_str.replace('\\', "/").to_ascii_lowercase();
    let fname = low.rsplit('/').next().unwrap_or(&low);
    if fname.ends_with(".example")
        || fname.ends_with(".sample")
        || fname.ends_with(".template")
        || fname.ends_with(".dist")
    {
        return false;
    }
    fname == ".env"
        || fname.starts_with(".env.")
        || fname == ".dev.vars"
        || fname.starts_with(".dev.vars.")
        || low.ends_with(".pem")
        || low.ends_with(".key")
}

pub fn find_live_secret_line(text: &str) -> Option<(usize, &'static str)> {
    if text.len() < 20 || !LIVE_SECRET_PREFILTER.is_match(text) {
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
    if text.len() < 8 || !ALL_SECRET_PREFILTER.is_match(text) {
        return false;
    }
    let p = safety_patterns();
    find_live_secret_line(text).is_some()
        || p.inline_credential
            .find_iter(text)
            .any(|m| !p.placeholder.is_match(m.as_str()))
}

pub fn scrub_secrets(text: &str) -> String {
    if text.len() < 8 || !ALL_SECRET_PREFILTER.is_match(text) {
        return text.to_string();
    }
    let p = safety_patterns();
    let s1 = p
        .live_secret
        .replace_all(text, |caps: &regex::Captures<'_>| {
            let matched = caps.get(0).map(|m| m.as_str()).unwrap_or("");
            if p.placeholder.is_match(matched) {
                matched.to_string()
            } else {
                "[REDACTED_SECRET]".to_string()
            }
        });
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

fn any_written_text_slice<'a>(args: &'a Value, mut pred: impl FnMut(&'a str) -> bool) -> bool {
    if let Some(s) = args.as_str() {
        return pred(s);
    }
    for k in [
        "Content",
        "content",
        "contents",
        "Replacement",
        "new_string",
        "new_str",
        "command",
        "patch",
        "input",
    ] {
        if let Some(s) = args.get(k).and_then(Value::as_str) {
            if pred(s) {
                return true;
            }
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
                if pred(s) {
                    return true;
                }
            }
        }
    }
    false
}

pub fn extract_written_text(args: &Value) -> String {
    if let Some(s) = args.as_str() {
        return s.to_string();
    }
    let mut parts = Vec::new();
    let _ = any_written_text_slice(args, |s| {
        parts.push(s);
        false
    });
    parts.join("\n")
}

fn is_safety_shell_tool(tool_name: &str) -> bool {
    let t = tool_name.trim();
    [
        "run_command",
        "bash",
        "powershell",
        "run_terminal_command",
        "shell",
        "execute_command",
        "terminal",
    ]
    .iter()
    .any(|cand| cand.len() == t.len() && t.eq_ignore_ascii_case(cand))
}

/// Non-nanny, sovereign local safety check:
/// - **NEVER intercepts `git push`, `ssh`, `gh`, `wrangler`, or any remote user workflow!**
/// - **NEVER nags on local pipes (`| python`, `| node`, `| powershell`).**
/// - Only blocks: 1) live secret written into non-.env source file, 2) root drive wipe, 3) remote `curl/irm https://... | sh/iex`.
pub fn evaluate_local_safety(ev: &NormalizedEvent) -> GateVerdict {
    let args = &ev.tool_args;

    if is_file_mutation_tool(&ev.tool_name) {
        // Scan raw JSON string slices directly with SIMD Aho-Corasick BEFORE allocating `parts.join` or calling `canon_path`!
        let has_candidate =
            any_written_text_slice(args, |s| s.len() >= 20 && LIVE_SECRET_PREFILTER.is_match(s));
        if !has_candidate {
            return GateVerdict::allow();
        }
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

    if is_safety_shell_tool(&ev.tool_name) {
        let cmd = ["CommandLine", "command", "cmd", "script"]
            .iter()
            .find_map(|k| args.get(*k).and_then(Value::as_str))
            .unwrap_or("");
        if cmd.is_empty() {
            return GateVerdict::allow();
        }
        let p = safety_patterns();
        if is_catastrophic_root_wipe(cmd) {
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

#[cfg(test)]
mod tests {
    use muninn_protocol::{normalize, GateAction, HarnessKind};
    use serde_json::json;

    use super::{
        contains_secret, evaluate_local_safety, find_live_secret_line, is_env_secret_file,
        scrub_secrets,
    };

    #[test]
    fn inline_credential_never_mangles_admin_or_root_code_paths() {
        for safe_path in [
            "import Dashboard from 'src/admin/dashboard.tsx';",
            "fetch('/api/admin/users')",
            "See docs/root/index.md and admin/settings.ts",
        ] {
            assert!(
                !contains_secret(safe_path),
                "Normal path must NOT be flagged as secret: {safe_path}"
            );
            assert_eq!(scrub_secrets(safe_path), safe_path);
        }

        let url_cred = "postgres://admin:RealProdPass9876@db.internal:5432/app";
        assert!(contains_secret(url_cred));
        assert!(scrub_secrets(url_cred).contains("[REDACTED_CREDENTIAL]"));
        assert!(!scrub_secrets(url_cred).contains("RealProdPass9876"));
    }

    #[test]
    fn root_wipe_blocks_all_flag_permutations_and_allows_normal_rm() {
        for bad in [
            "rm -rf /",
            "rm -fr /",
            "rm -r -f /",
            "rm -f -r /",
            "rm --recursive --force /",
            "rm --force --recursive /",
            "rm -rf / --no-preserve-root",
            "rm -rf --no-preserve-root /",
            "rm -fr /*",
            "sudo rm -fr -- /",
            "echo ok && rm -fr /",
        ] {
            let ev = normalize(
                HarnessKind::Claude,
                "PreToolUse",
                &json!({ "tool_name": "Bash", "tool_input": { "command": bad } }),
            );
            let verdict = evaluate_local_safety(&ev);
            assert_eq!(
                verdict.action,
                GateAction::Deny,
                "Must block catastrophic root wipe: {bad}"
            );
            assert_eq!(verdict.rule_id, "catastrophic_root_wipe");
        }

        for safe in [
            "rm -rf ./dist target/",
            "rm -fr /tmp/muninn-test-dir",
            "rm -r -f /var/tmp/cache/*",
        ] {
            let ev = normalize(
                HarnessKind::Claude,
                "PreToolUse",
                &json!({ "tool_name": "Bash", "tool_input": { "command": safe } }),
            );
            assert_eq!(
                evaluate_local_safety(&ev).action,
                GateAction::Allow,
                "Must allow non-root rm: {safe}"
            );
        }
    }

    #[test]
    fn env_templates_are_not_exempt_and_placeholder_live_secrets_stay_consistent() {
        assert!(is_env_secret_file(".env"));
        assert!(is_env_secret_file(".env.local"));
        assert!(is_env_secret_file(".dev.vars"));
        assert!(!is_env_secret_file(".env.example"));
        assert!(!is_env_secret_file(".env.sample"));
        assert!(!is_env_secret_file(".env.template"));
        assert!(!is_env_secret_file(".env.dist"));

        let fake_live = concat!("sk", "_live_", "AbCdEfGhIjKlMnOpQrStUvWxYz99");
        let placeholder_live = concat!("sk", "_live_", "example1234567890abcdef12345");

        // Placeholder live token is exempt across find_live_secret_line, contains_secret, AND scrub_secrets
        assert!(find_live_secret_line(placeholder_live).is_none());
        assert!(!contains_secret(placeholder_live));
        assert_eq!(scrub_secrets(placeholder_live), placeholder_live);

        // Real-shaped live token is blocked when written to `.env.example` or via `apply_patch`, but allowed in `.env`
        for (tool, args, expected) in [
            (
                "write_file",
                json!({ "Path": ".env.example", "Content": format!("KEY={fake_live}\n") }),
                GateAction::Deny,
            ),
            (
                "apply_patch",
                json!({ "command": format!("*** Begin Patch\n*** Add File: src/key.ts\n+export const K = \"{fake_live}\";\n*** End Patch") }),
                GateAction::Deny,
            ),
            (
                "write_file",
                json!({ "Path": ".env.local", "Content": format!("KEY={fake_live}\n") }),
                GateAction::Allow,
            ),
        ] {
            let ev = normalize(
                HarnessKind::Codex,
                "PreToolUse",
                &json!({ "tool_name": tool, "tool_input": args }),
            );
            assert_eq!(evaluate_local_safety(&ev).action, expected, "tool={tool}");
        }
    }

    #[test]
    fn aho_corasick_prefilter_covers_every_pem_and_live_secret_branch() {
        let samples = [
            (
                format!(
                    "{}{}{}",
                    concat!("-----", "BEGIN "),
                    "OPENSSH PRIVATE",
                    concat!(" KEY", "-----")
                ),
                "PEM private key",
            ),
            (
                format!("{}{}", concat!("sk", "_live_"), "AbCdEfGhIjKlMnOpQrSt12"),
                "live API token",
            ),
            (
                format!("{}{}", concat!("rk", "_live_"), "AbCdEfGhIjKlMnOpQrSt12"),
                "live API token",
            ),
            (
                format!("{}{}", concat!("wh", "sec_"), "AbCdEfGhIjKlMnOpQrStUvWx12"),
                "live API token",
            ),
            (
                format!("{}{}", concat!("AK", "IA"), "IOSFODNN7REALKEY"),
                "live API token",
            ),
            (
                format!(
                    "{}{}",
                    concat!("gh", "p_"),
                    "AbCdEfGhIjKlMnOpQrStUvWxYz987654"
                ),
                "live API token",
            ),
            (
                format!(
                    "{}{}",
                    concat!("github_", "pat_"),
                    "11ABCDEFG9876543210abcdefABCDEFG98765432"
                ),
                "live API token",
            ),
            (
                format!(
                    "{}{}",
                    concat!("sk", "-ant-", "api03-"),
                    "AbCdEfGhIjKlMnOpQrStUvWxYz98765432"
                ),
                "live API token",
            ),
            (
                format!("{}{}", "xoxb-", "987654321098-AbCdEfGhIjKlMnOpQr"),
                "live API token",
            ),
            (
                format!("{}{}", "xoxa-", "987654321098-AbCdEfGhIjKlMnOpQr"),
                "live API token",
            ),
            (
                format!("{}{}", "xoxp-", "987654321098-AbCdEfGhIjKlMnOpQr"),
                "live API token",
            ),
            (
                format!("{}{}", "xoxr-", "987654321098-AbCdEfGhIjKlMnOpQr"),
                "live API token",
            ),
            (
                format!("{}{}", "xoxs-", "987654321098-AbCdEfGhIjKlMnOpQr"),
                "live API token",
            ),
        ];

        for (secret, expected_kind) in &samples {
            let src = format!("const safe = 1;\nconst bad = \"{secret}\";\n");
            assert_eq!(find_live_secret_line(&src), Some((2, *expected_kind)));
            assert!(contains_secret(&src));

            let ev = normalize(
                HarnessKind::Antigravity,
                "PreToolUse",
                &json!({
                    "conversationId": "c1",
                    "workspacePaths": ["/ws"],
                    "toolCall": {
                        "id": "tc1",
                        "name": "edit_file",
                        "args": {
                            "Path": "src/config.ts",
                            "Edits": [{ "Target": "a", "Replacement": src }]
                        }
                    }
                }),
            );
            assert_eq!(evaluate_local_safety(&ev).action, GateAction::Deny);
        }
    }
}
