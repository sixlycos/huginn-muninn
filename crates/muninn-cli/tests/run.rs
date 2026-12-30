#![forbid(unsafe_code)]

use std::io::{self, Read, Write};
use std::process::{self, Command};

use serde_json::Value;
use tempfile::tempdir;

const BIN: &str = env!("CARGO_BIN_EXE_muninn");
const MISSING: &str = "muninn-nonexistent-for-tests-3cb8fc";

#[test]
fn git_previews_report_physical_rows_in_both_formats_and_omit_unknown_counts() {
    let dir = tempdir().unwrap();
    let cwd = dir.path();
    assert!(Command::new("git")
        .current_dir(cwd)
        .args(["init", "-q"])
        .status()
        .unwrap()
        .success());
    for name in ["aa", "bb", "cc", "dd"] {
        std::fs::write(cwd.join(name), b"").unwrap();
    }
    let run = |json: bool| {
        let mut cmd = Command::new(BIN);
        cmd.current_dir(cwd)
            .env("MUNINN_LEARN", "off")
            .args(["run", "--limit", "9"]);
        if json {
            cmd.arg("--json");
        }
        let out = cmd
            .args([
                "--",
                "git",
                "ls-files",
                "--others",
                ":::",
                "git",
                "ls-files",
                "--others",
                "-z",
                ":::",
                "git",
                "rev-parse",
                "--is-inside-work-tree",
            ])
            .output()
            .unwrap();
        assert!(out.status.success() && out.stderr.is_empty());
        String::from_utf8(out.stdout).unwrap()
    };
    let report: Value = serde_json::from_str(&run(true)).unwrap();
    let rows = report["results"].as_array().unwrap();
    assert_eq!(rows[0]["total_lines"], 4);
    assert_eq!(rows[0]["visible_lines"], 2);
    assert_eq!(rows[0]["stdout"], "aa\n…dd\n");
    assert_eq!(rows[1]["truncated"], true);
    assert!(rows[1].get("total_lines").is_none() && rows[1].get("visible_lines").is_none());
    assert_eq!(rows[2]["total_lines"], 1);
    assert_eq!(rows[2]["visible_lines"], 1);
    let text = run(false);
    assert!(text.contains("truncated 2/4 lines\naa\n…dd\n"));
    assert!(text.contains("truncated\n") && text.contains("1/1 lines\ntrue\n"));
}

