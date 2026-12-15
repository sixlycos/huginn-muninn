#![forbid(unsafe_code)]
use serde_json::Value;
use std::{fs, path::Path, process::Command};
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_muninn");
fn fixture() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    assert!(Command::new("git")
        .args(["init", "-q"])
        .current_dir(dir.path())
        .status()
        .unwrap()
        .success());
    dir
}
fn run(root: &Path, args: &[&str], code: i32) -> String {
    let out = Command::new(BIN)
        .current_dir(root)
        .args(args)
        .env("MUNINN_LEARN", "off")
        .env("MUNINN_HOME", root.join(".git/home"))
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    assert_eq!(
        out.status.code(),
        Some(code),
        "{args:?}: {text} {}",
        String::from_utf8_lossy(&out.stderr)
    );
    text
}
fn check(root: &Path, targets: &[&str], code: i32) -> Value {
    let mut args = vec!["verify", "--json"];
    args.extend(targets);
    serde_json::from_str(&run(root, &args, code)).unwrap()
}
fn node() -> bool {
    Command::new("node")
        .arg("--version")
        .output()
        .is_ok_and(|x| x.status.success())
}

#[test]
fn explicit_tests_require_evidence_but_unmapped_code_is_advisory() {
    let tmp = fixture();
    let root = tmp.path();
    fs::write(root.join("report.js"), "export const label = '20 views';").unwrap();
    fs::write(
        root.join("ui.test.js"),
        "describe('needs a runner', () => {});",
    )
    .unwrap();
    fs::write(root.join("notes.md"), "release").unwrap();
    let gap = check(root, &["report.js"], 0);
    assert_eq!(gap["status"], "no_tests");
    assert_eq!(gap["unmapped_files"][0], "report.js");
    assert_eq!(check(root, &["notes.md"], 0)["status"], "not_applicable");
    assert_eq!(
        check(root, &["report.js", "--fast"], 0)["status"],
        "preflight_only"
    );
    for args in [&["ui.test.js"][..], &["ui.test.js", "--fast"][..]] {
        let j = check(root, args, 4);
        assert_eq!(j["ok"], false);
        assert_eq!(j["status"], "incomplete");
        assert_eq!(j["incomplete_tests"][0]["path"], "ui.test.js");
        assert_eq!(j["executed_runs"], 0);
    }
    let msg = run(root, &["verify", "ui.test.js"], 4);
    assert!(
        msg.contains("INCOMPLETE") && msg.contains("ui.test.js"),
        "{msg}"
    );
    assert_eq!(check(root, &["missing.test.js"], 1)["status"], "failed");
    let outer = run(
        root,
        &[
            "run",
            "--focus",
            "--receipt",
            "--",
            BIN,
            "verify",
            "ui.test.js",
        ],
        4,
    );
    assert!(
        outer.contains("1 incomplete") && !outer.contains("1 failed"),
        "{outer}"
    );
    let outer = run(
        root,
        &[
            "run",
            "--flow",
            "--json",
            "--",
            BIN,
            "verify",
            "ui.test.js",
            ":then:",
            BIN,
            "guide",
        ],
        4,
    );
    let j: Value = serde_json::from_str(&outer).unwrap();
    assert_eq!(j["results"][0]["incomplete"], true);
    assert_eq!(j["skipped"][0], 2);
}

#[test]
fn proof_reuse_is_targeted_and_an_actual_failure_takes_priority() {
    if !node() {
        return;
    }
    let tmp = fixture();
    let root = tmp.path();
    fs::write(root.join("a-test.mjs"), "process.exit(0);").unwrap();
    fs::write(root.join("b-test.mjs"), "it('external',()=>{});").unwrap();
    fs::write(root.join("report.js"), "export const line = 'review';").unwrap();
    let j = check(root, &["a-test.mjs", "b-test.mjs", "report.js"], 4);
    assert_eq!(j["executed_runs"], 1);
    assert_eq!(j["incomplete_tests"].as_array().unwrap().len(), 1);
    assert_eq!(j["incomplete_tests"][0]["path"], "b-test.mjs");
    assert!(j["unmapped_files"]
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p == "report.js"));
    let j = check(root, &["a-test.mjs", "b-test.mjs"], 4);
    assert_eq!(j["cached_hits"], 1);
    assert_eq!(j["incomplete_tests"][0]["path"], "b-test.mjs");
    fs::write(root.join("b-test.mjs"), "process.exit(0);").unwrap();
    let j = check(root, &["a-test.mjs", "b-test.mjs"], 0);
    assert_eq!(j["status"], "passed");
    assert_eq!(j["cached_hits"], 1);
    assert_eq!(j["executed_runs"], 1);
    fs::write(root.join("a-test.mjs"), "process.exit(1);").unwrap();
    fs::write(root.join("b-test.mjs"), "describe('external',()=>{});").unwrap();
    let j = check(root, &["a-test.mjs", "b-test.mjs"], 1);
    assert_eq!(j["status"], "failed");
    assert_eq!(j["incomplete_tests"][0]["path"], "b-test.mjs");
}

