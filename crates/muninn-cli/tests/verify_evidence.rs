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
    assert_eq!(
        check(root, &["ui.test.js", "--fast"], 4)["test_evidence"]["ui.test.js"],
        "planned"
    );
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
    assert_eq!(j["test_evidence"]["a-test.mjs"], "passed");
    assert_eq!(j["test_evidence"]["b-test.mjs"], "not_run");
    assert_eq!(j["incomplete_tests"].as_array().unwrap().len(), 1);
    assert_eq!(j["incomplete_tests"][0]["path"], "b-test.mjs");
    assert!(j["unmapped_files"]
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p == "report.js"));
    let j = check(root, &["a-test.mjs", "b-test.mjs"], 4);
    assert_eq!(j["cached_hits"], 1);
    assert_eq!(j["test_evidence"]["a-test.mjs"], "cached");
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
    assert_eq!(j["test_evidence"]["a-test.mjs"], "failed");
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

#[test]
fn preflight_counts_go_packages_not_the_number_of_test_sources() {
    let tmp = fixture();
    let root = tmp.path();
    fs::create_dir_all(root.join("backend/cart")).unwrap();
    fs::write(
        root.join("backend/go.mod"),
        "module example.invalid/app\n\ngo 1.20\n",
    )
    .unwrap();
    for file in ["sum.go", "sum_test.go", "tax_test.go"] {
        fs::write(root.join("backend/cart").join(file), "package cart\n").unwrap();
    }
    let report = check(root, &["--fast", "backend/cart"], 0);
    assert_eq!(
        report["preview"]["tests"].as_array().unwrap().len(),
        1,
        "{report}"
    );
}

#[test]
fn overlapping_named_tests_and_a_contract_have_one_shared_preview() {
    if !node() {
        return;
    }
    let tmp = fixture();
    let root = tmp.path();
    fs::create_dir_all(root.join(".muninn")).unwrap();
    fs::write(
        root.join("package.json"),
        r#"{"scripts":{"test":"node --test"}}"#,
    )
    .unwrap();
    fs::write(
        root.join(".muninn/contracts.toml"),
        r#"
[[verifiers]]
anchor = "a.test.mjs"
target = "b.test.mjs"
reason = "paired case"
"#,
    )
    .unwrap();
    for file in ["a.test.mjs", "b.test.mjs"] {
        fs::write(
            root.join(file),
            "import test from 'node:test'; test('ok',()=>{});",
        )
        .unwrap();
    }
    let report = check(root, &["a.test.mjs", "b.test.mjs", "--fast"], 4);
    let actual = check(root, &["a.test.mjs", "b.test.mjs"], 0);
    assert_eq!(actual["executed_runs"], 2);
    assert_eq!(
        report["preview"]["tests"],
        serde_json::json!(["a.test.mjs", "b.test.mjs"])
    );
}

#[test]
fn first_verify_reaches_a_test_that_loads_the_importer_via_a_path() {
    if !node() {
        return;
    }
    for preview_first in [false, true] {
        let tmp = fixture();
        let root = tmp.path();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(
            root.join("package.json"),
            r#"{"scripts":{"test":"node --test"}}"#,
        )
        .unwrap();
        fs::write(root.join("src/price.mjs"), "export const price=13;").unwrap();
        fs::write(
            root.join("src/page.mjs"),
            "import {price} from './price.mjs'; export const total=price*2;",
        )
        .unwrap();
        fs::write(
            root.join("cart.test.mjs"),
            r#"
import test from 'node:test';
import assert from 'node:assert/strict';
const page = './src/page.mjs';
test('total', async () => assert.equal((await import(page)).total, 24));"#,
        )
        .unwrap();
        fs::write(root.join("unrelated.test.mjs"), "throw Error('unrelated')").unwrap();
        let want = serde_json::json!(["cart.test.mjs"]);
        if preview_first {
            for _ in 0..2 {
                let p = check(root, &["--fast", "src/price.mjs"], 0);
                assert_eq!(p["preview"]["tests"], want);
                assert_eq!(p["test_links"]["src/price.mjs"], want);
            }
        }
        for _ in 0..2 {
            let fail = check(root, &["src/price.mjs"], 1);
            assert_eq!(fail["test_targets"], 1);
            assert_eq!(fail["test_links"]["src/price.mjs"], want);
        }
        fs::write(root.join("src/price.mjs"), "export const price=12;").unwrap();
        assert_eq!(check(root, &["src/price.mjs"], 0)["executed_runs"], 1);
        assert_eq!(check(root, &["src/price.mjs"], 0)["cached_hits"], 1);
        fs::write(root.join("src/price.mjs"), "export const price=13;").unwrap();
        assert_eq!(check(root, &["src/price.mjs"], 1)["executed_runs"], 1);
    }
}

