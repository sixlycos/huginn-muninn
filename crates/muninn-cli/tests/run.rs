#![forbid(unsafe_code)]

use std::io::{self, Read, Write};
use std::process::{self, Command};

use serde_json::Value;
use tempfile::tempdir;

const BIN: &str = env!("CARGO_BIN_EXE_muninn");
const MISSING: &str = "muninn-nonexistent-for-tests-3cb8fc";

#[test]
fn ordered_results_propagate_the_first_nonzero_exit() {
    let out = Command::new(BIN)
        .args([
            "run",
            "--json",
            "--",
            BIN,
            "--version",
            ":::",
            BIN,
            "--bad-command",
            ":::",
            MISSING,
            "private-argument",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stderr.is_empty(), "{:?}", out.stderr);
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(!text.contains("private-argument"));
    let report: Value = serde_json::from_str(&text).unwrap();
    let results = report["results"].as_array().unwrap();
    assert_eq!(results.len(), 3);
    assert_eq!(results[0]["index"], 1);
    assert_eq!(results[0]["exit"], 0);
    assert!(results[0]["stdout"]
        .as_str()
        .unwrap()
        .starts_with("muninn "));
    assert_eq!(results[0]["truncated"], false);
    assert!(results[0]["elapsed_ms"].is_number());
    assert_eq!(results[1]["exit"], 1);
    assert!(results[1]["stderr"]
        .as_str()
        .unwrap()
        .contains("Unknown command"));
    assert_eq!(results[2]["exit"], 127);
    assert!(report["elapsed_ms"].is_number());
    let out = Command::new(BIN).args(["run", MISSING]).output().unwrap();
    assert_eq!(out.status.code(), Some(127));
}

#[test]
fn validation_finishes_before_any_child_starts() {
    let cwd = tempdir().unwrap();
    for bad in [
        vec![":::"],
        vec![":::", ":::", BIN],
        [":::", BIN].repeat(16),
    ] {
        let out = Command::new(BIN)
            .current_dir(cwd.path())
            .args(["run", "--", "git", "init", "marker"])
            .args(bad)
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert!(!cwd.path().join("marker").exists());
    }
    for bad in [
        ["--jobs", "0"],
        ["--jobs", "17"],
        ["--limit", "0"],
        ["--limit", "65537"],
        ["--bad", "1"],
    ] {
        let out = Command::new(BIN)
            .args(["run"])
            .args(bad)
            .args(["--", BIN, "--version"])
            .output()
            .unwrap();
        assert!(!out.status.success());
    }
}

#[test]
fn flood_both_pipes() {
    match std::env::var("MUNINN_RUN_FIXTURE").as_deref() {
        Ok("non-utf8") => {
            io::stdout().write_all(b"error: \xff; please fix").unwrap();
            return;
        }
        Ok("1") => {}
        _ => return,
    }
    let mut byte = [0];
    assert_eq!(io::stdin().read(&mut byte).unwrap(), 0);
    println!("OUT-BEGIN");
    eprintln!("ERR-BEGIN");
    let data = "雾尼".repeat(1024);
    for _ in 0..40 {
        println!("{data}");
        eprintln!("{data}");
    }
    println!("OUT-END");
    eprintln!("ERR-END");
    process::exit(7);
}

#[test]
fn lossy_utf8_conversion_can_use_unspent_budget() {
    let out = Command::new(BIN)
        .env("MUNINN_RUN_FIXTURE", "non-utf8")
        .args(["run", "--json", "--"])
        .arg(std::env::current_exe().unwrap())
        .args(["--exact", "flood_both_pipes", "--nocapture"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    let result = &report["results"][0];
    assert_eq!(result["truncated"], false);
    assert!(result["stdout"]
        .as_str()
        .unwrap()
        .contains("error: \u{fffd}; please fix"));
}

#[test]
fn budget_covers_both_streams_and_keeps_utf8_head_and_tail() {
    let exe = std::env::current_exe().unwrap();
    let dir = tempdir().unwrap();
    let out = Command::new(BIN)
        .current_dir(dir.path())
        .env("MUNINN_RUN_FIXTURE", "1")
        .args(["run", "--json", "--jobs", "1", "--limit", "257"])
        .arg(exe)
        .args(["--exact", "flood_both_pipes", "--nocapture"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(7));
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    let result = &report["results"][0];
    assert_eq!(result["truncated"], true);
    assert!(result["bytes"].as_u64().unwrap() > 480_000);
    let stdout = result["stdout"].as_str().unwrap();
    let stderr = result["stderr"].as_str().unwrap();
    assert!(stdout.len() + stderr.len() <= 257);
    for (s, label) in [(stdout, "OUT"), (stderr, "ERR")] {
        assert!(s.contains(&format!("{label}-BEGIN")), "{s}");
        assert!(s.contains(&format!("{label}-END")), "{s}");
        assert!(s.contains('…'));
        assert!(!s.contains('\u{fffd}'));
    }
    assert_eq!(dir.path().read_dir().unwrap().count(), 0);
}
