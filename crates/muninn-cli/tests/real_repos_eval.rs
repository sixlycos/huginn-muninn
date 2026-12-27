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
        "All 6 benchmark repositories must remain 100% untouched!"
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
        "All 6 benchmark repositories must remain 100% untouched!"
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

    // 1. Verify `h shell-init zsh` outputs zero-friction shell hook with zsh/datetime protection
    let init_out = Command::new(h_bin)
        .args(["shell-init", "zsh"])
        .output()
        .expect("run h shell-init zsh");
    assert!(init_out.status.success());
    let init_script = String::from_utf8_lossy(&init_out.stdout);
    assert!(
        init_script.contains("add-zsh-hook")
            && init_script.contains("shell-observe")
            && init_script.contains("zsh/datetime")
    );

    // 2. Simulate Claude Code hitting Next.js 16 OOM failure in `next_cf_app`, then fixing it with NODE_OPTIONS=4096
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
        &sb.next_cf_app,
        json!({
            "session_id": "s-e2e-1",
            "cwd": sb.next_cf_app,
            "hook_event_name": "PostToolUseFailure",
            "tool_name": "Bash",
            "tool_use_id": "tu-1",
            "tool_input": { "command": "next build" },
            "error": "Exit code 1\nERR_WORKER_OUT_OF_MEMORY JavaScript heap out of memory"
        }),
    );
    let _ = send_claude_hook(
        &sb.next_cf_app,
        json!({
            "session_id": "s-e2e-1",
            "cwd": sb.next_cf_app,
            "hook_event_name": "PostToolUse",
            "tool_name": "Bash",
            "tool_use_id": "tu-2",
            "tool_input": { "command": "NODE_OPTIONS=--max-old-space-size=4096 next build" },
            "tool_response": "Next.js 16 build ok"
        }),
    );

    // 3. Switch to brand-new sibling repo `next_vitest_app` and run `h build` directly!
    let h_build = Command::new(h_bin)
        .arg("build")
        .current_dir(&sb.next_vitest_app)
        .env("MUNINN_HOME", &sb.muninn_home)
        .output()
        .expect("run h build in next_vitest_app");
    assert!(
        h_build.status.success(),
        "h build in sibling next_vitest_app failed: stdout={} stderr={}",
        String::from_utf8_lossy(&h_build.stdout),
        String::from_utf8_lossy(&h_build.stderr)
    );
    assert!(
        String::from_utf8_lossy(&h_build.stdout).contains("max-old-space-size=4096"),
        "Expected learned NODE_OPTIONS gene in `h build` preview!"
    );

    // 4. Verify `h test --dry-run` in esm_guard_suite preserves ordered pre-guards,
    //    AND subdirectory `cwd` path normalization works (`planet.mjs` from `src/`)!
    let dry = Command::new(h_bin)
        .args(["test", "--dry-run", "planet.mjs"])
        .current_dir(sb.esm_guard_suite.join("src"))
        .env("MUNINN_HOME", &sb.muninn_home)
        .output()
        .expect("run h test --dry-run from src/ subdirectory");
    assert!(dry.status.success());
    let dry_text = String::from_utf8_lossy(&dry.stdout);
    assert!(
        dry_text.contains("released-data.mjs")
            && dry_text.contains("leak-guard.mjs")
            && dry_text.contains("planet.test.mjs")
            && !dry_text.contains("slow_09.test.mjs"),
        "Expected subdirectory path normalization to narrow to planet.test.mjs: {dry_text}"
    );
}

