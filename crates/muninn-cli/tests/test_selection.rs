use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use muninn_polyglot::causal::CausalWorkspaceGraph;
use serde_json::Value;
use tempfile::TempDir;

fn write(root: &Path, path: &str, content: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn git(root: &Path, args: &[&str]) {
    assert!(Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .unwrap()
        .status
        .success());
}

fn verify(repo: &Path, home: &Path, args: &[&str]) -> (Output, Value) {
    let output = Command::new(env!("CARGO_BIN_EXE_muninn"))
        .args(["verify", "--json"])
        .args(args)
        .env("MUNINN_HOME", home)
        .env("MUNINN_KERNEL", "off")
        .current_dir(repo)
        .output()
        .unwrap();
    let report = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|err| panic!("{err}: {}", String::from_utf8_lossy(&output.stderr)));
    (output, report)
}

fn has_node() -> bool {
    Command::new("node")
        .arg("--version")
        .output()
        .is_ok_and(|out| out.status.success())
}

#[test]
fn standalone_test_uses_syntax_even_after_an_index_upgrade() {
    if !has_node() {
        return;
    }
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    let home = tmp.path().join("home");
    write(&repo, "value.mjs", "export const value = 1;");
    git(&repo, &["init", "-q"]);
    write(
        &repo,
        "self-test.mjs",
        r#"import assert from 'node:assert/strict';
import { value } from './value.mjs';
// import { it } from 'vitest';
const text = 'it ( and "playwright"';
const template = `describe("suite") from 'jest'`;
assert.equal(value, 1);
"#,
    );
    write(
        &repo,
        "fake-test.mjs",
        r#"import './value.mjs';
// import assert from 'node:assert';
const text = 'process.exit(1)';
throw new Error('must not be executed');
"#,
    );
    write(
        &repo,
        "framework.test.mjs",
        "import './value.mjs'; import {it} from 'vitest'; it('framework', () => {});",
    );
    write(
        &repo,
        "public/static-test.mjs",
        "import './value.mjs'; console.assert(false); throw new Error('browser asset');",
    );
    git(&repo, &["add", "."]);
    git(
        &repo,
        &[
            "-c",
            "user.name=Muninn",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-qm",
            "fixture",
        ],
    );

    let (_, report) = verify(&repo, &home, &["self-test.mjs"]);
    assert_eq!(
        report["outcomes"][0]["id"], "node.script:self-test.mjs",
        "{report}"
    );
    let cache = repo.join(".git/muninn/causal.bin");
    let mut bytes = fs::read(&cache).unwrap();
    bytes[..8].copy_from_slice(b"MUNCSL05");
    fs::write(&cache, &bytes).unwrap();
    write(&repo, "value.mjs", "export const value = 2;");
    let (result, report) = verify(&repo, &home, &["--no-cache"]);
    assert!(!result.status.success(), "{report}");
    assert_eq!(report["selected_verifiers"], 1, "{report}");
    assert_eq!(
        report["outcomes"][0]["id"], "node.script:self-test.mjs",
        "{report}"
    );
    assert_ne!(&fs::read(&cache).unwrap()[..8], b"MUNCSL05");
}

#[test]
fn node_project_selection_preserves_the_loader_and_excludes_other_suite_files() {
    if !has_node() {
        return;
    }
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    let home = tmp.path().join("home");
    write(
        &repo,
        "package.json",
        r#"{"scripts":{"test":"node --import ./prepare.mjs --test --test-concurrency=1 tests/*.test.mjs","test:browser":"node --test tests/browser/*.test.mjs"}}"#,
    );
    git(&repo, &["init", "-q"]);
    write(&repo, "prepare.mjs", "globalThis.prepared = 1;");
    write(&repo, "work.mjs", "export const work = 1;");
    write(
        &repo,
        "tests/affected.test.mjs",
        "import test from 'node:test'; import assert from 'node:assert/strict'; import {work} from '../work.mjs'; test('uses project setup', () => assert.equal(work, globalThis.prepared));",
    );
    write(
        &repo,
        "tests/unrelated.test.mjs",
        "import test from 'node:test'; test('unrelated', () => {throw Error('unrelated file must not run')});",
    );
    write(
        &repo,
        "tests/other/not-listed.test.mjs",
        "import test from 'node:test';import '../work.mjs';test('different suite', () => {throw Error('outside script selector')});",
    );
    let graph = CausalWorkspaceGraph::build(&repo);
    let selected = graph.affected_verifiers(&repo, &["work.mjs".to_string()]);
    assert_eq!(
        selected[0].display_target_labels(),
        ["tests/affected.test.mjs"]
    );
    assert_eq!(selected.len(), 1);
    let (result, report) = verify(&repo, &home, &["tests/affected.test.mjs", "--no-cache"]);
    assert!(result.status.success(), "{report}");
    assert_eq!(report["selected_verifiers"], 1, "{report}");
    assert_eq!(
        report["outcomes"][0]["id"], "node.node_test:.:tests/affected.test.mjs",
        "{report}"
    );
}

