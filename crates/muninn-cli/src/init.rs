#![forbid(unsafe_code)]

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use muninn_polyglot::autosense::scan_workspace_topology;
use muninn_protocol::resolve_user_home;
use serde_json::{json, Value};

#[derive(Debug, Default, Clone)]
pub struct InitOptions {
    pub claude: bool,
    pub codex: bool,
    pub codex_workflow: bool,
    pub antigravity: bool,
    pub project_rules: bool,
}

impl InitOptions {
    pub fn is_read_only_preview(&self) -> bool {
        !(self.claude
            || self.codex
            || self.codex_workflow
            || self.antigravity
            || self.project_rules)
    }
}

pub fn detect_installed_ades(cwd: &Path, user_home: &Path) -> Vec<(&'static str, String)> {
    let mut found = Vec::new();
    if user_home.join(".claude").exists() || cwd.join(".claude").exists() {
        found.push((
            "Claude Code",
            "Opt-in Hook via `muninn init --claude`".to_string(),
        ));
    }
    if user_home.join(".codex").exists() || cwd.join(".codex").exists() {
        let flag = if cwd.join(".git").exists() {
            "--codex-workflow"
        } else {
            "--codex"
        };
        found.push(("Codex", format!("Opt in via `muninn init {flag}`")));
    }
    if user_home.join(".gemini/config").exists() || cwd.join(".agents").exists() {
        found.push((
            "Antigravity",
            "Opt-in Hook via `muninn init --antigravity`".to_string(),
        ));
    }
    found
}

fn backup_file_once(path: &Path) -> Result<Option<PathBuf>> {
    if !path.is_file() {
        return Ok(None);
    }
    let muninn_bak = PathBuf::from(format!("{}.muninn.bak", path.display()));
    let legacy_bak = PathBuf::from(format!("{}.cm.bak", path.display()));
    if muninn_bak.exists() {
        return Ok(Some(muninn_bak));
    }
    if legacy_bak.exists() {
        return Ok(Some(legacy_bak));
    }
    fs::copy(path, &muninn_bak)?;
    Ok(Some(muninn_bak))
}

fn current_muninn_command_str() -> String {
    if let Ok(exe) = std::env::current_exe() {
        let base = exe
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if matches!(base.as_str(), "muninn" | "muninn.exe") {
            return exe.to_string_lossy().replace('\\', "/");
        }
        if let Some(dir) = exe.parent() {
            for candidate in ["muninn.exe", "muninn"] {
                let p = dir.join(candidate);
                if p.is_file() {
                    return p.to_string_lossy().replace('\\', "/");
                }
            }
        }
    }
    "muninn".to_string()
}