#[test]
fn flow_waits_for_the_whole_group_and_skips_the_rest_on_failure() {
    let dir = tempdir().unwrap();
    let output = Command::new(BIN)
        .current_dir(dir.path())
        .args([
            "run",
            "--flow",
            "--json",
            "--",
            "git",
            "init",
            "-q",
            ".",
            ":then:",
            "git",
            "rev-parse",
            "--is-inside-work-tree",
            ":::",
            BIN,
            "--bad-command",
            ":::",
            BIN,
            "--version",
            ":then:",
            "git",
            "init",
            "marker",
            ":then:",
            MISSING,
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(!dir.path().join("marker").exists());
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    let rows = value["results"].as_array().unwrap();
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[1]["stdout"].as_str().unwrap().trim(), "true");
    for (i, row) in rows.iter().enumerate() {
        assert_eq!(row["index"], i + 1);
        assert_eq!(row["exit"], if i == 2 { 1 } else { 0 });
    }
    assert_eq!(value["skipped"], serde_json::json!([5, 6]));
}

#[test]
fn flow_validates_future_groups_before_launch_and_is_opt_in() {
    let dir = tempdir().unwrap();
    for bad in [
        vec![":then:"],
        vec![":then:", ":::", BIN],
        vec![":then:", BIN, ":::"],
        vec![":then:", BIN, ":then:", ":then:", BIN],
        [":then:", BIN].repeat(16),
    ] {
        let out = Command::new(BIN)
            .current_dir(dir.path())
            .args(["run", "--flow", "--", "git", "init", "marker"])
            .args(bad)
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert!(!dir.path().join("marker").exists());
    }
    let out = Command::new(BIN)
        .args(["run", "--json", "--", BIN, "--version", ":then:", MISSING])
        .output()
        .unwrap();
    assert!(out.status.success());
    let value: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(value["results"].as_array().unwrap().len(), 1);
    assert!(value.get("skipped").is_none());
    let ok = Command::new(BIN)
        .args([
            "run",
            "--flow",
            "--json",
            "--jobs",
            "1",
            "--",
            BIN,
            "--version",
            ":then:",
            BIN,
            "--version",
        ])
        .output()
        .unwrap();
    assert!(ok.status.success(), "{ok:?}");
    let parsed: Value = serde_json::from_slice(&ok.stdout).unwrap();
    assert_eq!(parsed["results"][1]["index"], 2);
    assert_eq!(parsed["skipped"], serde_json::json!([]));
}

#[test]
fn receipt_distinguishes_failures_skips_and_inconclusive_results() {
    let dir = tempdir().unwrap();
    let conflict = Command::new(BIN)
        .current_dir(dir.path())
        .args(["run", "--receipt", "--json", "--", "git", "init", "marker"])
        .output()
        .unwrap();
    assert!(!conflict.status.success());
    assert!(!dir.path().join("marker").exists());
    let run = |extra: &[&str]| {
        Command::new(BIN)
            .current_dir(dir.path())
            .env("MUNINN_RUN_FIXTURE", "success")
            .args([
                "run",
                "--flow",
                "--focus",
                "--receipt",
                "--",
                "git",
                "--version",
                ":::",
            ])
            .args(extra)
            .args([":then:", "git", "init", "marker"])
            .output()
            .unwrap()
    };
    let failed = run(&[MISSING]);
    assert_eq!(failed.status.code(), Some(127));
    let stdout = String::from_utf8(failed.stdout).unwrap();
    assert!(
        stdout.contains("1 succeeded, 1 failed, 1 skipped"),
        "{stdout}"
    );
    let uncertain = run(&[
        std::env::current_exe().unwrap().to_str().unwrap(),
        "--exact",
        "flood_both_pipes",
        "--nocapture",
    ]);
    assert_eq!(uncertain.status.code(), Some(3));
    let stdout = String::from_utf8(uncertain.stdout).unwrap();
    assert!(
        stdout.contains("1 succeeded, 1 inconclusive, 1 skipped"),
        "{stdout}"
    );
    assert!(!dir.path().join("marker").exists());
}

#[test]
fn focused_flow_stops_on_zero_tests_without_rewriting_the_child_exit() {
    let dir = tempdir().unwrap();
    let run = |json| {
        let mut cmd = Command::new(BIN);
        cmd.current_dir(dir.path())
            .env("MUNINN_RUN_FIXTURE", "success")
            .args(["run", "--flow", "--focus"]);
        if json {
            cmd.arg("--json");
        }
        cmd.arg("--")
            .arg(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "flood_both_pipes",
                "--nocapture",
                ":then:",
                "git",
                "init",
                "marker",
            ])
            .output()
            .unwrap()
    };
    let json = run(true);
    assert_eq!(json.status.code(), Some(3));
    let value: Value = serde_json::from_slice(&json.stdout).unwrap();
    assert_eq!(value["results"][0]["exit"], 0);
    assert_eq!(value["results"][0]["inconclusive"], true);
    assert_eq!(value["skipped"], serde_json::json!([2]));
    let output = String::from_utf8(run(false).stdout).unwrap();
    assert!(
        output.contains("inconclusive")
            && output.contains("skipped")
            && output.contains("0 passed"),
        "{output}"
    );
    assert!(!dir.path().join("marker").exists());
}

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
        Ok("pretty-ts") => {
            println!("\x1b[96mcase.ts\x1b[0m:\x1b[93m1\x1b[0m:\x1b[93m7\x1b[0m - \x1b[91merror\x1b[0m\x1b[90m TS2322: \x1b[0mType 'number' is not assignable to type 'string'.");
            println!("1  const label: string = 7;");
            process::exit(2);
        }
        Ok("short-rust") => {
            eprintln!(
                "label.rs:1:28: error[E0308]: mismatched types: expected `String`, found `&str`"
            );
            eprintln!("error: aborting due to 1 previous error");
            process::exit(1);
        }
        Ok("progress") => {
            eprint!("{}\rerror[E0308]: mismatched types\r\n  --> src/lib.rs:5:8\r\n   | expected `String`, found `&str`\r", "progress".repeat(4095));
            process::exit(101);
        }
        Ok("passed") => {
            println!("test result: ok. 13 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out");
            println!("test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out");
            process::exit(0);
        }
        Ok("partial") => {
            println!("test result: ok. 9 passed; 0 failed; 2 ignored; 0 measured; 14 filtered out");
            process::exit(0);
        }
        Ok("pytest") => {
            println!("FAILED tests/test_amount.py::test_round - AssertionError: private assertion");
            eprintln!("error: script ended with code 1");
            process::exit(1);
        }
        Ok("unittest") => {
            eprintln!(
                "{}\nFAIL: test_round (prices.Amount) (amount='private')",
                "=".repeat(70)
            );
            eprintln!(
                "{}\nRan 1 test in 0.01s\n\nFAILED (failures=1)",
                "detail\n".repeat(100)
            );
            process::exit(0);
        }
        Ok("sympy") => {
            println!("____ tests/test_price.py:test_round ____");
            println!(
                "{}\n=== tests finished: 1 failed, in 0.01 seconds ===",
                "detail\n".repeat(100)
            );
            process::exit(1);
        }
        Ok("sympy-masked") => {
            println!("____ very/long/directory/with/more/nested/subdirectories/tests/test_price.py:test_round ____");
            println!("tests finished: 1 passed, 1 exceptions,\nin 0.01 seconds");
            process::exit(0);
        }
        Ok("go") => {
            println!("--- FAIL: TestParse (0.10s)");
            println!("    parse_test.go:17: secret detail");
            println!("FAIL package");
            process::exit(1);
        }
        Ok("masked") => {
            println!("FAIL src/format.test.ts");
            println!("Tests:       1 failed, 3 passed, 4 total");
            process::exit(0);
        }
        Ok("diagnostic") => {
            let data = "progress ".repeat(240_000);
            println!("{data}");
            eprintln!("{data}");
            eprintln!("\x1b[31merror[E0308]\x1b[0m: mismatched types");
            eprintln!("  --> src/lib.rs:7:19\n   |\n  7 | private_source()\n   | ^^^ expected \x60String\x60, found \x60&str\x60");
            eprintln!("{data}");
            process::exit(101);
        }
        Ok("typescript") => {
            println!("src/测试.ts(17,4): error TS2322: Type 'number' is not assignable to type 'string'.");
            println!("{}", "trailer ".repeat(4096));
            process::exit(2);
        }
        Ok("success") => {
            println!("test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out");
            eprintln!("warning: unused function");
            println!("{}", "success ".repeat(4096));
            process::exit(0);
        }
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

