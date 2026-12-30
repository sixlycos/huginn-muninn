#![forbid(unsafe_code)]

pub(crate) mod auto;
mod discovery;
pub(crate) mod patterns;
mod recipe;
mod target;

use std::cmp::Reverse;
use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{bail, ensure, Context, Result};
use muninn_recorder::{git_store::GitRepoPaths, signals::scrub_secrets};
use muninn_rules::local_safety::find_live_secret_line;
use muninn_vault::store::{
    read_cli_notes, resolve_cli_project_dir, update_cli_note, CliNote, SHARED_GLOBAL_PROJECT_DIR,
};
use regex::Regex;
use serde::Serialize;
use tempfile::NamedTempFile;

pub(crate) use discovery::first_check;

#[derive(PartialEq, Eq, Clone, Copy)]
pub(super) enum Mode {
    Off,
    Project,
    Shared,
}

pub(super) fn mode() -> Mode {
    match std::env::var("MUNINN_LEARN").as_deref() {
        Err(std::env::VarError::NotPresent) | Ok("shared" | "1") => Mode::Shared,
        Ok(s) if s.eq_ignore_ascii_case("project") => Mode::Project,
        _ => Mode::Off,
    }
}

pub(super) fn safe_path(path: &str) -> bool {
    path.len() <= 96
        && path.split('/').all(|part| {
            !part.is_empty()
                && !part.starts_with('.')
                && part
                    .chars()
                    .all(|c| c.is_alphanumeric() || "-_.".contains(c))
        })
}

pub(super) fn source_path(path: &str) -> bool {
    safe_path(path)
        && matches!(
            path.rsplit('.').next(),
            Some("rs" | "ts" | "tsx" | "js" | "jsx" | "go" | "py")
        )
}

pub(super) fn test_path(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.starts_with("test_")
        || name.contains("_test.")
        || name.contains(".test.")
        || name.contains(".spec.")
        || path
            .split('/')
            .any(|part| matches!(part, "tests" | "__tests__" | "test"))
}

pub(crate) fn publish(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut tmp = NamedTempFile::new_in(path.parent().context("Missing memory directory")?)?;
    tmp.write_all(bytes)?;
    tmp.persist(path)?;
    Ok(())
}

/// Resolve the unified Markdown memory vault root for CLI commands & hooks:
/// 1. Explicit `MUNINN_MEMORY_ROOT` / `MEMORY_ROOT` / `MEMORY_SYNC_TARGET_ROOT`.
/// 2. `<muninn_home>/vault.path` pointer file (single-line path with `~` expansion).
/// 3. Fallback `<muninn_home>/vault` (initialized lazily only on `muninn remember`).
pub(crate) fn resolve_cli_vault_root(muninn_home: &Path) -> PathBuf {
    for var in [
        "MUNINN_MEMORY_ROOT",
        "MEMORY_ROOT",
        "MEMORY_SYNC_TARGET_ROOT",
    ] {
        if let Ok(val) = std::env::var(var) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed);
            }
        }
    }
    if let Some(pointed) = muninn_vault::read_vault_path_pointer(muninn_home) {
        return pointed;
    }
    muninn_home.join("vault")
}

// The exact string will be passed back to the host shell. Accept only a single
// printable literal, including Cargo integration tests verified in this checkout.
pub(crate) fn codex_check(cmd: &str, root: &Path) -> bool {
    cmd.trim() == cmd
        && cmd
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b" -_./".contains(&b))
        && recipe::recognize(cmd, root)
            .is_some_and(|r| !matches!(r.key.as_str(), "rust.build" | "node.build"))
}

const USAGE: &str = "muninn remember [--global] KEY \"FACT\"  (up to 160 characters)
muninn recall [--global] [--archived] [--limit N] [--json] [WORDS...]
muninn archive [--global] KEY";

pub(crate) struct Memory {
    vault_root: PathBuf,
    project_dir: Option<String>,
}

#[derive(Serialize)]
struct Hit {
    scope: &'static str,
    #[serde(flatten)]
    note: CliNote,
}

impl Hit {
    fn line(&self) -> String {
        format!(
            "[{} #{}] {}: {}",
            self.scope, self.note.revision, self.note.key, self.note.text
        )
    }
}

impl Memory {
    pub(crate) fn new(repo: Option<&GitRepoPaths>, home: &Path) -> Self {
        let vault_root = resolve_cli_vault_root(home);
        let project_dir =
            repo.map(|r| resolve_cli_project_dir(&vault_root, &r.repo_top, &r.common_git_dir));
        Self {
            vault_root,
            project_dir,
        }
    }

    fn notes(&self, global_only: bool, archived: bool) -> Result<Vec<Hit>> {
        let mut hits = Vec::new();
        if let Some(proj_dir) = self.project_dir.as_deref().filter(|_| !global_only) {
            for note in read_cli_notes(&self.vault_root, proj_dir, archived)? {
                hits.push(Hit {
                    scope: "project",
                    note,
                });
            }
        }
        let local_keys: HashSet<_> = hits.iter().map(|h| h.note.key.clone()).collect();
        for note in read_cli_notes(&self.vault_root, SHARED_GLOBAL_PROJECT_DIR, archived)? {
            if archived || !local_keys.contains(&note.key) {
                hits.push(Hit {
                    scope: "global",
                    note,
                });
            }
        }
        Ok(hits)
    }

