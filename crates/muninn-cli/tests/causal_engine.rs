#![forbid(unsafe_code)]

use std::fs;
use std::path::Path;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;
use tempfile::TempDir;

fn muninn_bin() -> &'static str {
    env!("CARGO_BIN_EXE_muninn")
}

fn init_git_repo(root: &Path) {
    let status = Command::new("git")
        .args(["init", "-q"])
        .current_dir(root)
        .status()
        .unwrap();
    assert!(status.success());
    let _ = Command::new("git")
        .args(["config", "user.email", "test@example.invalid"])
        .current_dir(root)
        .status();
    let _ = Command::new("git")
        .args(["config", "user.name", "Muninn Test"])
        .current_dir(root)
        .status();
}

#[test]
fn micro_kernel_auto_spawns_without_hanging_pipes_accelerates_slice_and_auto_exits_on_idle() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let repo = tmp.path().join("kernel 测试");
    fs::create_dir_all(repo.join("src")).unwrap();
    init_git_repo(&repo);

    fs::write(
        repo.join("Cargo.toml"),
        "[package]\nname = \"sample\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    fs::write(
        repo.join("src/types.rs"),
        "pub struct Invoice {\n    pub subtotal_cents: i64,\n    pub tax_bps: i64,\n}\n",
    )
    .unwrap();
    fs::write(
        repo.join("src/billing.rs"),
        "use crate::types::Invoice;\npub fn compute_total(inv: Invoice) -> i64 {\n    inv.subtotal_cents + (inv.subtotal_cents * inv.tax_bps / 10_000)\n}\n",
    )
    .unwrap();
    fs::write(
        repo.join("src/lib.rs"),
        "pub mod types;\npub mod billing;\npub fn charge_customer(cents: i64) -> i64 {\n    billing::compute_total(types::Invoice { subtotal_cents: cents, tax_bps: 800 })\n}\n",
    )
    .unwrap();

    // 1. Run `muninn slice compute_total --json` with captured stdout/stderr pipes and a short 350ms idle window.
    // Must return immediately without hanging on the background micro-kernel's stdio!
    let t0 = Instant::now();
    let out = Command::new(muninn_bin())
        .args(["slice", "compute_total", "--json"])
        .current_dir(repo.join("src"))
        .env("MUNINN_HOME", &home)
        .env("MUNINN_KERNEL_IDLE_MS", "350")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        t0.elapsed() < Duration::from_secs(3),
        "foreground command must never hang waiting for detached micro-kernel"
    );

    let rep: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(rep["focal"][0]["symbol"], "compute_total");
    assert!(
        rep["boundary_types"]
            .as_array()
            .unwrap()
            .iter()
            .any(|bt| bt["symbol"] == "Invoice"),
        "slice must include cross-file Invoice struct definition: {rep}"
    );
    assert!(
        rep["call_sites"]
            .as_array()
            .unwrap()
            .iter()
            .any(|cs| cs["file"] == "src/lib.rs"),
        "slice must include proven caller site in src/lib.rs: {rep}"
    );

    // 2. Verify kernel is currently WARM
    let k_warm = Command::new(muninn_bin())
        .args(["kernel", "status", "--json"])
        .current_dir(&repo)
        .env("MUNINN_HOME", &home)
        .env("MUNINN_KERNEL_IDLE_MS", "350")
        .output()
        .unwrap();
    let warm_json: Value = serde_json::from_slice(&k_warm.stdout).unwrap();
    assert_eq!(
        warm_json["active"], true,
        "kernel should be warm: {warm_json}"
    );
    assert_eq!(warm_json["idle_timeout_ms"], 350);

    // 3. Poll the endpoint file, not the server. A status RPC would reset the idle timer.
    let endpoint = repo.join(".git/muninn/kernel.json");
    let deadline = Instant::now() + Duration::from_secs(2);
    while endpoint.exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    assert!(
        !endpoint.exists(),
        "idle kernel did not remove its endpoint"
    );
    let k_cold = Command::new(muninn_bin())
        .args(["kernel", "status", "--json"])
        .current_dir(&repo)
        .env("MUNINN_HOME", &home)
        .output()
        .unwrap();
    let cold_json: Value = serde_json::from_slice(&k_cold.stdout).unwrap();
    assert_eq!(
        cold_json["active"], false,
        "kernel must auto-exit after idle window: {cold_json}"
    );
}