fn focused_fixture(name: &str, limit: usize, exit: i32) -> Value {
    let out = Command::new(BIN)
        .env("MUNINN_RUN_FIXTURE", name)
        .args([
            "run",
            "--focus",
            "--json",
            "--limit",
            &limit.to_string(),
            "--",
        ])
        .arg(std::env::current_exe().unwrap())
        .args(["--exact", "flood_both_pipes", "--nocapture"])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(exit),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    let row = &report["results"][0];
    assert_eq!(row["exit"], exit);
    assert_eq!(row["truncated"], true);
    assert!(row["stdout"].as_str().unwrap().len() + row["stderr"].as_str().unwrap().len() <= limit);
    row.clone()
}

#[test]
fn focus_keeps_the_test_and_panic_location_over_the_cargo_footer() {
    let tmp = tempdir().unwrap();
    std::fs::create_dir(tmp.path().join("src")).unwrap();
    std::fs::write(
        tmp.path().join("Cargo.toml"),
        "[package]\nname='checkout'\nversion='1.0.0'\nedition='2021'",
    )
    .unwrap();
    std::fs::write(
        tmp.path().join("src/lib.rs"),
        "#[test]\nfn check_discount() {\n    assert_eq!(10-5, 7);\n}",
    )
    .unwrap();
    let output = Command::new(BIN)
        .current_dir(tmp.path())
        .env_remove("CARGO_TARGET_DIR")
        .env("CARGO_NET_OFFLINE", "true")
        .args(["run", "--focus", "--limit", "96", "--", "cargo", "test"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(101));
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        text.contains("check_discount")
            && text.contains("src/lib.rs:3:5")
            && !text.contains("rerun pass"),
        "{text}"
    );
}

#[test]
fn focused_python_flow_stops_before_followup_and_preserves_child_status() {
    for (fixture, child, exit, key, name) in [
        (
            "unittest",
            0,
            3,
            "stderr",
            "FAIL test_round (prices.Amount)",
        ),
        (
            "sympy",
            1,
            1,
            "stdout",
            "FAIL test_round (tests/test_price.py)",
        ),
        (
            "sympy-masked",
            0,
            3,
            "stdout",
            "FAIL test_round (very/long/",
        ),
    ] {
        let dir = tempdir().unwrap();
        let out = Command::new(BIN)
            .current_dir(dir.path())
            .env("MUNINN_RUN_FIXTURE", fixture)
            .args(["run", "--flow", "--focus", "--json", "--limit", "64", "--"])
            .arg(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "flood_both_pipes",
                "--nocapture",
                ":then:",
                "git",
                "init",
                "marker",
            ])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(exit));
        let res: Value = serde_json::from_slice(&out.stdout).unwrap();
        let first = &res["results"][0];
        assert_eq!(first["exit"], child);
        let message = first[key].as_str().unwrap();
        assert!(
            message.starts_with(name) && message.len() <= 64,
            "{message}"
        );
        assert!(!message.contains("private"));
        if child == 0 {
            assert_eq!(first["inconclusive"], true);
        }
        assert_eq!(res["skipped"], serde_json::json!([2]));
        assert!(!dir.path().join("marker").exists());
    }
}

