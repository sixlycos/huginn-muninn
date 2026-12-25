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

#[test]
fn phase5_silent_autopilot_catches_agent_omissions_without_any_manual_command() {
    use muninn_cli::eval_bench::build_six_repo_sandbox;
    use serde_json::{json, Value};
    use std::fs;
    use std::io::Write;
    use std::process::{Command, Stdio};

    let sb = build_six_repo_sandbox();
    let muninn_bin = env!("CARGO_BIN_EXE_muninn");

    // Initialize real Git history in `starsea` so `git status --porcelain` tracks real uncommitted agent edits
    let _ = fs::remove_dir_all(sb.starsea.join(".git"));
    for args in [
        &["init", "-q"][..],
        &["config", "user.email", "eval@example.com"][..],
        &["config", "user.name", "Eval"][..],
        &["add", "."][..],
        &["commit", "-q", "-m", "baseline"][..],
    ] {
        let st = Command::new("git")
            .args(args)
            .current_dir(&sb.starsea)
            .status()
            .unwrap();
        assert!(st.success());
    }

    let send_stop = |harness_arg: &[&str], payload: Value| -> Value {
        let mut child = Command::new(muninn_bin)
            .args(harness_arg)
            .current_dir(&sb.starsea)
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
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    };

    // 1. Agent modifies `locales/zh.json` via direct script/file write (forgetting `"share"` key)
    //    and tries to Stop WITHOUT running any test or muninn command!
    fs::write(sb.starsea.join("locales/zh.json"), r#"{"title":"星海"}"#).unwrap();
    let stop_block_1 = send_stop(
        &["hook", "claude"],
        json!({
            "session_id": "auto-s1",
            "cwd": sb.starsea,
            "hook_event_name": "Stop"
        }),
    );
    assert_eq!(
        stop_block_1["decision"], "block",
        "Expected silent autopilot to block missing locale key: {stop_block_1}"
    );
    assert!(
        stop_block_1["reason"]
            .as_str()
            .unwrap_or("")
            .contains("Muninn Silent Autopilot"),
        "Expected autopilot block reason: {stop_block_1}"
    );

    // 2. Agent fixes locale key, but leaves an unreleased draft marker in `src/planet.mjs` -> Codex Stop also catches it!
    fs::write(
        sb.starsea.join("locales/zh.json"),
        r#"{"title":"星海","share":"分享"}"#,
    )
    .unwrap();
    fs::write(
        sb.starsea.join("src/planet.mjs"),
        "export const X = 'UNRELEASED_SECRET_PLANET';\nexport function orbitRadius(idx) { return (idx + 1) * 10; }\n",
    )
    .unwrap();
    let starsea_canon = sb
        .starsea
        .canonicalize()
        .unwrap_or_else(|_| sb.starsea.clone());
    let codex_block = send_stop(
        &["codex-hook"],
        json!({
            "session_id": "auto-s2",
            "turn_id": "turn-1",
            "cwd": starsea_canon,
            "hook_event_name": "Stop"
        }),
    );
    assert_eq!(
        codex_block["decision"], "block",
        "Expected Codex Stop gate to catch leak-guard: {codex_block}"
    );
    assert!(codex_block["reason"]
        .as_str()
        .unwrap_or("")
        .contains("leak-guard"));

    // 3. Agent fixes `src/planet.mjs` cleanly and hits Stop -> 100% silent allow (`{}`)!
    fs::write(
        sb.starsea.join("src/planet.mjs"),
        "export function orbitRadius(idx) { return (idx + 1) * 10; }\n",
    )
    .unwrap();
    let clean_stop = send_stop(
        &["hook", "claude"],
        json!({
            "session_id": "auto-s1",
            "cwd": sb.starsea,
            "hook_event_name": "Stop"
        }),
    );
    assert_eq!(
        clean_stop,
        json!({}),
        "Clean completion must be 100% silent: {clean_stop}"
    );
}

#[test]
fn phase6_memory_hub_recall_pin_drop_prune_and_dashboard_export() {
    use muninn_cli::cortex::CortexStore;
    use muninn_cli::eval_bench::{build_six_repo_sandbox, EvalEngine};
    use muninn_cli::hugin_jit::RefactoredHuginMuninnEngine;
    use muninn_polyglot::fingerprint::extract_fingerprint_cached;
    use std::fs;
    use std::process::Command;

    let sb = build_six_repo_sandbox();
    let engine = RefactoredHuginMuninnEngine;
    let muninn_bin = env!("CARGO_BIN_EXE_muninn");

    // Seed realistic memories across repos + 1 rolled-back quarantined memory
    engine.observe_failure_and_fix(
        &sb.mingli,
        &sb.muninn_home,
        &["next".into(), "build".into()],
        "ERR_WORKER_OUT_OF_MEMORY",
        &[
            "env".into(),
            "NODE_OPTIONS=--max-old-space-size=4096".into(),
            "next".into(),
            "build".into(),
        ],
    );
    engine.observe_failure_and_fix(
        &sb.calcweb,
        &sb.muninn_home,
        &["vitest".into()],
        "TIMEOUT",
        &["vitest".into(), "run".into(), "--bail=1".into()],
    );
    // Quarantine the vitest candidate via rollback to test `prune`
    let (calc_ctx, _) = extract_fingerprint_cached(&sb.calcweb, None);
    let vitest_atoms: Vec<_> = CortexStore::load_global(&sb.muninn_home)
        .into_iter()
        .filter(|a| serde_json::to_string(a).unwrap().contains("--bail=1"))
        .map(|a| a.id)
        .collect();
    CortexStore::record_gene_rollback(&sb.muninn_home, &vitest_atoms, &calc_ctx);
    CortexStore::record_gene_rollback(&sb.muninn_home, &vitest_atoms, &calc_ctx);

    // 1. Search recall (`muninn cortex search Next.js --json`)
    let search_out = Command::new(muninn_bin)
        .args(["cortex", "search", "Next.js", "--json"])
        .current_dir(&sb.mingli)
        .env("MUNINN_HOME", &sb.muninn_home)
        .output()
        .unwrap();
    assert!(search_out.status.success());
    let rep: serde_json::Value = serde_json::from_slice(&search_out.stdout).unwrap();
    let first_id = rep["cards"][0]["short_id"].as_str().unwrap().to_string();
    assert!(rep["cards"][0]["action_summary"]
        .as_str()
        .unwrap()
        .contains("4096"));

    // 2. Pin memory (`muninn cortex pin <short_id>`)
    let pin_out = Command::new(muninn_bin)
        .args(["cortex", "pin", &first_id])
        .current_dir(&sb.mingli)
        .env("MUNINN_HOME", &sb.muninn_home)
        .output()
        .unwrap();
    assert!(pin_out.status.success());

    // 3. Export interactive HTML dashboard (`muninn cortex dashboard ...`)
    let html_path = sb.cache_dir.join("hub.html");
    let dash_out = Command::new(muninn_bin)
        .args(["cortex", "dashboard", &html_path.to_string_lossy()])
        .current_dir(&sb.mingli)
        .env("MUNINN_HOME", &sb.muninn_home)
        .output()
        .unwrap();
    assert!(dash_out.status.success() && html_path.is_file());
    let html_body = fs::read_to_string(&html_path).unwrap();
    assert!(html_body.contains("已钉死铁律") && html_body.contains("max-old-space-size=4096"));

    // 4. Prune quarantined memories (`muninn cortex prune`) — pinned memory must survive!
    let prune_out = Command::new(muninn_bin)
        .args(["cortex", "prune"])
        .current_dir(&sb.mingli)
        .env("MUNINN_HOME", &sb.muninn_home)
        .output()
        .unwrap();
    assert!(prune_out.status.success());

    let after_out = Command::new(muninn_bin)
        .args(["cortex", "list", "--json"])
        .current_dir(&sb.mingli)
        .env("MUNINN_HOME", &sb.muninn_home)
        .output()
        .unwrap();
    let after_rep: serde_json::Value = serde_json::from_slice(&after_out.stdout).unwrap();
    assert_eq!(
        after_rep["cleanup_count"], 0,
        "Quarantined memories must be pruned"
    );
    assert_eq!(
        after_rep["pinned_count"], 1,
        "Pinned memory must survive prune"
    );
}
