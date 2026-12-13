#![forbid(unsafe_code)]

use regex::Regex;
use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::process::Command;

#[test]
fn onboarding_examples_use_public_commands_and_resolving_local_links() {
    let output = Command::new(env!("CARGO_BIN_EXE_muninn"))
        .arg("--help")
        .output()
        .unwrap();
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).unwrap();
    let commands: HashSet<_> = help
        .lines()
        .filter_map(|s| s.trim().strip_prefix("muninn ")?.split_whitespace().next())
        .collect();
    assert!(commands.contains("run") && commands.contains("guide"));

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut files: Vec<_> = [
        "README.md",
        "README.zh-CN.md",
        "AGENTS.md",
        "docs/CLI.md",
        "docs/START-HERE.txt",
        "skills/muninn/SKILL.md",
    ]
    .into_iter()
    .map(|file| root.join(file))
    .collect();
    files.extend(
        fs::read_dir(root.join("playbooks"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|file| file.extension().is_some_and(|e| e == "md")),
    );

    // Read examples as data. Never execute commands extracted from a contributor's Markdown.
    let cli =
        Regex::new(r"(?m)(?:^[ \t]*|\x60)(?:\.\\|\./)?(?:muninn(?:\.exe)?|cm) ([a-z][a-z0-9-]*)\b")
            .unwrap();
    let link = Regex::new(r##"(?:\]\(|src="|srcset=")(\.\.?/[^"#)\s]+)"##).unwrap();
    let mut errors = Vec::new();
    for path in files {
        let text = fs::read_to_string(&path).unwrap();
        for c in cli.captures_iter(&text) {
            if !commands.contains(&c[1]) {
                errors.push(format!(
                    "{} mentions unknown command {}",
                    path.display(),
                    &c[1]
                ));
            }
        }
        for c in link.captures_iter(&text) {
            if !path.parent().unwrap().join(&c[1]).exists() {
                errors.push(format!("{} points to missing {}", path.display(), &c[1]));
            }
        }
    }
    assert!(errors.is_empty(), "{}", errors.join("\n"));
}
