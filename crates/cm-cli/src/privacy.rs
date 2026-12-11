#![forbid(unsafe_code)]

use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::process::Command;

use anyhow::Result;
use regex::Regex;
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct PrivacyFinding {
    pub file: String,
    pub line: usize,
    pub rule: String,
    pub snippet: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct PrivacyAuditReport {
    pub ok: bool,
    pub scanned_files: usize,
    pub findings: Vec<PrivacyFinding>,
}

fn is_safe_placeholder_user(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "you"
            | "yourname"
            | "your-name"
            | "your_user"
            | "username"
            | "user"
            | "alice"
            | "bob"
            | "dev"
            | "developer"
            | "runner"
            | "admin"
            | "example"
            | "test"
            | "public"
            | "default"
    )
}

fn is_binary_or_skipped(rel: &str) -> bool {
    let low = rel.to_ascii_lowercase();
    for ext in [
        ".png", ".jpg", ".jpeg", ".webp", ".gif", ".ico", ".pdf", ".woff", ".woff2", ".ttf",
        ".eot", ".exe", ".dll", ".so", ".dylib", ".zip", ".tar", ".gz", ".lock",
    ] {
        if low.ends_with(ext) {
            return true;
        }
    }
    false
}

fn collect_repo_files(repo_root: &Path, staged_only: bool) -> Vec<String> {
    let args: &[&str] = if staged_only {
        &["diff", "--cached", "--name-only", "--diff-filter=ACMR"]
    } else {
        &["ls-files"]
    };
    let Ok(out) = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(args)
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let mut seen = HashSet::new();
    let mut files = Vec::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let rel = line.trim().trim_matches('"').replace('\\', "/");
        if !rel.is_empty() && !is_binary_or_skipped(&rel) && seen.insert(rel.clone()) {
            files.push(rel);
        }
    }
    files
}

