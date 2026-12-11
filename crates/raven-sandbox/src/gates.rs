#![forbid(unsafe_code)]

use std::path::Path;
use std::sync::OnceLock;

use raven_protocol::{canon_path, resolve_raven_home, GateVerdict};
use regex::Regex;
use serde::Deserialize;
use serde_json::Value;

use crate::secrets::{has_live_secret, is_env_secret_file};
use crate::worktree_tx::is_inside_active_sandbox;

#[derive(Debug, Default, Deserialize)]
pub struct UserPolicy {
    #[serde(default)]
    pub protected_private_dirs: Vec<String>,
    #[serde(default)]
    pub blocked_ports: Vec<u16>,
    #[serde(default)]
    pub forbidden_domains: Vec<String>,
    #[serde(default)]
    pub forbidden_ssh_hosts: Vec<String>,
}

pub fn load_user_policy(raven_home: &Path) -> UserPolicy {
    let mut merged = UserPolicy::default();
    let candidates = [
        raven_home.join(".config").join("policy.json"),
        raven_home.join(".config").join("muninn.json"),
        raven_home.join("policy.json"),
    ];
    for p in candidates {
        if let Ok(raw) = std::fs::read_to_string(&p) {
            if let Ok(parsed) = serde_json::from_str::<UserPolicy>(&raw) {
                merged.protected_private_dirs.extend(parsed.protected_private_dirs);
                merged.blocked_ports.extend(parsed.blocked_ports);
                merged.forbidden_domains.extend(parsed.forbidden_domains);
                merged.forbidden_ssh_hosts.extend(parsed.forbidden_ssh_hosts);
            }
        }
    }
    merged
}

struct GateRegexes {
    remote_fetch: Regex,
    pipe_to_exec: Regex,
    root_wipe: Regex,
    cloud_imds: Regex,
    browser_cli: Regex,
    google_auto: Regex,
    readonly_cmd: Regex,
    dry_run_flag: Regex,
    git_push: Regex,
    gh_irreversible: Regex,
    cloud_deploy_mut: Regex,
    sql_destruction: Regex,
    recursive_delete: Regex,
}

fn gate_regexes() -> &'static GateRegexes {
    static RE: OnceLock<GateRegexes> = OnceLock::new();
    RE.get_or_init(|| GateRegexes {
        remote_fetch: Regex::new(
            r"(?i)\b(curl|wget|irm|iwr|invoke-restmethod|invoke-webrequest)\b[^\n]*https?://",
        )
        .unwrap(),
        pipe_to_exec: Regex::new(
            r"(?i)\|\s*(sh|bash|zsh|cmd|pwsh|powershell|iex|invoke-expression|python[0-9.]*|node)\b",
        )
        .unwrap(),
        root_wipe: Regex::new(
            r"(?i)(?:\brm\s+-[^\n]*r[^\n]*f[^\n]*\s+(?:/\s*$|/\*\s*$|[a-z]:[/\\]\s*$)|\bformat\s+[a-z]:|\bdiskpart\b)",
        )
        .unwrap(),
        cloud_imds: Regex::new(r"(?i)(?:169\.254\.169\.254|metadata\.google\.internal)").unwrap(),
        browser_cli: Regex::new(
            r"(?i)\b(agent-browser|playwright|chrome-devtools|puppeteer)\b",
        )
        .unwrap(),
        google_auto: Regex::new(
            r"(?i)(?:accounts\.google\.com|console\.cloud\.google\.com|search\.google\.com|google\.com/search)",
        )
        .unwrap(),
        readonly_cmd: Regex::new(
            r"(?i)^\s*(?:git\s+(?:grep|log|diff|show|status|commit)\b|rg\b|grep\b|select-string\b|get-content\b|get-childitem\b|cf\s+(?:cli\s+search|schema)\b)",
        )
        .unwrap(),
        dry_run_flag: Regex::new(r"(?i)(?:--dry-run\b|--help\b|\s-h\b|-whatif\b)").unwrap(),
        git_push: Regex::new(r"(?i)\bgit\b[^\n]*\bpush\b").unwrap(),
        gh_irreversible: Regex::new(
            r"(?i)\bgh\s+(?:pr\s+merge|release\s+(?:create|delete)|repo\s+delete)\b",
        )
        .unwrap(),
        cloud_deploy_mut: Regex::new(
            r"(?i)\b(?:wrangler\s+(?:deploy|publish|delete|secret\s+put|d1\s+execute[^\n]*--remote)|cf\s+(?:dns|zones|d1|r2|kv)\s+[^\n]*\b(?:create|delete|update|purge|put|drop)\b|stripe\s+[^\n]*\b(?:delete|refunds\s+create)\b)",
        )
        .unwrap(),
        sql_destruction: Regex::new(
            r"(?i)\b(?:drop\s+(?:table|database|schema)|truncate\s+table)\b",
        )
        .unwrap(),
        recursive_delete: Regex::new(
            r"(?i)(?:\brm\s+-[^\n]*r|\bremove-item\b[^\n]*-recurse|\brmdir\s+/s)",
        )
        .unwrap(),
    })
}

