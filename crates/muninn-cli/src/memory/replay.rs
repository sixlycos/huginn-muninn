use std::fs;
use std::io::Write;
use std::path::Path;

use anyhow::{bail, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use muninn_recorder::git_store::discover_git_repo;
use serde::Serialize;
use serde_json::json;
use tempfile::NamedTempFile;

use super::{learned, Evidence, Hit, Memory};
use crate::hook::handle_hook_command_full;

#[derive(Serialize)]
struct Step {
    project: Option<String>,
    compatible: Option<String>,
    unrelated: Option<String>,
}

// The export schema deliberately has no fields for manual notes, console output, or file hashes.
#[derive(Serialize)]
struct Case {
    code: String,
    command: String,
    file: String,
    line: usize,
    column: usize,
    exit: i32,
    types: Option<String>,
    edit: Option<String>,
    at: i64,
    state: Option<&'static str>,
    steps: Vec<Step>,
}

#[derive(Serialize)]
struct Workflow {
    command: String,
    key: String,
    evidence: Evidence,
    revision: u64,
    archived: bool,
    shared: bool,
}

struct Report {
    cases: Vec<Case>,
    commands: Vec<Workflow>,
}

fn report(mem: &Memory) -> Result<Report> {
    let hits = learned::hits(mem, false, false, None);
    let shared = learned::hits(mem, true, false, None);
    let manual = mem.notes(false, false)?;
    let global_manual = mem.notes(true, false)?;
    let mut cases = Vec::new();
    for hit in hits
        .iter()
        .filter(|h| h.evidence == Some(Evidence::Recovery))
    {
        let Some(repair) = &hit.repair else { continue };
        let Some(site) = &repair.site else { continue };
        let Some((file, check)) = hit.note.text.split_once(" changed before ") else {
            continue;
        };
        let Some(command) = check.strip_suffix(" passed") else {
            continue;
        };
        let code = &hit.note.key;
        let preview = |list: &[Hit], notes: &[Hit]| -> Option<String> {
            let types = repair.types.as_deref()?;
            let line = list.iter().find(|h| h.lesson(code, types, notes))?.line();
            (line.chars().count() <= 120).then_some(line)
        };
        cases.push(Case {
            code: code.clone(),
            command: command.into(),
            file: file.into(),
            line: site.line,
            column: site.column,
            exit: site.exit,
            types: repair.types.clone(),
            edit: repair.edit.clone(),
            at: hit.note.at,
            state: hit.file_state,
            steps: vec![Step {
                project: preview(std::slice::from_ref(hit), &manual),
                compatible: preview(&shared, &global_manual),
                unrelated: None,
            }],
        });
    }
    cases.sort_by_key(|c| std::cmp::Reverse(c.at));
    let mut commands = Vec::new();
    for (archived, list) in [(false, hits), (true, learned::hits(mem, false, true, None))] {
        for hit in list {
            let Some(evidence @ (Evidence::Passed | Evidence::Observed)) = hit.evidence else {
                continue;
            };
            if hit.scope != "project" {
                continue;
            }
            // Revalidate even expired entries. Never export arbitrary text from the archive.
            let Some(recipe) = super::recipe::literal(&hit.note.text)
                .or_else(|| super::target::parse(&hit.note.text))
                .filter(|r| r.key == hit.note.key && r.command == hit.note.text)
            else {
                continue;
            };
            commands.push(Workflow {
                evidence,
                archived,
                revision: hit.note.revision,
                shared: !archived
                    && evidence == Evidence::Passed
                    && shared.iter().any(|h| {
                        h.note.key == recipe.key
                            && h.note.text == recipe.command
                            && !global_manual.iter().any(|m| m.shadows(h))
                    }),
                command: recipe.command,
                key: recipe.key,
            });
        }
    }
    commands.sort_by_key(|c| std::cmp::Reverse(c.revision));
    Ok(Report { cases, commands })
}

fn write(path: &Path, demo: bool, Report { cases, commands }: Report) -> Result<()> {
    ensure!(
        path.extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("html")),
        "Choose a new .html file"
    );
    let data = serde_json::to_string(&json!({"demo":demo,"cases":cases,"commands":commands}))?
        .replace('&', r"\u0026")
        .replace('<', r"\u003c")
        .replace('>', r"\u003e");
    let art = STANDARD.encode(include_bytes!("../../../../assets/hero.webp"));
    let html = include_str!("replay.html")
        .replace("__ART__", &art)
        .replace("__DATA__", &data);
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut output = NamedTempFile::new_in(parent)?;
    output.write_all(html.as_bytes())?;
    output
        .persist_noclobber(path)
        .context("Cannot create report. Choose an unused filename in an existing directory")?;
    println!(
        "{} recoveries · {} command revisions · {}",
        cases.len(),
        commands.len(),
        path.display()
    );
    Ok(())
}