/// Strictly non-invasive `muninn init`:
/// - With NO flags: 100% read-only! Auto-senses polyglot repo layout + installed ADEs and prints explicit opt-in commands.
/// - With explicit flags: writes ONLY the requested integration after creating a `.muninn.bak` backup.
pub fn run_init(cwd: &Path, user_home: &Path, opts: &InitOptions) -> Result<String> {
    anyhow::ensure!(
        !(opts.codex && opts.codex_workflow),
        "Choose one Codex integration at a time"
    );
    if opts.codex_workflow {
        anyhow::ensure!(
            cwd.join(".git").exists(),
            "Codex workflow requires a Git worktree"
        );
        check_workflow_paths(cwd)?;
    }
    let scan = scan_workspace_topology(cwd);
    let ades = detect_installed_ades(cwd, user_home);
    let mut out = Vec::new();

    out.push(format!(
        "muninn v{} — Workspace Auto-Sensing",
        env!("CARGO_PKG_VERSION")
    ));
    out.push(format!("  Root: {}", scan.workspace_root));
    if opts.is_read_only_preview() {
        out.extend(crate::memory::first_check(cwd, &scan));
    }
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
            "  Extended languages detected: {} (run `muninn lang list` for details)",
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
                    "Codex" if cwd.join(".git").exists() => {
                        suggested_flags.push("--codex-workflow")
                    }
                    "Codex" => suggested_flags.push("--codex"),
                    "Antigravity" => suggested_flags.push("--antigravity"),
                    _ => {}
                }
            }
            if !suggested_flags.is_empty() {
                out.push(String::new());
                out.push(format!(
                    "  Suggested copy-paste setup: muninn init {}",
                    suggested_flags.join(" ")
                ));
            }
        }
        out.push(String::new());
        out.push("Causal Nervous System (zero-config, works immediately):".to_string());
        out.push(
            "  muninn slice <SYMBOL_OR_PATH>   5-layer causal slice (focal + types + callers + twins + tests)"
                .to_string(),
        );
        out.push(
            "  muninn verify                   Run only affected tests/typechecks with Merkle proof cache"
                .to_string(),
        );
        out.push(
            "  muninn contract check           Validate declarative `.muninn/contracts.toml` & learned twins"
                .to_string(),
        );
        out.push(String::new());
        out.push("Choose explicitly what you want to enable:".to_string());
        out.push(
            "  muninn init --project-rules   Create `.muninn/rules.toml` & `.muninn/contracts.toml` starter templates"
                .to_string(),
        );
        out.push("  muninn init --claude          Register Pre/Post hooks in `~/.claude/settings.json` (creates .muninn.bak)".to_string());
        out.push("  muninn init --codex-workflow  Focus checks, run approved edit tests and report at Stop in this project (.codex/hooks.json)".to_string());
        out.push("  muninn init --codex           Register full recording hooks in ~/.codex/hooks.json (creates .muninn.bak)".to_string());
        out.push("  muninn init --antigravity     Register Pre/Post hooks in `~/.gemini/config/hooks.json` (creates .muninn.bak)".to_string());
        return Ok(out.join("\n"));
    }

    out.push(String::new());
    out.push("Applied explicit integrations:".to_string());
    let muninn_bin = current_muninn_command_str();

    if opts.project_rules {
        let rules_path = cwd.join(".muninn").join("rules.toml");
        let legacy_rules_path = cwd.join(".cm").join("rules.toml");
        if rules_path.exists() {
            out.push(format!(
                "  • Skipped {} (already exists)",
                rules_path.display()
            ));
        } else if legacy_rules_path.exists() {
            out.push(format!(
                "  • Skipped {} (legacy {} already exists; move it when ready)",
                rules_path.display(),
                legacy_rules_path.display()
            ));
        } else {
            fs::create_dir_all(cwd.join(".muninn"))?;
            let starter = r#"# Project-level `muninn` rules (shared with teammates via Git)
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
        let contracts_path = cwd.join(".muninn").join("contracts.toml");
        if !contracts_path.exists() {
            fs::create_dir_all(cwd.join(".muninn"))?;
            let contract_starter = "# Declarative Muninn causal contracts (pure data, zero shell execution, sorted for conflict-free merges)\n# Add twins with `muninn contract twin <ANCHOR> <SYNC> \"<REASON>\" --shared` or `muninn contract export`.\n";
            fs::write(&contracts_path, contract_starter)?;
            out.push(format!("  • Created {}", contracts_path.display()));
        }
    }

    if opts.claude {
        match install_harness_hook(user_home, "claude", &muninn_bin)? {
            InstallOutcome::Installed(p) => out.push(format!(
                "  • Registered Claude Code hooks in {}",
                p.display()
            )),
            InstallOutcome::Skipped(msg) => out.push(format!("  • Claude Code: {msg}")),
        }
    }
    if opts.codex {
        match install_harness_hook(user_home, "codex", &muninn_bin)? {
            InstallOutcome::Installed(p) => {
                out.push(format!("  • Registered Codex hooks in {}", p.display()))
            }
            InstallOutcome::Skipped(msg) => out.push(format!("  • Codex: {msg}")),
        }
    }
    if opts.codex_workflow {
        match install_harness_hook(cwd, "codex-workflow", &muninn_bin)? {
            InstallOutcome::Installed(p) => out.push(format!(
                "  • Registered project Codex workflow in {}\n    Review PreToolUse (Bash), PostToolUse (apply_patch) and Stop in /hooks. No tests approved.\n    Remove with muninn uninstall --codex-workflow", p.display()
            )),
            InstallOutcome::Skipped(msg) => out.push(format!("  • Codex workflow: {msg}")),
        }
    }
    if opts.antigravity {
        match install_harness_hook(user_home, "antigravity", &muninn_bin)? {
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
    let words = match tokens.as_slice() {
        [amp, rest @ ..] if amp == "&" && matches!(harness, "codex" | "codex-workflow") => rest,
        rest => rest,
    };
    if harness == "codex-workflow" {
        return matches!(words, [exe, command] if is_cm_or_muninn_bin(exe) && command == "codex-hook");
    }
    matches!(words, [exe, command, target, ..]
        if is_cm_or_muninn_bin(exe) && command.eq_ignore_ascii_case("hook")
            && harness_matches_arg(target, harness))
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

type HookConfig = serde_json::Map<String, Value>;

fn read_config(path: &Path) -> Result<HookConfig> {
    match fs::read(path) {
        Ok(raw) => serde_json::from_slice(&raw)
            .with_context(|| format!("Expected a JSON object in {}", path.display())),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(HookConfig::new()),
        Err(err) => Err(err).with_context(|| format!("Cannot read {}", path.display())),
    }
}

fn strip_managed_hooks_from_event_map(
    group: &mut Value,
    harness: &str,
    original: Option<&Value>,
) -> bool {
    let Some(events) = group.as_object_mut() else {
        return false;
    };
    let mut changed = false;
    events.retain(|event, value| {
        let Some(entries) = value.as_array_mut() else {
            return true;
        };
        let before = entries.len();
        entries.retain_mut(|item| {
            if is_cm_or_muninn_hook_handler(item, harness) {
                return false;
            }
            let Some(handlers) = item.get_mut("hooks").and_then(Value::as_array_mut) else {
                return true;
            };
            let count = handlers.len();
            handlers.retain(|h| !is_cm_or_muninn_hook_handler(h, harness));
            changed |= handlers.len() != count;
            count == 0 || !handlers.is_empty()
        });
        changed |= before != entries.len();
        before == 0 || !entries.is_empty() || original.is_some_and(|v| v.get(event).is_some())
    });
    changed
}

// Project configuration is in the checkout. Do not follow links to a user's
// global hook file or restore a backup from outside this worktree.
fn check_workflow_paths(root: &Path) -> Result<()> {
    let dir = root.join(".codex");
    for path in [
        dir.clone(),
        dir.join("hooks.json"),
        dir.join("hooks.json.muninn.bak"),
        dir.join("hooks.json.cm.bak"),
    ] {
        let metadata = match path.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            other => other?,
        };
        anyhow::ensure!(
            (if path == dir {
                metadata.is_dir()
            } else {
                metadata.is_file()
            }) && path.canonicalize()?.starts_with(root.canonicalize()?),
            "Unsafe Codex workflow path {}",
            path.display()
        );
    }
    Ok(())
}

fn write_hook_file(harness: &str, path: &Path, bytes: &[u8]) -> Result<()> {
    if harness == "codex-workflow" {
        // Replace the directory entry. A checkout may hard-link the old file.
        crate::memory::publish(path, bytes)
    } else {
        Ok(fs::write(path, bytes)?)
    }
}

fn install_harness_hook(
    user_home: &Path,
    harness: &str,
    muninn_bin: &str,
) -> Result<InstallOutcome> {
    let cfg_path = match harness {
        "claude" => user_home.join(".claude").join("settings.json"),
        "codex" | "codex-workflow" => user_home.join(".codex").join("hooks.json"),
        "antigravity" => user_home.join(".gemini").join("config").join("hooks.json"),
        _ => anyhow::bail!("Unsupported harness `{harness}`"),
    };

    let mut root = read_config(&cfg_path)?;
    if harness == "codex-workflow" {
        anyhow::ensure!(
            !root
                .get("hooks")
                .is_some_and(|v| value_invokes_cm_hook(v, "codex")),
            "A full project Codex hook already exists in {}",
            cfg_path.display()
        );
    }
    if harness == "antigravity" {
        if let Some((group, _)) = root.iter().find(|(_, v)| value_invokes_cm_hook(v, harness)) {
            return Ok(InstallOutcome::Skipped(format!(
                "Already installed under group \"{group}\"; skipped"
            )));
        }
        anyhow::ensure!(
            !root.contains_key("muninn"),
            "Group 'muninn' already exists in {}",
            cfg_path.display()
        );
    } else if root
        .get("hooks")
        .is_some_and(|v| value_invokes_cm_hook(v, harness))
    {
        return Ok(InstallOutcome::Skipped(format!(
            "Already installed in {}; skipped",
            cfg_path.display()
        )));
    }

    let invoke = if matches!(harness, "codex" | "codex-workflow") {
        crate::hook::codex::invocation(muninn_bin).context("Unsupported Muninn executable path")?
    } else if muninn_bin == "muninn" {
        muninn_bin.to_owned()
    } else {
        format!("\"{muninn_bin}\"")
    };
    let cmd_for = |ev: &str| format!("{invoke} hook {harness} --event {ev}");

    if harness == "antigravity" {
        // Antigravity `hooks.json` uses named top-level hook groups that merge sequentially
        // (preserving existing sibling groups such as `orca-status`).
        // SessionStart / PreInvocation / Stop are flat handler arrays; PreToolUse / PostToolUse are matcher-grouped.
        root.insert("muninn".to_string(), json!({
            "enabled": true,
            "SessionStart": [{ "type": "command", "command": cmd_for("SessionStart"), "timeout": 10 }],
            "PreInvocation": [{ "type": "command", "command": cmd_for("PreInvocation"), "timeout": 10 }],
            "PreToolUse": [{ "matcher": "*", "hooks": [{ "type": "command", "command": cmd_for("PreToolUse"), "timeout": 10 }] }],
            "PostToolUse": [{ "matcher": "*", "hooks": [{ "type": "command", "command": cmd_for("PostToolUse"), "timeout": 10 }] }],
            "Stop": [{ "type": "command", "command": cmd_for("Stop"), "timeout": 10 }]
        }));
    } else {
        let hooks = root
            .entry("hooks")
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .with_context(|| {
                format!("Expected 'hooks' to be an object in {}", cfg_path.display())
            })?;
        for event in [
            "SessionStart",
            "UserPromptSubmit",
            "PreToolUse",
            "PostToolUse",
            "PostToolUseFailure",
            "Stop",
        ] {
            if event == "PostToolUseFailure" && harness != "claude" {
                continue;
            }
            let entry = if harness == "codex-workflow" {
                let mut entry = json!({"hooks":[{"type":"command","command":format!("{invoke} codex-hook"),"timeout":5}]});
                match event {
                    "PreToolUse" => entry["matcher"] = json!("^Bash$"),
                    "PostToolUse" => entry["matcher"] = json!("^apply_patch$"),
                    "Stop" => (),
                    _ => continue,
                }
                entry
            } else {
                let mut entry =
                    json!({ "hooks": [{ "type": "command", "command": cmd_for(event) }] });
                match event {
                    "PreToolUse" | "PostToolUse" => entry["matcher"] = json!(".*"),
                    "PostToolUseFailure" => entry["matcher"] = json!("Bash|PowerShell"),
                    _ => {}
                }
                entry
            };
            hooks
                .entry(event)
                .or_insert_with(|| json!([]))
                .as_array_mut()
                .with_context(|| {
                    format!(
                        "Expected 'hooks.{event}' to be an array in {}",
                        cfg_path.display()
                    )
                })?
                .push(entry);
        }
    }

    if let Some(parent) = cfg_path.parent() {
        fs::create_dir_all(parent)?;
    }
    backup_file_once(&cfg_path)?;
    write_hook_file(harness, &cfg_path, &serde_json::to_vec_pretty(&root)?)
        .with_context(|| format!("Failed writing {}", cfg_path.display()))?;
    Ok(InstallOutcome::Installed(cfg_path))
}

pub fn run_uninstall(cwd: &Path, user_home: Option<&Path>, args: &[String]) -> Result<String> {
    for a in args {
        if !matches!(
            a.as_str(),
            "--all" | "--claude" | "--codex" | "--codex-workflow" | "--antigravity"
        ) {
            anyhow::bail!(
                "Unknown uninstall flag `{a}`. Usage: muninn uninstall [--all|--claude|--codex|--codex-workflow|--antigravity]"
            );
        }
    }
    let home = user_home
        .map(Path::to_path_buf)
        .unwrap_or_else(resolve_user_home);
    let all = args.is_empty() || args.iter().any(|a| a == "--all");
    let mut actions = Vec::new();

    for (flag, harness, file) in [
        (
            "--claude",
            "claude",
            home.join(".claude").join("settings.json"),
        ),
        ("--codex", "codex", home.join(".codex").join("hooks.json")),
        (
            "--codex-workflow",
            "codex-workflow",
            cwd.join(".codex").join("hooks.json"),
        ),
        (
            "--antigravity",
            "antigravity",
            home.join(".gemini").join("config").join("hooks.json"),
        ),
    ] {
        if !all && !args.iter().any(|a| a == flag) {
            continue;
        }
        if harness == "codex-workflow" {
            if args.is_empty() || !cwd.join(".git").exists() {
                continue;
            }
            check_workflow_paths(cwd)?;
        }
        let muninn_bak = PathBuf::from(format!("{}.muninn.bak", file.display()));
        let legacy_bak = PathBuf::from(format!("{}.cm.bak", file.display()));
        let active_bak = if muninn_bak.is_file() {
            Some((muninn_bak, ".muninn.bak"))
        } else if legacy_bak.is_file() {
            Some((legacy_bak, ".cm.bak"))
        } else {
            None
        };
        let mut root = read_config(&file)?;
        let original = match &active_bak {
            Some((bak, _)) => read_config(bak)?,
            None => HookConfig::new(),
        };
        let mut modified = false;
        for key in ["hooks", "muninn"] {
            if key == "muninn" && harness != "antigravity" {
                continue;
            }
            let Some(group) = root.get_mut(key) else {
                continue;
            };
            if !strip_managed_hooks_from_event_map(group, harness, original.get(key)) {
                continue;
            }
            modified = true;
            let empty = group.as_object().is_some_and(|entries| {
                entries.is_empty()
                    || (key == "muninn" && entries.len() == 1 && entries.contains_key("enabled"))
            });
            if empty && !original.contains_key(key) {
                root.remove(key);
            }
        }
        if harness == "antigravity" {
            for (name, value) in &root {
                if name != "orca-status" && value_invokes_cm_hook(value, harness) {
                    actions.push(format!(
                        "Note: group \"{name}\" in {} also invokes cm/muninn; left untouched because it was not created by `muninn init`.",
                        file.display()
                    ));
                }
            }
        }
        if !modified {
            continue;
        }
        // Reuse the exact original bytes only when no unrelated settings changed.
        if let Some((bak, label)) = &active_bak {
            if root == original {
                if harness == "codex-workflow" {
                    write_hook_file(harness, &file, &fs::read(bak)?)?;
                } else {
                    fs::copy(bak, &file)?;
                }
                fs::remove_file(bak)?;
                actions.push(format!("Restored {} from {label} backup", file.display()));
                continue;
            }
            actions.push(format!("Kept later settings and backup {}", bak.display()));
        }
        if harness == "codex-workflow" && root.is_empty() && active_bak.is_none() {
            fs::remove_file(&file)?;
        } else {
            write_hook_file(harness, &file, &serde_json::to_vec_pretty(&root)?)?;
        }
        actions.push(format!(
            "Removed muninn/cm `{harness}` hook entries from {}",
            file.display()
        ));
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
        Ok("Nothing to uninstall (no `.muninn.bak`/`.cm.bak` backups or managed hook entries found).".to_string())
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
            preview
                .contains("Suggested copy-paste setup: muninn init --claude --codex --antigravity"),
            "read-only preview must suggest ONLY the 3 supported harnesses: {preview}"
        );
        assert!(!preview.contains("Cursor"));
        assert!(!preview.contains("Windsurf"));
        assert!(!ws.path().join(".muninn").exists());
        assert!(!ws.path().join(".cm").exists());
        assert_eq!(
            std::fs::read_to_string(home.path().join(".claude/settings.json")).unwrap(),
            r#"{"theme":"dark"}"#
        );

        // 2. Explicit `--claude --project-rules` creates `.muninn.bak` & `.muninn/rules.toml` and uninstalls cleanly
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
        assert!(ws.path().join(".muninn/rules.toml").is_file());
        assert!(home
            .path()
            .join(".claude/settings.json.muninn.bak")
            .is_file());
        let claude_val: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(home.path().join(".claude/settings.json")).unwrap(),
        )
        .unwrap();
        let pre_cmd = claude_val["hooks"]["PreToolUse"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap_or("");
        assert!(
            pre_cmd.contains("muninn") && pre_cmd.contains("hook claude --event PreToolUse"),
            "init --claude must register muninn hook commands, got: {pre_cmd}"
        );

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
            !agy_dir.join("hooks.json.muninn.bak").exists()
                && !agy_dir.join("hooks.json.cm.bak").exists(),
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

        // 5. Phase 5.2: uninstall --all WITHOUT .bak cleans legacy `cm hook claude` and `cm hook codex` entries
        //    while preserving unrelated user hooks and settings!
        let claude_mixed = serde_json::json!({
            "theme": "dark",
            "hooks": {
                "PreToolUse": [
                    {
                        "matcher": ".*",
                        "hooks": [
                            { "type": "command", "command": "C:/Users/dev/.local/bin/cm.exe", "args": ["hook", "claude"] },
                            { "type": "command", "command": "echo keep-user-hook" }
                        ]
                    }
                ],
                "PostToolUse": [
                    {
                        "matcher": ".*",
                        "hooks": [
                            { "type": "command", "command": "\"/usr/local/bin/cm\" hook claude --event PostToolUse" }
                        ]
                    }
                ]
            }
        });
        std::fs::write(
            &claude_file,
            serde_json::to_string_pretty(&claude_mixed).unwrap(),
        )
        .unwrap();
        let uninst_legacy =
            run_uninstall(ws.path(), Some(home.path()), &["--all".to_string()]).unwrap();
        assert!(
            uninst_legacy.contains("Removed muninn/cm `claude` hook entries"),
            "expected claude legacy cm cleanup message, got: {uninst_legacy}"
        );
        assert!(
            uninst_legacy.contains("Removed muninn/cm `codex` hook entries"),
            "expected codex legacy cm cleanup message, got: {uninst_legacy}"
        );
        let claude_after: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&claude_file).unwrap()).unwrap();
        assert_eq!(claude_after["theme"], "dark");
        assert!(claude_after["hooks"].get("PostToolUse").is_none());
        assert_eq!(
            claude_after["hooks"]["PreToolUse"][0]["hooks"][0]["command"],
            "echo keep-user-hook"
        );
        let codex_after: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&codex_file).unwrap()).unwrap();
        assert!(
            codex_after.get("hooks").is_none(),
            "codex legacy cm hook must be fully removed, got: {codex_after}"
        );
    }

    #[test]
    fn uninstall_rejects_unknown_flags_instead_of_silently_succeeding() {
        let ws = TempDir::new().unwrap();
        let home = TempDir::new().unwrap();
        let err = run_uninstall(ws.path(), Some(home.path()), &["--cluade".to_string()])
            .expect_err("typo flag `--cluade` must return error");
        assert!(
            err.to_string()
                .contains("Unknown uninstall flag `--cluade`"),
            "unexpected error: {err:#}"
        );
    }
}
