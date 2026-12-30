#![forbid(unsafe_code)]

use std::collections::HashSet;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuleSpec {
    pub id: String,
    #[serde(default)]
    pub languages: Vec<String>,
    #[serde(default)]
    pub paths: Vec<String>,
    /// Intuitive code snippet pattern supporting `$VAR` (single expr) and `$$$` (variadic args)
    #[serde(default)]
    pub pattern: Option<String>,
    #[serde(default)]
    pub pattern_any: Vec<String>,
    /// Optional raw regex for advanced users
    #[serde(default)]
    pub regex: Option<String>,
    #[serde(default)]
    pub when_file_mentions: Vec<String>,
    #[serde(default)]
    pub unless_file_contains: Vec<String>,
    #[serde(default = "default_severity")]
    pub severity: String, // "warning" | "error"
    pub message: String,
    #[serde(default)]
    pub suggest_fix: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_severity() -> String {
    "warning".to_string()
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RulesFile {
    #[serde(default)]
    pub disabled_rules: Vec<String>,
    #[serde(default)]
    pub rules: Vec<RuleSpec>,
}

pub fn builtin_default_rules() -> Vec<RuleSpec> {
    vec![
        RuleSpec {
            id: "win-sqlite-no-os-replace".to_string(),
            languages: vec!["python".to_string()],
            paths: Vec::new(),
            pattern: Some("os.replace($SRC, $DST)".to_string()),
            pattern_any: Vec::new(),
            regex: None,
            when_file_mentions: vec!["sqlite".to_string(), ".db".to_string()],
            unless_file_contains: Vec::new(),
            severity: "error".to_string(),
            message: "Do not os.replace() an open SQLite database on Windows (triggers file lock error).".to_string(),
            suggest_fix: Some("Use sqlite3.Connection.backup() instead.".to_string()),
            enabled: true,
        },
        RuleSpec {
            id: "node22-no-direct-cmd-spawn".to_string(),
            languages: vec!["typescript".to_string(), "tsx".to_string(), "javascript".to_string()],
            paths: Vec::new(),
            pattern: None,
            pattern_any: Vec::new(),
            regex: Some(r"\b(?:spawn|execFile|spawnSync|execFileSync)\s*\(\s*['\x22`][^'\x22`]+\.(?:cmd|bat)['\x22`]".to_string()),
            when_file_mentions: Vec::new(),
            unless_file_contains: vec!["shell: true".to_string(), "shell:true".to_string()],
            severity: "error".to_string(),
            message: "Node 22+ throws EINVAL when spawning .cmd/.bat directly on Windows.".to_string(),
            suggest_fix: Some("Invoke the .exe binary directly or pass `{ shell: true }`.".to_string()),
            enabled: true,
        },
        RuleSpec {
            id: "webhook-verify-signature".to_string(),
            languages: vec![
                "typescript".to_string(),
                "tsx".to_string(),
                "javascript".to_string(),
                "python".to_string(),
                "go".to_string(),
                "rust".to_string(),
            ],
            paths: vec!["**/*{webhook,stripe,creem,paddle}*".to_string()],
            pattern: None,
            pattern_any: vec![
                "db.update($$$)".to_string(),
                "db.insert($$$)".to_string(),
            ],
            regex: Some(r"\b(?:prisma\.[A-Za-z0-9_]+\.(?:create|update|upsert)|db\.(?:update|insert))\s*\(".to_string()),
            when_file_mentions: Vec::new(),
            unless_file_contains: vec![
                "constructEvent".to_string(),
                "verifySignature".to_string(),
                "timingSafeEqual".to_string(),
                "createHmac".to_string(),
                "hmac".to_string(),
                "svix".to_string(),
            ],
            severity: "error".to_string(),
            message: "Payment webhook mutates database records without apparent signature verification.".to_string(),
            suggest_fix: Some("Verify webhook signature & idempotency key before mutating state.".to_string()),
            enabled: true,
        },
    ]
}

/// Merge built-in defaults + legacy `~/.cm/rules.toml` (read-compatible, never auto-migrated)
/// + global `~/.muninn/rules.toml` + legacy repo `.cm/rules.toml` + repo `.muninn/rules.toml`.
pub fn load_effective_rules(muninn_home: &Path, repo_root: Option<&Path>) -> Vec<RuleSpec> {
    let mut disabled = HashSet::new();
    let mut by_id: Vec<RuleSpec> = builtin_default_rules();

    let mut layer_paths = Vec::new();
    if muninn_home
        .file_name()
        .and_then(|s| s.to_str())
        .is_some_and(|n| n == ".muninn")
    {
        if let Some(parent) = muninn_home.parent() {
            let legacy_global = parent.join(".cm").join("rules.toml");
            if legacy_global.is_file() {
                layer_paths.push(legacy_global);
            }
        }
    }
    layer_paths.push(muninn_home.join("rules.toml"));
    if let Some(root) = repo_root {
        layer_paths.push(root.join(".cm").join("rules.toml"));
        layer_paths.push(root.join(".muninn").join("rules.toml"));
    }

    for p in layer_paths {
        let Ok(raw) = fs::read_to_string(&p) else {
            continue;
        };
        let Ok(parsed) = toml::from_str::<RulesFile>(&raw) else {
            continue;
        };
        for d in parsed.disabled_rules {
            disabled.insert(d);
        }
        for rule in parsed.rules {
            if let Some(existing) = by_id.iter_mut().find(|r| r.id == rule.id) {
                *existing = rule;
            } else {
                by_id.push(rule);
            }
        }
    }

    by_id
        .into_iter()
        .filter(|r| r.enabled && !disabled.contains(&r.id))
        .collect()
}

pub fn append_rule_to_toml(toml_path: &Path, rule: &RuleSpec) -> Result<()> {
    let mut file_data = if toml_path.is_file() {
        let raw = fs::read_to_string(toml_path)
            .with_context(|| format!("failed reading rules file {}", toml_path.display()))?;
        if raw.trim().is_empty() {
            RulesFile::default()
        } else {
            toml::from_str::<RulesFile>(&raw).with_context(|| {
                format!(
                    "refusing to overwrite corrupt rules TOML at {}",
                    toml_path.display()
                )
            })?
        }
    } else {
        RulesFile::default()
    };

    if let Some(existing) = file_data.rules.iter_mut().find(|r| r.id == rule.id) {
        *existing = rule.clone();
    } else {
        file_data.rules.push(rule.clone());
    }

    if let Some(parent) = toml_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let rendered = toml::to_string_pretty(&file_data)?;
    let tmp = toml_path.with_extension(format!("toml.tmp.{}", std::process::id()));
    fs::write(&tmp, rendered.as_bytes())?;
    if let Err(err) = fs::rename(&tmp, toml_path) {
        let _ = fs::remove_file(toml_path);
        if let Err(err2) = fs::rename(&tmp, toml_path) {
            let _ = fs::remove_file(&tmp);
            return Err(err2).with_context(|| {
                format!(
                    "failed atomically updating {} (initial error: {err})",
                    toml_path.display()
                )
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use tempfile::TempDir;

    use super::{append_rule_to_toml, builtin_default_rules};

    #[test]
    fn append_rule_to_toml_rejects_corrupt_non_empty_toml_without_clobbering_file() {
        let dir = TempDir::new().unwrap();
        let rules_path = dir.path().join("rules.toml");
        let broken = "[[rules]\nid = \"user-handwritten-rule\"\nmessage = \"do not lose me\"\n";
        fs::write(&rules_path, broken).unwrap();

        let sample_rule = builtin_default_rules().into_iter().next().unwrap();
        let res = append_rule_to_toml(&rules_path, &sample_rule);
        assert!(res.is_err(), "corrupt non-empty rules.toml must return Err");
        assert_eq!(
            fs::read_to_string(&rules_path).unwrap(),
            broken,
            "corrupt rules.toml must remain completely untouched on parse failure"
        );

        // Empty file is allowed and initialized cleanly
        let empty_path = dir.path().join("empty_rules.toml");
        fs::write(&empty_path, "   \n").unwrap();
        append_rule_to_toml(&empty_path, &sample_rule).unwrap();
        assert!(fs::read_to_string(&empty_path)
            .unwrap()
            .contains(&sample_rule.id));
    }
}
