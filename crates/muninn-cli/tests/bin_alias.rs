#![forbid(unsafe_code)]

use std::process::Command;

use muninn_cli::{should_emit_cm_alias_warning, CM_ALIAS_DEPRECATION_MSG};
use tempfile::TempDir;

#[test]
fn cm_alias_emits_deprecation_on_stderr_while_muninn_stays_quiet() {
    assert!(should_emit_cm_alias_warning("cm"));
    assert!(should_emit_cm_alias_warning(
        "C:\\Users\\dev\\.local\\bin\\cm.exe"
    ));
    assert!(should_emit_cm_alias_warning("/usr/local/bin/cm"));
    assert!(!should_emit_cm_alias_warning("muninn"));
    assert!(!should_emit_cm_alias_warning(
        "C:\\Users\\dev\\.local\\bin\\muninn.exe"
    ));

    let muninn_bin = env!("CARGO_BIN_EXE_muninn");
    let cm_bin = env!("CARGO_BIN_EXE_cm");

    let out_muninn = Command::new(muninn_bin)
        .arg("--version")
        .output()
        .expect("run muninn --version");
    assert!(out_muninn.status.success());
    let m_stdout = String::from_utf8_lossy(&out_muninn.stdout);
    let m_stderr = String::from_utf8_lossy(&out_muninn.stderr);
    assert!(
        m_stdout.trim().starts_with("muninn "),
        "unexpected muninn stdout: {m_stdout}"
    );
    assert!(
        m_stderr.trim().is_empty(),
        "muninn binary must not emit alias deprecation warning, got: {m_stderr}"
    );

    let out_cm = Command::new(cm_bin)
        .arg("--version")
        .output()
        .expect("run cm --version");
    assert!(out_cm.status.success());
    let c_stdout = String::from_utf8_lossy(&out_cm.stdout);
    let c_stderr = String::from_utf8_lossy(&out_cm.stderr);
    assert_eq!(
        c_stdout, m_stdout,
        "cm alias must behave identically to muninn on stdout"
    );
    assert!(
        c_stderr
            .lines()
            .any(|l| l.trim() == CM_ALIAS_DEPRECATION_MSG),
        "cm alias must print exact deprecation notice on stderr, got: {c_stderr}"
    );
}

#[test]
fn doctor_hints_legacy_cm_home_without_auto_migrating() {
    let home = TempDir::new().unwrap();
    let repo = TempDir::new().unwrap();
    let legacy_home = home.path().join(".cm");
    let muninn_home = home.path().join(".muninn");
    std::fs::create_dir_all(&legacy_home).unwrap();
    std::fs::write(legacy_home.join("rules.toml"), "disabled_rules = []\n").unwrap();
    std::fs::create_dir_all(repo.path().join(".cm")).unwrap();
    std::fs::write(repo.path().join(".cm/rules.toml"), "disabled_rules = []\n").unwrap();

    let muninn_bin = env!("CARGO_BIN_EXE_muninn");
    let out = Command::new(muninn_bin)
        .arg("doctor")
        .current_dir(repo.path())
        .env("MUNINN_TEST_HOME", home.path())
        .env_remove("MUNINN_HOME")
        .env_remove("CM_HOME")
        .output()
        .expect("run muninn doctor");
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("Legacy Home") && stdout.contains("not auto-migrated"),
        "doctor must hint legacy ~/.cm without auto-migrating: {stdout}"
    );
    assert!(
        stdout.contains("Legacy Rules"),
        "doctor must hint legacy .cm/rules.toml: {stdout}"
    );
    assert!(
        !muninn_home.exists(),
        "muninn doctor MUST NOT auto-create or auto-migrate ~/.muninn"
    );
}
