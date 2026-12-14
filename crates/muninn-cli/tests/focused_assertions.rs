#![forbid(unsafe_code)]

use std::fs;
use std::path::Path;
use std::process::{self, Command, Output};

use serde_json::Value;
use tempfile::tempdir;

const BIN: &str = env!("CARGO_BIN_EXE_muninn");
const LOCATION: &str = "FAIL calculate src/lib.rs:3:5";
const INTEGER_PAIR: &str = "left: -17, right: 702";

fn focus(dir: &Path, json: bool, limit: usize, child: &[&str]) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.current_dir(dir)
        .env("MUNINN_HOME", dir.join("home"))
        .env("MUNINN_TEST_HOME", dir)
        .env("MUNINN_LEARN", "off")
        .env("CARGO_NET_OFFLINE", "true")
        .env("CARGO_TERM_COLOR", "never")
        .env_remove("CARGO_TARGET_DIR")
        .args(["run", "--focus", "--limit", &limit.to_string()]);
    if json {
        cmd.arg("--json");
    }
    cmd.arg("--").args(child).output().unwrap()
}

fn json_row(output: &Output) -> Value {
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    result["results"][0].clone()
}

#[test]
fn focus_displays_small_scalar_pairs_from_real_cargo_only_if_both_fit() {
    let temp = tempdir().unwrap();
    let dir = temp.path();
    fs::create_dir(dir.join("src")).unwrap();
    fs::write(
        dir.join("Cargo.toml"),
        "[package]\nname='assertion-fixture'\nversion='1.0.0'\nedition='2021'\n",
    )
    .unwrap();
    fs::write(
        dir.join("src/lib.rs"),
        r#"#[test]
fn calculate() {
    assert_eq!(-17, 702);
}
#[test]
fn check_flag() {
    assert_eq!(false, true);
}
#[test]
fn compare_labels() {
    assert_eq!("private-fixture-text", "another-fixture-text");
}
"#,
    )
    .unwrap();
    let cargo = |name: &str, json, limit| {
        let output = focus(dir, json, limit, &["cargo", "test", name, "--", "--exact"]);
        assert_eq!(output.status.code(), Some(101), "{output:?}");
        output
    };

    let int = String::from_utf8(cargo("calculate", false, 128).stdout).unwrap();
    assert!(
        int.contains(&format!("{LOCATION}  {INTEGER_PAIR}")),
        "{int}"
    );
    let boundary = LOCATION.len() + 2 + INTEGER_PAIR.len();
    for limit in [1, 2, 3, LOCATION.len(), boundary - 1, boundary] {
        let row = json_row(&cargo("calculate", true, limit));
        let stdout = row["stdout"].as_str().unwrap();
        assert!(stdout.len() <= limit, "{row}");
        assert_eq!(row["stderr"], "");
        if limit == boundary {
            assert_eq!(stdout, format!("{LOCATION}  {INTEGER_PAIR}"));
        } else {
            for value in ["left:", "right:", "-17", "702"] {
                assert!(!stdout.contains(value), "{row}");
            }
            if limit >= LOCATION.len() {
                assert_eq!(stdout, LOCATION);
            }
        }
    }
    let boolean = json_row(&cargo("check_flag", true, 128));
    assert_eq!(
        boolean["stdout"],
        "FAIL check_flag src/lib.rs:7:5  left: false, right: true"
    );
    let text = json_row(&cargo("compare_labels", true, 128));
    assert_eq!(text["stdout"], "FAIL compare_labels src/lib.rs:11:5");
}

#[test]
fn focus_never_joins_split_streams_or_previews_raw_assertion_material() {
    let temp = tempdir().unwrap();
    let exe = std::env::current_exe().unwrap();
    let argv = [
        exe.to_str().unwrap(),
        "--exact",
        "emit_split_panic",
        "--nocapture",
    ];
    for site in ["known", "absent"] {
        fs::write(temp.path().join("split-panic"), site).unwrap();
        for limit in [1, 256, 4096] {
            let output = focus(temp.path(), true, limit, &argv);
            assert_eq!(output.status.code(), Some(19));
            let row = json_row(&output);
            assert_eq!(row["stderr"], "");
            assert_eq!(
                row["stdout"],
                if limit > 1 && site == "known" {
                    LOCATION
                } else {
                    ""
                }
            );
        }
    }
}

#[test]
fn flow_stops_on_masked_rust_panics_with_or_without_a_displayable_name() {
    let temp = tempdir().unwrap();
    let exe = std::env::current_exe().unwrap();
    for name in ["<unnamed>", "tokio-runtime-worker", "worker with spaces"] {
        fs::write(temp.path().join("split-panic"), format!("masked:{name}")).unwrap();
        let output = Command::new(BIN)
            .current_dir(temp.path())
            .env("MUNINN_HOME", temp.path().join("home"))
            .env("MUNINN_LEARN", "off")
            .args(["run", "--flow", "--focus", "--json", "--"])
            .arg(&exe)
            .args([
                "--exact",
                "emit_split_panic",
                "--nocapture",
                ":then:",
                BIN,
                "--version",
            ])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(3), "{output:?}");
        let json: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(json["skipped"], serde_json::json!([2]));
        assert_eq!(json["results"][0]["exit"], 0);
        assert_eq!(json["results"][0]["inconclusive"], true);
        assert!(!json.to_string().contains("private-fixture-site"));
    }
}

#[test]
fn emit_split_panic() {
    let Ok(site) = fs::read_to_string("split-panic") else {
        return;
    };
    if let Some(name) = site.strip_prefix("masked:") {
        println!("thread '{name}' panicked at src/lib.rs:3:5: private-fixture-site");
        return;
    }
    if site == "known" {
        println!("thread 'calculate' panicked at src/lib.rs:3:5: private-fixture-site");
    }
    println!("assertion `left == right` failed\n  left: 79");
    eprintln!(" right: 184");
    process::exit(19);
}