#[test]
fn skipped_named_test_cannot_borrow_a_siblings_success_or_a_batch_cache_hit() {
    if !node() {
        return;
    }
    let tmp = fixture();
    let root = tmp.path();
    fs::write(
        root.join("package.json"),
        r#"{"scripts":{"test":"node --test"}}"#,
    )
    .unwrap();
    fs::write(
        root.join("a.test.mjs"),
        "import test from 'node:test';test('active',()=>{});",
    )
    .unwrap();
    fs::write(
        root.join("b.test.mjs"),
        "import test from 'node:test';test.skip('later',()=>{});",
    )
    .unwrap();
    for _ in 0..2 {
        let j = check(root, &["a.test.mjs", "b.test.mjs"], 4);
        assert_eq!(j["incomplete_tests"].as_array().unwrap().len(), 1, "{j}");
        assert_eq!(j["incomplete_tests"][0]["path"], "b.test.mjs");
    }
    let j = check(root, &["b.test.mjs"], 4);
    assert_eq!(j["cached_hits"], 0);
    fs::write(
        root.join("b.test.mjs"),
        "import test from 'node:test';test('now',()=>{});",
    )
    .unwrap();
    assert_eq!(check(root, &["b.test.mjs"], 0)["status"], "passed");
    assert_eq!(check(root, &["b.test.mjs"], 0)["cached_hits"], 1);
}
#[cfg(unix)]
#[test]
fn unrelated_exit_four_stays_a_failure() {
    let tmp = fixture();
    let out = run(
        tmp.path(),
        &["run", "--receipt", "--", "sh", "-c", "exit 4"],
        4,
    );
    assert!(out.contains("1 failed") && !out.contains("1 incomplete"));
}

#[test]
fn a_typecheck_does_not_prove_an_explicit_test_or_clear_test_failures() {
    if !node() || Command::new("npm").arg("--version").output().is_err() {
        return;
    }
    let tmp = fixture();
    let root = tmp.path();
    fs::write(
        root.join("package.json"),
        r#"{"scripts":{"typecheck":"node -e \"process.exit(0)\"","test":"node --test"}}"#,
    )
    .unwrap();
    fs::write(root.join("subject.js"), "module.exports = 1;").unwrap();
    fs::write(
        root.join("crash.test.mjs"),
        "import test from 'node:test';test('bad',()=>{ throw Error('failed'); });",
    )
    .unwrap();
    check(root, &["crash.test.mjs"], 1);
    let j = check(root, &["subject.js"], 0);
    assert_eq!(j["status"], "checks_only", "{j}");
    assert_eq!(j["test_targets"], 0);
    assert_eq!(j["typecheck_targets"], 1);
    let out = run(root, &["status", "--json"], 0);
    let status: Value = serde_json::from_str(&out).unwrap();
    assert!(
        status["open_failures"]
            .as_array()
            .is_some_and(|v| !v.is_empty()),
        "{out}"
    );
}

#[test]
fn timeout_is_reported_without_creating_recovery_evidence() {
    if !node() {
        return;
    }
    let tmp = fixture();
    let root = tmp.path();
    fs::write(
        root.join("slow-test.mjs"),
        "setTimeout(()=>process.exit(0),3000);",
    )
    .unwrap();
    let j = check(root, &["slow-test.mjs", "--timeout-ms", "100"], 1);
    assert_eq!(j["outcomes"][0]["exit_code"], 124);
    assert!(j["outcomes"][0]["not_run"]
        .as_str()
        .unwrap()
        .contains("timeout"));
    fs::write(root.join("slow-test.mjs"), "process.exit(0);").unwrap();
    fs::write(root.join("other.js"), "export const value=42;").unwrap();
    let j = check(root, &["slow-test.mjs", "other.js"], 0);
    assert_eq!(j["learned_antibodies"], serde_json::json!([]));
}

