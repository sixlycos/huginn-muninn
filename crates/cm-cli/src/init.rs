#![forbid(unsafe_code)]

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use cm_polyglot::autosense::scan_workspace_topology;
use cm_protocol::resolve_user_home;
use serde_json::{json, Value};

#[derive(Debug, Default, Clone)]
pub struct InitOptions {
    pub claude: bool,
    pub codex: bool,
    pub antigravity: bool,
    pub zed_lsp: bool,
    pub vscode_lsp: bool,
    pub git_hook: bool,
    pub project_rules: bool,
}

impl InitOptions {
    pub fn is_read_only_preview(&self) -> bool {
        !(self.claude
            || self.codex
            || self.antigravity
            || self.zed_lsp
            || self.vscode_lsp
            || self.git_hook
            || self.project_rules)
    }
}

pub fn detect_installed_ades(cwd: &Path, user_home: &Path) -> Vec<(&'static str, String)> {
    let mut found = Vec::new();
    if user_home.join(".claude").exists() || cwd.join(".claude").exists() {
        found.push((
            "Claude Code",
            "Opt-in Hook via `cm init --claude`".to_string(),
        ));
    }
    if user_home.join(".codex").exists() || cwd.join(".codex").exists() {
        found.push(("Codex", "Opt-in Hook via `cm init --codex`".to_string()));
    }
    if user_home.join(".gemini/config").exists() || cwd.join(".agents").exists() {
        found.push((
            "Antigravity",
            "Opt-in Hook via `cm init --antigravity`".to_string(),
        ));
    }
    found
}

fn backup_file_once(path: &Path) -> Result<Option<PathBuf>> {
    if !path.is_file() {
        return Ok(None);
    }
    let bak = PathBuf::from(format!("{}.cm.bak", path.display()));
    if !bak.exists() {
        fs::copy(path, &bak)?;
    }
    Ok(Some(bak))
}

fn current_cm_command_str() -> String {
    std::env::current_exe()
        .ok()
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|| "cm".to_string())
}

