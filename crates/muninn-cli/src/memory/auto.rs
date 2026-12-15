//! Per-worktree approvals live outside the checkout. Git history can propose, never grant.
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use anyhow::{bail, ensure, Context, Result};
use muninn_recorder::cochange::CochangeCache;
use muninn_recorder::git_store::{read_head_and_branch, GitRepoPaths};
use serde::{Deserialize, Serialize};

use super::{learned, store, target};

mod activity;
pub(crate) mod turn;
mod worker;
pub(crate) use worker::{after_edit, warning, watched};

// Keep the entire permission domain separate, including worker locks, prior
// trials, queued work, undo receipts and pending Codex notifications.
const AUTO_DIR: &str = "auto-v2";

const USAGE: &str =
    "muninn auto list | try SOURCE | enable SOURCE | status | receipt [--json] | revoke SOURCE | revoke --all
Use Git-root-relative paths. Try runs project code once. Enable allows that test on future
edits in this trusted worktree via an existing PostToolUse hook. No hooks are installed.";

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum State {
    Trial,
    Watching,
    Queued,
    Running,
    Unverified,
    Passed(usize),
    Reused(usize),
    Failed(Failure),
    Paused,
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Failure {
    Worker,
    Launch,
    Check,
}

#[derive(Serialize, Deserialize)]
struct Receipt {
    snapshot: String,
    passed: Option<usize>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Rule {
    test: String,
    command: String,
    inputs: String,
    source_hash: String,
    state: State,
    #[serde(default)]
    queued_at_ms: i64,
    #[serde(default)]
    pending_changes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending_turn: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    receipt: Option<Receipt>,
}

type Rules = BTreeMap<String, Rule>;

// A copied 4.x ledger must not confer authority even in a new directory.
#[derive(Default, Serialize, Deserialize)]
enum ApprovalFormat {
    #[default]
    V2,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Ledger {
    format: ApprovalFormat,
    rules: Rules,
    history: activity::History,
}

pub(crate) fn directory(repo: &GitRepoPaths, home: &Path) -> Result<PathBuf> {
    let root = repo.repo_top.canonicalize()?;
    let git = repo.git_dir.canonicalize()?;
    let id = blake3::hash(&serde_json::to_vec(&(&root, git))?);
    let dir = home.join(AUTO_DIR).join(id.to_hex().as_str());
    ensure!(
        dir.is_absolute()
            && !dir
                .ancestors()
                .find(|p| p.exists())
                .context("unavailable Muninn home")?
                .canonicalize()?
                .starts_with(root),
        "Use an absolute MUNINN_HOME outside the checkout"
    );
    Ok(dir)
}

fn load(dir: &Path) -> Result<Ledger> {
    if !dir.join("tests.json").try_exists()? {
        return Ok(Ledger::default());
    }
    // On Windows an open reader can prevent the worker's atomic replacement.
    let reader = lockfile(dir, "writer.lock")?;
    reader.lock_shared()?;
    load_locked(dir)
}

fn load_locked(dir: &Path) -> Result<Ledger> {
    let path = dir.join("tests.json");
    if !path.try_exists()? {
        return Ok(Ledger::default());
    }
    let meta = path.symlink_metadata()?;
    ensure!(
        meta.is_file() && meta.len() <= 128 * 1024,
        "Invalid approval file"
    );
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    File::open(path)?.take(128 * 1024).read_to_end(&mut bytes)?;
    Ok(serde_json::from_slice(&bytes)?)
}

fn lockfile(dir: &Path, name: &str) -> Result<File> {
    Ok(File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join(name))?)
}

fn edit<T>(dir: &Path, change: impl FnOnce(&mut Rules) -> Result<T>) -> Result<T> {
    update(dir, |ledger| change(&mut ledger.rules))
}

fn update<T>(dir: &Path, change: impl FnOnce(&mut Ledger) -> Result<T>) -> Result<T> {
    fs::create_dir_all(dir)?;
    let writer = lockfile(dir, "writer.lock")?;
    writer.lock()?;
    let mut ledger = load_locked(dir)?;
    let before = serde_json::to_vec(&ledger)?;
    let result = change(&mut ledger)?;
    let mut bytes = serde_json::to_vec(&ledger)?;
    if bytes != before {
        while bytes.len() > 128 * 1024 && ledger.history.pop_front().is_some() {
            bytes = serde_json::to_vec(&ledger)?;
        }
        ensure!(
            ledger.rules.len() <= 64 && bytes.len() <= 128 * 1024,
            "Revoke an old test first"
        );
        store::publish(&dir.join("tests.json"), &bytes)?;
    }
    Ok(result)
}

fn digest(root: &Path, name: &str) -> Result<String> {
    let path = root.join(name);
    let meta = path.symlink_metadata()?;
    ensure!(
        meta.is_file()
            && meta.len() <= 2 * 1024 * 1024
            && path.canonicalize()?.starts_with(root.canonicalize()?),
        "Unsafe or oversized input"
    );
    Ok(blake3::hash(&fs::read(path)?).to_hex().to_string())
}

fn cargo(root: &Path) -> Result<PathBuf> {
    let path = std::env::var_os("PATH").context("missing PATH")?;
    let exe = std::env::split_paths(&path)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(format!("cargo{}", std::env::consts::EXE_SUFFIX)))
        .find(|p| p.is_file())
        .context("cargo unavailable")?;
    ensure!(
        !exe.canonicalize()?.starts_with(root.canonicalize()?),
        "Use Cargo outside this worktree"
    );
    Ok(exe)
}

fn inputs(repo: &GitRepoPaths, test: &str, include_lock: bool) -> Result<String> {
    let root = &repo.repo_top;
    let mut files = vec![
        test,
        "Cargo.toml",
        "build.rs",
        ".cargo/config.toml",
        ".cargo/config",
        "rust-toolchain",
        "rust-toolchain.toml",
    ];
    let member_files;
    if let Some((member, _)) = test.rsplit_once("/tests/") {
        member_files = [format!("{member}/Cargo.toml"), format!("{member}/build.rs")];
        files.extend(member_files.iter().map(String::as_str));
    }
    if include_lock {
        files.push("Cargo.lock");
    }
    let mut hash = blake3::Hasher::new();
    let (head, branch) = read_head_and_branch(repo);
    ensure!(head.is_some(), "Missing HEAD");
    hash.update(&serde_json::to_vec(&(
        cargo(root)?,
        &branch,
        (branch == "HEAD").then_some(head),
    ))?);
    for name in files {
        hash.update(name.as_bytes());
        if root.join(name).try_exists()? {
            hash.update(digest(root, name)?.as_bytes());
        }
    }
    Ok(hash.finalize().to_hex().to_string())
}

fn candidate(root: &Path, cache: &CochangeCache, source: &str) -> Option<Rule> {
    if !learned::source_path(source) || !source.ends_with(".rs") || learned::test_path(source) {
        return None;
    }
    let (test, command) = cache
        .partners
        .get(source)?
        .iter()
        .filter(|test| learned::source_path(test))
        .find_map(|test| Some((test, target::for_file(root, test)?.command)))?;
    Some(Rule {
        test: test.clone(),
        command,
        inputs: String::new(),
        source_hash: String::new(),
        state: State::Trial,
        queued_at_ms: 0,
        pending_changes: 0,
        pending_turn: None,
        receipt: None,
    })
}

fn show(source: &str, rule: &Rule, cache: &CochangeCache) {
    println!(
        "{source} -> {} ({}/{} commits together)\n  {}",
        rule.test,
        cache.together(source, &rule.test),
        cache.file_commits[source],
        rule.command
    );
}

fn spawn_test(root: &Path, rule: &Rule) -> Result<Child> {
    let recipe = target::for_file(root, &rule.test).context("Missing Cargo target")?;
    ensure!(recipe.command == rule.command, "Test command changed");
    Ok(Command::new(cargo(root)?)
        .current_dir(root)
        .args(recipe.command.split_ascii_whitespace().skip(1))
        .env("MUNINN_AUTO", "off")
        .env("CARGO_NET_OFFLINE", "true")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?)
}

fn current(repo: &GitRepoPaths, source: &str, rule: &Rule) -> Result<(), State> {
    if !learned::source_path(source)
        || !learned::source_path(&rule.test)
        || target::for_file(&repo.repo_top, &rule.test).is_none_or(|r| r.command != rule.command)
        || !inputs(repo, &rule.test, true).is_ok_and(|s| s == rule.inputs)
    {
        return Err(State::Paused);
    }
    if digest(&repo.repo_top, source).map_err(|_| State::Paused)? != rule.source_hash {
        return Err(State::Unverified);
    }
    Ok(())
}

fn trial(repo: &GitRepoPaths, dir: &Path, source: &str, mut rule: Rule) -> Result<()> {
    let root = &repo.repo_top;
    edit(dir, |rules| {
        ensure!(
            rules
                .get(source)
                .is_none_or(|r| matches!(r.state, State::Trial | State::Paused)),
            "Already enabled. Revoke first."
        );
        rules.remove(source);
        Ok(())
    })?;
    let had_lock = root.join("Cargo.lock").try_exists()?;
    let before = inputs(repo, &rule.test, had_lock)?;
    rule.source_hash = digest(root, source)?;
    let passed = crate::runner::test_receipt(spawn_test(root, &rule)?)?;
    rule.inputs = inputs(repo, &rule.test, true)?;
    ensure!(
        before == inputs(repo, &rule.test, had_lock)? && current(repo, source, &rule).is_ok(),
        "Files changed during trial. Try again."
    );
    edit(dir, |rules| {
        ensure!(
            !rules.contains_key(source),
            "Another trial replaced this one"
        );
        rules.insert(source.into(), rule);
        Ok(())
    })?;
    println!("{passed} passed. Automation is off.\nTo allow this test after edits in this trusted worktree: muninn auto enable {source}");
    Ok(())
}

pub(crate) fn command(repo: Option<&GitRepoPaths>, home: &Path, args: &[String]) -> Result<i32> {
    let words: Vec<_> = args.iter().map(String::as_str).collect();
    if matches!(words.as_slice(), ["--help" | "-h"]) {
        println!("{USAGE}");
        return Ok(0);
    }
    let repo = repo.context("Run muninn auto in a Git worktree")?;
    let root = &repo.repo_top;
    let dir = || directory(repo, home);
    match words.as_slice() {
        [] | ["list"] | ["try", _] => {
            let cache = CochangeCache::preview(root).context("No readable Git history yet")?;
            if let ["try", source] = words.as_slice() {
                let rule = candidate(root, &cache, source)
                    .context("No supported related test for this source")?;
                show(source, &rule, &cache);
                trial(repo, &dir()?, source, rule)?;
            } else {
                let mut found = false;
                for source in cache.partners.keys() {
                    if let Some(rule) =
                        candidate(root, &cache, source).filter(|_| root.join(source).is_file())
                    {
                        show(source, &rule, &cache);
                        println!("  muninn auto try {source}");
                        found = true;
                    }
                }
                if !found {
                    println!("No related Cargo test yet. Look for 5 joint commits covering at least 60% of changes to a source.");
                }
                println!("Only try tests in a trusted checkout. Trials run code once with Cargo offline.");
            }
        }
        ["enable", source] => {
            let dir = dir()?;
            ensure!(dir.is_dir(), "Run muninn auto try SOURCE first");
            edit(&dir, |rules| {
                let rule = rules
                    .get_mut(*source)
                    .context("Run muninn auto try SOURCE first")?;
                ensure!(
                    rule.state == State::Trial && current(repo, source, rule).is_ok(),
                    "A fresh passing trial is required"
                );
                rule.state = State::Watching;
                Ok(())
            })?;
            println!("Enabled for {source} via PostToolUse. Requires an existing edit hook. To review setup: muninn init\nTo stop: muninn auto revoke {source}");
        }
        ["revoke", source] => {
            let dir = dir()?;
            if !dir.is_dir() {
                println!("No approvals for this worktree.");
            } else if *source == "--all" {
                let writer = lockfile(&dir, "writer.lock")?;
                writer.lock()?;
                store::publish(
                    &dir.join("tests.json"),
                    &serde_json::to_vec(&Ledger::default())?,
                )?;
                println!("Cleared all trials and approvals. Already started tests may finish.");
            } else {
                let removed = edit(&dir, |rules| Ok(rules.remove(*source).is_some()))?;
                if removed {
                    println!("Revoked {source}. Already started tests may finish.");
                } else {
                    println!("No matching approval. Check muninn auto status.");
                }
            }
        }
        ["status"] => worker::status(repo, &dir()?)?,
        ["receipt"] | ["receipt", "--json"] => {
            activity::show(repo, load(&dir()?)?, words.len() == 2)?
        }
        ["--drain"] => worker::drain(repo, &dir()?)?,
        _ => bail!(USAGE),
    }
    Ok(0)
}