#[test]
fn grouped_named_tests_identify_the_stopped_group_and_prove_success_on_recovery() {
    if !node() {
        return;
    }
    let tmp = fixture();
    let root = tmp.path();
    fs::write(root.join("package.json"),r#"{"scripts":{"test":"pnpm test:a && pnpm test:b","test:a":"node --test a.test.mjs","test:b":"node --test b.test.mjs"}}"#).unwrap();
    let pair = ["a.test.mjs", "b.test.mjs"];
    fs::write(
        root.join(pair[0]),
        "import test from 'node:test';test('a',()=>{throw Error('fail')});",
    )
    .unwrap();
    fs::write(
        root.join(pair[1]),
        "import test from 'node:test';test('b',()=>{});",
    )
    .unwrap();
    let red = check(root, &pair, 1);
    assert_eq!(
        red["incomplete_tests"].as_array().unwrap().len(),
        1,
        "{red}"
    );
    assert_eq!(red["incomplete_tests"][0]["path"], pair[1]);
    fs::write(
        root.join(pair[0]),
        "import test from 'node:test';test('a',()=>{});",
    )
    .unwrap();
    let green = check(root, &pair, 0);
    assert_eq!(green["status"], "passed");
    assert_eq!(check(root, &pair, 0)["cached_hits"], 2);
    fs::write(
        root.join(pair[1]),
        "import test from 'node:test';test.skip('b',()=>{});",
    )
    .unwrap();
    let partial = check(root, &pair, 4);
    assert_eq!(
        partial["incomplete_tests"].as_array().unwrap().len(),
        1,
        "{partial}"
    );
    assert_eq!(partial["incomplete_tests"][0]["path"], pair[1]);
}

#[test]
fn an_empty_runner_file_is_not_a_silent_assertion_script() {
    if !node() {
        return;
    }
    let tmp = fixture();
    let root = tmp.path();
    fs::write(
        root.join("package.json"),
        r#"{"scripts":{"test":"node --test"}}"#,
    )
    .unwrap();
    fs::write(
        root.join("blank.test.mjs"),
        "import test from 'node:test';\n// no test registration yet\n",
    )
    .unwrap();
    let j = check(root, &["blank.test.mjs"], 4);
    assert_eq!(j["status"], "incomplete");
    assert_eq!(check(root, &["blank.test.mjs"], 4)["cached_hits"], 0);
    for src in [
        "// assert.equal(2, 2)\n",
        "import test from 'node:test'; import assert from 'node:assert';",
        "import t from 'node:test'; const message = 'assert(true)';",
    ] {
        fs::write(root.join("blank.test.mjs"), src).unwrap();
        assert_eq!(check(root, &["blank.test.mjs"], 4)["status"], "incomplete");
    }
    fs::write(
        root.join("blank.test.mjs"),
        "import assert from 'node:assert/strict';assert.equal(2,2);",
    )
    .unwrap();
    assert_eq!(check(root, &["blank.test.mjs"], 0)["status"], "passed");
}

#[test]
fn preflight_previews_the_real_plan_without_running_or_claiming_tests() {
    if !node() {
        return;
    }
    let tmp = fixture();
    let root = tmp.path();
    fs::write(
        root.join("package.json"),
        r#"{"scripts":{"test":"node --test"}}"#,
    )
    .unwrap();
    fs::write(root.join("price.mjs"), "export const price=7;").unwrap();
    fs::write(root.join("tax.mjs"), "export const tax=3;").unwrap();
    fs::write(root.join("price.test.mjs"),
      "import {price} from './price.mjs'; import {writeFileSync} from 'node:fs'; import test from 'node:test'; test('price',()=>writeFileSync('ran',String(price)));").unwrap();
    fs::write(root.join("tax.test.mjs"),
      "import {tax} from './tax.mjs'; import test from 'node:test'; test('tax',()=>{throw Error(tax)});").unwrap();

    let preview = check(root, &["--fast", "price.mjs"], 0);
    assert_eq!(preview["status"], "preflight_only");
    assert_eq!(
        preview["preview"]["tests"],
        serde_json::json!(["price.test.mjs"])
    );
    assert_eq!(
        preview["test_links"]["price.mjs"],
        preview["preview"]["tests"]
    );
    for k in [
        "executed_runs",
        "cached_hits",
        "selected_verifiers",
        "test_targets",
    ] {
        assert_eq!(preview[k], 0);
    }
    assert_eq!(preview["outcomes"], serde_json::json!([]));
    let msg = run(root, &["verify", "--fast", "price.mjs"], 0);
    assert!(
        msg.contains("price.test.mjs") && !msg.contains("tax.test.mjs") && !msg.contains("PASS"),
        "{msg}"
    );
    assert_eq!(
        check(root, &["--fast", "price.test.mjs"], 4)["status"],
        "incomplete"
    );
    assert!(!root.join("ran").exists());

    let actual = check(root, &["price.mjs"], 0);
    assert_eq!(actual["test_links"], preview["test_links"]);
    assert!(actual.get("preview").is_none());
    assert_eq!(actual["executed_runs"], 1);
    assert_eq!(fs::read_to_string(root.join("ran")).unwrap(), "7");
    assert_eq!(check(root, &["--fast", "price.mjs"], 0)["cached_hits"], 0);
    assert_eq!(check(root, &["price.mjs"], 0)["cached_hits"], 1);
}