/// Strictly non-invasive `cm init`:
/// - With NO flags: 100% read-only! Auto-senses polyglot repo layout + installed ADEs and prints explicit opt-in commands.
/// - With explicit flags: writes ONLY the requested integration after creating a `.cm.bak` backup.
pub fn run_init(cwd: &Path, user_home: &Path, opts: &InitOptions) -> Result<String> {
    let scan = scan_workspace_topology(cwd);
    let ades = detect_installed_ades(cwd, user_home);
    let mut out = Vec::new();

    out.push(format!(
        "cm v{} — Workspace Auto-Sensing",
        env!("CARGO_PKG_VERSION")
    ));
    out.push(format!("  Root: {}", scan.workspace_root));
    if scan.zones.is_empty() {
        out.push("  Sub-projects: (none detected yet)".to_string());
    } else {
        out.push(format!("  Sub-projects ({}):", scan.zones.len()));
        for z in &scan.zones {
            let chk = z.check_cmd.as_deref().unwrap_or("-");
            out.push(format!(
                "    • [{}] {} ({}) | check: `{}`",
                z.ecosystem, z.rel_root, z.manifest, chk
            ));
        }
    }
    out.push(format!(
        "  Built-in AST languages found: {}",
        if scan.builtin_languages_found.is_empty() {
            "none".to_string()
        } else {
            scan.builtin_languages_found.join(", ")
        }
    ));
    if !scan.extended_languages_found.is_empty() {
        out.push(format!(
            "  Extended languages detected: {} (run `cm lang list` for details)",
            scan.extended_languages_found.join(", ")
        ));
    }

    if opts.is_read_only_preview() {
        out.push(String::new());
        out.push("Read-Only Preview (0 files modified):".to_string());
        if !ades.is_empty() {
            out.push("  Detected environments on this machine:".to_string());
            for (name, hint) in &ades {
                out.push(format!("    • {name:<13} -> {hint}"));
            }
            let mut suggested_flags = Vec::new();
            for (name, _) in &ades {
                match *name {
                    "Claude Code" => suggested_flags.push("--claude"),
                    "Codex" => suggested_flags.push("--codex"),
                    "Antigravity" => suggested_flags.push("--antigravity"),
                    _ => {}
                }
            }
            if !suggested_flags.is_empty() {
                out.push(String::new());
                out.push(format!(
                    "  Suggested copy-paste setup: cm init {}",
                    suggested_flags.join(" ")
                ));
            }
        }
        out.push(String::new());
        out.push("Choose explicitly what you want to enable:".to_string());
        out.push(
            "  cm init --project-rules   Create `.cm/rules.toml` starter template in this repo"
                .to_string(),
        );
        out.push("  cm init --git-hook        Install local `.git/hooks/pre-commit` privacy/secret check".to_string());
        out.push(
            "  cm init --zed-lsp         Configure `.zed/settings.json` to run `cm lsp`"
                .to_string(),
        );
        out.push(
            "  cm init --vscode-lsp      Write `.vscode/settings.json` for `cm lsp`".to_string(),
        );
        out.push("  cm init --claude          Register Pre/Post hooks in `~/.claude/settings.json` (creates .cm.bak)".to_string());
        out.push("  cm init --codex           Register Pre/Post hooks in `~/.codex/hooks.json` (creates .cm.bak)".to_string());
        out.push("  cm init --antigravity     Register Pre/Post hooks in `~/.gemini/config/hooks.json` (creates .cm.bak)".to_string());
        return Ok(out.join("\n"));
    }

    out.push(String::new());
    out.push("Applied explicit integrations:".to_string());
    let cm_bin = current_cm_command_str();

    if opts.project_rules {
        let rules_path = cwd.join(".cm").join("rules.toml");
        if rules_path.exists() {
            out.push(format!(
                "  • Skipped {} (already exists)",
                rules_path.display()
            ));
        } else {
            fs::create_dir_all(cwd.join(".cm"))?;
            let starter = r#"# Project-level `cm` rules (shared with teammates via Git)
# Pattern syntax: `$VAR` matches a single argument/identifier, `$$$` matches variadic arguments.
# Comments in source code are masked via Tree-sitter AST so doc comments never trigger false positives.

disabled_rules = []

# Example custom rule (uncomment to activate):
# [[rules]]
# id = "no-raw-console-log-in-api"
# languages = ["typescript", "tsx", "javascript"]
# paths = ["src/api/**", "app/api/**"]
# pattern = "console.log($$$)"
# severity = "warning"
# message = "Use the structured `logger.info()` inside API routes instead of `console.log`."
# suggest_fix = "Replace with `logger.info(...)`"
"#;
            fs::write(&rules_path, starter)?;
            out.push(format!("  • Created {}", rules_path.display()));
        }
    }

    if opts.git_hook {
        let git_hooks_dir = cwd.join(".git").join("hooks");
        if git_hooks_dir.is_dir() {
            let pre_commit = git_hooks_dir.join("pre-commit");
            let _ = backup_file_once(&pre_commit)?;
            let script = "#!/bin/sh\n# Installed by `cm init --git-hook` (remove with `cm uninstall --git-hook`)\ncm audit-privacy --staged\n";
            fs::write(&pre_commit, script)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mut perms = fs::metadata(&pre_commit)?.permissions();
                perms.set_mode(0o755);
                fs::set_permissions(&pre_commit, perms)?;
            }
            out.push(format!("  • Installed {}", pre_commit.display()));
        } else {
            out.push("  • Skipped --git-hook (current directory has no `.git/hooks`)".to_string());
        }
    }

    if opts.zed_lsp {
        let zed_dir = cwd.join(".zed");
        fs::create_dir_all(&zed_dir)?;
        let zed_cfg = zed_dir.join("settings.json");
        let _ = backup_file_once(&zed_cfg)?;
        let mut root: Value = fs::read_to_string(&zed_cfg)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_else(|| json!({}));
        root["lsp"]["cm-lsp"] = json!({
            "binary": {
                "path": cm_bin,
                "arguments": ["lsp"]
            }
        });
        fs::write(&zed_cfg, serde_json::to_string_pretty(&root)?)?;
        out.push(format!(
            "  • Configured Zed STDIO LSP in {}",
            zed_cfg.display()
        ));
    }

    if opts.vscode_lsp {
        let vsc_dir = cwd.join(".vscode");
        fs::create_dir_all(&vsc_dir)?;
        let vsc_cfg = vsc_dir.join("settings.json");
        let _ = backup_file_once(&vsc_cfg)?;
        let mut root: Value = fs::read_to_string(&vsc_cfg)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_else(|| json!({}));
        root["cm.lsp.path"] = json!(cm_bin);
        fs::write(&vsc_cfg, serde_json::to_string_pretty(&root)?)?;
        out.push(format!(
            "  • Wrote `cm.lsp.path` in {} (pair with `adapters/vscode-cm-lsp`)",
            vsc_cfg.display()
        ));
    }

    if opts.claude {
        match install_harness_hook(user_home, "claude", &cm_bin)? {
            InstallOutcome::Installed(p) => out.push(format!(
                "  • Registered Claude Code hooks in {}",
                p.display()
            )),
            InstallOutcome::Skipped(msg) => out.push(format!("  • Claude Code: {msg}")),
        }
    }
    if opts.codex {
        match install_harness_hook(user_home, "codex", &cm_bin)? {
            InstallOutcome::Installed(p) => {
                out.push(format!("  • Registered Codex hooks in {}", p.display()))
            }
            InstallOutcome::Skipped(msg) => out.push(format!("  • Codex: {msg}")),
        }
    }
    if opts.antigravity {
        match install_harness_hook(user_home, "antigravity", &cm_bin)? {
            InstallOutcome::Installed(p) => out.push(format!(
                "  • Registered Antigravity hooks in {}",
                p.display()
            )),
            InstallOutcome::Skipped(msg) => out.push(format!("  • Antigravity: {msg}")),
        }
    }

    Ok(out.join("\n"))
}