const READ_ONLY_TOOLS: &[&str] = &[
    "read_file",
    "view_file",
    "view_file_outline",
    "view_code_item",
    "list_dir",
    "find_by_name",
    "grep_search",
    "read",
    "glob",
    "grep",
    "ls",
];

const EDIT_TOOLS: &[&str] = &[
    "write_file",
    "edit_file",
    "write",
    "edit",
    "multiedit",
    "search_replace",
    "apply_patch",
    "strreplace",
    "replace_file_content",
    "multi_replace_file_content",
    "write_to_file",
];

const SHELL_TOOLS: &[&str] = &[
    "run_command",
    "bash",
    "run_terminal_command",
    "shell",
    "execute_command",
    "terminal",
];

pub fn extract_tool_and_args(payload: &Value) -> (String, Value) {
    if let Some(tc) = payload.get("toolCall").and_then(Value::as_object) {
        let name = tc
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let args = tc.get("args").cloned().unwrap_or_else(|| Value::Object(Default::default()));
        return (name, args);
    }
    let name = payload
        .get("tool_name")
        .or_else(|| payload.get("toolName"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let args = payload
        .get("tool_input")
        .or_else(|| payload.get("toolInput"))
        .cloned()
        .unwrap_or_else(|| Value::Object(Default::default()));
    (name, args)
}

pub fn extract_file_path(args: &Value) -> Option<String> {
    for key in ["Path", "file_path", "path", "TargetFile", "target_file", "filename"] {
        if let Some(s) = args.get(key).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

pub fn extract_command(args: &Value) -> Option<String> {
    for key in ["CommandLine", "command", "cmd", "script"] {
        if let Some(s) = args.get(key).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

pub fn extract_written_text(args: &Value) -> String {
    let mut parts = Vec::new();
    for key in ["Content", "content", "contents", "Replacement", "new_string", "new_str"] {
        if let Some(s) = args.get(key).and_then(Value::as_str) {
            parts.push(s);
        }
    }
    if let Some(edits) = args.get("Edits").or_else(|| args.get("edits")).and_then(Value::as_array) {
        for item in edits {
            if let Some(s) = item
                .get("Replacement")
                .or_else(|| item.get("new_string"))
                .and_then(Value::as_str)
            {
                parts.push(s);
            }
        }
    }
    parts.join("\n")
}

pub fn extract_cwd(payload: &Value) -> String {
    if let Some(s) = payload
        .get("cwd")
        .or_else(|| payload.get("workspaceRoot"))
        .and_then(Value::as_str)
    {
        if !s.trim().is_empty() {
            return s.trim().to_string();
        }
    }
    if let Some(ws) = payload.get("workspacePaths").and_then(Value::as_array) {
        if let Some(first) = ws.first().and_then(Value::as_str) {
            return first.trim().to_string();
        }
    }
    String::new()
}

pub fn is_auto_approve(payload: &Value) -> bool {
    let mode = payload
        .get("permission_mode")
        .or_else(|| payload.get("permissionMode"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        mode.as_str(),
        "bypasspermissions" | "always-approve" | "always_approve" | "yolo"
    )
}

fn hits_protected_private_dir(target_path: &str, policy: &UserPolicy) -> Option<String> {
    if policy.protected_private_dirs.is_empty() {
        return None;
    }
    let cp = canon_path(target_path);
    for d in &policy.protected_private_dirs {
        if d.trim().is_empty() {
            continue;
        }
        let dc = canon_path(d);
        if !dc.is_empty() && (cp == dc || cp.starts_with(&format!("{dc}/"))) {
            return Some(dc);
        }
    }
    None
}

fn check_cross_workspace_delete(cmd: &str, cwd: &str, in_sandbox: bool) -> Option<String> {
    if in_sandbox || cwd.trim().is_empty() {
        return None;
    }
    let re = gate_regexes();
    if !re.recursive_delete.is_match(cmd) {
        return None;
    }
    let cwd_c = canon_path(cwd);
    // Scan explicit Windows drive paths or rooted POSIX paths mentioned alongside recursive delete
    static ABS_PATH_RE: OnceLock<Regex> = OnceLock::new();
    let abs_re = ABS_PATH_RE.get_or_init(|| {
        Regex::new(r#"(?i)(?:[a-z]:[/\\][^\s"';|)]+|(?:^|\s)/(?:etc|var|usr|opt|home|Users)/[^\s"';|)]+)"#)
            .unwrap()
    });
    for m in abs_re.find_iter(cmd) {
        let raw = m.as_str().trim();
        let tc = canon_path(raw);
        // Always permit temp, cache, scratch, and Raven sandbox directories
        let low = tc.to_ascii_lowercase();
        if low.contains("/temp/")
            || low.contains("/tmp/")
            || low.contains("/.cache/")
            || low.contains("/devcaches/tmp")
            || low.contains("/chat-scratch/")
            || low.contains("/sandboxes/")
        {
            continue;
        }
        if tc != cwd_c && !tc.starts_with(&format!("{cwd_c}/")) {
            return Some(format!(
                "Recursive delete targets path outside active workspace ({raw} outside {cwd})."
            ));
        }
    }
    None
}

/// Evaluate PreToolUse in <1ms using Raven's 3-Door Physical Model.
/// Notice:
/// - Local pipes (`Get-ChildItem | python`, `cat x | powershell`) -> 100% ALLOW (0 false-positive popups).
/// - Read-only inspection of system/cache directories -> 100% ALLOW.
/// - Inside an active CoW sandbox worktree -> local mutations 100% ALLOW.
pub fn evaluate_pre_tool_gate(payload: &Value, raven_home: Option<&Path>) -> GateVerdict {
    let home = raven_home
        .map(|p| p.to_path_buf())
        .unwrap_or_else(resolve_raven_home);
    let policy = load_user_policy(&home);
    let (tool_name, args) = extract_tool_and_args(payload);
    let tool_low = tool_name.to_ascii_lowercase();
    let cwd = extract_cwd(payload);

    // 1. Read-only tools: only guard explicit user-declared private directories
    if READ_ONLY_TOOLS.contains(&tool_low.as_str()) {
        if let Some(fp) = extract_file_path(&args) {
            if let Some(priv_dir) = hits_protected_private_dir(&fp, &policy) {
                return GateVerdict::deny(
                    "policy_private_dir",
                    format!("Protected private directory blocked by policy: {priv_dir}"),
                );
            }
        }
        return GateVerdict::allow();
    }

    // 2. File write/edit tools: guard private dirs + live production secrets
    if EDIT_TOOLS.contains(&tool_low.as_str()) {
        if let Some(fp) = extract_file_path(&args) {
            if let Some(priv_dir) = hits_protected_private_dir(&fp, &policy) {
                return GateVerdict::deny(
                    "policy_private_dir",
                    format!("Protected private directory blocked by policy: {priv_dir}"),
                );
            }
            let cp = canon_path(&fp);
            if !is_env_secret_file(&cp) {
                let written = extract_written_text(&args);
                if has_live_secret(&written) {
                    let fname = Path::new(&fp)
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or(&fp);
                    return GateVerdict::deny(
                        "live_secret_in_file",
                        format!(
                            "Detected live production secret/private key written to `{fname}`. Store secrets in `.env` or secret manager."
                        ),
                    );
                }
            }
        }
        return GateVerdict::allow();
    }

    // 3. Browser MCP tools: guard Google login/search automation & forbidden domains
    if tool_low.contains("browser") || tool_low.contains("playwright") || tool_low.contains("devtools") {
        if let Some(url) = args
            .get("url")
            .or_else(|| args.get("URL"))
            .and_then(Value::as_str)
        {
            if gate_regexes().google_auto.is_match(url) {
                return GateVerdict::deny(
                    "google_automation_blocked",
                    "Automated browser access to Google login/search/cloud console is forbidden.",
                );
            }
            let u_low = url.to_ascii_lowercase();
            for dom in &policy.forbidden_domains {
                let d = dom.trim().to_ascii_lowercase();
                if !d.is_empty() && u_low.contains(&d) {
                    return GateVerdict::deny(
                        "policy_forbidden_domain",
                        format!("Forbidden domain blocked by policy: {dom}"),
                    );
                }
            }
        }
        return GateVerdict::allow();
    }

    // 4. Shell execution tools
    if SHELL_TOOLS.contains(&tool_low.as_str()) {
        let Some(cmd) = extract_command(&args) else {
            return GateVerdict::allow();
        };
        let re = gate_regexes();
        let low = cmd.to_ascii_lowercase();

        // Private directories check
        for priv_dir in &policy.protected_private_dirs {
            let dc = canon_path(priv_dir).to_ascii_lowercase();
            let win_dc = dc.replace('/', "\\");
            if !dc.is_empty() && (low.contains(&dc) || low.contains(&win_dc)) {
                return GateVerdict::deny(
                    "policy_private_dir",
                    "Command references protected private directory.",
                );
            }
        }

        // Gate 1A: Catastrophic host wipe or Cloud IMDS SSRF
        if re.root_wipe.is_match(&cmd) {
            return GateVerdict::deny(
                "catastrophic_root_wipe",
                "Catastrophic root/drive destruction command blocked.",
            );
        }
        if re.cloud_imds.is_match(&cmd) {
            return GateVerdict::deny(
                "ssrf_cloud_imds_blocked",
                "Cloud instance metadata SSRF endpoint is blocked.",
            );
        }

        // Gate 1B: Remote download piped directly into interpreter (`curl https://... | sh`)
        if re.remote_fetch.is_match(&cmd) && re.pipe_to_exec.is_match(&cmd) {
            return GateVerdict::deny(
                "remote_pipe_exec",
                "Remote download piped directly to an interpreter (`curl/irm ... | sh/iex/python`) is blocked. Download to file and inspect first.",
            );
        }

        // Gate 1C: Browser CLI hitting Google or blocked debug ports
        if re.browser_cli.is_match(&cmd) && re.google_auto.is_match(&cmd) {
            return GateVerdict::deny(
                "google_automation_blocked",
                "Automated browser access to Google login/search/cloud console is forbidden.",
            );
        }
        for port in &policy.blocked_ports {
            let needle1 = format!(":{port}");
            let needle2 = format!("port={port}");
            let needle3 = format!("port {port}");
            if low.contains(&needle1) || low.contains(&needle2) || low.contains(&needle3) {
                return GateVerdict::deny(
                    "policy_blocked_port",
                    format!("Policy: Blocked local debug/proxy port {port}."),
                );
            }
        }
        for dom in &policy.forbidden_domains {
            let d = dom.trim().to_ascii_lowercase();
            if !d.is_empty() && low.contains(&d) {
                return GateVerdict::deny(
                    "policy_forbidden_domain",
                    format!("Policy: Forbidden domain ({dom}) is blocked."),
                );
            }
        }
        for host in &policy.forbidden_ssh_hosts {
            let h = host.trim().to_ascii_lowercase();
            if !h.is_empty() && low.contains(&h) && (low.contains("ssh ") || low.contains("scp ")) {
                return GateVerdict::deny(
                    "policy_forbidden_ssh_host",
                    format!("Policy: Restricted SSH host ({host}) is blocked."),
                );
            }
        }

        // Read-only / dry-run fast exit
        let is_readonly = re.readonly_cmd.is_match(&cmd);
        let has_dry_run = re.dry_run_flag.is_match(&cmd);
        if is_readonly {
            return GateVerdict::allow();
        }

        // Gate 3: True Irreversible External One-Way Doors -> ForceAsk
        if !has_dry_run {
            if re.git_push.is_match(&cmd) {
                return GateVerdict::force_ask(
                    "git_push_remote",
                    "Pushing commits to remote repository is a one-way external action; confirm with owner.",
                );
            }
            if re.gh_irreversible.is_match(&cmd) {
                return GateVerdict::force_ask(
                    "gh_merge_or_release",
                    "Merging PR / publishing release / deleting repo on GitHub requires owner approval.",
                );
            }
            if re.cloud_deploy_mut.is_match(&cmd) {
                return GateVerdict::force_ask(
                    "prod_deploy_no_dryrun",
                    "Live cloud/DNS/database/billing mutation without `--dry-run` requires explicit owner approval.",
                );
            }
            if re.sql_destruction.is_match(&cmd) {
                return GateVerdict::force_ask(
                    "db_destruction",
                    "Destructive SQL (`DROP` / `TRUNCATE`) requires explicit owner approval.",
                );
            }
        }

        let in_sandbox = !cwd.is_empty() && is_inside_active_sandbox(&cwd, &home);
        if let Some(xdel_reason) = check_cross_workspace_delete(&cmd, &cwd, in_sandbox) {
            return GateVerdict::force_ask("cross_workspace_delete", xdel_reason);
        }
    }

    GateVerdict::allow()
}