#[test]
fn project_groups_keep_order_stop_on_failure_and_leave_database_suite_unexecuted() {
    if !has_node() {
        return;
    }
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    let home = tmp.path().join("home");
    write(
        &repo,
        "package.json",
        r#"{"scripts":{
            "test":"pnpm test:z && pnpm test:a",
            "test:z":"node --test --test-concurrency=1 tests/first.test.mjs",
            "test:a":"node --test --test-concurrency=1 tests/second.test.mjs",
            "test:app:db":"node --test --test-concurrency=1 tests/app.integration.test.mjs"
        }}"#,
    );
    git(&repo, &["init", "-q"]);
    write(&repo, "work.mjs", "export const work = 1;");
    write(
        &repo,
        "tests/first.test.mjs",
        "import test from 'node:test'; import assert from 'node:assert/strict'; import {work} from '../work.mjs'; test('first', () => assert.equal(work, 2));",
    );
    write(
        &repo,
        "tests/second.test.mjs",
        "import test from 'node:test'; import {writeFileSync} from 'node:fs'; import '../work.mjs'; test('second', () => writeFileSync('second-ran', 'yes'));",
    );
    write(
        &repo,
        "tests/app.integration.test.mjs",
        "import test from 'node:test'; import {writeFileSync} from 'node:fs'; import '../work.mjs'; test('isolated', () => writeFileSync('isolated-ran', 'yes'));",
    );

    let graph = CausalWorkspaceGraph::build(&repo);
    let gaps = graph.node_test_selection_gaps(&repo, &["work.mjs".to_string()]);
    assert_eq!(gaps.len(), 1, "{gaps:?}");
    assert!(gaps[0].contains("test:app:db"), "{gaps:?}");
    let (failed, report) = verify(&repo, &home, &["work.mjs", "--no-cache"]);
    assert!(!failed.status.success(), "{report}");
    assert_eq!(
        report["outcomes"][0]["id"], "node.groups:.:tests/first.test.mjs,tests/second.test.mjs",
        "{report}"
    );
    assert!(!repo.join("second-ran").exists());
    assert!(!repo.join("isolated-ran").exists());
    write(&repo, "work.mjs", "export const work = 2;");
    let (_, report) = verify(&repo, &home, &["work.mjs", "--no-cache"]);
    assert_eq!(report["outcomes"][0]["passed"], true, "{report}");
    assert!(repo.join("second-ran").exists());
    assert!(!repo.join("isolated-ran").exists());
    assert!(!report["outcomes"][0]["command"]
        .as_str()
        .unwrap()
        .contains("spawn"));
}

#[test]
fn opaque_project_lifecycle_has_a_gap_without_executing_hooks() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    let home = tmp.path().join("home");
    write(
        &repo,
        "package.json",
        r#"{"scripts":{"pretest":"node prepare.mjs","test":"node --test safe.test.mjs"}}"#,
    );
    write(
        &repo,
        "prepare.mjs",
        "import {writeFileSync} from 'node:fs'; writeFileSync('hook-ran', 'yes');",
    );
    write(
        &repo,
        "safe.test.mjs",
        "import test from 'node:test'; test('must keep the project lifecycle', () => {});",
    );
    git(&repo, &["init", "-q"]);
    let graph = CausalWorkspaceGraph::build(&repo);
    let gaps = graph.node_test_selection_gaps(&repo, &["safe.test.mjs".to_string()]);
    assert!(gaps.iter().any(|gap| gap.contains("npm test")), "{gaps:?}");
    let (_, report) = verify(&repo, &home, &["safe.test.mjs", "--no-cache"]);
    assert_eq!(report["executed_runs"], 0, "{report}");
    assert!(!repo.join("hook-ran").exists());
}

#[test]
fn slice_replaces_a_live_kernel_with_an_obsolete_rule_version() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    let home = tmp.path().join("home");
    write(&repo, "code.mjs", "export function code() { return 42; }");
    git(&repo, &["init", "-q"]);
    let call = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_muninn"))
            .args(args)
            .env_remove("MUNINN_KERNEL")
            .env("MUNINN_HOME", &home)
            .env("MUNINN_KERNEL_IDLE_MS", "8000")
            .current_dir(&repo)
            .output()
            .unwrap()
    };
    assert!(call(&["slice", "code"]).status.success());
    let state = repo.join(".git/muninn/kernel.json");
    let mut old: Value = serde_json::from_slice(&fs::read(&state).unwrap()).unwrap();
    old.as_object_mut().unwrap().remove("causal_rules_version");
    fs::write(&state, serde_json::to_vec(&old).unwrap()).unwrap();
    let stale: Value =
        serde_json::from_slice(&call(&["kernel", "status", "--json"]).stdout).unwrap();
    assert_eq!(stale["active"], false);
    assert!(call(&["slice", "code"]).status.success());
    let latest: Value = serde_json::from_slice(&fs::read(&state).unwrap()).unwrap();
    assert!(call(&["kernel", "stop"]).status.success());
    assert_ne!(latest["pid"], old["pid"]);
    assert_eq!(
        latest["causal_rules_version"],
        muninn_polyglot::causal::CAUSAL_RULES_VERSION
    );
}