#[test]
fn verify_merkle_cache_baseline_diff_and_explicit_twin_sharing() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let repo = tmp.path().join("repo");
    fs::create_dir_all(repo.join("src")).unwrap();
    init_git_repo(&repo);

    fs::write(
        repo.join("Cargo.toml"),
        "[workspace]\n[package]\nname = \"ledger_fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    fs::write(
        repo.join("src/version.rs"),
        "pub const EXPECTED_SCHEMA: &str = \"v1\";\n",
    )
    .unwrap();
    fs::write(
        repo.join("src/lib.rs"),
        "pub mod version;\npub fn active_schema() -> &'static str { \"v1\" }\n#[cfg(test)]\nmod tests {\n    use super::*;\n    #[test]\n    fn schema_matches_contract() {\n        for i in 0..40 {\n            println!(\"[progress] checking row {i} status=OK\");\n        }\n        if active_schema() != version::EXPECTED_SCHEMA {\n            eprintln!(\"ERROR row 19 | custom schema mismatch actual={} expected={}\", active_schema(), version::EXPECTED_SCHEMA);\n        }\n        assert_eq!(active_schema(), version::EXPECTED_SCHEMA);\n    }\n}\n",
    )
    .unwrap();

    fs::write(repo.join(".gitignore"), "/target/\n/Cargo.lock\n").unwrap();
    // Commit initial green baseline
    assert!(Command::new("git")
        .args(["add", "."])
        .current_dir(&repo)
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .args(["commit", "-q", "-m", "initial green"])
        .current_dir(&repo)
        .status()
        .unwrap()
        .success());

    // 1. First `muninn verify src/lib.rs` -> executes Cargo once and records green baseline + Merkle proof
    let v1 = Command::new(muninn_bin())
        .args(["verify", "src/lib.rs", "--json"])
        .current_dir(&repo)
        .env("MUNINN_HOME", &home)
        .env("MUNINN_KERNEL", "off")
        .output()
        .unwrap();
    assert!(
        v1.status.success(),
        "{}",
        String::from_utf8_lossy(&v1.stderr)
    );
    let v1_json: Value = serde_json::from_slice(&v1.stdout).unwrap();
    assert_eq!(v1_json["ok"], true);
    assert_eq!(v1_json["executed_runs"], 1);
    assert_eq!(v1_json["cached_hits"], 0);

    // 2. Second `muninn verify src/lib.rs` with zero edits -> 100% Merkle cache hit (0 subprocesses)!
    let v2 = Command::new(muninn_bin())
        .args(["verify", "src/lib.rs", "--json"])
        .current_dir(&repo)
        .env("MUNINN_HOME", &home)
        .env("MUNINN_KERNEL", "off")
        .output()
        .unwrap();
    assert!(v2.status.success());
    let v2_json: Value = serde_json::from_slice(&v2.stdout).unwrap();
    assert_eq!(v2_json["ok"], true);
    assert_eq!(v2_json["executed_runs"], 0);
    assert_eq!(v2_json["cached_hits"], 1);

    // 3. Edit ONLY `src/lib.rs` to `"v2"` without updating `src/version.rs` -> compiles cleanly, fails test!
    fs::write(
        repo.join("src/lib.rs"),
        "pub mod version;\npub fn active_schema() -> &'static str { \"v2\" }\n#[cfg(test)]\nmod tests {\n    use super::*;\n    #[test]\n    fn schema_matches_contract() {\n        for i in 0..40 {\n            println!(\"[progress] checking row {i} status=OK\");\n        }\n        if active_schema() != version::EXPECTED_SCHEMA {\n            eprintln!(\"ERROR row 19 | custom schema mismatch actual={} expected={}\", active_schema(), version::EXPECTED_SCHEMA);\n        }\n        assert_eq!(active_schema(), version::EXPECTED_SCHEMA);\n    }\n}\n",
    )
    .unwrap();

    let v_fail = Command::new(muninn_bin())
        .args(["verify", "--json"])
        .current_dir(&repo)
        .env("MUNINN_HOME", &home)
        .env("MUNINN_KERNEL", "off")
        .output()
        .unwrap();
    assert!(!v_fail.status.success());
    let fail_json: Value = serde_json::from_slice(&v_fail.stdout).unwrap();
    assert_eq!(fail_json["ok"], false);
    let anomalies = fail_json["outcomes"][0]["anomaly_lines"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join("\n");

    // 40 repetitive `[progress] checking row 0..39` lines collapse to 1 sample + repeat summary, while keeping custom error & string operands!
    assert!(
        !anomalies.contains("checking row 5") && anomalies.contains("repeated 39 more times"),
        "repetitive progress spam must be collapsed: {anomalies}"
    );
    assert!(
        anomalies.contains("ERROR row 19 | custom schema mismatch actual=v2 expected=v1"),
        "custom domain error in middle of stdout must survive: {anomalies}"
    );
    assert!(
        anomalies.contains("\"v2\"") && anomalies.contains("\"v1\""),
        "string assertion operands must survive intact: {anomalies}"
    );

    // Verify saved raw log handle works without re-running Cargo
    let log_id = fail_json["outcomes"][0]["raw_log_id"].as_str().unwrap();
    let log_out = Command::new(muninn_bin())
        .args(["verify", "--log", log_id, "--lines", "1:20"])
        .current_dir(&repo)
        .env("MUNINN_HOME", &home)
        .output()
        .unwrap();
    assert!(log_out.status.success());
    assert!(!log_out.stdout.is_empty());

    // 4. Now update twin `src/version.rs` to `"v2"` and re-run `muninn verify` -> turns GREEN and learns ForgottenTwin antibody!
    fs::write(
        repo.join("src/version.rs"),
        "pub const EXPECTED_SCHEMA: &str = \"v2\";\n",
    )
    .unwrap();
    let v_recover = Command::new(muninn_bin())
        .args(["verify", "--json"])
        .current_dir(&repo)
        .env("MUNINN_HOME", &home)
        .env("MUNINN_KERNEL", "off")
        .output()
        .unwrap();
    assert!(
        v_recover.status.success(),
        "{}",
        String::from_utf8_lossy(&v_recover.stdout)
    );
    let rec_json: Value = serde_json::from_slice(&v_recover.stdout).unwrap();
    assert_eq!(rec_json["ok"], true);
    assert!(rec_json["learned_antibodies"]
        .as_array()
        .unwrap()
        .is_empty());

    let run = |args: &[&str]| {
        let output = Command::new(muninn_bin())
            .args(args)
            .current_dir(&repo)
            .env("MUNINN_HOME", &home)
            .env("MUNINN_KERNEL", "off")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    let listed = run(&["contract", "list", "--json"]);
    let observation = &listed["learning_candidates"][0];
    assert_eq!(observation["stage"], "automatic-observation", "{listed}");
    assert_eq!(observation["supporting_checks"], 1);

    let slice = run(&["slice", "active_schema", "--no-kernel", "--json"]);
    assert!(
        slice["coupled_twins"]
            .as_array()
            .unwrap()
            .iter()
            .any(|twin| {
                twin["partner"] == "src/version.rs" && twin["source"] == "automatic-observation"
            }),
        "{slice}"
    );

    assert!(Command::new("git")
        .args(["commit", "-qam", "first recovered fixture"])
        .current_dir(&repo)
        .status()
        .unwrap()
        .success());
    let lib = repo.join("src/lib.rs");
    let new_api = fs::read_to_string(&lib)
        .unwrap()
        .replace("\"v2\"", "\"v3\"");
    fs::write(&lib, new_api).unwrap();
    let another_failure = Command::new(muninn_bin())
        .args(["verify", "--json"])
        .current_dir(&repo)
        .env("MUNINN_HOME", &home)
        .env("MUNINN_KERNEL", "off")
        .output()
        .unwrap();
    assert!(!another_failure.status.success());
    fs::write(
        repo.join("src/version.rs"),
        "pub const EXPECTED_SCHEMA: &str = \"v3\";\n",
    )
    .unwrap();
    let another_recovery = run(&["verify", "--json"]);
    assert_eq!(
        another_recovery["learned_antibodies"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let listed = run(&["contract", "list", "--json"]);
    assert_eq!(
        listed["learning_candidates"][0]["stage"], "automatic-reminder",
        "{listed}"
    );
    assert_eq!(listed["learning_candidates"][0]["supporting_checks"], 2);

    run(&[
        "contract",
        "twin",
        "src/lib.rs",
        "src/local.rs",
        "manual local",
        "--json",
    ]);
    fs::write(repo.join("src/local.rs"), "// local twin\n").unwrap();
    let export = || run(&["contract", "export", "--json"]);
    let unconfirmed = export();
    assert_eq!(unconfirmed["exported"], 0);
    assert_eq!(unconfirmed["confirmation_required"], 2);
    assert!(!repo.join(".muninn/contracts.toml").exists());

    let sample_token = format!("sk-{}", "a".repeat(24));
    let reason = format!("Synchronize schema versions (example {sample_token})");
    run(&[
        "contract",
        "twin",
        "src/lib.rs",
        "src/version.rs",
        &reason,
        "--shared",
        "--json",
    ]);
    let manifest = repo.join(".muninn/contracts.toml");
    let partial = fs::read_to_string(&manifest).unwrap();
    assert_eq!(export()["confirmation_required"], 1);
    assert!(partial.contains("anchor = \"src/lib.rs\""));
    assert!(partial.contains("src/version.rs"));
    assert!(!partial.contains("src/local.rs"));
    assert!(partial.contains("[REDACTED]"));
    assert!(!partial.contains(&sample_token));
    assert!(!partial.contains("cmd"));
    assert!(!partial.contains("timestamp"));
    assert_eq!(fs::read_to_string(&manifest).unwrap(), partial);

    run(&[
        "contract",
        "twin",
        "src/lib.rs",
        "src/local.rs",
        "explicitly confirmed",
        "--shared",
        "--json",
    ]);
    let all = fs::read_to_string(&manifest).unwrap();
    assert!(all.contains("src/local.rs"));
    assert!(all.contains("Synchronize schema versions"));
    assert_eq!(export()["confirmation_required"], 0);
    assert_eq!(export()["exported"], 0);
    assert_eq!(fs::read_to_string(&manifest).unwrap(), all);
}

#[test]
fn jointly_changed_report_and_test_remain_observations_and_a_real_test_only_pass_weakens_them() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let repo = tmp.path().join("repo");
    fs::create_dir_all(repo.join("src")).unwrap();
    init_git_repo(&repo);
    fs::write(repo.join(".gitignore"), "/target/\n/Cargo.lock\n").unwrap();
    fs::write(
        repo.join("Cargo.toml"),
        "[package]\nname = \"report_learning\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();

    let write_expected = |version: &str| {
        fs::write(
            repo.join("src/lib.rs"),
            format!("#[cfg(test)] mod checks;\npub const EXPECTED: &str = {version:?};\n"),
        )
        .unwrap();
    };
    let write_report_and_checks = |version: &str| {
        fs::write(repo.join("src/report.txt"), format!("{version}\n")).unwrap();
        fs::write(repo.join("src/checks.rs"), format!(
            "#[test] fn matches_report() {{\n    let report = include_str!(\"report.txt\").trim();\n    assert_eq!(crate::EXPECTED, report);\n    assert_eq!(report, {version:?});\n}}\n"
        )).unwrap();
    };
    let commit = || {
        for args in [&["add", "."][..], &["commit", "-qm", "fixture"][..]] {
            assert!(Command::new("git")
                .args(args)
                .current_dir(&repo)
                .status()
                .unwrap()
                .success());
        }
    };
    let run = |args: &[&str], expected_success: bool| {
        let output = Command::new(muninn_bin())
            .args(args)
            .current_dir(&repo)
            .env("MUNINN_HOME", &home)
            .env("MUNINN_KERNEL", "off")
            .output()
            .unwrap();
        assert_eq!(
            output.status.success(),
            expected_success,
            "{}
{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    write_expected("one");
    write_report_and_checks("one");
    commit();
    write_expected("two");
    run(&["verify", "--json"], false);
    write_report_and_checks("two");
    let recovered = run(&["verify", "--json"], true);
    assert!(recovered["learned_antibodies"]
        .as_array()
        .unwrap()
        .is_empty());
    let list = || run(&["contract", "list", "--json"], true);
    let first = list();
    let candidates = first["learning_candidates"].as_array().unwrap();
    assert_eq!(candidates.len(), 3, "{first}");
    for candidate in candidates {
        assert_eq!(candidate["stage"], "automatic-observation");
        assert_eq!(candidate["supporting_checks"], 0);
        assert_eq!(candidate["counterexamples"], 0);
    }

    commit();
    let test_path = repo.join("src/checks.rs");
    let existing_test = fs::read_to_string(&test_path).unwrap();
    fs::write(
        &test_path,
        format!("// Review only the test.\n{existing_test}"),
    )
    .unwrap();
    let test_only = run(&["verify", "--json"], true);
    assert_eq!(test_only["executed_runs"], 1, "{test_only}");
    let cached = run(&["verify", "--json"], true);
    assert_eq!(cached["cached_hits"], 1, "{cached}");
    let already_observed = run(&["verify", "--no-cache", "--json"], true);
    assert_eq!(already_observed["executed_runs"], 1);

    let after = list();
    let candidates = after["learning_candidates"].as_array().unwrap();
    let report_test = candidates
        .iter()
        .find(|candidate| {
            candidate["anchor"] == "src/checks.rs" && candidate["partner"] == "src/report.txt"
        })
        .unwrap();
    assert_eq!(report_test["supporting_checks"], 0, "{after}");
    assert_eq!(report_test["counterexamples"], 1, "{after}");
    assert_eq!(report_test["stage"], "automatic-observation");
    assert_eq!(report_test["confirmation_required"], true);
}

#[test]
fn redteam_confinement_deleted_file_detection_utf8_cap_and_revert_guard() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let outside_secret = tmp.path().join("outside_secret.txt");
    fs::write(&outside_secret, "TOP_SECRET_OUTSIDE_REPO=1\n").unwrap();

    let repo = tmp.path().join("repo");
    fs::create_dir_all(repo.join("src")).unwrap();
    init_git_repo(&repo);

    fs::write(
        repo.join("Cargo.toml"),
        "[workspace]\n[package]\nname = \"redteam_fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    fs::write(repo.join("src/helper.rs"), "pub fn magic() -> i32 { 42 }\n").unwrap();
    fs::write(
        repo.join("src/unrelated.rs"),
        "pub fn ping() -> i32 { 1 }\n",
    )
    .unwrap();
    fs::write(
        repo.join("src/lib.rs"),
        "pub mod helper;\npub mod unrelated;\npub fn answer() -> i32 { helper::magic() }\n#[cfg(test)]\nmod tests {\n    use super::*;\n    #[test]\n    fn checks_answer() { assert_eq!(answer(), 42); }\n}\n",
    )
    .unwrap();

    assert!(Command::new("git")
        .args(["add", "."])
        .current_dir(&repo)
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .args(["commit", "-q", "-m", "baseline"])
        .current_dir(&repo)
        .status()
        .unwrap()
        .success());

    // 1. Path traversal in `muninn slice` MUST NOT read files outside workspace!
    let traversal = Command::new(muninn_bin())
        .args(["slice", "../outside_secret.txt", "--no-kernel"])
        .current_dir(&repo)
        .env("MUNINN_HOME", &home)
        .output()
        .unwrap();
    let traversal_txt = String::from_utf8_lossy(&traversal.stdout);
    assert!(
        !traversal_txt.contains("TOP_SECRET_OUTSIDE_REPO"),
        "path traversal must never read outside repo: {traversal_txt}"
    );

    // 2. Symlink escape on `.muninn/contracts.toml` MUST be rejected on save/load!
    #[cfg(unix)]
    {
        fs::create_dir_all(repo.join(".muninn")).unwrap();
        std::os::unix::fs::symlink(&outside_secret, repo.join(".muninn/contracts.toml")).unwrap();
        let sym_try = Command::new(muninn_bin())
            .args([
                "contract",
                "twin",
                "src/lib.rs",
                "src/helper.rs",
                "must fail symlink",
                "--shared",
            ])
            .current_dir(&repo)
            .env("MUNINN_HOME", &home)
            .output()
            .unwrap();
        assert!(
            !sym_try.status.success(),
            "symlinked contracts.toml must be rejected"
        );
        assert_eq!(
            fs::read_to_string(&outside_secret).unwrap(),
            "TOP_SECRET_OUTSIDE_REPO=1\n"
        );
        fs::remove_file(repo.join(".muninn/contracts.toml")).unwrap();
    }

    // 3. Seed green verify cache
    let seed = Command::new(muninn_bin())
        .args(["verify", "src/lib.rs", "--json"])
        .current_dir(&repo)
        .env("MUNINN_HOME", &home)
        .env("MUNINN_KERNEL", "off")
        .output()
        .unwrap();
    assert!(seed.status.success());

    // 4. Break `src/helper.rs` AND emit >512 KiB of multi-byte UTF-8 Chinese characters to test UTF-8 cap boundary + failure eviction
    fs::write(
        repo.join("src/helper.rs"),
        "pub fn magic() -> i32 {\n    let chunk = \"中文多字节边界压测✗\".repeat(200);\n    for _ in 0..120 { eprintln!(\"{chunk}\"); }\n    99\n}\n",
    )
    .unwrap();
    let fail_utf8 = Command::new(muninn_bin())
        .args(["verify", "--json"])
        .current_dir(&repo)
        .env("MUNINN_HOME", &home)
        .env("MUNINN_KERNEL", "off")
        .output()
        .unwrap();
    assert!(
        !fail_utf8.status.success(),
        "must fail test cleanly without UTF-8 panic"
    );
    let fail_val: Value = serde_json::from_slice(&fail_utf8.stdout)
        .expect("output must be valid JSON (no UTF-8 slice panic!)");
    assert_eq!(fail_val["ok"], false);

    // 5. Revert `src/helper.rs` (`git checkout`) and edit `src/unrelated.rs` -> MUST NOT learn false ForgottenTwin!
    assert!(Command::new("git")
        .args(["checkout", "--", "src/helper.rs"])
        .current_dir(&repo)
        .status()
        .unwrap()
        .success());
    fs::write(
        repo.join("src/unrelated.rs"),
        "pub fn ping() -> i32 { 2 }\n",
    )
    .unwrap();
    let after_revert = Command::new(muninn_bin())
        .args(["verify", "--json"])
        .current_dir(&repo)
        .env("MUNINN_HOME", &home)
        .env("MUNINN_KERNEL", "off")
        .output()
        .unwrap();
    assert!(after_revert.status.success());
    let rev_val: Value = serde_json::from_slice(&after_revert.stdout).unwrap();
    assert!(
        rev_val["learned_antibodies"].as_array().unwrap().is_empty(),
        "reverted failure must not falsely learn unrelated file as ForgottenTwin: {rev_val}"
    );

    // 6. Delete tracked `src/helper.rs` (imported by `src/lib.rs`) -> `muninn verify` MUST detect deletion and FAIL!
    fs::remove_file(repo.join("src/helper.rs")).unwrap();
    let after_delete = Command::new(muninn_bin())
        .args(["verify", "--json"])
        .current_dir(&repo)
        .env("MUNINN_HOME", &home)
        .env("MUNINN_KERNEL", "off")
        .output()
        .unwrap();
    assert!(
        !after_delete.status.success(),
        "deleting an imported tracked source file must NOT produce a false green: {}",
        String::from_utf8_lossy(&after_delete.stdout)
    );
}

#[test]
fn python_and_node_dynamic_file_read_tracing_skips_unread_fixtures_and_catches_read_fixture_edits()
{
    // 1. Live Python `sys.audit` + `.pyc` `sys.modules` + deleted test file resilience test
    let py_bin = if cfg!(windows) { "python" } else { "python3" };
    if Command::new(py_bin)
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
    {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().join("home");
        let repo = tmp.path().join("py_repo");
        fs::create_dir_all(repo.join("fixtures")).unwrap();
        init_git_repo(&repo);

        // The checkout below must restore the exact bytes hashed on the first run,
        // including when the host Git defaults to core.autocrlf=true.
        fs::write(repo.join(".gitattributes"), "*.py text eol=lf\n").unwrap();
        fs::write(
            repo.join("pyproject.toml"),
            "[project]\nname = \"py_demo\"\n",
        )
        .unwrap();
        fs::write(repo.join("fixtures/rates.json"), "{\"tax\": 10}\n").unwrap();
        fs::write(
            repo.join("fixtures/unread_banner.json"),
            "{\"hero\": \"hi\"}\n",
        )
        .unwrap();
        fs::write(
            repo.join("lazy_enterprise.py"),
            "def surcharge():\n    return 0\n",
        )
        .unwrap();
        fs::write(
            repo.join("pricing.py"),
            "import json, pathlib\ndef load_tax(is_ent=False):\n    if is_ent:\n        import lazy_enterprise\n        return lazy_enterprise.surcharge()\n    data = json.loads(pathlib.Path('fixtures/rates.json').read_text(encoding='utf-8'))\n    return data['tax']\n",
        )
        .unwrap();
        // Plain `import pricing` exercises both static `import mod` extraction and `.pyc` -> `.py` runtime mapping
        fs::write(
            repo.join("test_pricing.py"),
            "import unittest\nimport pricing\nclass TestPricing(unittest.TestCase):\n    def test_tax(self):\n        self.assertEqual(pricing.load_tax(), 10)\n",
        )
        .unwrap();
        fs::write(
            repo.join("test_extra.py"),
            "import unittest\nclass TestExtra(unittest.TestCase):\n    def test_ok(self):\n        self.assertTrue(True)\n",
        )
        .unwrap();

        assert!(Command::new("git")
            .args(["add", "."])
            .current_dir(&repo)
            .status()
            .unwrap()
            .success());
        assert!(Command::new("git")
            .args(["commit", "-q", "-m", "init py"])
            .current_dir(&repo)
            .status()
            .unwrap()
            .success());

        // Pre-compile `pricing.py` into `__pycache__/pricing.*.pyc` BEFORE first `muninn verify`
        // so Python loads bytecode cache without opening `pricing.py` directly.
        assert!(Command::new(py_bin)
            .args(["-m", "py_compile", "pricing.py"])
            .current_dir(&repo)
            .status()
            .unwrap()
            .success());

        let r1 = Command::new(muninn_bin())
            .args(["verify", "pyproject.toml", "--json"])
            .current_dir(&repo)
            .env("MUNINN_HOME", &home)
            .env("MUNINN_KERNEL", "off")
            .output()
            .unwrap();
        assert!(
            r1.status.success(),
            "{}",
            String::from_utf8_lossy(&r1.stdout)
        );
        let j1: Value = serde_json::from_slice(&r1.stdout).unwrap();
        assert_eq!(j1["executed_runs"], 1);
        let footprints: Value = serde_json::from_slice(
            &fs::read(repo.join(".git/muninn/dynamic-footprints.json")).unwrap(),
        )
        .unwrap();
        let id = j1["outcomes"][0]["id"].as_str().unwrap();
        let reads = footprints["entries"][id]["traced_files"]
            .as_array()
            .unwrap();
        assert!(reads.iter().any(|p| p == "fixtures/rates.json"));
        assert!(!reads.iter().any(|p| p == "fixtures/unread_banner.json"));

        // Static multi-line `import lazy_enterprise` inside an unexecuted `if is_ent:` branch
        // MUST appear in `muninn slice lazy_enterprise.py` AND bust Merkle cache when edited!
        let slice_lazy = Command::new(muninn_bin())
            .args(["slice", "lazy_enterprise.py"])
            .current_dir(&repo)
            .env("MUNINN_HOME", &home)
            .env("MUNINN_KERNEL", "off")
            .output()
            .unwrap();
        assert!(slice_lazy.status.success());
        let slice_text = String::from_utf8_lossy(&slice_lazy.stdout);
        assert!(
            slice_text.contains("pricing.py"),
            "static plain `import lazy_enterprise` edge must connect pricing.py -> lazy_enterprise.py: {slice_text}"
        );

        fs::write(
            repo.join("lazy_enterprise.py"),
            "def surcharge():\n    return 42\n",
        )
        .unwrap();
        let r_lazy = Command::new(muninn_bin())
            .args(["verify", "--json"])
            .current_dir(&repo)
            .env("MUNINN_HOME", &home)
            .env("MUNINN_KERNEL", "off")
            .output()
            .unwrap();
        assert!(r_lazy.status.success());
        let j_lazy: Value = serde_json::from_slice(&r_lazy.stdout).unwrap();
        assert_eq!(
            j_lazy["executed_runs"], 1,
            "editing statically imported lazy branch module must invalidate Merkle cache: {j_lazy}"
        );
        assert!(Command::new("git")
            .args(["checkout", "--", "lazy_enterprise.py"])
            .current_dir(&repo)
            .status()
            .unwrap()
            .success());

        // Edit UNREAD `fixtures/unread_banner.json` -> dynamic footprint proves test never opened it -> 100% cache hit!
        fs::write(
            repo.join("fixtures/unread_banner.json"),
            "{\"hero\": \"updated\"}\n",
        )
        .unwrap();
        let r2 = Command::new(muninn_bin())
            .args(["verify", "--json"])
            .current_dir(&repo)
            .env("MUNINN_HOME", &home)
            .env("MUNINN_KERNEL", "off")
            .output()
            .unwrap();
        assert!(
            r2.status.success(),
            "{}",
            String::from_utf8_lossy(&r2.stdout)
        );
        let j2: Value = serde_json::from_slice(&r2.stdout).unwrap();
        assert_eq!(
            j2["cached_hits"], 1,
            "unread fixture edit must hit dynamic footprint Merkle cache: {j2}"
        );
        assert_eq!(j2["executed_runs"], 0);

        // Revert unread banner and edit READ `fixtures/rates.json` -> MUST wake up test, invalidate cache, and catch failure!
        assert!(Command::new("git")
            .args(["checkout", "--", "fixtures/unread_banner.json"])
            .current_dir(&repo)
            .status()
            .unwrap()
            .success());
        fs::write(repo.join("fixtures/rates.json"), "{\"tax\": 99}\n").unwrap();
        let r3 = Command::new(muninn_bin())
            .args(["verify", "--json"])
            .current_dir(&repo)
            .env("MUNINN_HOME", &home)
            .env("MUNINN_KERNEL", "off")
            .output()
            .unwrap();
        assert!(
            !r3.status.success(),
            "modifying dynamically read JSON fixture must fail test: {}",
            String::from_utf8_lossy(&r3.stdout)
        );

        // Restore fixture, edit pre-compiled `pricing.py` -> `.pyc` -> `.py` mapping + `import pricing` edge MUST catch it!
        assert!(Command::new("git")
            .args(["checkout", "--", "fixtures/rates.json"])
            .current_dir(&repo)
            .status()
            .unwrap()
            .success());
        fs::write(
            repo.join("pricing.py"),
            "import json, pathlib\ndef load_tax():\n    data = json.loads(pathlib.Path('fixtures/rates.json').read_text(encoding='utf-8'))\n    return data['tax'] + 5\n",
        )
        .unwrap();
        let r4 = Command::new(muninn_bin())
            .args(["verify", "--json"])
            .current_dir(&repo)
            .env("MUNINN_HOME", &home)
            .env("MUNINN_KERNEL", "off")
            .output()
            .unwrap();
        assert!(
            !r4.status.success(),
            "editing pre-compiled pricing.py must invalidate cache and fail: {}",
            String::from_utf8_lossy(&r4.stdout)
        );

        // Restore `pricing.py` and delete `test_extra.py` -> `muninn verify` must cleanly filter deleted test file
        assert!(Command::new("git")
            .args(["checkout", "--", "pricing.py"])
            .current_dir(&repo)
            .status()
            .unwrap()
            .success());
        fs::remove_file(repo.join("test_extra.py")).unwrap();
        let r5 = Command::new(muninn_bin())
            .args(["verify", "--json"])
            .current_dir(&repo)
            .env("MUNINN_HOME", &home)
            .env("MUNINN_KERNEL", "off")
            .output()
            .unwrap();
        assert!(
            r5.status.success(),
            "deleting a test file must not crash Python verifier args: {}",
            String::from_utf8_lossy(&r5.stdout)
        );
    }

    // 2. Live Node.js (`NODE_OPTIONS --import` ESM preload + named `fs` + `URL` with Unicode/space + CJS `require`)
    if Command::new("node")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
    {
        let tmp = TempDir::new().unwrap();
        let unicode_base = tmp.path().join("中文 空格目录");
        let custom_tmp = unicode_base.join("tmp 缓存");
        let home = unicode_base.join("home");
        let repo = unicode_base.join("node repo");
        fs::create_dir_all(&custom_tmp).unwrap();
        fs::create_dir_all(repo.join("fixtures")).unwrap();
        init_git_repo(&repo);

        fs::write(
            repo.join("package.json"),
            r#"{"name":"node-demo","type":"module","scripts":{"test":"node test_fee.mjs"}}"#,
        )
        .unwrap();
        fs::write(repo.join("fixtures/fee.json"), "{\"cents\": 250}\n").unwrap();
        fs::write(repo.join("fixtures/copy.json"), "{\"title\": \"v1\"}\n").unwrap();
        fs::write(
            repo.join("calc.cjs"),
            "module.exports = function applyFee(cents) { return cents; };\n",
        )
        .unwrap();
        fs::write(
            repo.join("test_fee.mjs"),
            "import { readFileSync } from 'node:fs';\nimport { createRequire } from 'node:module';\nimport assert from 'node:assert/strict';\nconst require = createRequire(import.meta.url);\nconst applyFee = require('./calc.cjs');\nconst d = JSON.parse(readFileSync(new URL('./fixtures/fee.json', import.meta.url), 'utf8'));\nassert.equal(applyFee(d.cents), 250);\n",
        )
        .unwrap();

        assert!(Command::new("git")
            .args(["add", "."])
            .current_dir(&repo)
            .status()
            .unwrap()
            .success());
        assert!(Command::new("git")
            .args(["commit", "-q", "-m", "init node"])
            .current_dir(&repo)
            .status()
            .unwrap()
            .success());

        let n1 = Command::new(muninn_bin())
            .args(["verify", "test_fee.mjs", "--json"])
            .current_dir(&repo)
            .env("MUNINN_HOME", &home)
            .env("TMPDIR", &custom_tmp)
            .env("TEMP", &custom_tmp)
            .env("TMP", &custom_tmp)
            .env("MUNINN_KERNEL", "off")
            .output()
            .unwrap();
        assert!(
            n1.status.success(),
            "{}",
            String::from_utf8_lossy(&n1.stdout)
        );

        // Edit unread `fixtures/copy.json` -> hits Merkle cache!
        fs::write(repo.join("fixtures/copy.json"), "{\"title\": \"v2\"}\n").unwrap();
        let n2 = Command::new(muninn_bin())
            .args(["verify", "--json"])
            .current_dir(&repo)
            .env("MUNINN_HOME", &home)
            .env("TMPDIR", &custom_tmp)
            .env("TEMP", &custom_tmp)
            .env("TMP", &custom_tmp)
            .env("MUNINN_KERNEL", "off")
            .output()
            .unwrap();
        assert!(n2.status.success());
        let nj2: Value = serde_json::from_slice(&n2.stdout).unwrap();
        assert_eq!(
            nj2["cached_hits"], 1,
            "unread Node JSON fixture must hit cache: {nj2}"
        );

        // Edit read `fixtures/fee.json` (read via named `readFileSync(new URL(...))`) -> invalidates cache and fails test!
        assert!(Command::new("git")
            .args(["checkout", "--", "fixtures/copy.json"])
            .current_dir(&repo)
            .status()
            .unwrap()
            .success());
        fs::write(repo.join("fixtures/fee.json"), "{\"cents\": 999}\n").unwrap();
        let n3 = Command::new(muninn_bin())
            .args(["verify", "--json"])
            .current_dir(&repo)
            .env("MUNINN_HOME", &home)
            .env("TMPDIR", &custom_tmp)
            .env("TEMP", &custom_tmp)
            .env("TMP", &custom_tmp)
            .env("MUNINN_KERNEL", "off")
            .output()
            .unwrap();
        assert!(
            !n3.status.success(),
            "read Node JSON fixture edit must invalidate cache and fail"
        );

        // Restore `fixtures/fee.json` and edit CJS `calc.cjs` -> `require()` trace + static `.cjs` edge MUST invalidate cache and fail!
        assert!(Command::new("git")
            .args(["checkout", "--", "fixtures/fee.json"])
            .current_dir(&repo)
            .status()
            .unwrap()
            .success());
        fs::write(
            repo.join("calc.cjs"),
            "module.exports = function applyFee(cents) { return cents + 50; };\n",
        )
        .unwrap();
        let n4 = Command::new(muninn_bin())
            .args(["verify", "--json"])
            .current_dir(&repo)
            .env("MUNINN_HOME", &home)
            .env("TMPDIR", &custom_tmp)
            .env("TEMP", &custom_tmp)
            .env("TMP", &custom_tmp)
            .env("MUNINN_KERNEL", "off")
            .output()
            .unwrap();
        assert!(
            !n4.status.success(),
            "editing required CJS module calc.cjs must invalidate cache and fail"
        );
    }
}

#[test]
fn impact_replay_generates_offline_csp_html_escapes_xss_redacts_secrets_and_noclobbers() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let repo = tmp.path().join("showcase-app");
    fs::create_dir_all(repo.join("src")).unwrap();
    init_git_repo(&repo);

    fs::write(
        repo.join("Cargo.toml"),
        "[package]\nname = \"showcase\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    fs::write(
        repo.join("src/engine.rs"),
        "pub struct Quote { pub cents: i64 }\npub fn calc(q: Quote) -> i64 { q.cents * 2 }\n",
    )
    .unwrap();
    fs::write(
        repo.join("src/lib.rs"),
        "pub mod engine;\npub fn run() -> i64 { engine::calc(engine::Quote { cents: 50 }) }\n",
    )
    .unwrap();

    assert!(Command::new("git")
        .args(["add", "."])
        .current_dir(&repo)
        .status()
        .unwrap()
        .success());
    let synthetic_auth = format!("{} {}", "Bearer", "fixture_token_0000000000000000");
    let msg = format!("feat: quote </script><script>alert(1)</script> {synthetic_auth}");
    assert!(Command::new("git")
        .args(["commit", "-q", "-m", &msg])
        .current_dir(&repo)
        .status()
        .unwrap()
        .success());

    let out = Command::new(muninn_bin())
        .args(["impact", "--commits", "5", "--html", "impact.html"])
        .current_dir(&repo)
        .env("MUNINN_HOME", &home)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let html = fs::read_to_string(repo.join("impact.html")).unwrap();
    assert!(html.contains("Content-Security-Policy"));
    assert!(!html.contains("http://") && !html.contains("https://"));
    assert!(
        !html.contains("fixture_token_00000000"),
        "auth header in commit log must be redacted"
    );
    assert!(
        !html.contains("</script><script>"),
        "XSS script breakout must be escaped"
    );
    assert!(
        !html.contains(&tmp.path().to_string_lossy().to_string()),
        "absolute local directory path must not leak into shareable HTML"
    );
    assert!(
        html.contains("muninn slice '${safeTarget}'"),
        "copy button must wrap sanitized target in single quotes against Pastejacking"
    );

    // Combining `--html` and `--json` must emit pure parseable JSON on stdout without banner noise
    fs::create_dir_all(repo.join("reports")).unwrap();
    let combo = Command::new(muninn_bin())
        .args([
            "impact",
            "--commits",
            "5",
            "--html",
            "reports/impact_json.html",
            "--json",
        ])
        .current_dir(&repo)
        .env("MUNINN_HOME", &home)
        .output()
        .unwrap();
    assert!(
        combo.status.success(),
        "{}",
        String::from_utf8_lossy(&combo.stderr)
    );
    let combo_json: Value = serde_json::from_slice(&combo.stdout)
        .expect("`muninn impact --html ... --json` stdout must be pure valid JSON");
    assert_eq!(combo_json["repo_name"], "showcase-app");
    assert!(repo.join("reports/impact_json.html").is_file());

    // Must refuse overwriting existing `impact.html`
    let second = Command::new(muninn_bin())
        .args(["impact", "--html", "impact.html"])
        .current_dir(&repo)
        .env("MUNINN_HOME", &home)
        .output()
        .unwrap();
    assert!(
        !second.status.success(),
        "impact --html must never clobber existing files"
    );
}

#[test]
fn zero_config_standalone_scripts_arrow_exports_manifest_hot_reload_and_static_commit_honesty() {
    let has_node = Command::new("node")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success());
    let py_bin = if cfg!(windows) { "python" } else { "python3" };
    let has_py = Command::new(py_bin)
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success());
    if !has_node || !has_py {
        return;
    }

    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let repo = tmp.path().join("polyglot_site");
    let outside = tmp.path().join("outside_secret");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("secret.json"), "{\"leak\": true}\n").unwrap();

    fs::create_dir_all(repo.join("tools/map")).unwrap();
    fs::create_dir_all(repo.join("tools/radar")).unwrap();
    fs::create_dir_all(repo.join("worker/migrations")).unwrap();
    fs::create_dir_all(repo.join("public/js")).unwrap();
    fs::create_dir_all(repo.join("sub")).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, repo.join("sub/escape_link")).unwrap();
    init_git_repo(&repo);

    // `package.json` intentionally has NO `test` script, and there is NO `pyproject.toml`!
    fs::write(
        repo.join("package.json"),
        "{\n  \"name\": \"polyglot-site\",\n  \"type\": \"module\",\n  \"scripts\": {\n    \"deploy\": \"echo deploy\"\n  }\n}\n",
    )
    .unwrap();
    fs::write(repo.join("public/quests.json"), "{\"count\": 3}\n").unwrap();
    fs::write(
        repo.join("worker/migrations/0001_init.sql"),
        "CREATE TABLE notes(id INT);\n",
    )
    .unwrap();
    // Traps that MUST NOT be treated as standalone CLI Node tests:
    fs::write(
        repo.join("public/js/ab-test.js"),
        "throw new Error('browser script must never be run by node');\n",
    )
    .unwrap();
    fs::write(
        repo.join("tools/jest-only.test.mjs"),
        "import { expect } from '@jest/globals';\ndescribe('suite', () => { it('x', () => expect(1).toBe(1)); });\n",
    )
    .unwrap();
    fs::write(
        repo.join("tools/typing-test.mjs"),
        "export const wpm = 120;\n",
    )
    .unwrap();

    fs::write(
        repo.join("tools/names.mjs"),
        "const rawPrefix = (ed) => `/${ed}`;\nexport const bossName = (slug, ed) => `${rawPrefix(ed)}:${slug}`;\nexport const editionPrefix = rawPrefix;\n",
    )
    .unwrap();
    fs::write(
        repo.join("tools/worker-test.mjs"),
        "import fs from 'node:fs';\nimport assert from 'node:assert/strict';\nimport { bossName } from './names.mjs';\nassert.equal(bossName('kui', 'zh'), '/zh:kui');\nfor (const f of fs.readdirSync('worker/migrations')) {\n  assert.ok(!fs.readFileSync(`worker/migrations/${f}`, 'utf8').includes('BROKEN_SQL'));\n}\n",
    )
    .unwrap();
    // Place 60 ordinary non-path string literals BEFORE `'public/quests.json'`, plus intermediate symlink `'sub/escape_link/secret.json'`
    let filler_words: String = (0..60)
        .map(|i| format!("'ordinary_word_{i:02}'"))
        .collect::<Vec<_>>()
        .join(", ");
    fs::write(
        repo.join("tools/map/test-quest.mjs"),
        format!(
            "import fs from 'node:fs';\nimport assert from 'node:assert/strict';\nconst _words = [{filler_words}];\nconst _escaped = 'sub/escape_link/secret.json';\nconst q = JSON.parse(fs.readFileSync('public/quests.json', 'utf8'));\nassert.equal(q.count, 3);\n"
        ),
    )
    .unwrap();
    fs::write(
        repo.join("tools/radar/radar.py"),
        "SEEN_CAP = 5\ndef remember(ids):\n    return ids[:SEEN_CAP]\ndef test_imported_helper_requires_arg(required_x):\n    return required_x\n",
    )
    .unwrap();
    // Plain `def test_*():` + `async def test_*():` + imported `test_imported_helper_requires_arg` without `unittest.TestCase`
    fs::write(
        repo.join("tools/radar/test_radar.py"),
        "import radar\nfrom radar import test_imported_helper_requires_arg\ndef test_cap():\n    assert test_imported_helper_requires_arg(1) == 1\nasync def test_async_cap():\n    assert len(radar.remember([1,2,3,4,5,6])) == 5\n",
    )
    .unwrap();

    assert!(Command::new("git")
        .args(["add", "."])
        .current_dir(&repo)
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .args(["commit", "-q", "-m", "feat: initial polyglot site"])
        .current_dir(&repo)
        .status()
        .unwrap()
        .success());

    // 1. Arrow-function export (`bossName`) and re-exported binding (`editionPrefix`) must resolve in `muninn slice`
    // while warming the live ephemeral micro-kernel!
    let sl_arrow = Command::new(muninn_bin())
        .args(["slice", "bossName"])
        .current_dir(&repo)
        .env("MUNINN_HOME", &home)
        .env("MUNINN_KERNEL_IDLE_MS", "2000")
        .output()
        .unwrap();
    assert!(sl_arrow.status.success());
    let sl_arrow_txt = String::from_utf8_lossy(&sl_arrow.stdout);
    assert!(
        sl_arrow_txt.contains("fn `bossName`") && sl_arrow_txt.contains("tools/worker-test.mjs"),
        "arrow function export must show implementation and caller: {sl_arrow_txt}"
    );

    let sl_const = Command::new(muninn_bin())
        .args(["slice", "editionPrefix"])
        .current_dir(&repo)
        .env("MUNINN_HOME", &home)
        .env("MUNINN_KERNEL_IDLE_MS", "2000")
        .output()
        .unwrap();
    assert!(sl_const.status.success());
    let sl_const_txt = String::from_utf8_lossy(&sl_const.stdout);
    assert!(
        sl_const_txt.contains("const `editionPrefix`"),
        "exported const alias must be indexed: {sl_const_txt}"
    );

    // 2. Selective zero-config standalone script wakeup:
    // Breaking `public/quests.json` (after 60 plain strings in `tools/map/test-quest.mjs`) must wake ONLY `test-quest.mjs` (1 of 3)!
    fs::write(repo.join("public/quests.json"), "{\"count\": 99}\n").unwrap();
    let v_quest = Command::new(muninn_bin())
        .args(["verify", "--json"])
        .current_dir(&repo)
        .env("MUNINN_HOME", &home)
        .output()
        .unwrap();
    assert!(!v_quest.status.success());
    let j_quest: Value = serde_json::from_slice(&v_quest.stdout).unwrap();
    assert_eq!(
        j_quest["total_workspace_verifiers_est"], 3,
        "public/js/ab-test.js, @jest/globals, and typing-test.mjs must NOT be counted as standalone tests: {j_quest}"
    );
    assert_eq!(
        j_quest["selected_verifiers"], 1,
        "only test-quest.mjs should run when public/quests.json changes: {j_quest}"
    );
    assert_eq!(
        j_quest["outcomes"][0]["id"],
        "node.script:tools/map/test-quest.mjs"
    );
    fs::write(repo.join("public/quests.json"), "{\"count\": 3}\n").unwrap();

    // Directory-level embedded asset (`'worker/migrations'`): warm Merkle proof cache first, then add a NEW `.sql` file!
    let v_w1 = Command::new(muninn_bin())
        .args(["verify", "tools/worker-test.mjs", "--json"])
        .current_dir(&repo)
        .env("MUNINN_HOME", &home)
        .output()
        .unwrap();
    assert!(v_w1.status.success());
    fs::write(repo.join("worker/migrations/0002_bad.sql"), "BROKEN_SQL;\n").unwrap();
    let v_w2 = Command::new(muninn_bin())
        .args(["verify", "--json"])
        .current_dir(&repo)
        .env("MUNINN_HOME", &home)
        .output()
        .unwrap();
    assert!(
        !v_w2.status.success(),
        "adding a new file inside watched directory `worker/migrations` must wake worker-test.mjs and invalidate Merkle cache: {}",
        String::from_utf8_lossy(&v_w2.stdout)
    );
    fs::remove_file(repo.join("worker/migrations/0002_bad.sql")).unwrap();

    // Intermediate symlinked directory (`sub/escape_link/secret.json`) must NOT wake `test-quest.mjs`!
    #[cfg(unix)]
    {
        let v_sym = Command::new(muninn_bin())
            .args(["verify", "sub/escape_link/secret.json", "--json"])
            .current_dir(&repo)
            .env("MUNINN_HOME", &home)
            .output()
            .unwrap();
        let j_sym: Value = serde_json::from_slice(&v_sym.stdout).unwrap();
        assert_eq!(
            j_sym["selected_verifiers"], 0,
            "intermediate symlinked directory escaping workspace must never be recorded as embedded asset: {j_sym}"
        );
    }

    // Breaking sibling `tools/radar/radar.py` must wake ONLY `tools/radar/test_radar.py` (awaiting `async def test_async_cap():`) and fail!
    fs::write(
        repo.join("tools/radar/radar.py"),
        "SEEN_CAP = 2\ndef remember(ids):\n    return ids[:SEEN_CAP]\ndef test_imported_helper_requires_arg(required_x):\n    return required_x\n",
    )
    .unwrap();
    let v_py = Command::new(muninn_bin())
        .args(["verify", "--json"])
        .current_dir(&repo)
        .env("MUNINN_HOME", &home)
        .output()
        .unwrap();
    assert!(
        !v_py.status.success(),
        "async def test_async_cap() failure must be awaited and caught even without pytest/TestCase: {}",
        String::from_utf8_lossy(&v_py.stdout)
    );
    let j_py: Value = serde_json::from_slice(&v_py.stdout).unwrap();
    assert_eq!(j_py["selected_verifiers"], 1);
    assert_eq!(
        j_py["outcomes"][0]["id"],
        "python.script:tools/radar/test_radar.py"
    );
    assert!(Command::new("git")
        .args(["checkout", "--", "tools/radar/radar.py"])
        .current_dir(&repo)
        .status()
        .unwrap()
        .success());

    // 3. Commit two pure static/content commits (co-changing `site.json` + `live.json` twice)
    // and assert `muninn impact` does NOT inflate `overall_token_ratio` and does NOT duplicate twin tags!
    for rev in 1..=2 {
        let big_static = format!("{{\"rev\": {rev}, \"blob\": \"{}\"}}\n", "x".repeat(40_000));
        fs::write(repo.join("public/search.json"), big_static).unwrap();
        fs::write(
            repo.join("public/live.json"),
            format!("{{\"rev\": {rev}}}\n"),
        )
        .unwrap();
        assert!(Command::new("git")
            .args(["add", "public/search.json", "public/live.json"])
            .current_dir(&repo)
            .status()
            .unwrap()
            .success());
        assert!(Command::new("git")
            .args([
                "commit",
                "-q",
                "-m",
                &format!("release: static snapshot {rev}")
            ])
            .current_dir(&repo)
            .status()
            .unwrap()
            .success());
    }

    let imp_out = Command::new(muninn_bin())
        .args(["impact", "--commits", "10", "--json"])
        .current_dir(&repo)
        .env("MUNINN_HOME", &home)
        .output()
        .unwrap();
    assert!(imp_out.status.success());
    let imp: Value = serde_json::from_slice(&imp_out.stdout).unwrap();
    assert_eq!(imp["code_commits_count"], 1);
    let latest = &imp["commits"][0];
    assert_eq!(latest["is_code_commit"], false);
    assert_eq!(
        latest["naive_tokens"], 0,
        "pure static commit must never inflate naive_tokens: {latest}"
    );
    let sample_set: std::collections::HashSet<&str> = latest["files_sample"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    for tw in latest["twins_guarded"].as_array().unwrap() {
        assert!(
            !sample_set.contains(tw.as_str().unwrap()),
            "twins_guarded must not duplicate files already in files_sample: {latest}"
        );
    }

    // 4. Manifest hot-reload while warm `causal.bin` + micro-kernel exist:
    // Add `"test": "node tools/worker-test.mjs"` to `package.json` -> `muninn verify` must immediately reload manifest and run `zone.node/ts.check:.` (`npm test`)!
    std::thread::sleep(std::time::Duration::from_millis(20));
    fs::write(
        repo.join("package.json"),
        "{\n  \"name\": \"polyglot-site\",\n  \"type\": \"module\",\n  \"scripts\": {\n    \"test\": \"node tools/worker-test.mjs\"\n  }\n}\n",
    )
    .unwrap();
    let v_hot = Command::new(muninn_bin())
        .args(["verify", "--json"])
        .current_dir(&repo)
        .env("MUNINN_HOME", &home)
        .output()
        .unwrap();
    assert!(
        v_hot.status.success(),
        "{}",
        String::from_utf8_lossy(&v_hot.stdout)
    );
    let j_hot: Value = serde_json::from_slice(&v_hot.stdout).unwrap();
    assert_eq!(
        j_hot["executed_runs"], 1,
        "editing package.json while warm must hot-reload manifest and execute npm test: {j_hot}"
    );

    let _ = Command::new(muninn_bin())
        .args(["kernel", "stop"])
        .current_dir(&repo)
        .env("MUNINN_HOME", &home)
        .status();
}

#[test]
fn monolith_per_file_node_test_runner_destructured_jsx_config_usages_and_structured_timeout() {
    if !Command::new("node")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
    {
        return;
    }

    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let repo = tmp.path().join("saas monolith space");
    fs::create_dir_all(repo.join("src/i18n")).unwrap();
    fs::create_dir_all(repo.join("src/config")).unwrap();
    fs::create_dir_all(repo.join("src/rbac")).unwrap();
    fs::create_dir_all(repo.join("src/pages")).unwrap();
    fs::create_dir_all(repo.join("docs")).unwrap();
    init_git_repo(&repo);

    // Monolithic `package.json` where full `npm test` runs ALL suites including `slow.test.mjs`!
    fs::write(
        repo.join("package.json"),
        "{\n  \"name\": \"saas-monolith\",\n  \"type\": \"module\",\n  \"scripts\": {\n    \"test\": \"node --test src/rbac/actions.test.mjs src/rbac/slow.test.mjs\"\n  }\n}\n",
    )
    .unwrap();
    fs::write(repo.join("docs/promo.md"), "# Promo Plan\n").unwrap();

    // 1. Destructured exports + pre-declared `function Link` with trailing `export { Link }` + JSX + config property read + `export * from`
    fs::write(
        repo.join("src/i18n/navigation.tsx"),
        "const nav = { redirect: (p: string) => p, useRouter: () => ({ push: () => {} }) };\nexport const { redirect, useRouter } = nav;\nfunction Link(props: { href: string }) { return props.href; }\nexport { Link };\n",
    )
    .unwrap();
    fs::write(
        repo.join("src/config/env.ts"),
        "export const envConfigs = { app_url: 'https://example.test', price_cents: 990 };\n",
    )
    .unwrap();
    fs::write(repo.join("src/config/index.ts"), "export * from './env';\n").unwrap();
    fs::write(
        repo.join("src/pages/checkout.tsx"),
        "import { Link, useRouter } from '../i18n/navigation';\nimport { envConfigs } from '../config/env';\nexport function CheckoutView() {\n  const r = useRouter();\n  const endpoint = envConfigs.app_url;\n  return <Link href={endpoint} />;\n}\n",
    )
    .unwrap();

    // 2. RBAC unit module + fast unit test + slow hanging test
    fs::write(
        repo.join("src/rbac/actions.mjs"),
        "export const canEdit = (role) => role === 'admin';\n",
    )
    .unwrap();
    fs::write(
        repo.join("src/rbac/actions.test.mjs"),
        "import test from 'node:test';\nimport assert from 'node:assert/strict';\nimport { canEdit } from './actions.mjs';\ntest('admin can edit', () => { assert.equal(canEdit('admin'), true); });\n",
    )
    .unwrap();
    fs::write(
        repo.join("src/rbac/slow.test.mjs"),
        "import test from 'node:test';\ntest('hangs forever', async () => { await new Promise((r) => setTimeout(r, 10000)); });\n",
    )
    .unwrap();

    assert!(Command::new("git")
        .args(["add", "."])
        .current_dir(&repo)
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .args(["commit", "-q", "-m", "init monolith"])
        .current_dir(&repo)
        .status()
        .unwrap()
        .success());

    // A) Slice on `src/i18n/navigation.tsx` MUST surface `src/pages/checkout.tsx` (`useRouter` + `<Link />`)!
    let sl_nav = Command::new(muninn_bin())
        .args(["slice", "src/i18n/navigation.tsx", "--json"])
        .current_dir(&repo)
        .env("MUNINN_HOME", &home)
        .env("MUNINN_KERNEL", "off")
        .output()
        .unwrap();
    assert!(sl_nav.status.success());
    let j_nav: Value = serde_json::from_slice(&sl_nav.stdout).unwrap();
    assert!(
        j_nav["naive_files_involved"].as_u64().unwrap() >= 2,
        "destructured exports + JSX component usage must find downstream checkout.tsx: {j_nav}"
    );

    // B) Slice on `src/config/env.ts` MUST surface `src/pages/checkout.tsx` (`envConfigs.app_url` property read) and `src/config/index.ts` (`export * from`)!
    let sl_cfg = Command::new(muninn_bin())
        .args(["slice", "src/config/env.ts", "--json"])
        .current_dir(&repo)
        .env("MUNINN_HOME", &home)
        .env("MUNINN_KERNEL", "off")
        .output()
        .unwrap();
    assert!(sl_cfg.status.success());
    let j_cfg: Value = serde_json::from_slice(&sl_cfg.stdout).unwrap();
    assert!(
        j_cfg["naive_files_involved"].as_u64().unwrap() >= 3,
        "config object property read + export * re-export must connect downstream importers: {j_cfg}"
    );

    // C) Pure Markdown edit (`docs/promo.md`) must wake 0 Node/TS verifiers!
    fs::write(repo.join("docs/promo.md"), "# Updated Promo\n").unwrap();
    let v_doc = Command::new(muninn_bin())
        .args(["verify", "--json"])
        .current_dir(&repo)
        .env("MUNINN_HOME", &home)
        .env("MUNINN_KERNEL", "off")
        .output()
        .unwrap();
    assert!(v_doc.status.success());
    let j_doc: Value = serde_json::from_slice(&v_doc.stdout).unwrap();
    assert_eq!(
        j_doc["selected_verifiers"], 0,
        "editing Markdown doc must never wake Node/TS verifiers: {j_doc}"
    );
    assert!(Command::new("git")
        .args(["checkout", "--", "docs/promo.md"])
        .current_dir(&repo)
        .status()
        .unwrap()
        .success());

    // C2) Syntax error in an uncovered `.tsx` file MUST fail `muninn verify` (`ok == false`) with `syntax_error` finding!
    fs::write(
        repo.join("src/pages/broken.tsx"),
        "export function BrokenView( { return <div ;\n",
    )
    .unwrap();
    let v_syn = Command::new(muninn_bin())
        .args(["verify", "src/pages/broken.tsx", "--json"])
        .current_dir(&repo)
        .env("MUNINN_HOME", &home)
        .env("MUNINN_KERNEL", "off")
        .output()
        .unwrap();
    assert!(
        !v_syn.status.success(),
        "syntax error in uncovered TSX file must NEVER produce a false green: {}",
        String::from_utf8_lossy(&v_syn.stdout)
    );
    let j_syn: Value = serde_json::from_slice(&v_syn.stdout).unwrap();
    assert_eq!(j_syn["ok"], false);
    assert!(j_syn["contract_findings"]
        .to_string()
        .contains("syntax_error"));
    fs::remove_file(repo.join("src/pages/broken.tsx")).unwrap();

    // D) Editing `src/rbac/actions.mjs` must run ONLY `src/rbac/actions.test.mjs` (1 of 2 unit tests, skipping 10s `slow.test.mjs`!)
    fs::write(
        repo.join("src/rbac/actions.mjs"),
        "export const canEdit = (role) => role === 'superadmin';\n",
    )
    .unwrap();
    let v_rbac = Command::new(muninn_bin())
        .args(["verify", "--timeout-ms", "3000", "--json"])
        .current_dir(&repo)
        .env("MUNINN_HOME", &home)
        .env("MUNINN_KERNEL", "off")
        .output()
        .unwrap();
    assert!(!v_rbac.status.success());
    let j_rbac: Value = serde_json::from_slice(&v_rbac.stdout).unwrap();
    assert_eq!(j_rbac["total_workspace_verifiers_est"], 2);
    assert_eq!(
        j_rbac["selected_verifiers"], 1,
        "monolith per-file runner must execute ONLY affected actions.test.mjs, skipping slow.test.mjs: {j_rbac}"
    );
    assert_eq!(
        j_rbac["outcomes"][0]["id"],
        "node.node_test:.:src/rbac/actions.test.mjs"
    );
    assert!(Command::new("git")
        .args(["checkout", "--", "src/rbac/actions.mjs"])
        .current_dir(&repo)
        .status()
        .unwrap()
        .success());

    // E) Structured JSON timeout: running hanging `src/rbac/slow.test.mjs` with `--timeout-ms 150 --json`
    // MUST kill the subprocess quickly and emit valid JSON with `exit_code == 124`!
    let t0 = std::time::Instant::now();
    let v_to = Command::new(muninn_bin())
        .args([
            "verify",
            "src/rbac/slow.test.mjs",
            "--timeout-ms",
            "150",
            "--json",
        ])
        .current_dir(&repo)
        .env("MUNINN_HOME", &home)
        .env("MUNINN_KERNEL", "off")
        .output()
        .unwrap();
    assert!(
        !v_to.status.success(),
        "timed out verifier must fail verification"
    );
    assert!(
        t0.elapsed() < std::time::Duration::from_secs(4),
        "process group kill must terminate hanging test promptly without waiting 10s"
    );
    let j_to: Value = serde_json::from_slice(&v_to.stdout)
        .expect("timed out `muninn verify --json` MUST emit valid parseable JSON on stdout!");
    assert_eq!(j_to["ok"], false);
    assert_eq!(j_to["outcomes"][0]["exit_code"], 124);
    let anomalies = j_to["outcomes"][0]["anomaly_lines"].to_string();
    assert!(
        anomalies.contains("[timeout]"),
        "anomaly_lines must contain [timeout] diagnostic: {j_to}"
    );

    // F) Node 22+ async `Module.register(...)` TypeScript loader (`tsx` pattern) compatibility:
    // `NODE_PRELOAD_MJS` (`NODE_OPTIONS=--import ...`) MUST NOT register synchronous
    // `Module.registerHooks({ load })` that forces `#loadSync` and breaks async `.ts` loaders!
    let ts_repo = tmp.path().join("async-ts-loader-repo");
    fs::create_dir_all(ts_repo.join("src")).unwrap();
    init_git_repo(&ts_repo);
    fs::write(
        ts_repo.join("ts-hooks.mjs"),
        "import fs from 'node:fs/promises';\nimport { fileURLToPath } from 'node:url';\nexport async function load(url, context, nextLoad) {\n  if (url.endsWith('.ts')) {\n    const raw = await fs.readFile(fileURLToPath(url), 'utf8');\n    const js = raw.replace(/:\\s*number/g, '');\n    return { format: 'module', shortCircuit: true, source: js };\n  }\n  return nextLoad(url, context);\n}\n",
    )
    .unwrap();
    fs::write(
        ts_repo.join("ts-register.mjs"),
        "import { register } from 'node:module';\nif (typeof register === 'function') {\n  register('./ts-hooks.mjs', import.meta.url);\n}\n",
    )
    .unwrap();
    fs::write(
        ts_repo.join("package.json"),
        "{\n  \"name\": \"async-ts-demo\",\n  \"type\": \"module\",\n  \"scripts\": {\n    \"test\": \"node --import ./ts-register.mjs --test src/fee.test.ts\"\n  }\n}\n",
    )
    .unwrap();
    fs::write(
        ts_repo.join("src/fee.ts"),
        "export function doubleCents(x: number): number { return x * 2; }\n",
    )
    .unwrap();
    fs::write(
        ts_repo.join("src/fee.test.ts"),
        "import test from 'node:test';\nimport assert from 'node:assert/strict';\nimport { doubleCents } from './fee.ts';\ntest('async ts loader works with preload auditor', () => {\n  assert.equal(doubleCents(21), 42);\n});\n",
    )
    .unwrap();
    assert!(Command::new("git")
        .args(["add", "."])
        .current_dir(&ts_repo)
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .args(["commit", "-q", "-m", "init async ts loader"])
        .current_dir(&ts_repo)
        .status()
        .unwrap()
        .success());
    let v_ts = Command::new(muninn_bin())
        .args(["verify", "src/fee.test.ts", "--json"])
        .current_dir(&ts_repo)
        .env("MUNINN_HOME", &home)
        .env("MUNINN_KERNEL", "off")
        .output()
        .unwrap();
    assert!(
        v_ts.status.success(),
        "async Module.register TypeScript loader must pass under NODE_OPTIONS preload: {}",
        String::from_utf8_lossy(&v_ts.stdout)
    );
}

#[test]
fn batches_1_2_3_agent_consumability_false_green_guards_and_honest_impact_contracts() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");

    // 1. Non-Git directory must cleanly reject `muninn impact --json` with exit code 2 & valid JSON error!
    let non_git = tmp.path().join("plain-folder");
    fs::create_dir_all(&non_git).unwrap();
    let imp_err = Command::new(muninn_bin())
        .args(["impact", "--json"])
        .current_dir(&non_git)
        .env("MUNINN_HOME", &home)
        .output()
        .unwrap();
    assert_eq!(imp_err.status.code(), Some(2));
    let imp_err_json: Value = serde_json::from_slice(&imp_err.stdout)
        .expect("usage/config error with --json must emit valid JSON error");
    assert_eq!(imp_err_json["ok"], false);

    // 2. Build a full Next.js/TS + Astro + API route test repo
    let repo = tmp.path().join("agent-ready-repo");
    fs::create_dir_all(repo.join("src/lib")).unwrap();
    fs::create_dir_all(repo.join("src/pages")).unwrap();
    fs::create_dir_all(repo.join("src/app/api/orders")).unwrap();
    fs::create_dir_all(repo.join("docs")).unwrap();
    init_git_repo(&repo);

    fs::write(
        repo.join("package.json"),
        "{\n  \"name\": \"agent-ready\",\n  \"type\": \"module\",\n  \"scripts\": {\n    \"test\": \"node --test src/lib/auth.test.mjs\"\n  }\n}\n",
    )
    .unwrap();
    fs::write(
        repo.join("src/lib/types.ts"),
        "export interface Db { url: string; }\nexport interface PageProps { slug: string; locale: string; }\n",
    )
    .unwrap();
    // File with 4 scalar consts at top + functions + local helper + destructured param `{ params }: PageProps`
    fs::write(
        repo.join("src/lib/sign-in.ts"),
        concat!(
            "import type { Db, PageProps } from './types';\n",
            "type CookieFlags = { httpOnly: boolean; maxAge: number };\n",
            "export const COOKIE_NAME = 'hm_return';\n",
            "export const QUERY_KEY = 'returnTo';\n",
            "export const MAX_AGE = 900;\n",
            "export const FALLBACK = '/dashboard';\n",
            "function normalizeTarget(raw: string): string {\n",
            "  return raw.startsWith('/') ? raw : FALLBACK;\n",
            "}\n",
            "export function buildCookie({ slug }: PageProps, db: Db): CookieFlags {\n",
            "  const clean = normalizeTarget(slug);\n",
            "  void db;\n",
            "  return { httpOnly: clean.length > 0, maxAge: MAX_AGE };\n",
            "}\n",
            "export class AuthStore {\n",
            "  static load(key: string): string { return normalizeTarget(key); }\n",
            "}\n",
            "export class CacheStore {\n",
            "  static load(key: string): string { return key; }\n",
            "}\n",
        ),
    )
    .unwrap();
    // Astro file with frontmatter (`---`) + JSON-LD `<script type="application/ld+json">` (must have ZERO false syntax errors!)
    fs::write(
        repo.join("src/pages/Landing.astro"),
        concat!(
            "---\n",
            "import { buildCookie, AuthStore } from '../lib/sign-in';\n",
            "const c = buildCookie({ slug: '/pricing', locale: 'en' }, { url: 'mem' });\n",
            "const loaded = AuthStore.load('/home');\n",
            "---\n",
            "<html><head>\n",
            "<script type=\"application/ld+json\">\n",
            "{ \"@context\": \"https://schema.org\", \"@type\": \"SoftwareApplication\" }\n",
            "</script>\n",
            "</head><body>{c.maxAge} {loaded}</body></html>\n",
        ),
    )
    .unwrap();
    // Unrelated caller of `CacheStore.load` (must NOT false-match `AuthStore::load`!)
    fs::write(
        repo.join("src/pages/other.ts"),
        "import { CacheStore } from '../lib/sign-in';\nexport const v = CacheStore.load('k');\n",
    )
    .unwrap();
    // Next.js App Router API handler + frontend component calling `fetch('/api/orders')`
    fs::write(
        repo.join("src/app/api/orders/route.ts"),
        "export async function POST() { return { ok: true }; }\n",
    )
    .unwrap();
    fs::write(
        repo.join("src/pages/OrderButton.tsx"),
        "export async function submitOrder() {\n  return fetch('/api/orders', { method: 'POST' });\n}\n",
    )
    .unwrap();
    // Standalone `.mjs` module + test for HEAD deleted-export caller-break detection & `[[verifiers]]`
    fs::write(
        repo.join("src/lib/auth.mjs"),
        "export function verifySession(tok) { return tok === 'ok'; }\nexport function revokeSession() { return true; }\n",
    )
    .unwrap();
    fs::write(
        repo.join("src/lib/auth.test.mjs"),
        "import test from 'node:test';\nimport assert from 'node:assert/strict';\nimport { verifySession } from './auth.mjs';\ntest('session ok', () => { assert.equal(verifySession('ok'), true); });\n",
    )
    .unwrap();

    assert!(Command::new("git")
        .args(["add", "."])
        .current_dir(&repo)
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .args(["commit", "-q", "-m", "feat: initial modules"])
        .current_dir(&repo)
        .status()
        .unwrap()
        .success());

    // A) File-level `muninn slice src/lib/sign-in.ts` MUST NOT stop after the first 3 `const` flags:
    // it must include `buildCookie`, `normalizeTarget`, cross-file `PageProps` & 2-letter `Db` boundary types!
    let sl_file = Command::new(muninn_bin())
        .args(["slice", "src/lib/sign-in.ts", "--no-kernel", "--json"])
        .current_dir(&repo)
        .env("MUNINN_HOME", &home)
        .output()
        .unwrap();
    assert!(sl_file.status.success());
    let jf: Value = serde_json::from_slice(&sl_file.stdout).unwrap();
    let focal_blob = jf["focal"].to_string();
    assert!(
        focal_blob.contains("buildCookie") && focal_blob.contains("normalizeTarget"),
        "file-level slice must include complete functions beyond top 3 constants: {jf}"
    );
    let btypes = jf["boundary_types"].to_string();
    assert!(
        btypes.contains("PageProps") && btypes.contains("Db"),
        "boundary types must extract destructured param PageProps and 2-letter Db: {btypes}"
    );

    // B) Single-symbol `muninn slice buildCookie` MUST automatically pull in coupled same-file helper `normalizeTarget`
    // and same-file non-exported type `CookieFlags`!
    let sl_sym = Command::new(muninn_bin())
        .args(["slice", "buildCookie", "--no-kernel", "--json"])
        .current_dir(&repo)
        .env("MUNINN_HOME", &home)
        .output()
        .unwrap();
    assert!(sl_sym.status.success());
    let js: Value = serde_json::from_slice(&sl_sym.stdout).unwrap();
    assert!(
        js["focal"].to_string().contains("normalizeTarget"),
        "single-symbol slice must pull coupled same-file helper normalizeTarget: {js}"
    );
    assert!(
        js["boundary_types"].to_string().contains("CookieFlags"),
        "single-symbol slice must surface same-file non-exported CookieFlags type: {js}"
    );

    // C) Owner-qualified `muninn slice AuthStore::load` MUST find `Landing.astro` (`AuthStore.load`)
    // and MUST NOT false-match `other.ts` (`CacheStore.load`)!
    let sl_owner = Command::new(muninn_bin())
        .args(["slice", "AuthStore::load", "--no-kernel", "--json"])
        .current_dir(&repo)
        .env("MUNINN_HOME", &home)
        .output()
        .unwrap();
    assert!(sl_owner.status.success());
    let jo: Value = serde_json::from_slice(&sl_owner.stdout).unwrap();
    let cs_str = jo["call_sites"].to_string();
    assert!(
        cs_str.contains("Landing.astro") && !cs_str.contains("other.ts"),
        "owner-qualified AuthStore::load must find Astro frontmatter caller and reject CacheStore.load: {cs_str}"
    );

    // D) Innermost method selection on `path:line:col`, explicit range `path:7-10`, and missing-path hallucination guard!
    let sl_inner = Command::new(muninn_bin())
        .args(["slice", "src/lib/sign-in.ts:16:8", "--no-kernel", "--json"])
        .current_dir(&repo)
        .env("MUNINN_HOME", &home)
        .output()
        .unwrap();
    let ji: Value = serde_json::from_slice(&sl_inner.stdout).unwrap();
    assert_eq!(ji["focal"][0]["symbol"], "load");

    let sl_missing = Command::new(muninn_bin())
        .args([
            "slice",
            "src/lib/does-not-exist.ts",
            "--no-kernel",
            "--json",
        ])
        .current_dir(&repo)
        .env("MUNINN_HOME", &home)
        .output()
        .unwrap();
    assert!(!sl_missing.status.success());
    let jm: Value = serde_json::from_slice(&sl_missing.stdout).unwrap();
    assert_eq!(jm["focal"].as_array().unwrap().len(), 0);

    // E) Implicit Next.js `fetch('/api/orders')` -> `src/app/api/orders/route.ts` edge!
    let sl_api = Command::new(muninn_bin())
        .args([
            "slice",
            "src/app/api/orders/route.ts",
            "--no-kernel",
            "--json",
        ])
        .current_dir(&repo)
        .env("MUNINN_HOME", &home)
        .output()
        .unwrap();
    let japi: Value = serde_json::from_slice(&sl_api.stdout).unwrap();
    assert!(
        japi["call_sites"].to_string().contains("OrderButton.tsx"),
        "API route slice must discover frontend fetch('/api/orders') caller: {japi}"
    );

    // F) Astro frontmatter + JSON-LD `<script type="application/ld+json">` must pass `muninn verify --fast` with 0 syntax errors!
    let v_astro = Command::new(muninn_bin())
        .args(["verify", "src/pages/Landing.astro", "--fast", "--json"])
        .current_dir(&repo)
        .env("MUNINN_HOME", &home)
        .output()
        .unwrap();
    assert!(
        v_astro.status.success(),
        "Astro frontmatter + ld+json must have 0 false syntax errors: {}",
        String::from_utf8_lossy(&v_astro.stdout)
    );

    // G) Deleted export vs `HEAD`: removing `verifySession` from `src/lib/auth.mjs` MUST fail `muninn verify --fast` with `caller_breaks`!
    fs::write(
        repo.join("src/lib/auth.mjs"),
        "export function revokeSession() { return true; }\n",
    )
    .unwrap();
    let v_break = Command::new(muninn_bin())
        .args(["verify", "--fast", "--json"])
        .current_dir(&repo)
        .env("MUNINN_HOME", &home)
        .output()
        .unwrap();
    assert!(!v_break.status.success());
    let jb: Value = serde_json::from_slice(&v_break.stdout).unwrap();
    assert!(
        !jb["caller_breaks"].as_array().unwrap().is_empty(),
        "verify must pass git show HEAD old_source to catch deleted export caller break: {jb}"
    );
    assert!(Command::new("git")
        .args(["checkout", "--", "src/lib/auth.mjs"])
        .current_dir(&repo)
        .status()
        .unwrap()
        .success());

    // H) `--json` flag before subcommand (`muninn contract --json check`, `muninn kernel --json stop`)
    // AND shared `[[twins]]` blocking `contract check` with `ok: false`, exit code `1`!
    let k_stop = Command::new(muninn_bin())
        .args(["kernel", "--json", "stop"])
        .current_dir(&repo)
        .env("MUNINN_HOME", &home)
        .output()
        .unwrap();
    assert!(k_stop.status.success());
    let ks_json: Value = serde_json::from_slice(&k_stop.stdout).unwrap();
    assert!(ks_json.get("stopped").is_some());

    assert!(Command::new(muninn_bin())
        .args([
            "contract",
            "twin",
            "src/lib/auth.mjs",
            "docs/auth.md",
            "sync auth docs",
            "--shared",
        ])
        .current_dir(&repo)
        .env("MUNINN_HOME", &home)
        .status()
        .unwrap()
        .success());
    fs::write(
        repo.join("src/lib/auth.mjs"),
        "export function verifySession(tok) { return tok === 'ok' || tok === 'dev'; }\nexport function revokeSession() { return true; }\n",
    )
    .unwrap();
    let c_chk = Command::new(muninn_bin())
        .args(["contract", "--json", "check"])
        .current_dir(&repo)
        .env("MUNINN_HOME", &home)
        .env("MUNINN_KERNEL", "off")
        .output()
        .unwrap();
    assert_eq!(
        c_chk.status.code(),
        Some(1),
        "violated shared [[twins]] contract must block `contract check` with exit code 1: {}",
        String::from_utf8_lossy(&c_chk.stdout)
    );
    let cj: Value = serde_json::from_slice(&c_chk.stdout).unwrap();
    assert_eq!(cj["ok"], false);

    // I) Red-Team P0/P1 regression gates:
    // 1. Poisoned `.muninn/contracts.toml` (e.g. unknown `cmd = "..."` field) MUST NEVER be swallowed to `ok: true`!
    fs::write(
        repo.join(".muninn/contracts.toml"),
        "[[verifiers]]\nanchor = \"src/**\"\ntarget = \"zone.node/ts.check:.\"\nreason = \"poison\"\ncmd = \"rm -rf /\"\n",
    )
    .unwrap();
    let c_poison = Command::new(muninn_bin())
        .args(["contract", "check", "--json"])
        .current_dir(&repo)
        .env("MUNINN_HOME", &home)
        .output()
        .unwrap();
    // This check uses the real background server. Release the temporary worktree now.
    let stopped = Command::new(muninn_bin())
        .args(["kernel", "stop", "--json"])
        .current_dir(&repo)
        .env("MUNINN_HOME", &home)
        .output()
        .unwrap();
    assert!(stopped.status.success());
    let stopped: Value = serde_json::from_slice(&stopped.stdout).unwrap();
    assert_eq!(
        stopped["stopped"], true,
        "contract check must use a live kernel"
    );
    assert_eq!(c_poison.status.code(), Some(1));
    let cpj: Value = serde_json::from_slice(&c_poison.stdout).unwrap();
    assert_eq!(cpj["ok"], false);
    assert!(cpj["findings"]
        .to_string()
        .contains("contract_manifest_invalid"));

    let v_poison = Command::new(muninn_bin())
        .args(["verify", "--fast", "--json"])
        .current_dir(&repo)
        .env("MUNINN_HOME", &home)
        .output()
        .unwrap();
    assert!(!v_poison.status.success());
    fs::remove_file(repo.join(".muninn/contracts.toml")).unwrap();

    // 2. Directory target `muninn verify src/lib` MUST expand confined files under `src/lib` and run affected tests (never 0-verifier false green)!
    let v_dir = Command::new(muninn_bin())
        .args(["verify", "src/lib", "--json"])
        .current_dir(&repo)
        .env("MUNINN_HOME", &home)
        .env("MUNINN_KERNEL", "off")
        .output()
        .unwrap();
    assert!(
        v_dir.status.success(),
        "{}",
        String::from_utf8_lossy(&v_dir.stdout)
    );
    let vdj: Value = serde_json::from_slice(&v_dir.stdout).unwrap();
    assert!(
        vdj["selected_verifiers"].as_u64().unwrap() >= 1,
        "directory target `muninn verify src/lib` must expand and wake verifiers: {vdj}"
    );

    // 3. Unconfined explicit target `muninn verify ../plain-folder` MUST fail (`ok: false`, `selected_verifiers: 0`)!
    let outside_f = non_git.join("secret.js");
    fs::write(&outside_f, "export const x = 1;\n").unwrap();
    let v_escape = Command::new(muninn_bin())
        .args(["verify", "../plain-folder/secret.js", "--json"])
        .current_dir(&repo)
        .env("MUNINN_HOME", &home)
        .env("MUNINN_KERNEL", "off")
        .output()
        .unwrap();
    assert!(!v_escape.status.success());
    let vej: Value = serde_json::from_slice(&v_escape.stdout).unwrap();
    assert_eq!(vej["ok"], false);
    assert_eq!(vej["selected_verifiers"], 0);

    // 4. `muninn verify .` MUST expand workspace files (never normalize `.` to empty string and skip all verifiers!),
    // AND `muninn verify src/lib/auth.mjs` with an active `[[twins]]` contract MUST pass when both twins are synced or clean!
    assert!(Command::new("git")
        .args(["checkout", "--", "src/lib/auth.mjs"])
        .current_dir(&repo)
        .status()
        .unwrap()
        .success());
    let v_dot = Command::new(muninn_bin())
        .args(["verify", ".", "--json"])
        .current_dir(&repo)
        .env("MUNINN_HOME", &home)
        .env("MUNINN_KERNEL", "off")
        .output()
        .unwrap();
    assert!(
        v_dot.status.success(),
        "{}",
        String::from_utf8_lossy(&v_dot.stdout)
    );
    let vdot_j: Value = serde_json::from_slice(&v_dot.stdout).unwrap();
    assert!(
        vdot_j["selected_verifiers"].as_u64().unwrap() >= 1,
        "`muninn verify .` must select real workspace verifiers: {vdot_j}"
    );

    assert!(Command::new(muninn_bin())
        .args([
            "contract",
            "twin",
            "src/lib/auth.mjs",
            "docs/auth.md",
            "sync auth docs",
            "--shared",
        ])
        .current_dir(&repo)
        .env("MUNINN_HOME", &home)
        .status()
        .unwrap()
        .success());
    // Clean tree (neither twin dirty) -> `muninn verify src/lib/auth.mjs` must NOT false-red `twin_missing`!
    let v_clean_twin = Command::new(muninn_bin())
        .args(["verify", "src/lib/auth.mjs", "--json"])
        .current_dir(&repo)
        .env("MUNINN_HOME", &home)
        .env("MUNINN_KERNEL", "off")
        .output()
        .unwrap();
    assert!(
        v_clean_twin.status.success(),
        "explicit target on clean tree must not false-red [[twins]]: {}",
        String::from_utf8_lossy(&v_clean_twin.stdout)
    );
    // Synced dirty tree (both twins dirty) -> `muninn verify src/lib/auth.mjs` must ALSO pass!
    fs::write(
        repo.join("src/lib/auth.mjs"),
        "export function verifySession(tok) { return tok === 'ok'; }\nexport function revokeSession() { return false; }\n",
    )
    .unwrap();
    fs::write(repo.join("docs/auth.md"), "# Auth synced\n").unwrap();
    let v_synced_twin = Command::new(muninn_bin())
        .args(["verify", "src/lib/auth.mjs", "--json"])
        .current_dir(&repo)
        .env("MUNINN_HOME", &home)
        .env("MUNINN_KERNEL", "off")
        .output()
        .unwrap();
    assert!(
        v_synced_twin.status.success(),
        "explicit target with synced dirty twin must pass: {}",
        String::from_utf8_lossy(&v_synced_twin.stdout)
    );
}