/// Scan tracked (or `--staged`) repository files for leaked personal machine paths,
/// hostnames, PEM private keys, and live API secrets (`0` Python required).
pub fn run_privacy_audit(repo_root: &Path, staged_only: bool) -> Result<PrivacyAuditReport> {
    let files = collect_repo_files(repo_root, staged_only);

    let mac_home_re = Regex::new(r"/Users/([A-Za-z0-9._-]{2,32})[/\\]")?;
    let win_home_re = Regex::new(r"(?i)[A-Z]:[/\\]Users[/\\]([A-Za-z0-9._-]{2,32})[/\\]")?;
    let win_drive_re = Regex::new(r"(?i)\b([D-Z]):[/\\]([A-Za-z0-9_.-]{2,40})")?;
    let hostname_re = Regex::new(r"\b(?:DESKTOP|LAPTOP|WIN)-[A-Z0-9]{5,16}\b")?;

    // Construct live secret patterns via concat! so our own source never looks like a secret
    let secret_rules: Vec<(&str, Regex)> = vec![
        (
            "openai-api-key",
            Regex::new(&format!(
                r"\b{}[A-Za-z0-9_-]{{20,}}",
                concat!("sk-", "proj-")
            ))?,
        ),
        (
            "anthropic-api-key",
            Regex::new(&format!(
                r"\b{}[A-Za-z0-9_-]{{20,}}",
                concat!("sk-", "ant-")
            ))?,
        ),
        (
            "github-pat",
            Regex::new(&format!(
                r"\b(?:{}|{}|{})[A-Za-z0-9_]{{24,}}",
                concat!("gh", "p_"),
                concat!("github_", "pat_"),
                concat!("gh", "s_")
            ))?,
        ),
        (
            "aws-access-key",
            Regex::new(&format!(r"\b{}[0-9A-Z]{{16}}\b", concat!("AK", "IA")))?,
        ),
        (
            "stripe-live-secret",
            Regex::new(&format!(
                r"\b(?:{}|{})[A-Za-z0-9]{{20,}}",
                concat!("sk_", "live_"),
                concat!("rk_", "live_")
            ))?,
        ),
        (
            "slack-token",
            Regex::new(&format!(
                r"\b{}[abprs]-[A-Za-z0-9-]{{20,}}",
                concat!("xo", "x")
            ))?,
        ),
        (
            "pem-private-key",
            Regex::new(&format!(
                r"{}[A-Z ]*{}",
                concat!("-----", "BEGIN "),
                concat!("PRIVATE ", "KEY-----")
            ))?,
        ),
        (
            "orca-pairing-token",
            Regex::new(&format!(
                r"\b{}[A-Za-z0-9+/=_-]{{16,}}",
                concat!("orca", "1:")
            ))?,
        ),
    ];

    let mut findings = Vec::new();
    let mut scanned = 0usize;

    for rel in &files {
        let full = repo_root.join(rel);
        let Ok(meta) = fs::metadata(&full) else {
            continue;
        };
        if !meta.is_file() || meta.len() > 2 * 1024 * 1024 {
            continue;
        }
        let Ok(content) = fs::read_to_string(&full) else {
            continue;
        };
        scanned += 1;

        for (idx, line) in content.lines().enumerate() {
            let line_no = idx + 1;

            for cap in mac_home_re.captures_iter(line) {
                let user = &cap[1];
                if !is_safe_placeholder_user(user) {
                    findings.push(PrivacyFinding {
                        file: rel.clone(),
                        line: line_no,
                        rule: "personal-macos-home-path".to_string(),
                        snippet: format!("/Users/{user}/..."),
                    });
                }
            }

            for cap in win_home_re.captures_iter(line) {
                let user = &cap[1];
                if !is_safe_placeholder_user(user) {
                    findings.push(PrivacyFinding {
                        file: rel.clone(),
                        line: line_no,
                        rule: "personal-windows-home-path".to_string(),
                        snippet: format!("C:\\Users\\{user}\\..."),
                    });
                }
            }

            for cap in win_drive_re.captures_iter(line) {
                let folder = cap[2].to_ascii_lowercase();
                if !matches!(
                    folder.as_str(),
                    "projects" | "workspace" | "repo" | "code" | "app" | "example"
                ) {
                    findings.push(PrivacyFinding {
                        file: rel.clone(),
                        line: line_no,
                        rule: "personal-windows-drive-path".to_string(),
                        snippet: format!("{}:\\{}...", &cap[1], &cap[2]),
                    });
                }
            }

            if let Some(m) = hostname_re.find(line) {
                findings.push(PrivacyFinding {
                    file: rel.clone(),
                    line: line_no,
                    rule: "machine-hostname".to_string(),
                    snippet: m.as_str().to_string(),
                });
            }

            for (rule_id, re) in &secret_rules {
                if re.is_match(line) {
                    findings.push(PrivacyFinding {
                        file: rel.clone(),
                        line: line_no,
                        rule: (*rule_id).to_string(),
                        snippet: "[REDACTED SECRET MATCH]".to_string(),
                    });
                }
            }
        }
    }

    Ok(PrivacyAuditReport {
        ok: findings.is_empty(),
        scanned_files: scanned,
        findings,
    })
}

#[cfg(test)]
mod tests {
    use std::process::Command;
    use tempfile::TempDir;

    use super::run_privacy_audit;

    #[test]
    fn catches_personal_paths_and_secrets_while_allowing_doc_placeholders() {
        let repo = TempDir::new().unwrap();
        let root = repo.path();

        Command::new("git")
            .args(["init"])
            .current_dir(root)
            .output()
            .unwrap();
        std::fs::write(
            root.join("README.md"),
            "Example paths: `/Users/you/.cm/rules.toml` and `C:\\Users\\you\\.cm\\rules.toml`\n",
        )
        .unwrap();
        Command::new("git")
            .args(["add", "README.md"])
            .current_dir(root)
            .output()
            .unwrap();

        let clean = run_privacy_audit(root, false).unwrap();
        assert!(
            clean.ok,
            "Safe doc placeholders must pass: {:?}",
            clean.findings
        );

        let leaked_tok = format!(
            "{}{}",
            concat!("gh", "p_"),
            "ABCDEFGHIJKLMNOPQRSTUVWXYZ123456"
        );
        std::fs::write(
            root.join("leak.txt"),
            format!("token = {leaked_tok}\npath = C:\\Users\\Administrator\\secret.txt\n"),
        )
        .unwrap();
        Command::new("git")
            .args(["add", "leak.txt"])
            .current_dir(root)
            .output()
            .unwrap();

        let dirty = run_privacy_audit(root, false).unwrap();
        assert!(!dirty.ok);
        assert!(dirty.findings.iter().any(|f| f.rule == "github-pat"));
        assert!(dirty
            .findings
            .iter()
            .any(|f| f.rule == "personal-windows-home-path"));
    }
}
