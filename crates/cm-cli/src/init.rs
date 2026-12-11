#![forbid(unsafe_code)]

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use cm_polyglot::autosense::scan_workspace_topology;
use cm_protocol::resolve_user_home;
use muninn_recorder::git_store::discover_git_repo;
use muninn_recorder::live_rules::{disable_live_rules, enable_live_rules};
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
    pub live_rules: bool,
}

impl InitOptions {
    pub fn is_read_only_preview(&self) -> bool {
        !(self.claude
            || self.codex
            || self.antigravity
            || self.zed_lsp
            || self.vscode_lsp
            || self.git_hook
            || self.project_rules
            || self.live_rules)
    }
}

pub fn detect_installed_ades(cwd: &Path, user_home: &Path) -> Vec<(&'static str, String)> {
    let mut found = Vec::new();
    if cwd.join(".cursor").exists() || user_home.join(".cursor").exists() {
        found.push((
            "Cursor",
            "Editor LSP via `cm lsp` (see docs/ADE_SETUP.md)".to_string(),
        ));
    }
    if cwd.join(".windsurf").exists() || user_home.join(".codeium").exists() {
        found.push((
            "Windsurf",
            "Editor LSP via `cm lsp` (see docs/ADE_SETUP.md)".to_string(),
        ));
    }
    if cwd.join(".vscode").exists() || user_home.join(".vscode").exists() {
        found.push((
            "VS Code",
            "Editor LSP via `cm init --vscode-lsp`".to_string(),
        ));
    }
    if cwd.join(".zed").exists()
        || user_home.join(".config/zed").exists()
        || user_home.join("AppData/Roaming/Zed").exists()
    {
        found.push((
            "Zed",
            "Native STDIO LSP via `cm init --zed-lsp`".to_string(),
        ));
    }
    if user_home.join(".claude").exists() {
        found.push((
            "Claude Code",
            "Opt-in Hook via `cm init --claude`".to_string(),
        ));
    }
    if user_home.join(".codex").exists() {
        found.push(("Codex", "Opt-in Hook via `cm init --codex`".to_string()));
    }
    if user_home.join(".gemini/config").exists() {
        found.push((
            "Antigravity",
            "Opt-in Hook via `cm init --antigravity`".to_string(),
        ));
    }
    if cwd.join(".aider.conf.yml").exists() || user_home.join(".aider.conf.yml").exists() {
        found.push((
            "Aider",
            "CLI / Git timeline (`cm check`, `cm undo`)".to_string(),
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
                    "Zed" => suggested_flags.push("--zed-lsp"),
                    "VS Code" => suggested_flags.push("--vscode-lsp"),
                    "Windsurf" => suggested_flags.push("--live-rules"),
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
        out.push(
            "  cm init --live-rules      Enable `.windsurf/rules/muninn-live.md` fallback via `.git/info/exclude`"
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
        out.push(
            "  See `docs/ADE_SETUP.md` for Cursor, Windsurf, Neovim, Aider & OpenCode.".to_string(),
        );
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
        let p = install_harness_hook(user_home, "claude", &cm_bin)?;
        out.push(format!(
            "  • Registered Claude Code hooks in {}",
            p.display()
        ));
    }
    if opts.codex {
        let p = install_harness_hook(user_home, "codex", &cm_bin)?;
        out.push(format!("  • Registered Codex hooks in {}", p.display()));
    }
    if opts.antigravity {
        let p = install_harness_hook(user_home, "antigravity", &cm_bin)?;
        out.push(format!(
            "  • Registered Antigravity hooks in {}",
            p.display()
        ));
    }
    if opts.live_rules {
        let repo = discover_git_repo(cwd).context("`--live-rules` requires a Git repository")?;
        let include_cursor = cwd.join(".cursor").exists() || user_home.join(".cursor").exists();
        let cfg = enable_live_rules(&repo, include_cursor)?;
        out.push(format!(
            "  • Enabled live-rules fallback ({}) excluded via `.git/info/exclude`",
            cfg.targets.join(", ")
        ));
    }

    Ok(out.join("\n"))
}

fn install_harness_hook(user_home: &Path, harness: &str, cm_bin: &str) -> Result<PathBuf> {
    let cfg_path = match harness {
        "claude" => user_home.join(".claude").join("settings.json"),
        "codex" => user_home.join(".codex").join("hooks.json"),
        "antigravity" => user_home.join(".gemini").join("config").join("hooks.json"),
        _ => anyhow::bail!("Unsupported harness `{harness}`"),
    };
    if let Some(parent) = cfg_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let _ = backup_file_once(&cfg_path)?;

    let mut root: Value = fs::read_to_string(&cfg_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| json!({}));

    let cmd_for = |ev: &str| format!("\"{cm_bin}\" hook {harness} --event {ev}");

    if harness == "antigravity" {
        root["hooks"]["PreInvocation"] =
            json!([{ "hooks": [{ "type": "command", "command": cmd_for("PreInvocation") }] }]);
        root["hooks"]["PreToolUse"] = json!([{ "matcher": "*", "hooks": [{ "type": "command", "command": cmd_for("PreToolUse") }] }]);
        root["hooks"]["PostToolUse"] = json!([{ "matcher": "*", "hooks": [{ "type": "command", "command": cmd_for("PostToolUse") }] }]);
        root["hooks"]["Stop"] =
            json!([{ "hooks": [{ "type": "command", "command": cmd_for("Stop") }] }]);
    } else if harness == "claude" {
        root["hooks"]["SessionStart"] =
            json!([{ "hooks": [{ "type": "command", "command": cmd_for("SessionStart") }] }]);
        root["hooks"]["UserPromptSubmit"] =
            json!([{ "hooks": [{ "type": "command", "command": cmd_for("UserPromptSubmit") }] }]);
        root["hooks"]["PreToolUse"] = json!([{ "matcher": ".*", "hooks": [{ "type": "command", "command": cmd_for("PreToolUse") }] }]);
        root["hooks"]["PostToolUse"] = json!([{ "matcher": ".*", "hooks": [{ "type": "command", "command": cmd_for("PostToolUse") }] }]);
        root["hooks"]["PostToolUseFailure"] = json!([{ "matcher": "Bash|PowerShell", "hooks": [{ "type": "command", "command": cmd_for("PostToolUseFailure") }] }]);
        root["hooks"]["Stop"] =
            json!([{ "hooks": [{ "type": "command", "command": cmd_for("Stop") }] }]);
    } else {
        root["hooks"]["SessionStart"] =
            json!([{ "hooks": [{ "type": "command", "command": cmd_for("SessionStart") }] }]);
        root["hooks"]["UserPromptSubmit"] =
            json!([{ "hooks": [{ "type": "command", "command": cmd_for("UserPromptSubmit") }] }]);
        root["hooks"]["PreToolUse"] = json!([{ "matcher": ".*", "hooks": [{ "type": "command", "command": cmd_for("PreToolUse") }] }]);
        root["hooks"]["PostToolUse"] = json!([{ "matcher": ".*", "hooks": [{ "type": "command", "command": cmd_for("PostToolUse") }] }]);
        root["hooks"]["Stop"] =
            json!([{ "hooks": [{ "type": "command", "command": cmd_for("Stop") }] }]);
    }

    fs::write(&cfg_path, serde_json::to_string_pretty(&root)?)
        .with_context(|| format!("Failed writing {}", cfg_path.display()))?;
    Ok(cfg_path)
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
        } else if flag == "--git-hook" && file.is_file() {
            if let Ok(txt) = fs::read_to_string(&file) {
                if txt.contains("cm audit-privacy") {
                    let _ = fs::remove_file(&file);
                    actions.push(format!("Removed {}", file.display()));
                }
            }
        }
    }

    if all || args.iter().any(|a| a == "--live-rules") {
        if let Some(repo) = discover_git_repo(cwd) {
            if disable_live_rules(&repo)? {
                actions
                    .push("Removed live-rules files and `.git/info/exclude` entries".to_string());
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
        std::fs::create_dir_all(home.path().join(".codeium/windsurf")).unwrap();
        let preview = run_init(ws.path(), home.path(), &InitOptions::default()).unwrap();
        assert!(preview.contains("Read-Only Preview (0 files modified)"));
        assert!(
            preview.contains("Suggested copy-paste setup: cm init "),
            "read-only preview must suggest a single copy-paste command: {preview}"
        );
        assert!(preview.contains("--claude"));
        assert!(preview.contains("--codex"));
        assert!(preview.contains("--live-rules"));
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
}
