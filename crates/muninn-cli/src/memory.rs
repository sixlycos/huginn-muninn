mod book;
mod learned;
mod recipe;
mod repair;
mod replay;
mod store;

use std::cmp::Reverse;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{bail, ensure, Context, Result};
use muninn_recorder::{git_store::GitRepoPaths, signals::scrub_secrets};
use muninn_rules::local_safety::find_live_secret_line;
use regex::Regex;
use serde::Serialize;

use book::Evidence;
pub(crate) use learned::{observe_batch, observe_edits, observe_shell, pending, start_run, Check};
use repair::Repair;
pub(crate) use replay::demo_report;
use store::Note;

const USAGE: &str = "muninn remember [--global] KEY \"FACT\"  (up to 160 characters)
muninn recall [--auto] [--global] [--archived] [--limit N] [--json] [WORDS...]
muninn recall --html FILE.html
muninn archive [--global] KEY";

pub(crate) struct Memory {
    root: Option<PathBuf>,
    project: Option<PathBuf>,
    global: PathBuf,
}

#[derive(Serialize)]
struct Hit {
    scope: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    evidence: Option<Evidence>,
    #[serde(skip_serializing_if = "Option::is_none")]
    repair: Option<Repair>,
    #[serde(skip_serializing_if = "Option::is_none")]
    file_state: Option<&'static str>,
    #[serde(flatten)]
    note: Note,
}

impl Hit {
    fn lesson(&self, code: &str, types: &str, manual: &[Hit]) -> bool {
        self.note.key == code
            && !manual.iter().any(|m| m.shadows(self))
            && self
                .repair
                .as_ref()
                .is_some_and(|r| r.types.as_deref() == Some(types) && r.edit.is_some())
    }

    fn shadows(&self, automatic: &Self) -> bool {
        self.note.key == automatic.note.key.to_lowercase()
            || automatic
                .note
                .key
                .split_once('.')
                .is_some_and(|(_, task)| task == self.note.key)
    }

    fn line(&self) -> String {
        if let Some(proof) = self.evidence {
            if let Some(repair) = &self.repair {
                let mut line = format!("[{} {}] {}", self.scope, proof.label(), self.note.key);
                if let Some(types) = &repair.types {
                    line.push_str(&format!(" ({types})"));
                }
                if let Some(edit) = &repair.edit {
                    line.push_str(&format!(" {edit}"));
                }
                if let Some((path, command)) = self.note.text.split_once(" changed before ") {
                    let changed = if self.file_state == Some("changed") {
                        " [changed]"
                    } else {
                        ""
                    };
                    return format!("{line} | {path}{changed} | {command}");
                }
                return format!("{line} | {}", self.note.text);
            }
            return format!(
                "[{} {}] {}: {}",
                self.scope,
                proof.label(),
                self.note.key,
                self.note.text
            );
        }
        format!(
            "[{} #{}] {}: {}",
            self.scope, self.note.revision, self.note.key, self.note.text
        )
    }
}

impl Memory {
    pub(crate) fn new(repo: Option<&GitRepoPaths>, home: &Path) -> Self {
        Self {
            root: repo.map(|r| r.repo_top.clone()),
            project: repo.map(|r| r.common_git_dir.join("muninn/memory")),
            global: home.join("memory"),
        }
    }

    fn notes(&self, global_only: bool, archived: bool) -> Result<Vec<Hit>> {
        let mut hits = Vec::new();
        if let Some(dir) = self.project.as_ref().filter(|_| !global_only) {
            for note in store::notes(dir, archived)? {
                hits.push(Hit {
                    scope: "project",
                    evidence: None,
                    repair: None,
                    file_state: None,
                    note,
                });
            }
        }
        let local_keys: std::collections::HashSet<_> =
            hits.iter().map(|h| h.note.key.clone()).collect();
        for note in store::notes(&self.global, archived)? {
            if archived || !local_keys.contains(&note.key) {
                hits.push(Hit {
                    scope: "global",
                    evidence: None,
                    repair: None,
                    file_state: None,
                    note,
                });
            }
        }
        Ok(hits)
    }