    fn change(&self, global: bool, key: &str, text: Option<&str>) -> Result<Option<u64>> {
        let target_project = if global {
            SHARED_GLOBAL_PROJECT_DIR
        } else {
            self.project_dir.as_deref().context(
                "Project memory requires a Git repository. Use --global only for shared facts.",
            )?
        };
        let normalized = key.to_lowercase();
        ensure!(
            normalized.starts_with(char::is_alphanumeric)
                && normalized.chars().count() <= 48
                && normalized
                    .chars()
                    .all(|c| c.is_alphanumeric() || "-_.".contains(c)),
            "Use a short topic key (letters, numbers, dot, dash or underscore, up to 48 characters)"
        );
        let text = text.map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "));
        if let Some(fact) = &text {
            ensure!(
                (1..=160).contains(&fact.chars().count()) && !fact.contains(char::is_control),
                "{USAGE}"
            );
        }
        let input = format!("{key} {}", text.as_deref().unwrap_or_default());
        static CREDENTIAL: OnceLock<Regex> = OnceLock::new();
        let credential = CREDENTIAL.get_or_init(|| {
            Regex::new(concat!(
                r#"(?i)(?:password|passwd|pwd|secret|token|api[_-]?key|private[_-]?key|secret[_-]?key)["']?\s*[:=]|://[^/\s]+:[^/\s]+@|"#,
                "-----",
                "BEGIN [^-]*PRIVATE KEY",
                "-----"
            ))
            .unwrap()
        });
        ensure!(
            !credential.is_match(&input)
                && find_live_secret_line(&input).is_none()
                && scrub_secrets(&input) == input,
            "Possible credential. Remove it before saving a memory."
        );
        update_cli_note(
            &self.vault_root,
            target_project,
            &normalized,
            text.as_deref(),
        )
    }

    // Free text search is explicit. Hooks only match a named topic, never words in the fact.
    pub(crate) fn prompt_hint(&self, prompt: &str) -> Option<String> {
        let prompt = prompt.chars().take(4096).collect::<String>().to_lowercase();
        for (scope, proj_dir) in [
            ("project", self.project_dir.as_deref()),
            ("global", Some(SHARED_GLOBAL_PROJECT_DIR)),
        ] {
            let Some(proj_dir) = proj_dir else { continue };
            let Ok(notes) = read_cli_notes(&self.vault_root, proj_dir, false) else {
                continue;
            };
            if let Some(hit) = notes
                .into_iter()
                .filter(|n| n.is_topic_note && topic_matches(&prompt, &n.key))
                .map(|note| Hit { scope, note })
                .max_by_key(|h| (h.note.key.chars().count(), h.note.revision))
            {
                return Some(format!("Memory {}", hit.line()));
            }
        }
        None
    }

    fn recall(&self, args: &[String]) -> Result<()> {
        let (mut global, mut archived, mut json) = (false, false, false);
        let mut limit = 3usize;
        let mut terms = Vec::new();
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--global" => global = true,
                "--archived" => archived = true,
                "--json" => json = true,
                "--limit" => limit = args.next().context(USAGE)?.parse().context(USAGE)?,
                s if s.starts_with('-') => bail!("{USAGE}"),
                s => terms.extend(s.split_whitespace().map(str::to_lowercase)),
            }
        }
        ensure!((1..=20).contains(&limit), "--limit must be in 1..=20");
        let mut hits = self.notes(global, archived)?;
        hits.retain(|h| {
            let key_low = h.note.key.to_lowercase();
            let text_low = h.note.text.to_lowercase();
            terms
                .iter()
                .all(|t| key_low.contains(t) || text_low.contains(t))
        });
        hits.sort_by_key(|h| {
            Reverse((
                terms.contains(&h.note.key),
                terms.iter().filter(|t| h.note.key.contains(*t)).count(),
                h.scope == "project",
                h.note.at,
                h.note.revision,
            ))
        });
        hits.truncate(limit);
        if json {
            println!("{}", serde_json::to_string(&hits)?);
        } else {
            for hit in hits {
                println!("{}", hit.line());
            }
        }
        Ok(())
    }

    pub(crate) fn command(&self, name: &str, args: &[String]) -> Result<i32> {
        if args.first().is_some_and(|a| a == "-h" || a == "--help") {
            println!("{USAGE}");
        } else if name == "recall" {
            self.recall(args)?;
        } else {
            let global = args.first().is_some_and(|a| a == "--global");
            let (key, rest) = args[usize::from(global)..].split_first().context(USAGE)?;
            let text = match name {
                "remember" if !rest.is_empty() => Some(rest.join(" ")),
                "archive" if rest.is_empty() => None,
                _ => bail!("{USAGE}"),
            };
            let scope = if global { "global" } else { "project" };
            match self.change(global, key, text.as_deref())? {
                Some(id) if text.is_some() => println!("[{scope} #{id}] {key} saved"),
                Some(_) => println!("[{scope}] {key} archived"),
                None => println!("[{scope}] {key} unchanged"),
            }
        }
        Ok(0)
    }
}

fn topic_matches(prompt: &str, key: &str) -> bool {
    if key.chars().count() < 2 {
        return false;
    }
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    prompt.match_indices(key).any(|(i, _)| {
        !(key.starts_with(word) && prompt[..i].ends_with(word)
            || key.ends_with(word) && prompt[i + key.len()..].starts_with(word))
    })
}