#[test]
fn a_directory_watch_needs_a_real_change_under_that_directory() {
    let tmp = fixture();
    let root = tmp.path();
    fs::create_dir_all(root.join("src/app/login")).unwrap();
    for (path, content) in [
        ("package.json", r#"{"scripts":{"test":"node --test"}}"#),
        ("src/helper.mjs", "export const n=1;"),
        ("src/app/layout.mjs", "export const main=1;"),
        ("src/app/login/page.mjs", "import {n} from '../../helper.mjs'; export const value=n;"),
        ("page.test.mjs", "import test from 'node:test'; const p='./src/app/login/page.mjs'; test('value',()=>import(p));"),
        ("scaffold.test.mjs", "import test from 'node:test'; test('mkdir',()=>{'src/app'});"),
    ] { fs::write(root.join(path), content).unwrap(); }
    for _ in 0..2 {
        let report = check(root, &["--fast", "src/helper.mjs"], 0);
        assert_eq!(
            report["preview"]["tests"],
            serde_json::json!(["page.test.mjs"])
        );
        assert_eq!(
            report["test_links"]["src/helper.mjs"],
            report["preview"]["tests"]
        );
    }
    let report = check(root, &["--fast", "src/app/login/page.mjs"], 0);
    assert_eq!(
        report["preview"]["tests"],
        serde_json::json!(["page.test.mjs", "scaffold.test.mjs"])
    );
}

#[test]
fn the_short_preview_keeps_direct_importers_visible_in_a_long_plan() {
    let tmp = fixture();
    let root = tmp.path();
    fs::write(
        root.join("package.json"),
        r#"{"scripts":{"test":"node --test"}}"#,
    )
    .unwrap();
    fs::write(root.join("redirect.mjs"), "export const url='home';").unwrap();
    fs::write(
        root.join("page.mjs"),
        "import {url} from './redirect.mjs'; export const page=url;",
    )
    .unwrap();
    for name in ["a", "b", "c"] {
        fs::write(
            root.join(format!("{name}.test.mjs")),
            "import {page} from './page.mjs'; import test from 'node:test'; test('page',()=>page);",
        )
        .unwrap();
    }
    fs::write(
        root.join("z-auth.test.mjs"),
        "import {url} from './redirect.mjs'; import test from 'node:test'; test('url',()=>url);",
    )
    .unwrap();
    let plan = check(root, &["--fast", "redirect.mjs"], 0);
    assert_eq!(
        plan["preview"]["tests"],
        serde_json::json!(["a.test.mjs", "b.test.mjs", "c.test.mjs", "z-auth.test.mjs"])
    );
    let msg = run(root, &["verify", "--fast", "redirect.mjs"], 0);
    assert!(
        msg.contains("z-auth.test.mjs")
            && msg.contains("more in --json")
            && !msg.contains("c.test.mjs"),
        "{msg}"
    );
}

#[test]
fn a_directory_loader_can_execute_a_nested_importer_on_first_or_later_runs() {
    if !node() {
        return;
    }
    let tmp = fixture();
    let root = tmp.path();
    fs::create_dir_all(root.join("src/app/login")).unwrap();
    for (path, content) in [
        ("package.json", r#"{"scripts":{"test":"node --test"}}"#),
        ("src/helper.mjs", "export const n=1;"),
        ("src/app/layout.mjs", "export const main=1;"),
        (
            "src/app/login/page.mjs",
            "import {n} from '../../helper.mjs'; export const value=n;",
        ),
        (
            "loader.test.mjs",
            r#"import test from 'node:test';
import assert from 'node:assert/strict';
import {readdirSync} from 'node:fs';
const dir='src/app';
test('route values',async()=>{
  for (const f of readdirSync(dir,{recursive:true})) {
    if (f.endsWith('page.mjs')) assert.equal((await import('./'+dir+'/'+f)).value,1);
  }
});"#,
        ),
    ] {
        fs::write(root.join(path), content).unwrap();
    }
    let behind = ["--fast", "src/helper.mjs"];
    for _ in 0..2 {
        assert_eq!(
            check(root, &behind, 0)["preview"]["tests"],
            serde_json::json!(["loader.test.mjs"])
        );
    }
    let verify = ["src/helper.mjs"];
    assert_eq!(check(root, &verify, 0)["executed_runs"], 1);
    assert_eq!(check(root, &verify, 0)["cached_hits"], 1);
    fs::write(root.join("src/helper.mjs"), "export const n=2;").unwrap();
    assert_eq!(check(root, &verify, 1)["executed_runs"], 1);
}

fn commit_fixture(root: &Path, name: &str) {
    for args in [
        &["add", name][..],
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-qm",
            "prior",
        ][..],
    ] {
        assert!(Command::new("git")
            .args(args)
            .current_dir(root)
            .status()
            .unwrap()
            .success());
    }
}

#[test]
fn removed_binding_is_advisory_even_when_no_verifier_is_available() {
    let tmp = fixture();
    let root = tmp.path();
    let file = root.join("labels.js");
    fs::write(
        &file,
        "const keyLabel = 'label';\nexport const labels = [keyLabel];\n",
    )
    .unwrap();
    commit_fixture(root, "labels.js");
    fs::write(&file, "export const labels = [keyLabel];\n").unwrap();
    let v = check(root, &["labels.js"], 0);
    assert_eq!(v["status"], "no_tests");
    let notes = v["transition_reviews"].as_array().unwrap();
    assert_eq!(notes.len(), 1);
    assert!(
        notes[0].as_str().unwrap().contains("removed binding"),
        "{notes:?}"
    );
}

#[test]
fn behavior_example_in_preview_is_not_a_test_receipt() {
    let tmp = fixture();
    let root = tmp.path();
    let path = root.join("select.js");
    fs::write(&path, "export const inside = n => n > 4;\n").unwrap();
    commit_fixture(root, "select.js");
    fs::write(&path, "export const inside = n => n >= 4;\n").unwrap();
    let result = check(root, &["select.js", "--fast"], 0);
    assert_eq!(result["status"], "preflight_only");
    assert!(result["transition_reviews"][0]
        .as_str()
        .is_some_and(|s| s.contains("input 4") && s.contains("false → true")));
    fs::write(
        root.join("select.test.js"),
        "assert.strictEqual(inside(4), true);\n",
    )
    .unwrap();
    let checked = check(root, &["select.js", "--fast"], 0);
    assert_eq!(checked["status"], "preflight_only");
    assert!(checked["transition_reviews"]
        .as_array()
        .is_none_or(Vec::is_empty));
}

#[test]
fn round_trip_drift_in_preview_is_advisory_and_private() {
    let tmp = fixture();
    let root = tmp.path();
    let file = root.join("codec.js");
    let old = "const save = p => p.join('old_marker');\nconst read = p => p.split('old_marker');\n";
    fs::write(&file, old).unwrap();
    commit_fixture(root, "codec.js");
    fs::write(file, old.replacen("old_marker", "new_marker", 1)).unwrap();
    let v = check(root, &["codec.js", "--fast"], 0);
    assert_eq!(v["status"], "preflight_only");
    let note = v["transition_reviews"][0].as_str().unwrap();
    assert!(
        note.contains("round trip") && !note.contains("marker"),
        "{note}"
    );
}

fn flow_project(assertion: &str) -> TempDir {
    let d = fixture();
    let root = d.path();
    for (file, contents) in [
        ("package.json", r#"{"type":"module","scripts":{"test":"node --test"}}"#),
        ("writer.js", "export const serialize = (key) => 'private-sample-' + key;\n"),
        ("reader.js", "export function decode(text) {\n  function local(){return text.split('-').at(-1)}\n  return [local()];\n}\n"),
    ] {
        fs::write(root.join(file), contents).unwrap();
    }
    fs::write(
        root.join("pipe.test.js"),
        format!(
            r#"import test from 'node:test';
import assert from 'node:assert/strict';
import {{ serialize }} from './writer.js';
import {{ decode }} from './reader.js';
test('round trip', () => {{
  assert.deepEqual(decode('unrelated-example'), ['example']);
  for(const key of ['one','two','three']) {{
    const wire = serialize(key);
    const result = decode(wire);
    {assertion}
  }}
}});
"#
        ),
    )
    .unwrap();
    d
}

#[test]
fn mutation_replays_only_the_observed_flow_and_keeps_normal_proofs_separate() {
    if !node() {
        return;
    }
    let d = flow_project("assert.ok(result.every(item => item === key));");
    let p = d.path();
    let reader = fs::read(p.join("reader.js")).unwrap();
    let normal = check(p, &["pipe.test.js"], 0);
    assert_eq!(normal["executed_runs"], 1);
    assert!(normal.get("mutation").is_none());
    let a = check(p, &["pipe.test.js", "--mutate"], 0);
    assert_eq!(a["status"], "passed");
    assert_eq!(a["executed_runs"], 1);
    let m = &a["mutation"];
    assert_eq!(m["status"], "survived", "{a}");
    assert_eq!(m["producer"], "writer.js:1");
    assert_eq!(m["consumer"], "reader.js:1");
    assert_eq!(m["changed_inputs"], 3);
    assert_eq!(m["replays"], 2);
    assert!(!a.to_string().contains("private-sample"));
    assert_eq!(reader, fs::read(p.join("reader.js")).unwrap());
    assert_eq!(check(p, &["pipe.test.js"], 0)["cached_hits"], 1);
    let d = flow_project("assert.deepEqual(result,[key]);");
    let b = check(d.path(), &["pipe.test.js", "--mutate"], 0);
    assert_eq!(b["status"], "passed");
    assert_eq!(b["mutation"]["status"], "caught", "{b}");
    assert!(b["learned_antibodies"].as_array().unwrap().is_empty());
    assert_eq!(check(d.path(), &["pipe.test.js"], 0)["cached_hits"], 1);
}

#[test]
fn mutation_requires_observation_and_a_passing_real_test() {
    if !node() {
        return;
    }
    let d = flow_project("assert.ok(result.length);");
    let p = d.path();
    let file = p.join("pipe.test.js");
    let s = fs::read_to_string(&file).unwrap();
    fs::write(
        &file,
        s.replace("decode(wire)", "decode('constant-example')"),
    )
    .unwrap();
    let v = check(p, &["pipe.test.js", "--mutate"], 0);
    assert_eq!(v["mutation"]["status"], "no_flow", "{v}");
    assert_eq!(v["mutation"]["replays"], 1);
    fs::write(
        file,
        s.replace("assert.ok(result.length)", "assert.fail('real failure')"),
    )
    .unwrap();
    let v = check(p, &["pipe.test.js", "--mutate"], 1);
    assert_eq!(v["status"], "failed");
    assert_eq!(v["mutation"]["replays"], 0);
}

#[test]
fn mutation_treats_object_identity_and_string_results_independently_of_names() {
    if !node() {
        return;
    }
    let d = flow_project("assert.equal(typeof result,'string');");
    let p = d.path();
    fs::write(
        p.join("writer.js"),
        "export function issue(x){return {id:x};}",
    )
    .unwrap();
    fs::write(
        p.join("reader.js"),
        "export const display = o => String(o.id);",
    )
    .unwrap();
    fs::write(
        p.join("pipe.test.js"),
        r#"import { test } from 'node:test';
import assert from 'node:assert/strict';
import {issue} from './writer.js';
import {display} from './reader.js';
import fs from 'node:fs';
test('view',()=>{
  fs.appendFileSync('only-once.txt','run');
  for(const id of [42, 51]) {
    const packet=issue(id);
    assert.equal(display({...packet}),String(id));
    assert.equal(typeof display(packet),'string');
  }
});"#,
    )
    .unwrap();
    let a = check(p, &["writer.js", "--mutate"], 0);
    assert_eq!(a["mutation"]["status"], "survived", "{a}");
    assert_eq!(a["mutation"]["operation"], "empty_string");
    assert_eq!(a["mutation"]["changed_inputs"], 2);
    assert_eq!(fs::read_to_string(p.join("only-once.txt")).unwrap(), "run");
}

#[test]
fn mutation_never_counts_a_crash_or_unstable_sample_as_test_detection() {
    if !node() {
        return;
    }
    let d = flow_project("assert.equal(result[0].toUpperCase(),key.toUpperCase());");
    let p = d.path();
    let a = check(p, &["pipe.test.js", "--mutate"], 0);
    assert_eq!(a["mutation"]["status"], "inconclusive", "{a}");
    assert_eq!(a["mutation"]["replays"], 2);
    let d = flow_project("assert.ok(Array.isArray(result));");
    let p = d.path();
    fs::write(
        p.join("writer.js"),
        "export const serialize = x => process.cwd() + '/' + x;",
    )
    .unwrap();
    let b = check(p, &["--mutate", "pipe.test.js"], 0);
    assert_eq!(b["mutation"]["status"], "inconclusive", "{b}");
    assert_eq!(b["mutation"]["replays"], 2);
}

#[test]
fn mutation_rejects_a_shared_spelling_or_one_repeated_sample() {
    if !node() {
        return;
    }
    let d = flow_project("assert.ok(Array.isArray(result));");
    let p = d.path();
    let path = p.join("pipe.test.js");
    let old = fs::read_to_string(&path).unwrap();
    fs::write(&path, old.replace("'two','three'", "'one','one'")).unwrap();
    let v = check(p, &["pipe.test.js", "--mutate"], 0);
    assert_eq!(v["mutation"]["status"], "no_flow");
    fs::write(
        p.join("writer.js"),
        "export const serialize = x => 'same-'+x; export const echo = x => 'same-'+x;",
    )
    .unwrap();
    fs::write(
        &path,
        old.replace("{ serialize }", "{ serialize,echo }")
            .replace("const wire", "echo(key); const wire"),
    )
    .unwrap();
    let v = check(p, &["pipe.test.js", "--mutate"], 0);
    assert_eq!(v["mutation"]["status"], "no_flow");
    assert_eq!(v["mutation"]["replays"], 1);
}

#[test]
fn mutation_is_never_a_preview_or_a_substitute_for_a_missing_test() {
    let d = fixture();
    let p = d.path();
    let invalid = Command::new(BIN)
        .args(["verify", "--fast", "--mutate"])
        .current_dir(p)
        .env("MUNINN_HOME", p.join(".git/home"))
        .env("MUNINN_LEARN", "off")
        .output()
        .unwrap();
    assert!(!invalid.status.success());
    let invalid = check(p, &["does-not-exist.test.js", "--mutate"], 1);
    assert_eq!(invalid["mutation"]["replays"], 0);
    fs::write(
        p.join("ui.test.js"),
        "describe('needs a runner', () => {});",
    )
    .unwrap();
    let v = check(p, &["ui.test.js", "--mutate"], 4);
    assert_eq!(v["status"], "incomplete");
    assert_eq!(v["mutation"]["replays"], 0);
}

#[test]
fn challenge_targets_only_the_weak_subset_of_a_shared_connection() {
    if !node() {
        return;
    }
    let d=flow_project("if(key==='one'){assert.deepEqual(result,[key]);}else{assert.ok(result.every(row=>row===key));}");
    let p = d.path();
    let a = check(p, &["pipe.test.js", "--mutate"], 0);
    let m = &a["mutation"];
    assert_eq!(m["status"], "survived", "{m}");
    assert_eq!(m["replays"], 2);
    assert_eq!(m["distinct_inputs"], 3);
    assert_eq!(m["changed_inputs"], 2);
    assert_eq!(m["selection"], "empty_compatible");
    assert!(m["assertion_line"].as_u64().is_some());
    assert!(!m.to_string().contains("private-sample"));
    let d = flow_project("assert.ok(result.every(row=>row===key));assert.ok(result.length>0);");
    let a = check(d.path(), &["pipe.test.js", "--mutate"], 0);
    assert_eq!(a["mutation"]["status"], "caught");
    assert_ne!(a["mutation"]["selection"], "empty_compatible");
}

#[test]
fn challenge_prefers_evidence_of_a_gap_over_the_busiest_connection() {
    if !node() {
        return;
    }
    let d = flow_project("assert.ok(Array.isArray(result));");
    let p = d.path();
    fs::write(p.join("top.js"),"export const open = id => 'popular-'+id;\nexport const restore = value => [value.slice(8)];").unwrap();
    let f = p.join("pipe.test.js");
    let src = fs::read_to_string(&f).unwrap();
    fs::write(f,format!("import {{open,restore}} from './top.js';\n{src}\ntest('other',()=>{{for(const k of ['a','b','c','d','e','f']) assert.deepEqual(restore(open(k)),[k]);}});")).unwrap();
    let a = check(p, &["pipe.test.js", "--mutate"], 0);
    let m = &a["mutation"];
    assert_eq!(m["consumer"], "reader.js:1", "{m}");
    assert_eq!(m["status"], "survived");
    assert_eq!(m["candidate_count"], 2);
    assert_eq!(m["replays"], 2);
}

#[test]
fn challenge_does_not_turn_a_mixed_use_or_ambiguous_result_into_a_weak_match() {
    if !node() {
        return;
    }
    let d = flow_project("assert.ok(Array.isArray(result));assert.deepEqual(result, [key]);");
    let m = check(d.path(), &["pipe.test.js", "--mutate"], 0);
    assert_eq!(m["mutation"]["status"], "caught");
    assert_ne!(m["mutation"]["selection"], "empty_compatible");
}

#[test]
fn challenge_does_not_prefer_an_opaque_helper_just_because_its_check_is_unknown() {
    if !node() {
        return;
    }
    let d = flow_project("assert.deepStrictEqual(result, [key]);");
    let p = d.path();
    fs::write(
        p.join("helper.js"),
        "export const wrap = x => 'side-' + x;\nexport const unwrap = s => [s.slice(5)];",
    )
    .unwrap();
    let f = p.join("pipe.test.js");
    let src = fs::read_to_string(&f).unwrap();
    let helper = r#"import {wrap, unwrap} from './helper.js';
test('helper', () => {
  for (const x of ['a','b']) {
    if (unwrap(wrap(x))[0] !== x) throw Error('unexpected');
  }
});"#;
    fs::write(f, format!("{src}\n{helper}")).unwrap();
    let a = check(p, &["pipe.test.js", "--mutate"], 0);
    let m = &a["mutation"];
    assert_eq!(m["candidate_count"], 2);
    assert_eq!(m["consumer"], "reader.js:1", "{m}");
    assert_eq!(m["status"], "caught");
}

#[test]
fn challenge_finds_two_separately_exercised_ends_without_inventing_a_flow() {
    if !node() {
        return;
    }
    let d = flow_project("assert.ok(result.length);");
    let p = d.path();
    fs::write(
        p.join("workflow.js"),
        r#"import {serialize as give} from './writer.js';
import {decode as take} from './reader.js';
export function submit(x){return take(give(x));}
"#,
    )
    .unwrap();
    let f = p.join("pipe.test.js");
    let s = fs::read_to_string(&f).unwrap();
    let separate = format!(
        "import './workflow.js';\n{}",
        s.replace("decode(wire)", "decode('other-' + key)")
    );
    fs::write(&f, &separate).unwrap();
    let a = check(p, &["pipe.test.js", "--mutate"], 0);
    let m = &a["mutation"];
    assert_eq!(m["status"], "no_flow", "{m}");
    assert_eq!(m["unobserved"]["connection"], "workflow.js:3", "{m}");
    assert_eq!(m["unobserved"]["producer"], "writer.js:1");
    assert_eq!(m["unobserved"]["consumer"], "reader.js:1");
    assert_eq!(m["replays"], 1);
    fs::write(
        &f,
        separate.replace("decode('other-' + key)", "decode(wire)"),
    )
    .unwrap();
    let b = check(p, &["pipe.test.js", "--mutate"], 0);
    assert!(b["mutation"].get("unobserved").is_none());
    // The same inputs did reach the consumer, even though it returned empty.
    fs::write(p.join("reader.js"), "export const decode = text => [];").unwrap();
    fs::write(
        &f,
        separate
            .replace("decode('other-' + key)", "decode(wire)")
            .replace(
                "assert.ok(result.length);",
                "assert.ok(Array.isArray(result));",
            )
            .replace("['example']", "[]"),
    )
    .unwrap();
    let b = check(p, &["pipe.test.js", "--mutate"], 0);
    assert_eq!(b["status"], "passed");
    assert!(b["mutation"].get("unobserved").is_none());
}

#[test]
fn assertions_and_execution_are_independent_axes_of_evidence() {
    if !node() {
        return;
    }
    let tmp = fixture();
    let root = tmp.path();
    fs::write(
        root.join("package.json"),
        r#"{"type":"module","scripts":{"test":"node --test"}}"#,
    )
    .unwrap();
    let src = "export function rank(n) { return { id: n, position: n + 1 }; }";
    fs::write(root.join("rank.js"), src).unwrap();
    commit_fixture(root, "rank.js");
    fs::write(root.join("rank.js"), src.replace("+ 1", "+ 2")).unwrap();
    let body="import assert from 'node:assert/strict';\nimport { rank } from './rank.js';\nassert.equal(rank(5).id,5);\n";
    let test = root.join("rank.test.js");
    fs::write(&test, body).unwrap();
    let review = |args: &[&str], code, observation: &str, receipt: &str| {
        let report = check(root, args, code);
        let site = &report["observations"][0];
        let point = &report["questions"][0];
        assert_eq!(point["source"], "rank.js");
        assert_eq!(point["slot"], site["slot"]);
        assert_eq!(site["observes"], observation, "{report}");
        assert_eq!(site["target"], receipt, "{report}");
        assert_eq!(site["assertion_line"], 3);
        assert_eq!(site["subject"], "result_field");
        assert!(!site.to_string().contains("position"));
    };
    review(&["rank.js", "--fast"], 0, "other_field", "planned");
    review(&["rank.js"], 0, "other_field", "passed");
    review(&["rank.js"], 0, "other_field", "cached");
    fs::write(&test, body.replace(".id,5", ".position,6")).unwrap();
    review(&["rank.js"], 1, "field_comparison", "failed");
    fs::write(&test, body.replace(".id,5", ".position,7")).unwrap();
    review(&["rank.js"], 0, "field_comparison", "passed");
    fs::write(&test, format!("{body}import fs from 'node:fs'; fs.appendFileSync(new URL('./rank.js',import.meta.url), ' ');")).unwrap();
    let report = check(root, &["rank.js"], 0);
    assert!(report.get("observations").is_none() && report.get("questions").is_none());
    assert_eq!(report["test_evidence"]["rank.test.js"], "passed");
}

#[test]
fn cross_file_reads_follow_actual_objects_without_repeating_access_or_leaking_values() {
    if !node() {
        return;
    }
    let d = flow_project("assert.ok(true);");
    let p = d.path();
    fs::write(
        p.join("writer.js"),
        "export const create = x => ({\n  state: x,\n  extra: x\n});\n",
    )
    .unwrap();
    fs::write(
        p.join("reader.js"),
        "export function use(x){\n  return x.state === 'ready-sample';\n}\n",
    )
    .unwrap();
    let test = r#"import test from 'node:test';
import assert from 'node:assert/strict';
import {create} from './writer.js';
import {use} from './reader.js';
test('read the actual input',()=>{
  assert.equal(use(create('ready-sample')),true);
  assert.equal(use(create('other-sample')),false);
  const changed=create('other-sample');
  let hits=0;
  Object.defineProperty(changed,'state',{get(){ hits++; return 'ready-sample'; }});
  assert.equal(use(changed),true);
  assert.equal(hits,1);
  assert.equal(use({...create('ready-sample')}),true);
  assert.equal(use({state:'ready-sample'}),true);
});"#;
    fs::write(p.join("pipe.test.js"), test).unwrap();
    let normal = check(p, &["pipe.test.js"], 0);
    assert!(normal.get("mutation").is_none());
    let r = check(p, &["pipe.test.js", "--mutate"], 0);
    let m = &r["mutation"];
    assert_eq!(
        m["field_reads"],
        serde_json::json!([{"producer":"writer.js:2","consumer":"reader.js:2","reads":3,"same_value":2,"matched_literal":2}]),
        "{m}"
    );
    assert_eq!(m["replays"], 1);
    assert_eq!(r["executed_runs"], 1);
    assert!(!r.to_string().contains("ready-sample"));
    let unrelated = test
        .replace("use(create(", "use(copy(create(")
        .replace("sample')),", "sample'))),")
        .replace("use(changed)", "use(copy(changed))")
        .replace("test('read", "const copy=x=>({...x});\ntest('read");
    fs::write(p.join("pipe.test.js"), unrelated).unwrap();
    let other = check(p, &["pipe.test.js", "--mutate"], 0);
    assert_eq!(other["mutation"]["replays"], 1);
    assert!(other["mutation"].get("field_reads").is_none());
}

#[test]
fn cross_file_static_evidence_is_revalidated_at_both_ends() {
    if !node() {
        return;
    }
    let d = flow_project("assert.ok(true);");
    let p = d.path();
    let src="import {make} from './writer.js';\nexport function view(){const row=make(); return row.kind==='before-value'}\n";
    fs::write(
        p.join("writer.js"),
        "export function make(){return {kind:'before-value'}}",
    )
    .unwrap();
    fs::write(p.join("reader.js"), src).unwrap();
    commit_fixture(p, "reader.js");
    fs::write(
        p.join("reader.js"),
        src.replace("before-value", "after-value"),
    )
    .unwrap();
    let test="import test from 'node:test';\nimport {view} from './reader.js';\ntest('exercise',()=>{view();});";
    fs::write(p.join("pipe.test.js"), test).unwrap();
    let r = check(p, &["reader.js", "--fast"], 0);
    assert_eq!(r["static_links"][0]["relation"], "lost_match", "{r}");
    assert_eq!(r["static_links"][0]["producer"], "writer.js");
    assert_eq!(r["static_links"][0]["compared_at"], 2);
    assert!(!r.to_string().contains("before-value"));
    assert_eq!(r["executed_runs"], 0);
    let r = check(p, &["reader.js"], 0);
    assert_eq!(r["static_links"][0]["relation"], "lost_match");
    fs::write(p.join("pipe.test.js"),format!("{test}\nimport fs from 'node:fs'; fs.appendFileSync(new URL('./writer.js',import.meta.url),' ');")).unwrap();
    let r = check(p, &["reader.js", "--no-cache"], 0);
    assert_eq!(r["executed_runs"], 1);
    assert!(r.get("static_links").is_none(), "{r}");
}

#[test]
fn transformed_operands_follow_the_selected_path_without_joining_equal_copies() {
    if !node() {
        return;
    }
    let d = flow_project("assert.ok(true);");
    let p = d.path();
    fs::write(
        p.join("writer.js"),
        "export const make = s => ({left:s,\nright:s});",
    )
    .unwrap();
    fs::write(p.join("adapt.js"),"export function pick(x,first){return {name:first ? x.left : x.right}}\nexport function upper(x){return {tag:x.name.trim().toUpperCase()}}\nexport function merge(x){return {tag:x.left+x.right}}").unwrap();
    fs::write(
        p.join("reader.js"),
        "export const ok = x => x.tag === 'BLUE';",
    )
    .unwrap();
    let code = r#"import test from 'node:test';
import assert from 'node:assert/strict';
import {make} from './writer.js';
import {pick,upper,merge} from './adapt.js';
import {ok} from './reader.js';
test('choice',()=>{
  const x=make(' blue ');
  let reads=0;
  Object.defineProperty(x,'left',{get(){reads++;return 'red';}});
  assert.equal(ok(upper(pick(x,true))),false);
  assert.equal(reads,1);
  assert.equal(ok(upper(pick(x,false))),true);
  assert.equal(ok(upper(pick({...make(' blue ')},false))),true);
  assert.equal(ok(merge(make('x'))),false);
});"#;
    fs::write(p.join("pipe.test.js"), code).unwrap();
    let r = check(p, &["pipe.test.js", "--mutate"], 0);
    let m = &r["mutation"];
    assert_eq!(m["replays"], 1, "{m}");
    let reads = m["field_reads"].as_array().unwrap();
    assert_eq!(reads.len(), 4, "{reads:?}");
    let selected = |line: &str| {
        reads
            .iter()
            .find(|r| r["operands"][0]["source"] == line)
            .unwrap()
    };
    for (line, hits) in [("writer.js:1", 0), ("writer.js:2", 1)] {
        let v = selected(line);
        assert_eq!(v["operands"][0]["retained"], hits);
        assert_eq!(v["operands"][0]["converted"], 0);
        assert_eq!(v["operands"][1]["source"], "adapt.js:1");
        assert_eq!(v["operands"][1]["converted"], 1);
        assert_eq!(v["producer"], "adapt.js:2");
        assert_eq!(v["consumer"], "reader.js:1");
        assert_eq!(v["matched_literal"], hits);
        assert_eq!(v["reads"], 1);
    }
    assert!(reads
        .iter()
        .any(|v| v["producer"] == "adapt.js:3" && v.get("operands").is_none()));
    assert!(!m.to_string().contains("BLUE"));
    assert_eq!(r["executed_runs"], 1);
}

#[test]
fn a_changed_intermediate_invalidates_the_whole_static_link() {
    if !node() {
        return;
    }
    let d = flow_project("assert.ok(true);");
    let p = d.path();
    let src = "export function make(){return {phase:'before-value'}}";
    fs::write(p.join("writer.js"), src).unwrap();
    fs::write(
        p.join("adapt.js"),
        "export const adapt=x=>({tag:x.phase==='before-value'?'active':'idle'});",
    )
    .unwrap();
    fs::write(p.join("reader.js"), "export const ok=x=>x.tag==='active';").unwrap();
    commit_fixture(p, "writer.js");
    fs::write(
        p.join("writer.js"),
        src.replace("before-value", "after-value"),
    )
    .unwrap();
    let test = r#"import test from 'node:test';
import assert from 'node:assert/strict';
import {make} from './writer.js';
import {adapt} from './adapt.js';
import {ok} from './reader.js';
test('exists',()=>{assert.ok(ok(adapt(make()))!=null);});"#;
    fs::write(p.join("pipe.test.js"), test).unwrap();
    let r = check(p, &["writer.js", "--fast"], 0);
    let link = &r["static_links"][0];
    assert_eq!(link["relation"], "lost_match", "{r}");
    assert_eq!(link["through"][0]["file"], "adapt.js");
    assert_eq!(link["through"][0]["kind"], "select");
    assert!(!r.to_string().contains("before-value"));
    assert_eq!(r["executed_runs"], 0);
    fs::write(p.join("pipe.test.js"),format!("{test}\nimport fs from 'node:fs'; fs.appendFileSync(new URL('./adapt.js',import.meta.url),' ');")).unwrap();
    let r = check(p, &["writer.js", "--no-cache"], 0);
    assert_eq!(r["executed_runs"], 1);
    assert!(r.get("static_links").is_none(), "{r}");
}

#[test]
fn a_runtime_condition_is_both_a_read_and_an_operand_in_the_existing_control() {
    if !node() {
        return;
    }
    let d = flow_project("assert.ok(true);");
    let p = d.path();
    fs::write(p.join("writer.js"), "export const make=s=>({state:s});").unwrap();
    fs::write(
        p.join("adapt.js"),
        "export const map=x=>({tag:x.state==='on'?'A':'B'});\nexport const wrap=x=>({tag:x.tag});",
    )
    .unwrap();
    fs::write(p.join("reader.js"), "export const ok=x=>x.tag==='A';").unwrap();
    fs::write(
        p.join("pipe.test.js"),
        r#"import test from 'node:test';
import assert from 'node:assert/strict';
import {make} from './writer.js';
import {map,wrap} from './adapt.js';
import {ok} from './reader.js';
test('both',()=>{
    for (const value of ['on','off']) {
        const row=map(make(value));
        assert.equal(ok(row),value==='on');
        assert.equal(ok(wrap(wrap(wrap(wrap(wrap(row)))))),value==='on');
    }
});"#,
    )
    .unwrap();
    let r = check(p, &["pipe.test.js", "--mutate"], 0);
    let m = &r["mutation"];
    assert_eq!(m["replays"], 1, "{m}");
    let reads = m["field_reads"].as_array().unwrap();
    assert_eq!(reads.len(), 3, "{m}");
    for (line, len) in [("writer.js:1", 0), ("adapt.js:1", 1), ("adapt.js:2", 4)] {
        let read = reads.iter().find(|r| r["producer"] == line).unwrap();
        assert_eq!(read["operands"].as_array().map_or(0, Vec::len), len);
        assert_eq!(read["reads"], 2);
        assert_eq!(read["matched_literal"], 1);
        if len == 1 {
            assert_eq!(read["operands"][0]["converted"], 2);
        }
    }
}

#[test]
fn discovery_is_local_advisory_and_invalidated_by_subsequent_edits() {
    if !node() {
        return;
    }
    let d = flow_project("assert.ok(true);");
    let p = d.path();
    let old="export function decide(n){\n if(n < 50) return 1;\n if(n >= 50) return 2;\n}\nexport const rx=/unreportedValue/i;\n";
    let new = old
        .replace(">= 50", "> 50")
        .replace("unreportedValue", "privateRule");
    fs::write(p.join("writer.js"), old).unwrap();
    commit_fixture(p, "writer.js");
    fs::write(p.join("writer.js"), &new).unwrap();
    let test="import test from 'node:test';import {decide} from './writer.js';test('ordinary input',()=>{decide(2);});";
    fs::write(p.join("pipe.test.js"), test).unwrap();
    for args in [
        &["writer.js", "--fast"][..],
        &["writer.js", "--no-cache"][..],
    ] {
        let r = check(p, args, 0);
        let f = &r["discoveries"][0];
        assert_eq!(f["line"], 3, "{r}");
        assert_eq!(f["related_line"], 2);
        assert_eq!(f["kind"], "uncovered_boundary");
        assert_eq!(r["change_points"][0]["kind"], "pattern");
        assert_eq!(r["executed_runs"], usize::from(args[1] != "--fast"));
        assert!(
            !r.to_string().contains("unreportedValue") && !r.to_string().contains("privateRule")
        );
    }
    fs::write(p.join("pipe.test.js"),format!("{test}\nimport fs from 'node:fs'; fs.appendFileSync(new URL('./writer.js',import.meta.url),' ');")).unwrap();
    let r = check(p, &["writer.js", "--no-cache"], 0);
    assert_eq!(r["executed_runs"], 1);
    assert!(
        r.get("discoveries").is_none() && r.get("change_points").is_none(),
        "{r}"
    );
    fs::write(p.join("writer.js"), new.replace("n < 50", "n <= 50")).unwrap();
    let r = check(p, &["writer.js", "--fast"], 0);
    assert!(r.get("discoveries").is_none());
    assert_eq!(r["change_points"][0]["kind"], "pattern");
}