#[test]
fn phase5_silent_autopilot_catches_agent_omissions_across_claude_codex_and_antigravity() {
    use muninn_cli::eval_bench::build_six_repo_sandbox;
    use serde_json::{json, Value};
    use std::fs;
    use std::io::Write;
    use std::process::{Command, Stdio};

    let sb = build_six_repo_sandbox();
    let muninn_bin = env!("CARGO_BIN_EXE_muninn");
    // Match the hook's current_dir. Windows canonicalize adds a verbatim
    // prefix that is absent from the process working directory.
    let repo_dir = sb.esm_guard_suite.clone();
    #[cfg(unix)]
    let repo_dir = repo_dir.canonicalize().unwrap();

    // Initialize real Git history in `esm_guard_suite`
    let _ = fs::remove_dir_all(repo_dir.join(".git"));
    for args in [
        &["init", "-q"][..],
        &["config", "user.email", "eval@example.com"][..],
        &["config", "user.name", "Eval"][..],
        &["add", "."][..],
        &["commit", "-q", "-m", "baseline"][..],
    ] {
        let st = Command::new("git")
            .args(args)
            .current_dir(&repo_dir)
            .status()
            .unwrap();
        assert!(st.success());
    }

    let send_hook = |harness_arg: &[&str], payload: Value| -> Value {
        let mut child = Command::new(muninn_bin)
            .args(harness_arg)
            .current_dir(&repo_dir)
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

    // 0. Read-only Q&A session in a repo with pre-existing dirty files must NEVER block on Stop!
    fs::write(repo_dir.join("locales/zh.json"), r#"{"title":"星雲"}"#).unwrap();
    let readonly_stop = send_hook(
        &["hook", "claude"],
        json!({
            "session_id": "readonly-qna-session",
            "cwd": repo_dir,
            "hook_event_name": "Stop"
        }),
    );
    assert_eq!(
        readonly_stop,
        json!({}),
        "Read-only session must never block on pre-existing dirty files: {readonly_stop}"
    );

    // 0b. Doc-only edit (`README.md`) in this session must NEVER run full-repo tests or block on Stop!
    fs::write(repo_dir.join("README.md"), "# Docs updated\n").unwrap();
    let _ = send_hook(
        &["hook", "claude"],
        json!({
            "session_id": "doc-only-session",
            "cwd": repo_dir,
            "hook_event_name": "PostToolUse",
            "tool_name": "Edit",
            "tool_use_id": "tu-doc-1",
            "tool_input": { "file_path": repo_dir.join("README.md") }
        }),
    );
    let doc_stop = send_hook(
        &["hook", "claude"],
        json!({
            "session_id": "doc-only-session",
            "cwd": repo_dir,
            "hook_event_name": "Stop"
        }),
    );
    assert_eq!(
        doc_stop,
        json!({}),
        "Doc-only session must never trigger test failures from unrelated dirty files: {doc_stop}"
    );

    // 1. Claude modifies `locales/zh.json` (forgetting `"share"` key) -> PostToolUse records provenance -> Stop blocks!
    let _ = send_hook(
        &["hook", "claude"],
        json!({
            "session_id": "auto-s1",
            "cwd": repo_dir,
            "hook_event_name": "PostToolUse",
            "tool_name": "Edit",
            "tool_use_id": "tu-edit-zh",
            "tool_input": { "file_path": repo_dir.join("locales/zh.json") }
        }),
    );
    let stop_block_1 = send_hook(
        &["hook", "claude"],
        json!({
            "session_id": "auto-s1",
            "cwd": repo_dir,
            "hook_event_name": "Stop"
        }),
    );
    assert_eq!(
        stop_block_1["decision"], "block",
        "Expected silent autopilot to block missing locale key: {stop_block_1}"
    );
    assert!(stop_block_1["reason"]
        .as_str()
        .unwrap_or("")
        .contains("Muninn Silent Autopilot"));

    // 1b. Anti-loop guard: if the exact same session + unchanged broken content hits Stop again, never loop forever!
    let stop_dedup = send_hook(
        &["hook", "claude"],
        json!({
            "session_id": "auto-s1",
            "cwd": repo_dir,
            "hook_event_name": "Stop"
        }),
    );
    assert_eq!(
        stop_dedup,
        json!({}),
        "Same unchanged broken state must not loop infinitely on repeated Stop: {stop_dedup}"
    );

    // 2. Clean `.git/muninn` and test Codex `codex-hook` (`apply_patch` -> `Stop`) without creating `.git/muninn`!
    let _ = fs::remove_dir_all(repo_dir.join(".git/muninn"));
    fs::write(
        repo_dir.join("locales/zh.json"),
        r#"{"title":"星雲工具集","share":"分享"}"#,
    )
    .unwrap();
    fs::write(
        repo_dir.join("src/planet.mjs"),
        "export const X = 'UNRELEASED_SECRET_PLANET';\nexport function orbitRadius(idx) { return (idx + 1) * 10; }\n",
    )
    .unwrap();
    let patch_body = "*** Begin Patch\n*** Update File: src/planet.mjs\n*** End Patch";
    let _ = send_hook(
        &["codex-hook"],
        json!({
            "session_id": "auto-codex-1",
            "turn_id": "turn-1",
            "tool_use_id": "tu-patch-1",
            "cwd": repo_dir,
            "hook_event_name": "PostToolUse",
            "tool_name": "apply_patch",
            "tool_input": { "command": patch_body },
            "tool_response": "Exit code: 0\nOutput:\nSuccess."
        }),
    );
    let codex_block = send_hook(
        &["codex-hook"],
        json!({
            "session_id": "auto-codex-1",
            "turn_id": "turn-1",
            "cwd": repo_dir,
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
    assert!(
        !repo_dir.join(".git/muninn").exists(),
        "Project-scoped `codex-hook` must never create `.git/muninn`!"
    );

    // 3. Antigravity official `Stop` contract (`"decision": "continue"` on primary NO_TOOL_CALL, `{}` on continuationActive/cancel/subagent)!
    let _ = send_hook(
        &["hook", "antigravity"],
        json!({
            "conversationId": "agy-conv-1",
            "rootConversationId": "agy-conv-1",
            "cwd": repo_dir,
            "hookEventName": "PostToolUse",
            "toolCall": {
                "id": "call-1",
                "name": "edit_file",
                "args": { "Path": repo_dir.join("src/planet.mjs") }
            },
            "result": "Edited 1 file"
        }),
    );
    // Subagent stop -> allow `{"decision": ""}`
    let agy_subagent_stop = send_hook(
        &["hook", "antigravity"],
        json!({
            "conversationId": "agy-sub-99",
            "rootConversationId": "agy-conv-1",
            "cwd": repo_dir,
            "hookEventName": "Stop",
            "terminationReason": "NO_TOOL_CALL"
        }),
    );
    assert_eq!(agy_subagent_stop, json!({ "decision": "" }));
    // User canceled -> allow `{"decision": ""}`
    let agy_canceled_stop = send_hook(
        &["hook", "antigravity"],
        json!({
            "conversationId": "agy-conv-1",
            "rootConversationId": "agy-conv-1",
            "cwd": repo_dir,
            "hookEventName": "Stop",
            "terminationReason": "USER_CANCELED"
        }),
    );
    assert_eq!(agy_canceled_stop, json!({ "decision": "" }));
    // Primary agent NO_TOOL_CALL -> official `{"decision": "continue", "reason": ...}`!
    let agy_block = send_hook(
        &["hook", "antigravity"],
        json!({
            "conversationId": "agy-conv-1",
            "rootConversationId": "agy-conv-1",
            "cwd": repo_dir,
            "hookEventName": "Stop",
            "continuationActive": false,
            "fullyIdle": true,
            "terminationReason": "NO_TOOL_CALL"
        }),
    );
    assert_eq!(
        agy_block["decision"], "continue",
        "Antigravity Stop block MUST emit official `\"decision\": \"continue\"`: {agy_block}"
    );
    // `continuationActive: true` -> allow `{"decision": ""}`
    let agy_cont_stop = send_hook(
        &["hook", "antigravity"],
        json!({
            "conversationId": "agy-conv-1",
            "rootConversationId": "agy-conv-1",
            "cwd": repo_dir,
            "hookEventName": "Stop",
            "continuationActive": true,
            "terminationReason": "NO_TOOL_CALL"
        }),
    );
    assert_eq!(agy_cont_stop, json!({ "decision": "" }));

    // 4. Agent fixes `src/planet.mjs` cleanly and hits Stop -> 100% silent allow (`{}`)!
    fs::write(
        repo_dir.join("src/planet.mjs"),
        "export function orbitRadius(idx) { return (idx + 1) * 10; }\n",
    )
    .unwrap();
    let _ = send_hook(
        &["hook", "claude"],
        json!({
            "session_id": "auto-s1",
            "cwd": repo_dir,
            "hook_event_name": "PostToolUse",
            "tool_name": "Edit",
            "tool_use_id": "tu-fix-planet",
            "tool_input": { "file_path": repo_dir.join("src/planet.mjs") }
        }),
    );
    let clean_stop = send_hook(
        &["hook", "claude"],
        json!({
            "session_id": "auto-s1",
            "cwd": repo_dir,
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

    // Seed realistic memories across repos (including `<项目本地:preview-entry>` slot!) + 1 rolled-back quarantined memory
    engine.observe_failure_and_fix(
        &sb.next_cf_app,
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
    engine.observe_success(
        &sb.polyglot_media_app,
        &sb.muninn_home,
        &["node".into(), "scripts/preview-local.mjs".into()],
    );
    engine.observe_failure_and_fix(
        &sb.next_vitest_app,
        &sb.muninn_home,
        &["vitest".into()],
        "TIMEOUT",
        &["vitest".into(), "run".into(), "--bail=1".into()],
    );
    let (calc_ctx, _) = extract_fingerprint_cached(&sb.next_vitest_app, None);
    let vitest_atoms: Vec<_> = CortexStore::load_global(&sb.muninn_home)
        .into_iter()
        .filter(|a| serde_json::to_string(a).unwrap().contains("--bail=1"))
        .map(|a| a.id)
        .collect();
    CortexStore::record_gene_rollback(&sb.muninn_home, None, &vitest_atoms, &calc_ctx);
    CortexStore::record_gene_rollback(&sb.muninn_home, None, &vitest_atoms, &calc_ctx);

    // 1. Search recall (`muninn cortex search Next.js --json`)
    let search_out = Command::new(muninn_bin)
        .args(["cortex", "search", "Next.js", "--json"])
        .current_dir(&sb.next_cf_app)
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

    // 2. Short/empty prefix safety: `muninn cortex drop "#"` or 2-char prefix MUST fail with exit 2 and delete 0 entries!
    for bad_prefix in ["#", "ab"] {
        let bad_drop = Command::new(muninn_bin)
            .args(["cortex", "drop", bad_prefix])
            .current_dir(&sb.next_cf_app)
            .env("MUNINN_HOME", &sb.muninn_home)
            .output()
            .unwrap();
        assert!(
            !bad_drop.status.success(),
            "Short prefix `{bad_prefix}` must be rejected!"
        );
    }

    // 3. Pin memory (`muninn cortex pin <short_id>`) — and verify rollback NEVER quarantines a Pinned memory!
    let pin_out = Command::new(muninn_bin)
        .args(["cortex", "pin", &first_id])
        .current_dir(&sb.next_cf_app)
        .env("MUNINN_HOME", &sb.muninn_home)
        .output()
        .unwrap();
    assert!(pin_out.status.success());

    let pinned_ids: Vec<_> = CortexStore::load_global(&sb.muninn_home)
        .into_iter()
        .filter(|a| matches!(a.scope, muninn_protocol::cortex::AtomScope::Pinned))
        .map(|a| a.id)
        .collect();
    assert_eq!(pinned_ids.len(), 1);
    CortexStore::record_gene_rollback(&sb.muninn_home, None, &pinned_ids, &calc_ctx);
    CortexStore::record_gene_rollback(&sb.muninn_home, None, &pinned_ids, &calc_ctx);

    // 4. Export interactive HTML dashboard (`muninn cortex dashboard ...`) — verify `<项目本地:...>` escaping & CSP!
    let html_path = sb.cache_dir.join("hub.html");
    let dash_out = Command::new(muninn_bin)
        .args(["cortex", "dashboard", &html_path.to_string_lossy()])
        .current_dir(&sb.next_cf_app)
        .env("MUNINN_HOME", &sb.muninn_home)
        .output()
        .unwrap();
    assert!(dash_out.status.success() && html_path.is_file());
    let html_body = fs::read_to_string(&html_path).unwrap();
    assert!(html_body.contains("Content-Security-Policy"));
    assert!(html_body.contains("\\u003c项目本地:preview-entry\\u003e"));
    assert!(html_body.contains("function esc("));
    assert!(html_body.contains("已钉死铁律") && html_body.contains("max-old-space-size=4096"));

    // 5. Prune quarantined memories (`muninn cortex prune`) — pinned memory must survive!
    let prune_out = Command::new(muninn_bin)
        .args(["cortex", "prune"])
        .current_dir(&sb.next_cf_app)
        .env("MUNINN_HOME", &sb.muninn_home)
        .output()
        .unwrap();
    assert!(prune_out.status.success());

    let after_out = Command::new(muninn_bin)
        .args(["cortex", "list", "--json"])
        .current_dir(&sb.next_cf_app)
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
        "Pinned memory must survive rollback and prune"
    );
}

#[test]
fn phase7_round1_adversarial_counterexamples_regression_suite() {
    use muninn_cli::cortex::CortexStore;
    use muninn_cli::eval_bench::{build_six_repo_sandbox, EvalEngine};
    use muninn_cli::hugin_jit::{compile_pipeline, execute_pipeline, RefactoredHuginMuninnEngine};
    use muninn_protocol::cortex::{shell_words_split, IntentKind, TRAIT_MACOS, TRAIT_NON_TTY};
    use serde_json::json;
    use std::fs;
    use std::io::Write;
    use std::process::{Command, Stdio};

    let sb = build_six_repo_sandbox();
    let engine = RefactoredHuginMuninnEngine;
    let muninn_bin = env!("CARGO_BIN_EXE_muninn");

    // 1. Quoted shell arguments (`NODE_OPTIONS='--max-old-space-size=4096 --no-warnings'`) split cleanly
    let toks = shell_words_split(
        "NODE_OPTIONS='--max-old-space-size=4096 --no-warnings' node --test \"tests/my suite.test.mjs\"",
    );
    assert_eq!(
        toks,
        vec![
            "NODE_OPTIONS=--max-old-space-size=4096 --no-warnings",
            "node",
            "--test",
            "tests/my suite.test.mjs"
        ]
    );

    // 2. Narrow test filter flags (`--test-name-pattern=...`, `-k`, `--filter`) NEVER leak into global PatchArgs memory!
    engine.observe_failure_and_fix(
        &sb.esm_guard_suite,
        &sb.muninn_home,
        &[
            "node".into(),
            "--test".into(),
            "tests/planet.test.mjs".into(),
        ],
        "AssertionError: unrelated failure",
        &[
            "node".into(),
            "--test".into(),
            "--test-name-pattern=only_orbit".into(),
            "tests/planet.test.mjs".into(),
        ],
    );
    let sib_plan = engine.synthesize_plan(
        &sb.esm_glob_site,
        &sb.muninn_home,
        &sb.cache_dir,
        IntentKind::Test,
        &[],
    );
    assert!(
        !sib_plan.all_text().contains("test-name-pattern"),
        "Test filter flag leaked into global memory and would cause 0-test false green: {}",
        sib_plan.all_text()
    );

    // 3. Recursive `**` glob + dynamic `[id]` route directory in `package.json` + bare `node --test` + >192KB output non-deadlock!
    let deep_repo = sb.cache_dir.join("deep-glob-repo");
    fs::create_dir_all(deep_repo.join(".git/objects")).unwrap();
    fs::create_dir_all(deep_repo.join(".git/refs/heads")).unwrap();
    fs::write(deep_repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::create_dir_all(deep_repo.join("src/app/[id]")).unwrap();
    fs::write(
        deep_repo.join("src/app/[id]/heavy.test.mjs"),
        r#"import test from 'node:test';
import assert from 'node:assert/strict';
test('heavy stdout > 192KB without pipe deadlock', () => {
  const chunk = 'X'.repeat(8192) + '\n';
  for (let i = 0; i < 28; i++) process.stdout.write(chunk);
  assert.equal(1 + 1, 2);
  console.log('heavy-fixture-completed');
});
"#,
    )
    .unwrap();
    fs::write(
        deep_repo.join("package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "deep-glob-repo",
            "private": true,
            "type": "module",
            "scripts": {
                "test": "NODE_OPTIONS='--no-warnings' node --test 'src/**/*.test.mjs'"
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let spec = compile_pipeline(&deep_repo, &sb.muninn_home, None, IntentKind::Test, &[]);
    assert_eq!(spec.dag_layers.len(), 1);
    let stage = &spec.dag_layers[0][0];
    assert!(
        stage
            .args
            .iter()
            .any(|a| a.contains("src/app/[[]id[]]/heavy.test.mjs")),
        "Recursive `**` glob must escape dynamic route `[id]` into picomatch `[[]id[]]` so Node v20+ executes 1 real test instead of 0: {:?}",
        stage.args
    );
    assert!(
        stage
            .env
            .iter()
            .any(|(k, v)| k == "NODE_OPTIONS" && v == "--no-warnings"),
        "Leading KEY=VAL in script segment must be extracted into StageSpec.env: {:?}",
        stage.env
    );
    let run_rep = execute_pipeline(&deep_repo, &sb.muninn_home, None, &spec, None);
    // TAP and spec print different summaries. Require one actual execution
    // of the fixture and enough captured output to exercise pipe draining.
    let completions = run_rep
        .output_log
        .matches("heavy-fixture-completed")
        .count();
    assert!(
        run_rep.ok && !run_rep.any_timed_out && completions == 1 && run_rep.output_log.len() > 192 * 1024,
        "expected one completed [id] test with >192 KiB of output, got {completions} completions, {} bytes, timed_out={}",
        run_rep.output_log.len(),
        run_rep.any_timed_out
    );

    // 4. `CortexStore::record_gene_rollback` must mask out `TRAIT_NON_TTY | TRAIT_MACOS` from `conflict_traits`
    engine.observe_failure_and_fix(
        &sb.next_vitest_app,
        &sb.muninn_home,
        &["vitest".into()],
        "TIMEOUT",
        &["vitest".into(), "run".into(), "--bail=1".into()],
    );
    let (ctx, _) = muninn_polyglot::fingerprint::extract_fingerprint_cached(&sb.next_sibling, None);
    let atoms_before = CortexStore::load_global(&sb.muninn_home);
    let vitest_id = atoms_before
        .iter()
        .find(|a| serde_json::to_string(a).unwrap().contains("--bail=1"))
        .unwrap()
        .id;
    CortexStore::record_gene_rollback(&sb.muninn_home, None, &[vitest_id], &ctx);
    let rolled = CortexStore::load_global(&sb.muninn_home)
        .into_iter()
        .find(|a| a.id == vitest_id)
        .unwrap();
    assert_eq!(
        rolled.gate.conflict_traits & (TRAIT_NON_TTY | TRAIT_MACOS),
        0,
        "Host constants TRAIT_NON_TTY/TRAIT_MACOS must NEVER poison conflict_traits!"
    );

    // 5. `MUNINN_LEARN=project` writes strictly to repo-local cortex and 0 atoms to fresh global home!
    let isolated_home = sb.cache_dir.join("project-only-home");
    fs::create_dir_all(&isolated_home).unwrap();
    let run_agy = |payload: serde_json::Value| -> serde_json::Value {
        let mut child = Command::new(muninn_bin)
            .args(["hook", "antigravity"])
            .current_dir(&sb.rust_ws)
            .env("MUNINN_HOME", &isolated_home)
            .env("MUNINN_LEARN", "project")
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
        serde_json::from_slice(&out.stdout).unwrap()
    };

    // Antigravity PostToolUse shell failure -> fix in project-only mode!
    let _ = run_agy(json!({
        "conversationId": "agy-learn-1",
        "cwd": sb.rust_ws,
        "hookEventName": "PostToolUse",
        "toolCall": {
            "id": "c-fail-1",
            "name": "run_command",
            "args": { "CommandLine": "cargo test" }
        },
        "result": "Command exited with code 101.\n\nCommand output:\nBlocking waiting for file lock on package cache"
    }));
    let _ = run_agy(json!({
        "conversationId": "agy-learn-1",
        "cwd": sb.rust_ws,
        "hookEventName": "PostToolUse",
        "toolCall": {
            "id": "c-ok-1",
            "name": "run_command",
            "args": { "CommandLine": "cargo test --locked" }
        },
        "result": "Command exited with code 0.\n\nCommand output:\ntest result: ok."
    }));

    assert!(
        CortexStore::load_global(&isolated_home).is_empty(),
        "MUNINN_LEARN=project must write 0 atoms to global MUNINN_HOME!"
    );
    let local_atoms = CortexStore::load_local(Some(&sb.rust_ws.join(".git/muninn")));
    assert!(
        !local_atoms.is_empty(),
        "Antigravity shell failure->fix must learn into repo-local cortex under MUNINN_LEARN=project!"
    );
}

#[test]
fn phase8_round2_concurrency_process_group_and_edge_cases_regression_suite() {
    use muninn_cli::cortex::CortexStore;
    use muninn_cli::eval_bench::{build_six_repo_sandbox, EvalEngine};
    use muninn_cli::hugin_jit::{
        compile_pipeline, compile_pipeline_with_mode, execute_pipeline, expand_test_glob,
        CompileMode, RefactoredHuginMuninnEngine,
    };
    use muninn_protocol::cortex::{IntentKind, PipelineSpec, StageSpec};
    use serde_json::json;
    use std::fs;
    use std::io::Write;
    use std::process::{Command, Stdio};
    use std::time::Instant;

    let sb = build_six_repo_sandbox();
    let engine = RefactoredHuginMuninnEngine;
    let muninn_bin = env!("CARGO_BIN_EXE_muninn");

    // 1. Grandchild holding stdio open across timeout MUST terminate entire process group without deadlock!
    let t0 = Instant::now();
    let hang_spec = PipelineSpec {
        intent: IntentKind::Test,
        active_traits: 0,
        blocked_dangerous_scripts: Vec::new(),
        dag_layers: vec![vec![StageSpec {
            stage_id: "test:grandchild_hang".to_string(),
            cwd: sb.cache_dir.clone(),
            program: if cfg!(windows) {
                "cmd".into()
            } else {
                "sh".into()
            },
            args: if cfg!(windows) {
                vec!["/C".into(), "ping -n 30 127.0.0.1".into()]
            } else {
                vec![
                    "-c".into(),
                    "node -e 'setTimeout(() => {}, 30000)' & sleep 30".into(),
                ]
            },
            env: Vec::new(),
            idle_timeout_ms: 400,
            focus_output: true,
            applied_genes: Vec::new(),
            speculative_genes: Vec::new(),
            fallback_args: None,
            fallback_env: None,
            optional_speculative: false,
        }]],
    };
    let hang_rep = execute_pipeline(&sb.cache_dir, &sb.muninn_home, None, &hang_spec, None);
    assert!(
        hang_rep.any_timed_out && t0.elapsed().as_millis() < 2500,
        "Process-group kill + bounded channel drain must return promptly without grandchild pipe deadlock! elapsed={}ms",
        t0.elapsed().as_millis()
    );

    // 2. Positional filter (`cargo test warnings`) & orphan two-word value (`eslint . --format json`)
    //    must NEVER pollute global PatchArgs, AND `--` delimiter boundary must be respected!
    engine.observe_failure_and_fix(
        &sb.rust_ws,
        &sb.muninn_home,
        &["cargo".into(), "test".into()],
        "failed",
        &["cargo".into(), "test".into(), "warnings".into()],
    );
    engine.observe_failure_and_fix(
        &sb.next_cf_app,
        &sb.muninn_home,
        &["eslint".into(), ".".into()],
        "failed",
        &[
            "eslint".into(),
            ".".into(),
            "--format".into(),
            "json".into(),
        ],
    );
    let rust_plan = engine.synthesize_plan(
        &sb.rust_sibling,
        &sb.muninn_home,
        &sb.cache_dir,
        IntentKind::Test,
        &[],
    );
    assert!(
        !rust_plan.all_text().contains("warnings"),
        "Positional test filter `warnings` must NEVER enter global PatchArgs: {}",
        rust_plan.all_text()
    );
    let next_check = engine.synthesize_plan(
        &sb.next_vitest_app,
        &sb.muninn_home,
        &sb.cache_dir,
        IntentKind::Check,
        &[],
    );
    assert!(
        !next_check.all_text().contains(" json"),
        "Orphan `--format json` value `json` must NEVER enter global PatchArgs: {}",
        next_check.all_text()
    );
    // Verify two-phase gene layering + `--` boundary:
    // (a) When `cargo clippy -- -D warnings` is promoted across 2 repos (`GlobalVerified`),
    //     Phase 1 applies it as verified baseline and Phase 2 inserts speculative `--offline` strictly BEFORE `--`!
    for repo in [&sb.rust_ws, &sb.rust_sibling] {
        engine.observe_failure_and_fix(
            repo,
            &sb.muninn_home,
            &["cargo".into(), "check".into()],
            "warning",
            &[
                "cargo".into(),
                "clippy".into(),
                "--workspace".into(),
                "--".into(),
                "-D".into(),
                "warnings".into(),
            ],
        );
    }
    engine.observe_failure_and_fix(
        &sb.rust_ws,
        &sb.muninn_home,
        &["cargo".into(), "clippy".into()],
        "network offline",
        &["cargo".into(), "clippy".into(), "--offline".into()],
    );
    let clippy_plan = engine.synthesize_plan(
        &sb.rust_sibling,
        &sb.muninn_home,
        &sb.cache_dir,
        IntentKind::Check,
        &[],
    );
    let clippy_txt = clippy_plan.all_text();
    let idx_off = clippy_txt.find("--offline").expect("expected --offline");
    let idx_sep = clippy_txt.find(" -- ").expect("expected ` -- ` separator");
    assert!(
        idx_off < idx_sep,
        "`--offline` MUST be inserted BEFORE `--`, got: {clippy_txt}"
    );

    // 3. Read-only diagnostic commands (`git status`, `ls`, `rg`) between failure and fix must NOT wipe recovery slot!
    let send_claude = |payload: serde_json::Value| {
        let mut child = Command::new(muninn_bin)
            .args(["hook", "claude"])
            .current_dir(&sb.next_cf_app)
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
    };
    send_claude(json!({
        "session_id": "diag-s1",
        "cwd": sb.next_cf_app,
        "hook_event_name": "PostToolUseFailure",
        "tool_name": "Bash",
        "tool_use_id": "d-1",
        "tool_input": { "command": "next build" },
        "error": "Exit code 1\nERR_WORKER_OUT_OF_MEMORY"
    }));
    // Interleaved read-only diagnostics
    for (idx, diag) in ["git status -sb", "ls -la", "rg NODE_OPTIONS package.json"]
        .iter()
        .enumerate()
    {
        send_claude(json!({
            "session_id": "diag-s1",
            "cwd": sb.next_cf_app,
            "hook_event_name": "PostToolUse",
            "tool_name": "Bash",
            "tool_use_id": format!("d-diag-{idx}"),
            "tool_input": { "command": diag },
            "tool_response": "ok"
        }));
    }
    send_claude(json!({
        "session_id": "diag-s1",
        "cwd": sb.next_cf_app,
        "hook_event_name": "PostToolUse",
        "tool_name": "Bash",
        "tool_use_id": "d-fix",
        "tool_input": { "command": "NODE_OPTIONS=--max-old-space-size=4096 next build" },
        "tool_response": "ok"
    }));
    let post_diag_build = engine.synthesize_plan(
        &sb.next_vitest_app,
        &sb.muninn_home,
        &sb.cache_dir,
        IntentKind::Build,
        &[],
    );
    assert!(
        post_diag_build
            .all_text()
            .contains("max-old-space-size=4096"),
        "Interleaved `git status`/`ls`/`rg` must NOT wipe pending failure recovery: {}",
        post_diag_build.all_text()
    );

    // 4. `expand_test_glob` 4 edge cases (`**/exact.mjs`, `packages/**/tests/*.test.mjs`, root `test-*.mjs`, raw disk paths)
    let glob_repo = sb.cache_dir.join("glob-edge-repo");
    fs::create_dir_all(glob_repo.join("packages/a/tests")).unwrap();
    fs::create_dir_all(glob_repo.join("packages/a/e2e")).unwrap();
    fs::create_dir_all(glob_repo.join("src/nested/[slug]")).unwrap();
    fs::write(glob_repo.join("test-root.mjs"), "// root\n").unwrap();
    fs::write(glob_repo.join("packages/a/tests/unit.test.mjs"), "// ok\n").unwrap();
    fs::write(glob_repo.join("packages/a/e2e/heavy.test.mjs"), "// skip\n").unwrap();
    fs::write(
        glob_repo.join("src/nested/[slug]/exact.test.mjs"),
        "// exact\n",
    )
    .unwrap();
    fs::write(glob_repo.join("src/nested/readme.md"), "# doc\n").unwrap();

    assert_eq!(
        expand_test_glob(&glob_repo, "test-*.mjs"),
        vec!["test-root.mjs"]
    );
    assert_eq!(
        expand_test_glob(&glob_repo, "packages/**/tests/*.test.mjs"),
        vec!["packages/a/tests/unit.test.mjs"]
    );
    assert_eq!(
        expand_test_glob(&glob_repo, "src/**/exact.test.mjs"),
        vec!["src/nested/[slug]/exact.test.mjs"],
        "Exact filename after `**/` must match ONLY exact.test.mjs with raw disk brackets!"
    );

    // 5. Non-`node --test` ESM repo (Playwright/Jest with `"type": "module"`) must NOT synthesize `node --test` on StopGate!
    let jest_esm = sb.cache_dir.join("jest-esm-repo");
    fs::create_dir_all(jest_esm.join("tests")).unwrap();
    fs::write(
        jest_esm.join("package.json"),
        r#"{"name":"jest-esm","private":true,"type":"module","scripts":{"test":"jest"}}"#,
    )
    .unwrap();
    fs::write(jest_esm.join("tests/login.spec.ts"), "// jest spec\n").unwrap();
    let jest_stop_spec = compile_pipeline_with_mode(
        &jest_esm,
        &sb.muninn_home,
        None,
        IntentKind::Test,
        &["tests/login.spec.ts".to_string()],
        CompileMode::StopGate,
    );
    assert!(
        jest_stop_spec.dag_layers.is_empty(),
        "Jest/Playwright ESM repo without `node --test` must NOT synthesize `node --test`: {:?}",
        jest_stop_spec.dag_layers
    );

    // 6. Pure pytest + pure Go + `PORT=3001 next dev` preview synthesis
    let py_repo = sb.cache_dir.join("pure-pytest");
    fs::create_dir_all(&py_repo).unwrap();
    fs::write(py_repo.join("pytest.ini"), "[pytest]\n").unwrap();
    let py_spec = compile_pipeline(&py_repo, &sb.muninn_home, None, IntentKind::Test, &[]);
    assert_eq!(py_spec.dag_layers[0][0].program, "pytest");

    let go_repo = sb.cache_dir.join("pure-go");
    fs::create_dir_all(&go_repo).unwrap();
    fs::write(go_repo.join("go.mod"), "module example.com/app\ngo 1.22\n").unwrap();
    let go_spec = compile_pipeline(&go_repo, &sb.muninn_home, None, IntentKind::Test, &[]);
    assert_eq!(go_spec.dag_layers[0][0].program, "go");

    let env_prev_repo = sb.cache_dir.join("env-preview");
    fs::create_dir_all(&env_prev_repo).unwrap();
    fs::write(
        env_prev_repo.join("package.json"),
        r#"{"name":"env-prev","private":true,"scripts":{"dev":"PORT=3001 next dev"}}"#,
    )
    .unwrap();
    let prev_spec = compile_pipeline(
        &env_prev_repo,
        &sb.muninn_home,
        None,
        IntentKind::Preview,
        &[],
    );
    assert_eq!(prev_spec.dag_layers[0][0].program, "next");
    assert!(prev_spec.dag_layers[0][0]
        .env
        .contains(&("PORT".to_string(), "3001".to_string())));

    // 7. `GEMINI_KEY=AIza...` & `--env-file` blocked from memory; corrupt cortex file backed up instead of silent loss!
    let sec_home = sb.cache_dir.join("sec-home");
    fs::create_dir_all(&sec_home).unwrap();
    engine.observe_failure_and_fix(
        &sb.next_cf_app,
        &sec_home,
        &["node".into(), "run.mjs".into()],
        "missing key",
        &[
            "GEMINI_KEY=AIzaSyD99887766554433221100abcdef".into(),
            "node".into(),
            "--env-file=/Users/bob/.env.prod".into(),
            "run.mjs".into(),
        ],
    );
    assert!(
        CortexStore::load_global(&sec_home).is_empty(),
        "AIza / _KEY= / --env-file command must be completely blocked from global cortex!"
    );

    // Corrupt `cortex-v2.bin` backup check
    let corrupt_file = sec_home.join("cortex-v2.bin");
    fs::write(&corrupt_file, b"CORRUPT_NON_EMPTY_BYTES").unwrap();
    engine.observe_failure_and_fix(
        &sb.rust_ws,
        &sec_home,
        &["cargo".into(), "test".into()],
        "lock",
        &["cargo".into(), "test".into(), "--locked".into()],
    );
    let has_backup = fs::read_dir(&sec_home)
        .unwrap()
        .flatten()
        .any(|e| e.file_name().to_string_lossy().contains("corrupt."));
    assert!(
        has_backup,
        "Corrupt cortex-v2.bin must be backed up to `*.corrupt.<ts>` before recovery!"
    );
}