#[test]
fn focus_prefers_specific_test_failures_and_flags_masked_exits() {
    let py = focused_fixture("pytest", 96, 1);
    let msg = py["stdout"].as_str().unwrap();
    assert!(
        msg.contains("tests/test_amount.py::test_round") && !msg.contains("private"),
        "{msg}"
    );
    let go = focused_fixture("go", 96, 1);
    let msg = go["stdout"].as_str().unwrap();
    assert!(
        msg.contains("TestParse") && msg.contains("parse_test.go:17") && !msg.contains("secret"),
        "{msg}"
    );
    let js = focused_fixture("masked", 96, 0);
    assert_eq!(js["inconclusive"], true);
    assert!(js["stdout"]
        .as_str()
        .unwrap()
        .contains("src/format.test.ts"));
}

#[test]
fn terminal_and_short_diagnostics_use_the_same_budget() {
    assert_eq!(
        focused_fixture("pretty-ts", 60, 2)["stdout"],
        "TS2322 case.ts:1:7  number -> string"
    );
    assert_eq!(
        focused_fixture("short-rust", 60, 1)["stderr"],
        "E0308 label.rs:1:28  &str -> String"
    );
}

#[test]
fn progress_overwrites_and_empty_suites_preserve_signal_without_noise() {
    let output = focused_fixture("progress", 80, 101);
    let msg = output["stderr"].as_str().unwrap();
    assert!(
        msg.contains("E0308 src/lib.rs:5:8") && msg.contains("&str -> String"),
        "{msg}"
    );
    let ok = focused_fixture("passed", 80, 0);
    assert_eq!(ok["stdout"], "13 passed");
    assert!(ok.get("inconclusive").is_none());
    let part = focused_fixture("partial", 80, 0);
    assert_eq!(part["stdout"], "9 passed, 2 ignored, 14 filtered");
}

#[test]
fn focus_finds_a_colored_diagnostic_between_megabytes_of_noise() {
    let row = focused_fixture("diagnostic", 128, 101);
    assert!(row["bytes"].as_u64().unwrap() > 6_000_000);
    let msg = row["stderr"].as_str().unwrap();
    for input in ["E0308", "src/lib.rs:7:19", "String", "&str"] {
        assert!(msg.contains(input), "{msg}");
    }
    for input in ["progress", "private_source", "\x1b"] {
        assert!(!msg.contains(input), "{msg}");
    }
}

#[test]
fn focus_recognizes_typescript_and_honors_byte_limits() {
    let row = focused_fixture("typescript", 96, 2);
    let msg = row["stdout"].as_str().unwrap();
    assert!(
        msg.contains("TS2322") && msg.contains("测试.ts") && !msg.contains("trailer"),
        "{msg}"
    );
    for limit in [1, 5, 15, 16, 17] {
        focused_fixture("typescript", limit, 2);
    }
}

#[test]
fn successful_exit_does_not_hide_zero_tests_or_a_warning() {
    let row = focused_fixture("success", 120, 0);
    assert!(row["stdout"].as_str().unwrap().contains("0 passed"));
    assert!(row["stderr"].as_str().unwrap().contains("unused function"));
    assert!(!row.to_string().contains("success success"));
}

#[cfg(windows)]
#[test]
fn package_managers_resolve_path_shims_only_for_plain_arguments() {
    let tmp = tempdir().unwrap();
    let bin = tmp.path().join("local bin");
    std::fs::create_dir(&bin).unwrap();
    std::fs::write(bin.join("npm.cmd"), "@echo off\r\necho from-path %1 %2\r\n").unwrap();
    std::fs::write(tmp.path().join("npm.cmd"), "@echo wrong-directory\r\n").unwrap();
    let call = |args: &[&str]| {
        Command::new(BIN)
            .current_dir(tmp.path())
            .env("PATH", &bin)
            .args(["run", "--", "npm"])
            .args(args)
            .output()
            .unwrap()
    };
    let good = call(&["run", "typecheck"]);
    assert!(good.status.success(), "{good:?}");
    assert!(String::from_utf8_lossy(&good.stdout).contains("from-path run typecheck"));
    for arg in ["--testing=a&b", "run lint", "%TEMP%", "!foo!"] {
        let out = call(&[arg]);
        assert!(!out.status.success(), "{out:?}");
        assert!(!String::from_utf8_lossy(&out.stdout).contains("from-path"));
    }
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