pub(super) fn snapshot(mem: &Memory, path: &Path) -> Result<()> {
    ensure!(
        mem.project.is_some(),
        "Run inside a Git project to export its recoveries"
    );
    write(path, false, report(mem)?)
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
        let sample = json!({"tool_name":"Bash","session_id":format!("demo-{i}"),"tool_input":{"command":cmd}});
        handle_hook_command_full(
            "claude",
            "PostToolUse",
            &serde_json::to_vec(&sample)?,
            root,
            home,
        );
    }
    Ok(())
}

fn demo_project(root: &Path, home: &Path) -> Result<Memory> {
    for dir in [".git", "src"] {
        fs::create_dir_all(root.join(dir))?;
    }
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\n[package]\nname='example'\nversion='0.1.0'",
    )?;
    fs::write(root.join("pnpm-lock.yaml"), "")?;
    fs::write(
        root.join("package.json"),
        r#"{"scripts":{"typecheck":"tsc --noEmit"}}"#,
    )?;
    Ok(Memory::new(discover_git_repo(root).as_ref(), home))
}

fn replay_repairs(root: &Path, home: &Path, mem: &Memory) -> Result<Report> {
    let mut first = std::collections::BTreeMap::new();
    let rust = (
        "E0308", "src/lib.rs", "cargo check",
        "Exit code 101\nerror[E0308]: mismatched types\n  --> src/lib.rs:2:5\n   | expected \x60String\x60, found \x60&str\x60",
        "pub fn label() -> String {\n    \"muninn\"\n}",
        "pub fn label() -> String {\n    \"muninn\".to_owned()\n}",
    );
    let typescript = (
        "TS2322", "src/label.ts", "pnpm typecheck",
        "Exit code 2\nsrc/label.ts(1,7): error TS2322: Type 'number' is not assignable to type 'string'.",
        "const label: string = 7;",
        "const label: string = String(7);",
    );
    for (code, path, command, error, before, after) in [rust, typescript] {
        for turn in 1..=2 {
            let session = format!("demo-{code}-{turn}");
            for (event, source) in [
                ("PostToolUseFailure", before),
                ("PreToolUse", after),
                ("PostToolUse", after),
            ] {
                fs::write(root.join(path), source)?;
                let mut input = json!({
                    "tool_name":"Bash", "session_id":session, "tool_use_id":format!("{session}-{}",event=="PostToolUseFailure"),
                    "tool_input":{"command":command}
                });
                if event == "PostToolUseFailure" {
                    input["error"] = json!(error);
                }
                handle_hook_command_full("claude", event, &serde_json::to_vec(&input)?, root, home);
            }
            if turn == 1 {
                let case = report(mem)?
                    .cases
                    .into_iter()
                    .find(|c| c.code == code)
                    .context("No automatic learning available. Check MUNINN_LEARN.")?;
                first.insert(code, case.steps);
            }
        }
    }
    let mut examples = report(mem)?;
    examples.cases.sort_by(|a, b| a.code.cmp(&b.code));
    for case in &mut examples.cases {
        if let Some(mut steps) = first.remove(case.code.as_str()) {
            steps.append(&mut case.steps);
            case.steps = steps;
        }
    }
    Ok(examples)
}

pub(crate) fn demo_report(args: &[String]) -> Result<i32> {
    const USAGE: &str = "muninn demo [--html FILE.html]";
    let file = match args {
        [] => None,
        [flag] if matches!(flag.as_str(), "--help" | "-h") => {
            println!("{USAGE}");
            return Ok(0);
        }
        [flag, file] if flag == "--html" => Some(Path::new(file)),
        _ => bail!(USAGE),
    };
    let temp = tempfile::tempdir()?;
    let home = temp.path().join("home");
    let root = temp.path().join("work");
    let mem = demo_project(&root, &home)?;
    demo_commands(&root, &home)?;
    let query = "How do I test this change?";
    let Some(current) = mem.prompt_hint(query) else {
        ensure!(
            file.is_none(),
            "No automatic learning available. Check MUNINN_LEARN."
        );
        println!("No automatic memory available. Check MUNINN_LEARN.");
        return Ok(0);
    };
    let examples = replay_repairs(&root, &home, &mem)?;
    if let Some(file) = file {
        write(file, true, examples)?;
        return Ok(0);
    }

    let next = demo_project(&temp.path().join("other"), &home)?;
    let other = next
        .prompt_hint(query)
        .unwrap_or_else(|| "sharing disabled".into());
    let old = learned::hits(&mem, false, true, None)
        .into_iter()
        .find(|h| h.evidence == Some(Evidence::Passed))
        .context("Missing archive")?;
    println!("Hook replay, no remember    {query}\n  Repo A    {current}\n  archived  {}\n  Repo B    {other}", old.line());
    for case in examples.cases {
        if let Some(line) = next.prompt_hint(&case.code) {
            println!("            {line}");
        }
    }
    println!("Try  muninn run -- git status -sb ::: git log -1 --oneline");
    Ok(0)
}
