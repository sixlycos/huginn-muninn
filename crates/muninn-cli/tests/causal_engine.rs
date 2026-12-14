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
    let repo = tmp.path().join("repo");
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
        .current_dir(&repo)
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

    // 3. Wait past the 350ms idle timeout -> kernel must self-terminate to 0 MB resident!
    thread::sleep(Duration::from_millis(650));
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
fn verify_merkle_cache_baseline_diff_and_counterfactual_twin_export_close_full_loop() {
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
    assert_eq!(
        rec_json["learned_antibodies"].as_array().unwrap().len(),
        1,
        "must automatically learn ForgottenTwin antibody: {rec_json}"
    );

    // 5. Export learned local twin antibody to `.muninn/contracts.toml` and verify zero-RCE declarative format!
    let exp = Command::new(muninn_bin())
        .args(["contract", "export", "--json"])
        .current_dir(&repo)
        .env("MUNINN_HOME", &home)
        .output()
        .unwrap();
    assert!(exp.status.success());
    let shared_toml = fs::read_to_string(repo.join(".muninn/contracts.toml")).unwrap();
    assert!(shared_toml.contains("anchor = \"src/lib.rs\""));
    assert!(shared_toml.contains("src/version.rs"));
    assert!(!shared_toml.contains("cmd"));
    assert!(!shared_toml.contains("timestamp"));

    // 6. Future causal slice of `active_schema` automatically surfaces the twin & antibody in 1 shot!
    let sl = Command::new(muninn_bin())
        .args(["slice", "active_schema", "--no-kernel", "--json"])
        .current_dir(&repo)
        .env("MUNINN_HOME", &home)
        .output()
        .unwrap();
    assert!(sl.status.success());
    let sl_json: Value = serde_json::from_slice(&sl.stdout).unwrap();
    assert!(
        sl_json["coupled_twins"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["partner"] == "src/version.rs"),
        "slice must surface learned twin contract: {sl_json}"
    );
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
