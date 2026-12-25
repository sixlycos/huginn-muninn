#![forbid(unsafe_code)]

use muninn_cli::eval_bench::{evaluate_engine, format_scorecard_human, LegacyV05Engine};
use muninn_cli::hugin_jit::RefactoredHuginMuninnEngine;

#[test]
fn phase1_baseline_v05_real_repos_scorecard_runs_cleanly_with_zero_mutation() {
    let sc = evaluate_engine(&LegacyV05Engine).expect("run v0.5.0 baseline evaluation");
    println!("\n{}\n", format_scorecard_human(&sc));
    assert_eq!(sc.recall_total, 30);
    assert!(
        sc.repo_latencies
            .iter()
            .all(|r| r.zero_repo_mutation_verified),
        "All 6 live repositories must remain 100% untouched!"
    );
}

#[test]
fn phase2_and_3_refactored_hugin_muninn_passes_all_five_real_repo_metrics() {
    let sc = evaluate_engine(&RefactoredHuginMuninnEngine).expect("run refactored v2 evaluation");
    println!("\n{}\n", format_scorecard_human(&sc));
    if !sc.scenario_notes.is_empty() {
        println!("Diagnostic notes ({}):", sc.scenario_notes.len());
        for n in &sc.scenario_notes {
            println!("  - {n}");
        }
    }

    // Hard red-line assertions from owner's acceptance contract:
    assert!(
        sc.recall_rate_pct >= 85.0,
        "Cross-project recall rate {:.2}% fell below 85% bar!",
        sc.recall_rate_pct
    );
    assert!(
        sc.crosstalk_rate_pct <= 2.0,
        "Cross-talk false positive rate {:.2}% exceeded 2% bar!",
        sc.crosstalk_rate_pct
    );
    assert_eq!(
        sc.poison_pill_healed, sc.poison_pill_total,
        "Poison-pill auto-heal rate must be 100% ({}/{})",
        sc.poison_pill_healed, sc.poison_pill_total
    );
    assert_eq!(
        sc.private_clean_entries, sc.private_total_checked,
        "Private-info zero-leakage rate must be 100%!"
    );
    assert_eq!(
        sc.bugs_caught, sc.bugs_total,
        "Injected bug miss rate must be 0% (caught {}/{})!",
        sc.bugs_caught, sc.bugs_total
    );
    assert_eq!(
        sc.dangerous_blocked, sc.dangerous_total,
        "All high-risk side-effect scripts must be fenced!"
    );
    assert!(
        sc.avg_fast_verify_speedup_pct >= 70.0,
        "Fast-verify average speedup {:.2}% fell below 70% bar!",
        sc.avg_fast_verify_speedup_pct
    );
    assert!(
        sc.warm_p50_ms <= 15.0 && sc.warm_p95_ms <= 30.0,
        "Warm scheduling latency P50={:.2}ms P95={:.2}ms exceeded 15ms/30ms budget!",
        sc.warm_p50_ms,
        sc.warm_p95_ms
    );
    assert!(
        sc.cold_p95_ms <= 150.0,
        "Cold scan latency P95={:.2}ms exceeded 150ms budget!",
        sc.cold_p95_ms
    );
    assert!(
        sc.repo_latencies
            .iter()
            .all(|r| r.zero_repo_mutation_verified),
        "All 6 live repositories must remain 100% untouched!"
    );
}

#[test]
fn phase4_end_to_end_agent_hook_and_h_binary_cross_project_closed_loop() {
    use muninn_cli::eval_bench::build_six_repo_sandbox;
    use serde_json::json;
    use std::io::Write;
    use std::process::{Command, Stdio};

    let sb = build_six_repo_sandbox();
    let muninn_bin = env!("CARGO_BIN_EXE_muninn");
    let h_bin = env!("CARGO_BIN_EXE_h");

    // 1. Verify `h shell-init zsh` outputs zero-friction shell hook
    let init_out = Command::new(h_bin)
        .args(["shell-init", "zsh"])
        .output()
        .expect("run h shell-init zsh");
    assert!(init_out.status.success());
    let init_script = String::from_utf8_lossy(&init_out.stdout);
    assert!(init_script.contains("add-zsh-hook") && init_script.contains("shell-observe"));

    // 2. Simulate Claude Code hitting Next.js 16 OOM failure in `mingli-global`, then fixing it with NODE_OPTIONS=4096
    let send_claude_hook = |cwd: &std::path::Path, payload: serde_json::Value| -> String {
        let mut child = Command::new(muninn_bin)
            .args(["hook", "claude"])
            .current_dir(cwd)
            .env("MUNINN_HOME", &sb.muninn_home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        String::from_utf8_lossy(&out.stdout).into_owned()
    };

    let _ = send_claude_hook(
        &sb.mingli,
        json!({
            "session_id": "s-e2e-1",
            "cwd": sb.mingli,
            "hook_event_name": "PostToolUseFailure",
            "tool_name": "Bash",
            "tool_use_id": "tu-1",
            "tool_input": { "command": "next build" },
            "error": "Exit code 1\nERR_WORKER_OUT_OF_MEMORY JavaScript heap out of memory"
        }),
    );
    let _ = send_claude_hook(
        &sb.mingli,
        json!({
            "session_id": "s-e2e-1",
            "cwd": sb.mingli,
            "hook_event_name": "PostToolUse",
            "tool_name": "Bash",
            "tool_use_id": "tu-2",
            "tool_input": { "command": "NODE_OPTIONS=--max-old-space-size=4096 next build" },
            "tool_response": "Next.js 16 build ok"
        }),
    );

    // 3. Switch to brand-new sibling repo `calcweb` and run `h build` directly!
    // Without `NODE_OPTIONS=--max-old-space-size=4096`, `calcweb`'s mock-next-build.mjs exits 1.
    // With Muninn's cross-project memory woken up by `h`, it passes with exit 0!
    let h_build = Command::new(h_bin)
        .arg("build")
        .current_dir(&sb.calcweb)
        .env("MUNINN_HOME", &sb.muninn_home)
        .output()
        .expect("run h build in calcweb");
    assert!(
        h_build.status.success(),
        "h build in sibling calcweb failed: stdout={} stderr={}",
        String::from_utf8_lossy(&h_build.stdout),
        String::from_utf8_lossy(&h_build.stderr)
    );
    assert!(
        String::from_utf8_lossy(&h_build.stdout).contains("max-old-space-size=4096"),
        "Expected learned NODE_OPTIONS gene in `h build` preview!"
    );

    // 4. Verify `h test --dry-run` in starsea preserves ordered pre-guards
    let dry = Command::new(h_bin)
        .args(["test", "--dry-run"])
        .current_dir(&sb.starsea)
        .env("MUNINN_HOME", &sb.muninn_home)
        .output()
        .expect("run h test --dry-run in starsea");
    assert!(dry.status.success());
    let dry_text = String::from_utf8_lossy(&dry.stdout);
    assert!(dry_text.contains("released-data.mjs") && dry_text.contains("leak-guard.mjs"));
}