enum InstallOutcome {
    Installed(PathBuf),
    Skipped(String),
}

fn tokenize_command(cmd: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_quote: Option<char> = None;
    for ch in cmd.chars() {
        match in_quote {
            Some(q) if ch == q => {
                in_quote = None;
            }
            Some(_) => cur.push(ch),
            None if ch == '"' || ch == '\'' => {
                in_quote = Some(ch);
            }
            None if ch.is_whitespace() => {
                if !cur.is_empty() {
                    tokens.push(std::mem::take(&mut cur));
                }
            }
            None => cur.push(ch),
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

fn is_cm_or_muninn_bin(exe: &str) -> bool {
    let base = exe
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(exe)
        .to_ascii_lowercase();
    matches!(base.as_str(), "cm" | "cm.exe" | "muninn" | "muninn.exe")
}

fn harness_matches_arg(arg: &str, harness: &str) -> bool {
    let low = arg.to_ascii_lowercase();
    match harness {
        "antigravity" => matches!(low.as_str(), "antigravity" | "agy"),
        "claude" => matches!(low.as_str(), "claude" | "claude-code"),
        "codex" => low == "codex",
        other => low == other,
    }
}

fn is_cm_or_muninn_hook_handler(handler: &Value, harness: &str) -> bool {
    let Some(obj) = handler.as_object() else {
        return false;
    };
    let Some(cmd) = obj.get("command").and_then(Value::as_str) else {
        return false;
    };
    let mut tokens = tokenize_command(cmd);
    if let Some(args) = obj.get("args").and_then(Value::as_array) {
        for a in args {
            if let Some(s) = a.as_str() {
                tokens.push(s.to_string());
            }
        }
    }
    if tokens.is_empty() || !is_cm_or_muninn_bin(&tokens[0]) {
        return false;
    }
    tokens
        .windows(2)
        .any(|w| w[0].eq_ignore_ascii_case("hook") && harness_matches_arg(&w[1], harness))
}

fn value_invokes_cm_hook(val: &Value, harness: &str) -> bool {
    match val {
        Value::Object(map) => {
            if is_cm_or_muninn_hook_handler(val, harness) {
                return true;
            }
            map.values().any(|v| value_invokes_cm_hook(v, harness))
        }
        Value::Array(arr) => arr.iter().any(|v| value_invokes_cm_hook(v, harness)),
        _ => false,
    }
}

fn find_agy_installed_group(root: &Value) -> Option<String> {
    let map = root.as_object()?;
    for (group_name, group_val) in map {
        if value_invokes_cm_hook(group_val, "antigravity") {
            return Some(group_name.clone());
        }
    }
    None
}

fn claude_or_codex_already_installed(root: &Value, harness: &str) -> bool {
    root.get("hooks")
        .is_some_and(|h| value_invokes_cm_hook(h, harness))
}

fn append_event_hook(root: &mut Value, event: &str, entry: Value) {
    if !root.is_object() {
        *root = json!({});
    }
    if !root.get("hooks").is_some_and(Value::is_object) {
        root["hooks"] = json!({});
    }
    let hooks_obj = root["hooks"].as_object_mut().expect("hooks object");
    let arr = hooks_obj
        .entry(event.to_string())
        .or_insert_with(|| Value::Array(Vec::new()));
    if let Some(list) = arr.as_array_mut() {
        list.push(entry);
    } else {
        *arr = Value::Array(vec![entry]);
    }
}

fn strip_cm_from_legacy_agy_hooks_group(group: &mut Value) -> bool {
    let Some(events_map) = group.as_object_mut() else {
        return false;
    };
    let mut changed = false;
    let mut empty_events = Vec::new();
    for (ev_name, ev_val) in events_map.iter_mut() {
        let Some(arr) = ev_val.as_array_mut() else {
            continue;
        };
        let orig_len = arr.len();
        for item in arr.iter_mut() {
            if let Some(sub_hooks) = item.get_mut("hooks").and_then(Value::as_array_mut) {
                let sub_before = sub_hooks.len();
                sub_hooks.retain(|h| !is_cm_or_muninn_hook_handler(h, "antigravity"));
                if sub_hooks.len() != sub_before {
                    changed = true;
                }
            }
        }
        arr.retain(|item| {
            if is_cm_or_muninn_hook_handler(item, "antigravity") {
                return false;
            }
            if let Some(sub_hooks) = item.get("hooks").and_then(Value::as_array) {
                return !sub_hooks.is_empty();
            }
            true
        });
        if arr.len() != orig_len {
            changed = true;
        }
        if arr.is_empty() {
            empty_events.push(ev_name.clone());
        }
    }
    for k in empty_events {
        events_map.remove(&k);
    }
    changed
}

fn install_harness_hook(user_home: &Path, harness: &str, cm_bin: &str) -> Result<InstallOutcome> {
    let cfg_path = match harness {
        "claude" => user_home.join(".claude").join("settings.json"),
        "codex" => user_home.join(".codex").join("hooks.json"),
        "antigravity" => user_home.join(".gemini").join("config").join("hooks.json"),
        _ => anyhow::bail!("Unsupported harness `{harness}`"),
    };

    let mut root: Value = fs::read_to_string(&cfg_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| json!({}));

    if harness == "antigravity" {
        if let Some(group) = find_agy_installed_group(&root) {
            return Ok(InstallOutcome::Skipped(format!(
                "Already installed under group \"{group}\"; skipped"
            )));
        }
    } else if claude_or_codex_already_installed(&root, harness) {
        return Ok(InstallOutcome::Skipped(format!(
            "Already installed in {}; skipped",
            cfg_path.display()
        )));
    }

    if let Some(parent) = cfg_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let _ = backup_file_once(&cfg_path)?;

    let cmd_for = |ev: &str| format!("\"{cm_bin}\" hook {harness} --event {ev}");

    if harness == "antigravity" {
        // Antigravity `hooks.json` uses named top-level hook groups that merge sequentially
        // (preserving existing sibling groups such as `orca-status`).
        // SessionStart / PreInvocation / Stop are flat handler arrays; PreToolUse / PostToolUse are matcher-grouped.
        root["muninn"] = json!({
            "enabled": true,
            "SessionStart": [{ "type": "command", "command": cmd_for("SessionStart"), "timeout": 10 }],
            "PreInvocation": [{ "type": "command", "command": cmd_for("PreInvocation"), "timeout": 10 }],
            "PreToolUse": [{ "matcher": "*", "hooks": [{ "type": "command", "command": cmd_for("PreToolUse"), "timeout": 10 }] }],
            "PostToolUse": [{ "matcher": "*", "hooks": [{ "type": "command", "command": cmd_for("PostToolUse"), "timeout": 10 }] }],
            "Stop": [{ "type": "command", "command": cmd_for("Stop"), "timeout": 10 }]
        });
    } else if harness == "claude" {
        append_event_hook(
            &mut root,
            "SessionStart",
            json!({ "hooks": [{ "type": "command", "command": cmd_for("SessionStart") }] }),
        );
        append_event_hook(
            &mut root,
            "UserPromptSubmit",
            json!({ "hooks": [{ "type": "command", "command": cmd_for("UserPromptSubmit") }] }),
        );
        append_event_hook(
            &mut root,
            "PreToolUse",
            json!({ "matcher": ".*", "hooks": [{ "type": "command", "command": cmd_for("PreToolUse") }] }),
        );
        append_event_hook(
            &mut root,
            "PostToolUse",
            json!({ "matcher": ".*", "hooks": [{ "type": "command", "command": cmd_for("PostToolUse") }] }),
        );
        append_event_hook(
            &mut root,
            "PostToolUseFailure",
            json!({ "matcher": "Bash|PowerShell", "hooks": [{ "type": "command", "command": cmd_for("PostToolUseFailure") }] }),
        );
        append_event_hook(
            &mut root,
            "Stop",
            json!({ "hooks": [{ "type": "command", "command": cmd_for("Stop") }] }),
        );
    } else {
        append_event_hook(
            &mut root,
            "SessionStart",
            json!({ "hooks": [{ "type": "command", "command": cmd_for("SessionStart") }] }),
        );
        append_event_hook(
            &mut root,
            "UserPromptSubmit",
            json!({ "hooks": [{ "type": "command", "command": cmd_for("UserPromptSubmit") }] }),
        );
        append_event_hook(
            &mut root,
            "PreToolUse",
            json!({ "matcher": ".*", "hooks": [{ "type": "command", "command": cmd_for("PreToolUse") }] }),
        );
        append_event_hook(
            &mut root,
            "PostToolUse",
            json!({ "matcher": ".*", "hooks": [{ "type": "command", "command": cmd_for("PostToolUse") }] }),
        );
        append_event_hook(
            &mut root,
            "Stop",
            json!({ "hooks": [{ "type": "command", "command": cmd_for("Stop") }] }),
        );
    }

    fs::write(&cfg_path, serde_json::to_string_pretty(&root)?)
        .with_context(|| format!("Failed writing {}", cfg_path.display()))?;
    Ok(InstallOutcome::Installed(cfg_path))
}

pub fn run_uninstall(cwd: &Path, user_home: Option<&Path>, args: &[String]) -> Result<String> {
    let home = user_home
        .map(Path::to_path_buf)
        .unwrap_or_else(resolve_user_home);
    let all = args.is_empty() || args.iter().any(|a| a == "--all");
    let mut actions = Vec::new();

    for (flag, file) in [
        ("--claude", home.join(".claude").join("settings.json")),
        ("--codex", home.join(".codex").join("hooks.json")),
        (
            "--antigravity",
            home.join(".gemini").join("config").join("hooks.json"),
        ),
        (
            "--git-hook",
            cwd.join(".git").join("hooks").join("pre-commit"),
        ),
    ] {
        if !all && !args.iter().any(|a| a == flag) {
            continue;
        }
        let bak = PathBuf::from(format!("{}.cm.bak", file.display()));
        if bak.is_file() {
            fs::copy(&bak, &file)?;
            let _ = fs::remove_file(&bak);
            actions.push(format!("Restored {} from .cm.bak backup", file.display()));
            if flag == "--antigravity" {
                if let Ok(raw) = fs::read_to_string(&file) {
                    if let Ok(val) = serde_json::from_str::<Value>(&raw) {
                        if let Some(map) = val.as_object() {
                            for (gname, gval) in map {
                                if gname != "orca-status"
                                    && gname != "muninn"
                                    && gname != "hooks"
                                    && value_invokes_cm_hook(gval, "antigravity")
                                {
                                    actions.push(format!(
                                        "Note: group \"{gname}\" in {} also invokes cm/muninn; left untouched because it was not created by `cm init`.",
                                        file.display()
                                    ));
                                }
                            }
                        }
                    }
                }
            }
        } else if flag == "--antigravity" && file.is_file() {
            if let Ok(raw) = fs::read_to_string(&file) {
                if let Ok(mut root) = serde_json::from_str::<Value>(&raw) {
                    let mut modified = false;
                    if let Some(map) = root.as_object_mut() {
                        if map.remove("muninn").is_some() {
                            modified = true;
                            actions.push(format!(
                                "Removed `muninn` hook group from {}",
                                file.display()
                            ));
                        }
                        if let Some(legacy_hooks) = map.get_mut("hooks") {
                            if strip_cm_from_legacy_agy_hooks_group(legacy_hooks) {
                                modified = true;
                                if legacy_hooks.as_object().is_some_and(|m| m.is_empty()) {
                                    map.remove("hooks");
                                }
                                actions.push(format!(
                                    "Removed legacy v3.1 `hooks` cm entries from {}",
                                    file.display()
                                ));
                            }
                        }
                        for (gname, gval) in map.iter() {
                            if gname != "orca-status" && value_invokes_cm_hook(gval, "antigravity")
                            {
                                actions.push(format!(
                                    "Note: group \"{gname}\" in {} also invokes cm/muninn; left untouched because it was not created by `cm init`.",
                                    file.display()
                                ));
                            }
                        }
                    }
                    if modified {
                        fs::write(&file, serde_json::to_string_pretty(&root)?)?;
                    }
                }
            }
        } else if flag == "--git-hook" && file.is_file() {
            if let Ok(txt) = fs::read_to_string(&file) {
                if txt.contains("cm audit-privacy") {
                    let _ = fs::remove_file(&file);
                    actions.push(format!("Removed {}", file.display()));
                }
            }
        }
    }

    if all {
        let legacy_ledger = home.join(".cm").join("state").join("recent_ai_edits.json");
        if legacy_ledger.is_file() {
            let _ = fs::remove_file(&legacy_ledger);
            actions.push(format!(
                "Removed deprecated legacy ledger {}",
                legacy_ledger.display()
            ));
        }
    }

    if actions.is_empty() {
        Ok("Nothing to uninstall (no `.cm.bak` backups or `cm` git-hooks found).".to_string())
    } else {
        Ok(actions.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::{run_init, run_uninstall, InitOptions};

    #[test]
    fn init_without_flags_is_100_percent_read_only_and_explicit_flags_backup_cleanly() {
        let ws = TempDir::new().unwrap();
        let home = TempDir::new().unwrap();
        std::fs::write(ws.path().join("package.json"), r#"{"name":"demo"}"#).unwrap();
        std::fs::create_dir_all(home.path().join(".claude")).unwrap();
        std::fs::write(
            home.path().join(".claude/settings.json"),
            r#"{"theme":"dark"}"#,
        )
        .unwrap();

        // 1. Default `cm init` MUST NOT create `.cm/` or modify `~/.claude/settings.json`!
        std::fs::create_dir_all(home.path().join(".codex")).unwrap();
        std::fs::create_dir_all(home.path().join(".gemini/config")).unwrap();
        std::fs::create_dir_all(home.path().join(".cursor")).unwrap();
        std::fs::create_dir_all(home.path().join(".codeium/windsurf")).unwrap();
        let preview = run_init(ws.path(), home.path(), &InitOptions::default()).unwrap();
        assert!(preview.contains("Read-Only Preview (0 files modified)"));
        assert!(
            preview.contains("Suggested copy-paste setup: cm init --claude --codex --antigravity"),
            "read-only preview must suggest ONLY the 3 supported harnesses: {preview}"
        );
        assert!(!preview.contains("Cursor"));
        assert!(!preview.contains("Windsurf"));
        assert!(!ws.path().join(".cm").exists());
        assert_eq!(
            std::fs::read_to_string(home.path().join(".claude/settings.json")).unwrap(),
            r#"{"theme":"dark"}"#
        );

        // 2. Explicit `--claude --project-rules` creates `.cm.bak` and can be cleanly uninstalled
        let applied = run_init(
            ws.path(),
            home.path(),
            &InitOptions {
                claude: true,
                project_rules: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(applied.contains("Registered Claude Code hooks"));
        assert!(ws.path().join(".cm/rules.toml").is_file());
        assert!(home.path().join(".claude/settings.json.cm.bak").is_file());

        run_uninstall(ws.path(), Some(home.path()), &["--claude".to_string()]).unwrap();
        assert_eq!(
            std::fs::read_to_string(home.path().join(".claude/settings.json")).unwrap(),
            r#"{"theme":"dark"}"#
        );

        // 3. `uninstall --all` cleans up deprecated global `~/.cm/state/recent_ai_edits.json`
        let legacy_state = home.path().join(".cm/state");
        std::fs::create_dir_all(&legacy_state).unwrap();
        let legacy_file = legacy_state.join("recent_ai_edits.json");
        std::fs::write(&legacy_file, r#"{"entries":{}}"#).unwrap();
        run_uninstall(ws.path(), Some(home.path()), &["--all".to_string()]).unwrap();
        assert!(!legacy_file.exists());
    }

    #[test]
    fn init_antigravity_preserves_orca_status_and_writes_named_flat_and_grouped_hooks() {
        let ws = TempDir::new().unwrap();
        let home = TempDir::new().unwrap();
        let agy_dir = home.path().join(".gemini/config");
        std::fs::create_dir_all(&agy_dir).unwrap();
        let hooks_file = agy_dir.join("hooks.json");
        let existing_orca = serde_json::json!({
            "orca-status": {
                "PreInvocation": [{ "type": "command", "command": "orca-pre-inv", "timeout": 30 }],
                "PreToolUse": [{ "matcher": "*", "hooks": [{ "type": "command", "command": "orca-pre-tool", "timeout": 30 }] }]
            }
        });
        let before_str = serde_json::to_string_pretty(&existing_orca).unwrap();
        std::fs::write(&hooks_file, &before_str).unwrap();

        let _ = run_init(
            ws.path(),
            home.path(),
            &InitOptions {
                antigravity: true,
                ..Default::default()
            },
        )
        .unwrap();

        let after: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&hooks_file).unwrap()).unwrap();
        assert_eq!(
            after["orca-status"], existing_orca["orca-status"],
            "`orca-status` hook group MUST remain completely untouched"
        );
        assert!(after["muninn"]["SessionStart"][0]["command"].is_string());
        assert!(after["muninn"]["PreInvocation"][0]["command"].is_string());
        assert_eq!(after["muninn"]["PreToolUse"][0]["matcher"], "*");
        assert!(after["muninn"]["PreToolUse"][0]["hooks"][0]["command"].is_string());
        assert!(after.get("hooks").is_none());

        // Uninstall restores original hooks.json byte-for-byte
        run_uninstall(ws.path(), Some(home.path()), &["--antigravity".to_string()]).unwrap();
        assert_eq!(std::fs::read_to_string(&hooks_file).unwrap(), before_str);
    }

    #[test]
    fn phase4_6_duplicate_install_guard_and_uninstall_cleanup() {
        let ws = TempDir::new().unwrap();
        let home = TempDir::new().unwrap();

        // 1. AGY: existing `poteto-guard` calling cm.exe + `orca-status` -> init MUST skip without modifying file!
        let agy_dir = home.path().join(".gemini/config");
        std::fs::create_dir_all(&agy_dir).unwrap();
        let agy_hooks = agy_dir.join("hooks.json");
        let agy_existing = serde_json::json!({
            "orca-status": {
                "PreInvocation": [{ "type": "command", "command": "orca-pre-inv", "timeout": 30 }],
                "PreToolUse": [{ "matcher": "*", "hooks": [{ "type": "command", "command": "orca-pre-tool", "timeout": 30 }] }]
            },
            "poteto-guard": {
                "enabled": true,
                "PreToolUse": [{
                    "matcher": "*",
                    "hooks": [{ "type": "command", "command": "C:/Users/dev/.local/bin/cm.exe hook antigravity --event PreToolUse", "timeout": 10 }]
                }]
            }
        });
        let agy_before_str = serde_json::to_string_pretty(&agy_existing).unwrap();
        std::fs::write(&agy_hooks, &agy_before_str).unwrap();

        let agy_out = run_init(
            ws.path(),
            home.path(),
            &InitOptions {
                antigravity: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            agy_out.contains("Already installed under group \"poteto-guard\"; skipped"),
            "expected duplicate-install skip message, got: {agy_out}"
        );
        assert_eq!(
            std::fs::read_to_string(&agy_hooks).unwrap(),
            agy_before_str,
            "AGY hooks.json must stay byte-for-byte identical when skipped"
        );
        assert!(
            !agy_dir.join("hooks.json.cm.bak").exists(),
            "must not create backup when skipping"
        );

        // 2. AGY uninstall --all (no .bak): removes `muninn` + legacy v3.1.0 `hooks` cm group,
        //    preserves `orca-status` byte-for-byte, and only warns (does NOT delete) `poteto-guard`!
        let agy_upgrade_state = serde_json::json!({
            "orca-status": agy_existing["orca-status"].clone(),
            "poteto-guard": agy_existing["poteto-guard"].clone(),
            "muninn": {
                "enabled": true,
                "PreToolUse": [{ "matcher": "*", "hooks": [{ "type": "command", "command": "\"/usr/local/bin/cm\" hook antigravity --event PreToolUse", "timeout": 10 }] }]
            },
            "hooks": {
                "PreInvocation": [{ "hooks": [{ "type": "command", "command": "\"/usr/local/bin/cm\" hook antigravity --event PreInvocation" }] }],
                "PreToolUse": [{ "matcher": "*", "hooks": [{ "type": "command", "command": "\"/usr/local/bin/cm\" hook antigravity --event PreToolUse" }] }]
            }
        });
        let orca_before_json = serde_json::to_string(&agy_upgrade_state["orca-status"]).unwrap();
        std::fs::write(
            &agy_hooks,
            serde_json::to_string_pretty(&agy_upgrade_state).unwrap(),
        )
        .unwrap();

        let uninst_out =
            run_uninstall(ws.path(), Some(home.path()), &["--all".to_string()]).unwrap();
        let after_val: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&agy_hooks).unwrap()).unwrap();
        assert!(
            after_val.get("muninn").is_none(),
            "`muninn` group must be removed"
        );
        assert!(
            after_val.get("hooks").is_none(),
            "legacy v3.1.0 `hooks` cm group must be removed"
        );
        assert_eq!(
            serde_json::to_string(&after_val["orca-status"]).unwrap(),
            orca_before_json,
            "`orca-status` must remain byte-for-byte identical"
        );
        assert_eq!(
            after_val["poteto-guard"], agy_existing["poteto-guard"],
            "`poteto-guard` was not created by cm init and must NOT be deleted"
        );
        assert!(
            uninst_out.contains("poteto-guard"),
            "uninstall must inform user about untouched non-cm group `poteto-guard`: {uninst_out}"
        );

        // 3. Claude: already installed via split command + args -> init MUST skip without modifying!
        let claude_dir = home.path().join(".claude");
        std::fs::create_dir_all(&claude_dir).unwrap();
        let claude_file = claude_dir.join("settings.json");
        let claude_before = serde_json::to_string_pretty(&serde_json::json!({
            "hooks": {
                "PreToolUse": [{
                    "matcher": ".*",
                    "hooks": [{
                        "type": "command",
                        "command": "C:/Users/dev/.local/bin/cm.exe",
                        "args": ["hook", "claude"]
                    }]
                }]
            }
        }))
        .unwrap();
        std::fs::write(&claude_file, &claude_before).unwrap();
        let claude_out = run_init(
            ws.path(),
            home.path(),
            &InitOptions {
                claude: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            claude_out.contains("Already installed") && claude_out.contains("skipped"),
            "Claude init must skip when already installed: {claude_out}"
        );
        assert_eq!(
            std::fs::read_to_string(&claude_file).unwrap(),
            claude_before
        );

        // 4. Codex: already installed -> init MUST skip without modifying!
        let codex_dir = home.path().join(".codex");
        std::fs::create_dir_all(&codex_dir).unwrap();
        let codex_file = codex_dir.join("hooks.json");
        let codex_before = serde_json::to_string_pretty(&serde_json::json!({
            "hooks": {
                "PreToolUse": [{
                    "matcher": "*",
                    "hooks": [{
                        "type": "command",
                        "command": "C:/Users/dev/.local/bin/cm.exe hook codex"
                    }]
                }]
            }
        }))
        .unwrap();
        std::fs::write(&codex_file, &codex_before).unwrap();
        let codex_out = run_init(
            ws.path(),
            home.path(),
            &InitOptions {
                codex: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            codex_out.contains("Already installed") && codex_out.contains("skipped"),
            "Codex init must skip when already installed: {codex_out}"
        );
        assert_eq!(std::fs::read_to_string(&codex_file).unwrap(), codex_before);
    }
}