    fn change(&self, global: bool, key: &str, text: Option<&str>) -> Result<Option<u64>> {
        let dir = if global {
            &self.global
        } else {
            self.project.as_ref().context(
                "Project memory requires a Git repository. Use --global only for shared facts.",
            )?
        };
        let normalized = key.to_lowercase();
        ensure!(
            normalized.starts_with(char::is_alphanumeric) && normalized.chars().count() <= 48
                && normalized.chars().all(|c| c.is_alphanumeric() || "-_.".contains(c)),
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
        let credential = CREDENTIAL.get_or_init(|| Regex::new(
            r#"(?i)(?:password|passwd|pwd|secret|token|api[_-]?key|private[_-]?key|secret[_-]?key)["']?\s*[:=]|://[^/\s]+:[^/\s]+@|-----BEGIN [^-]*PRIVATE KEY-----"#
        ).unwrap());
        ensure!(
            !credential.is_match(&input)
                && find_live_secret_line(&input).is_none()
                && scrub_secrets(&input) == input,
            "Possible credential. Remove it before saving a memory."
        );
        store::update(dir, &normalized, text)
    }

    // Free text search is explicit. Hooks only match a named topic, never words in the fact.
    pub(crate) fn prompt_hint(&self, prompt: &str) -> Option<String> {
        let original = prompt.chars().take(4096).collect::<String>();
        let prompt = original.to_lowercase();
        let mut manual = Vec::new();
        for (scope, dir) in [
            ("project", self.project.as_ref()),
            ("global", Some(&self.global)),
        ] {
            let Some(dir) = dir else { continue };
            let notes = store::notes(dir, false).ok()?;
            manual.extend(notes.into_iter().map(|note| Hit {
                scope,
                note,
                evidence: None,
                repair: None,
                file_state: None,
            }));
            if let Some(hit) = manual
                .iter()
                .filter(|h| topic_matches(&prompt, &h.note.key))
                .max_by_key(|h| (h.note.key.chars().count(), h.note.revision))
            {
                return Some(format!("Memory {}", hit.line()));
            }
        }
        learned::hint(self, &prompt, &original, &manual)
    }

    fn recall(&self, args: &[String]) -> Result<()> {
        if let [flag, file] = args {
            if flag == "--html" {
                return replay::snapshot(self, Path::new(file));
            }
        }
        let (mut global, mut archived, mut json, mut auto) = (false, false, false, false);
        let mut limit = 3usize;
        let mut terms = Vec::new();
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--global" => global = true,
                "--auto" => auto = true,
                "--archived" => archived = true,
                "--json" => json = true,
                "--limit" => limit = args.next().context(USAGE)?.parse().context(USAGE)?,
                s if s.starts_with('-') => bail!("{USAGE}"),
                s => terms.extend(s.split_whitespace().map(str::to_lowercase)),
            }
        }
        ensure!((1..=20).contains(&limit), "--limit must be in 1..=20");
        let mut hits = if auto {
            Vec::new()
        } else {
            self.notes(global, archived)?
        };
        for hit in learned::hits(self, global, archived, None) {
            if archived || !hits.iter().any(|h| h.evidence.is_none() && h.shadows(&hit)) {
                hits.push(hit);
            }
        }
        hits.retain(|h| {
            let text = h.note.text.to_lowercase();
            terms.iter().all(|t| {
                h.note.key.to_lowercase().contains(t)
                    || text.contains(t)
                    || learned::matches_topic(h, t)
            })
        });
        hits.sort_by_key(|h| {
            Reverse((
                terms.contains(&h.note.key),
                h.evidence.is_none(),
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

fn demo_commands(root: &Path, home: &Path) -> Result<()> {
    for (i, cmd) in [
        "cargo test",
        "cargo test",
        "cargo test --workspace",
        "cargo test --workspace",
    ]
    .iter()
    .enumerate()
    {
        let sample = serde_json::json!({"tool_name":"Bash","session_id":format!("demo-{i}"),"tool_input":{"command":cmd}});
        crate::hook::handle_hook_command_full(
            "claude",
            "PostToolUse",
            &serde_json::to_vec(&sample)?,
            root,
            home,
        );
    }
    Ok(())
}

pub(crate) fn demo() -> Result<()> {
    use muninn_recorder::git_store::discover_git_repo;
    use std::fs;

    let temp = tempfile::tempdir()?;
    let home = temp.path().join("shared");
    let a = temp.path().join("a");
    let b = temp.path().join("b");
    for root in [&a, &b] {
        fs::create_dir_all(root.join(".git"))?;
        fs::write(root.join("Cargo.toml"), "[workspace]\nmembers = []\n")?;
    }
    demo_commands(&a, &home)?;
    let project = |root: &Path| Memory::new(discover_git_repo(root).as_ref(), &home);
    let query = "How do I test this change?";
    let Some(current) = project(&a).prompt_hint(query) else {
        println!("No automatic memory available. Check MUNINN_LEARN.");
        return Ok(());
    };
    let other = project(&b)
        .prompt_hint(query)
        .unwrap_or_else(|| "sharing disabled".into());
    let old = learned::hits(&project(&a), false, true, None)
        .into_iter()
        .next()
        .context("Missing archive")?;
    temp.close()?;
    println!(
        "Replay of 4 successful sessions, no remember    {query}\n  Repo A    {current}\n  Repo B    {other}\n  archived  {}",
        old.line()
    );
    Ok(())
}
