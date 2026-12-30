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

#[test]
fn uninstall_rejects_typo_flag_and_h_help_skips_git_status_subprocess() {
    let dir = tempfile::TempDir::new().unwrap();
    let bad_uninstall = Command::new(env!("CARGO_BIN_EXE_muninn"))
        .current_dir(dir.path())
        .env("MUNINN_TEST_HOME", dir.path())
        .args(["uninstall", "--cluade"])
        .output()
        .unwrap();
    assert!(
        !bad_uninstall.status.success(),
        "unknown uninstall flag must fail: {bad_uninstall:?}"
    );
    let stderr = String::from_utf8_lossy(&bad_uninstall.stderr);
    assert!(
        stderr.contains("Unknown uninstall flag `--cluade`"),
        "stderr={stderr}"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let fake_bin = dir.path().join("fake-bin");
        let git_marker = dir.path().join("git-was-called");
        fs::create_dir_all(&fake_bin).unwrap();
        let fake_git = fake_bin.join("git");
        fs::write(
            &fake_git,
            format!(
                "#!/bin/sh\necho called > \"{}\"\nexit 1\n",
                git_marker.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&fake_git, fs::Permissions::from_mode(0o755)).unwrap();

        let orig_path = std::env::var("PATH").unwrap_or_default();
        let custom_path = format!("{}:{orig_path}", fake_bin.display());

        let muninn_h_help = Command::new(env!("CARGO_BIN_EXE_muninn"))
            .current_dir(dir.path())
            .env("PATH", &custom_path)
            .args(["h", "--help"])
            .output()
            .unwrap();
        assert!(muninn_h_help.status.success());
        assert!(
            !git_marker.exists(),
            "`muninn h --help` must not invoke `git status`"
        );

        let h_bin_help = Command::new(env!("CARGO_BIN_EXE_h"))
            .current_dir(dir.path())
            .env("PATH", &custom_path)
            .arg("--help")
            .output()
            .unwrap();
        assert!(h_bin_help.status.success());
        assert!(
            !git_marker.exists(),
            "`h --help` must not invoke `git status`"
        );
    }
}

#[cfg(unix)]
#[test]
fn verify_full_cache_hit_skips_redundant_disk_rewrites() {
    use std::os::unix::fs::MetadataExt;

    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    assert!(Command::new("git")
        .current_dir(root)
        .args(["init", "-q"])
        .status()
        .unwrap()
        .success());
    fs::write(
        root.join("package.json"),
        r#"{"name":"cache-demo","type":"module","scripts":{"test":"node --test"}}"#,
    )
    .unwrap();
    fs::create_dir_all(root.join("test")).unwrap();
    fs::write(
        root.join("test/math.test.mjs"),
        "import test from 'node:test';\nimport assert from 'node:assert/strict';\ntest('adds', () => { assert.equal(1 + 1, 2); });\n",
    )
    .unwrap();

    let first = Command::new(env!("CARGO_BIN_EXE_muninn"))
        .current_dir(root)
        .env("MUNINN_HOME", root.join("home"))
        .args(["verify", "test/math.test.mjs", "--json"])
        .output()
        .unwrap();
    assert!(first.status.success(), "{first:?}");

    let cache_file = root.join(".git/muninn/verify-cache.json");
    let baseline_file = root.join(".git/muninn/green-baselines.json");
    let cache_ino_1 = fs::metadata(&cache_file).unwrap().ino();
    let base_ino_1 = fs::metadata(&baseline_file).unwrap().ino();

    let second = Command::new(env!("CARGO_BIN_EXE_muninn"))
        .current_dir(root)
        .env("MUNINN_HOME", root.join("home"))
        .args(["verify", "test/math.test.mjs", "--json"])
        .output()
        .unwrap();
    assert!(second.status.success(), "{second:?}");
    let rep: serde_json::Value = serde_json::from_slice(&second.stdout).unwrap();
    assert_eq!(rep["cached_hits"], 1);
    assert_eq!(rep["executed_runs"], 0);

    // Atomic `save()` writes a fresh temp file and renames it, which always changes `ino()`.
    // Unchanged inodes prove 100% cache hit skipped redundant disk rewrites!
    assert_eq!(fs::metadata(&cache_file).unwrap().ino(), cache_ino_1);
    assert_eq!(fs::metadata(&baseline_file).unwrap().ino(), base_ino_1);
}
