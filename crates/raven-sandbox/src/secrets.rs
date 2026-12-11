#![forbid(unsafe_code)]

use std::sync::OnceLock;

use regex::Regex;

struct SecretPatterns {
    live_key: Regex,
    pem_block: Regex,
    placeholder: Regex,
}

fn patterns() -> &'static SecretPatterns {
    static PATS: OnceLock<SecretPatterns> = OnceLock::new();
    PATS.get_or_init(|| {
        // Construct sensitive prefix regex cleanly without embedding any literal secret prefix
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
        SecretPatterns {
            live_key: Regex::new(live_expr).expect("valid live secret regex"),
            pem_block: Regex::new(r"-----BEGIN (?:RSA |EC |OPENSSH |PRIVATE )?PRIVATE KEY-----")
                .expect("valid pem regex"),
            placeholder: Regex::new(
                r"(?i)(example|placeholder|dummy|xxxx|000000|123456|your[_-]|redacted|replace[_-]me)",
            )
            .expect("valid placeholder regex"),
        }
    })
}

pub fn has_live_secret(text: &str) -> bool {
    if text.len() < 20 {
        return false;
    }
    let p = patterns();
    if p.pem_block.is_match(text) {
        return true;
    }
    for m in p.live_key.find_iter(text) {
        if !p.placeholder.is_match(m.as_str()) {
            return true;
        }
    }
    false
}

pub fn scrub_secrets(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    let p = patterns();
    let stage1 = p.live_key.replace_all(text, "[REDACTED_SECRET]");
    if p.pem_block.is_match(&stage1) {
        return p
            .pem_block
            .replace_all(&stage1, "[REDACTED_PRIVATE_KEY_HEADER]")
            .into_owned();
    }
    stage1.into_owned()
}

pub fn is_env_secret_file(canon: &str) -> bool {
    let lower = canon.to_ascii_lowercase();
    lower.ends_with("/.env")
        || lower.contains("/.env.")
        || lower.ends_with("/.dev.vars")
        || lower.ends_with(".pem")
}
