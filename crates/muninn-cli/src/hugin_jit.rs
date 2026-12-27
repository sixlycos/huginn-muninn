#![forbid(unsafe_code)]

use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use anyhow::Result;
use muninn_polyglot::causal::CausalWorkspaceGraph;
use muninn_polyglot::fingerprint::{extract_fingerprint_cached, is_dangerous_side_effect_script};
use muninn_protocol::cortex::{
    has_complex_shell_syntax, shell_words_split, AtomPayload, AtomScope, ContextVector, IntentKind,
    LocalLexicon, MemoryAtom, MutationOp, PipelineSpec, SlotToken, StageSpec, TRAIT_ESLINT,
    TRAIT_GO, TRAIT_NEXTJS, TRAIT_NODE_TEST, TRAIT_PYTEST, TRAIT_PYTHON, TRAIT_PY_UNITTEST,
    TRAIT_RUST, TRAIT_TS, TRAIT_VITEST,
};
use muninn_recorder::git_store::discover_git_repo;

use crate::cortex::CortexStore;
use crate::eval_bench::{EvalEngine, ExecutionOutcome, SynthesizedOverview, SynthesizedStageView};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompileMode {
    Standard,
    /// Tight bounded Stop-hook mode: never expands an empty affected cone into a full-repo suite.
    StopGate,
}

#[derive(Debug, Clone)]
pub struct PipelineRunReport {
    pub spec: PipelineSpec,
    pub ok: bool,
    pub any_timed_out: bool,
    pub healed_stages: Vec<String>,
    pub elapsed_ms: u64,
    pub output_log: String,
}

pub fn compile_pipeline(
    ws_root: &Path,
    muninn_home: &Path,
    cache_dir: Option<&Path>,
    intent: IntentKind,
    changed_files: &[String],
) -> PipelineSpec {
    compile_pipeline_with_mode(
        ws_root,
        muninn_home,
        cache_dir,
        intent,
        changed_files,
        CompileMode::Standard,
    )
}

pub fn compile_pipeline_with_mode(
    ws_root: &Path,
    muninn_home: &Path,
    cache_dir: Option<&Path>,
    intent: IntentKind,
    changed_files: &[String],
    mode: CompileMode,
) -> PipelineSpec {
    let git_repo = discover_git_repo(ws_root);
    let effective_cache = cache_dir
        .map(Path::to_path_buf)
        .or_else(|| git_repo.as_ref().map(|r| r.common_git_dir.join("muninn")));
    let local_cortex_dir = git_repo
        .as_ref()
        .map(|r| r.common_git_dir.join("muninn"))
        .or_else(|| cache_dir.map(|d| d.join("local-cortex")));

    let (ctx, lexicon) = extract_fingerprint_cached(ws_root, effective_cache.as_deref());

    if !changed_files.is_empty() {
        if let Some(sub_spec) =
            try_compile_isolated_subproject(ws_root, intent, changed_files, &ctx, &lexicon)
        {
            return sub_spec;
        }
    }

    let sub_intents: Vec<IntentKind> = match intent {
        IntentKind::Auto => {
            if changed_files.is_empty() {
                vec![IntentKind::Test]
            } else {
                vec![IntentKind::Check, IntentKind::Test]
            }
        }
        IntentKind::ShipDry => vec![IntentKind::Check, IntentKind::Test],
        other => vec![other],
    };

    let mut dag_layers: Vec<Vec<StageSpec>> = Vec::new();
    for sub in sub_intents {
        let genes = CortexStore::recall_genes(muninn_home, local_cortex_dir.as_deref(), &ctx, sub);
        let mut sub_layers = build_base_layers_for_intent(
            ws_root,
            effective_cache.as_deref(),
            sub,
            changed_files,
            &ctx,
            &lexicon,
            mode,
        );
        apply_genes_to_layers(ws_root, sub, &mut sub_layers, &genes, &ctx, &lexicon);
        for layer in sub_layers {
            if !layer.is_empty() {
                dag_layers.push(layer);
            }
        }
    }

    PipelineSpec {
        intent,
        active_traits: ctx.traits,
        blocked_dangerous_scripts: lexicon.dangerous_scripts.clone(),
        dag_layers,
    }
}

fn try_compile_isolated_subproject(
    ws_root: &Path,
    intent: IntentKind,
    changed_files: &[String],
    ctx: &ContextVector,
    lexicon: &LocalLexicon,
) -> Option<PipelineSpec> {
    if (ctx.traits & TRAIT_RUST) == 0 || intent != IntentKind::Check {
        return None;
    }
    let first = changed_files.first()?;
    let parts: Vec<&str> = first.split('/').collect();
    if parts.len() < 3 {
        return None;
    }
    let sub_rel = format!("{}/{}", parts[0], parts[1]);
    let prefix = format!("{sub_rel}/");
    if !changed_files.iter().all(|f| f.starts_with(&prefix)) {
        return None;
    }
    let sub_dir = ws_root.join(&sub_rel);
    if !sub_dir.join("tsconfig.json").is_file() {
        return None;
    }
    let tsc_prog = if sub_dir.join("node_modules/.bin/tsc").is_file() {
        "./node_modules/.bin/tsc".to_string()
    } else {
        "tsc".to_string()
    };
    let stage = new_stage(
        format!("subproject:{sub_rel}:typecheck"),
        sub_dir,
        tsc_prog,
        vec!["--noEmit".to_string()],
        Vec::new(),
        15_000,
        true,
    );
    Some(PipelineSpec {
        intent,
        active_traits: ctx.traits,
        blocked_dangerous_scripts: lexicon.dangerous_scripts.clone(),
        dag_layers: vec![vec![stage]],
    })
}

fn new_stage(
    stage_id: String,
    cwd: PathBuf,
    program: String,
    args: Vec<String>,
    env: Vec<(String, String)>,
    idle_timeout_ms: u32,
    focus_output: bool,
) -> StageSpec {
    StageSpec {
        stage_id,
        cwd,
        program,
        args,
        env,
        idle_timeout_ms,
        focus_output,
        applied_genes: Vec::new(),
        speculative_genes: Vec::new(),
        fallback_args: None,
        fallback_env: None,
        optional_speculative: false,
    }
}

fn stage_from_script_segment(
    ws_root: &Path,
    stage_id: String,
    seg: &str,
    idle_timeout_ms: u32,
    focus_output: bool,
    expand_globs: bool,
) -> Option<StageSpec> {
    let trimmed = seg.trim();
    if trimmed.is_empty() {
        return None;
    }
    if has_complex_shell_syntax(trimmed) {
        #[cfg(windows)]
        let (sh_prog, sh_args) = (
            "cmd".to_string(),
            vec!["/C".to_string(), trimmed.to_string()],
        );
        #[cfg(not(windows))]
        let (sh_prog, sh_args) = (
            "sh".to_string(),
            vec!["-c".to_string(), trimmed.to_string()],
        );
        return Some(new_stage(
            stage_id,
            ws_root.to_path_buf(),
            sh_prog,
            sh_args,
            Vec::new(),
            idle_timeout_ms,
            focus_output,
        ));
    }

    let words = shell_words_split(trimmed);
    let mut env = Vec::new();
    let mut idx = 0;
    while idx < words.len() {
        let tok = words[idx].as_str();
        if tok == "env" {
            idx += 1;
            continue;
        }
        if let Some((k, v)) = tok.split_once('=') {
            if !k.is_empty()
                && !k.starts_with('-')
                && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            {
                env.push((k.to_string(), v.to_string()));
                idx += 1;
                continue;
            }
        }
        break;
    }
    if idx >= words.len() {
        return None;
    }
    let prog = words[idx].clone();
    let mut args = Vec::new();
    for tok in &words[idx + 1..] {
        if expand_globs && tok.contains('*') {
            let expanded = expand_test_glob(ws_root, tok);
            if expanded.is_empty() {
                args.push(tok.clone());
            } else {
                args.extend(expanded);
            }
        } else {
            args.push(tok.clone());
        }
    }
    Some(new_stage(
        stage_id,
        ws_root.to_path_buf(),
        prog,
        args,
        env,
        idle_timeout_ms,
        focus_output,
    ))
}

#[allow(clippy::too_many_arguments)]
fn build_base_layers_for_intent(
    ws_root: &Path,
    cache_dir: Option<&Path>,
    intent: IntentKind,
    changed_files: &[String],
    ctx: &ContextVector,
    lexicon: &LocalLexicon,
    mode: CompileMode,
) -> Vec<Vec<StageSpec>> {
    match intent {
        IntentKind::Check => {
            build_check_layers(ws_root, cache_dir, changed_files, ctx, lexicon, mode)
        }
        IntentKind::Build => build_build_layers(ws_root, ctx, lexicon),
        IntentKind::Preview => build_preview_layers(ws_root, lexicon),
        IntentKind::Test | IntentKind::Auto | IntentKind::ShipDry => {
            build_test_layers(ws_root, cache_dir, changed_files, ctx, lexicon, mode)
        }
    }
}

fn build_check_layers(
    ws_root: &Path,
    cache_dir: Option<&Path>,
    changed_files: &[String],
    ctx: &ContextVector,
    lexicon: &LocalLexicon,
    mode: CompileMode,
) -> Vec<Vec<StageSpec>> {
    let touch_rust = changed_files.is_empty()
        || changed_files
            .iter()
            .any(|f| f.ends_with(".rs") || f.ends_with("Cargo.toml") || f.ends_with("Cargo.lock"));
    let touch_go = changed_files.is_empty()
        || changed_files
            .iter()
            .any(|f| f.ends_with(".go") || f.ends_with("go.mod") || f.ends_with("go.sum"));
    let touch_js = changed_files.is_empty()
        || changed_files.iter().any(|f| {
            f.ends_with(".mjs")
                || f.ends_with(".cjs")
                || f.ends_with(".js")
                || f.ends_with(".ts")
                || f.ends_with(".tsx")
                || f.ends_with(".jsx")
        });

    let mut parallel = Vec::new();
    if (ctx.traits & TRAIT_RUST) != 0 && touch_rust {
        parallel.push(new_stage(
            "rust:check".to_string(),
            ws_root.to_path_buf(),
            "cargo".to_string(),
            vec!["check".to_string(), "--workspace".to_string()],
            Vec::new(),
            60_000,
            true,
        ));
    }
    if (ctx.traits & TRAIT_GO) != 0 && touch_go {
        parallel.push(new_stage(
            "go:vet".to_string(),
            ws_root.to_path_buf(),
            "go".to_string(),
            vec!["vet".to_string(), "./...".to_string()],
            Vec::new(),
            30_000,
            true,
        ));
    }
    if (ctx.traits & TRAIT_TS) != 0 && touch_js && ws_root.join("tsconfig.json").is_file() {
        let prog = if ws_root.join("node_modules/.bin/tsc").is_file() {
            "./node_modules/.bin/tsc".to_string()
        } else {
            "tsc".to_string()
        };
        parallel.push(new_stage(
            "ts:typecheck".to_string(),
            ws_root.to_path_buf(),
            prog,
            vec!["--noEmit".to_string()],
            Vec::new(),
            30_000,
            true,
        ));
    }
    if (ctx.traits & TRAIT_ESLINT) != 0 && touch_js {
        let prog = if ws_root.join("node_modules/.bin/eslint").is_file() {
            "./node_modules/.bin/eslint".to_string()
        } else {
            "eslint".to_string()
        };
        parallel.push(new_stage(
            "js:eslint".to_string(),
            ws_root.to_path_buf(),
            prog,
            vec![".".to_string()],
            Vec::new(),
            30_000,
            true,
        ));
    }
    if !parallel.is_empty() {
        return vec![parallel];
    }

    for check_key in ["check", "verify", "guard", "lint"] {
        if let Some((_, body)) = lexicon.script_entries.iter().find(|(k, _)| k == check_key) {
            if !is_dangerous_side_effect_script(check_key, body) {
                let mut seq_layers = Vec::new();
                for (idx, seg) in body.split("&&").enumerate() {
                    if let Some(st) = stage_from_script_segment(
                        ws_root,
                        format!("{check_key}:{idx}"),
                        seg,
                        30_000,
                        true,
                        true,
                    ) {
                        seq_layers.push(vec![st]);
                    }
                }
                if !seq_layers.is_empty() {
                    return seq_layers;
                }
            }
        }
    }

    build_test_layers(ws_root, cache_dir, changed_files, ctx, lexicon, mode)
}

fn build_build_layers(
    ws_root: &Path,
    ctx: &ContextVector,
    lexicon: &LocalLexicon,
) -> Vec<Vec<StageSpec>> {
    let mut layers = Vec::new();
    if let Some((_, body)) = lexicon.script_entries.iter().find(|(k, _)| k == "build") {
        if !is_dangerous_side_effect_script("build", body) {
            for (idx, seg) in body.split("&&").enumerate() {
                if let Some(st) = stage_from_script_segment(
                    ws_root,
                    format!("build:{idx}"),
                    seg,
                    120_000,
                    true,
                    false,
                ) {
                    layers.push(vec![st]);
                }
            }
            return layers;
        }
    }
    if (ctx.traits & TRAIT_RUST) != 0 {
        layers.push(vec![new_stage(
            "rust:build".to_string(),
            ws_root.to_path_buf(),
            "cargo".to_string(),
            vec!["build".to_string(), "--workspace".to_string()],
            Vec::new(),
            120_000,
            true,
        )]);
    }
    if (ctx.traits & TRAIT_GO) != 0 {
        layers.push(vec![new_stage(
            "go:build".to_string(),
            ws_root.to_path_buf(),
            "go".to_string(),
            vec!["build".to_string(), "./...".to_string()],
            Vec::new(),
            120_000,
            true,
        )]);
    }
    layers
}

fn build_preview_layers(ws_root: &Path, lexicon: &LocalLexicon) -> Vec<Vec<StageSpec>> {
    // Prefer `scripts/preview-local.mjs` when detected, otherwise parse raw `preview` / `dev` script
    // via `stage_from_script_segment` so `PORT=3001 next dev` and `&&` chains work seamlessly!
    if let Some(cmd) = &lexicon.preview_command {
        if cmd.len() >= 2 && cmd[0] == "node" && cmd[1].contains("preview-local") {
            return vec![vec![new_stage(
                "preview:server".to_string(),
                ws_root.to_path_buf(),
                cmd[0].clone(),
                cmd[1..].to_vec(),
                Vec::new(),
                0,
                false,
            )]];
        }
    }
    for key in ["preview", "dev"] {
        if let Some((_, raw_body)) = lexicon.script_entries.iter().find(|(k, _)| k == key) {
            let mut layers = Vec::new();
            for (idx, seg) in raw_body.split("&&").enumerate() {
                if let Some(st) = stage_from_script_segment(
                    ws_root,
                    format!("preview:{idx}"),
                    seg,
                    0,
                    false,
                    false,
                ) {
                    layers.push(vec![st]);
                }
            }
            if !layers.is_empty() {
                return layers;
            }
        }
    }
    if let Some(cmd) = &lexicon.preview_command {
        if let Some(st) = stage_from_script_segment(
            ws_root,
            "preview:server".to_string(),
            &cmd.join(" "),
            0,
            false,
            false,
        ) {
            return vec![vec![st]];
        }
    }
    Vec::new()
}

fn build_test_layers(
    ws_root: &Path,
    cache_dir: Option<&Path>,
    changed_files: &[String],
    ctx: &ContextVector,
    lexicon: &LocalLexicon,
    mode: CompileMode,
) -> Vec<Vec<StageSpec>> {
    let mut layers: Vec<Vec<StageSpec>> = Vec::new();

    // 1. Always preserve ordered pre-test guard scripts (`released-data.mjs` -> `leak-guard.mjs`, `verify-repo.py`)
    for (idx, guard_cmd) in lexicon.guard_commands.iter().enumerate() {
        if let Some((prog, rest)) = guard_cmd.split_first() {
            layers.push(vec![new_stage(
                format!("guard:{idx}"),
                ws_root.to_path_buf(),
                prog.clone(),
                rest.to_vec(),
                Vec::new(),
                15_000,
                true,
            )]);
        }
    }

    let touch_rust = changed_files.is_empty()
        || changed_files
            .iter()
            .any(|f| f.ends_with(".rs") || f.ends_with("Cargo.toml") || f.ends_with("Cargo.lock"));

    // 2. Rust workspace test synthesis + single integration test narrowing (only when Rust files are touched!)
    if (ctx.traits & TRAIT_RUST) != 0 && touch_rust {
        if let Some(narrow_stage) = try_narrow_rust_test(ws_root, changed_files) {
            layers.push(vec![narrow_stage]);
        } else if mode == CompileMode::StopGate {
            // In StopGate mode, never trigger a full 60s workspace test build when no single test target narrowed;
            // run fast package check only if `.rs` or `Cargo.toml` changed.
            layers.push(vec![new_stage(
                "rust:stop_check".to_string(),
                ws_root.to_path_buf(),
                "cargo".to_string(),
                vec!["check".to_string(), "--workspace".to_string()],
                Vec::new(),
                4_000,
                true,
            )]);
        } else {
            layers.push(vec![new_stage(
                "rust:test".to_string(),
                ws_root.to_path_buf(),
                "cargo".to_string(),
                vec!["test".to_string(), "--workspace".to_string()],
                Vec::new(),
                120_000,
                true,
            )]);
        }
        if changed_files.is_empty() {
            return layers;
        }
    }

    // 3. Locale-only edit fast path: run localization parity test directly
    if !changed_files.is_empty() && changed_files.iter().all(|f| is_locale_rel_path(f)) {
        if let Some(loc_test) = find_localization_test_file(ws_root, lexicon) {
            layers.push(vec![new_stage(
                "i18n:parity".to_string(),
                ws_root.to_path_buf(),
                "node".to_string(),
                vec!["--test".to_string(), escape_node_test_brackets(&loc_test)],
                Vec::new(),
                10_000,
                true,
            )]);
            return layers;
        } else if mode == CompileMode::StopGate {
            return layers;
        }
    }

    let touch_py = changed_files.is_empty()
        || changed_files.iter().any(|f| {
            f.ends_with(".py") || f.ends_with("pyproject.toml") || f.ends_with("pytest.ini")
        });
    let touch_go = changed_files.is_empty()
        || changed_files
            .iter()
            .any(|f| f.ends_with(".go") || f.ends_with("go.mod") || f.ends_with("go.sum"));
    let touch_js = changed_files.is_empty()
        || changed_files.iter().any(|f| {
            f.ends_with(".mjs")
                || f.ends_with(".cjs")
                || f.ends_with(".js")
                || f.ends_with(".ts")
                || f.ends_with(".tsx")
                || f.ends_with(".jsx")
                || is_locale_rel_path(f)
        });

    let mut parallel_tests = Vec::new();

    // 4. Python unittest / pytest stages
    if (ctx.traits & TRAIT_PYTHON) != 0 && touch_py {
        if (ctx.traits & TRAIT_PY_UNITTEST) != 0 {
            if let Some(py_args) = extract_python_unittest_args(lexicon) {
                parallel_tests.push(new_stage(
                    "python:unittest".to_string(),
                    ws_root.to_path_buf(),
                    "python3".to_string(),
                    py_args,
                    Vec::new(),
                    30_000,
                    true,
                ));
            }
        } else if (ctx.traits & TRAIT_PYTEST) != 0 {
            parallel_tests.push(new_stage(
                "python:pytest".to_string(),
                ws_root.to_path_buf(),
                "pytest".to_string(),
                vec!["-q".to_string()],
                Vec::new(),
                30_000,
                true,
            ));
        }
    }

    // 4b. Go test stage
    if (ctx.traits & TRAIT_GO) != 0 && touch_go {
        parallel_tests.push(new_stage(
            "go:test".to_string(),
            ws_root.to_path_buf(),
            "go".to_string(),
            vec!["test".to_string(), "./...".to_string()],
            Vec::new(),
            30_000,
            true,
        ));
    }

    // 5. Vitest runner
    if (ctx.traits & TRAIT_VITEST) != 0 && touch_js {
        let prog = if ws_root.join("node_modules/.bin/vitest").is_file() {
            "./node_modules/.bin/vitest".to_string()
        } else {
            "vitest".to_string()
        };
        let selected = select_affected_js_tests(ws_root, cache_dir, changed_files, lexicon, false);
        if !(mode == CompileMode::StopGate && !changed_files.is_empty() && selected.is_empty()) {
            let mut v_args = vec!["run".to_string()];
            v_args.extend(selected);
            parallel_tests.push(new_stage(
                "js:vitest".to_string(),
                ws_root.to_path_buf(),
                prog,
                v_args,
                Vec::new(),
                15_000,
                true,
            ));
        }
    } else if (ctx.traits & TRAIT_NODE_TEST) != 0 && touch_js {
        // 6. Native `node --test` / `node --import tsx --test`
        let NodeTestInventory {
            base_env,
            base_flags,
            files: all_configured_tests,
            had_bare_node_test,
        } = collect_node_test_inventory(ws_root, lexicon);
        let target_tests = if changed_files.is_empty() {
            all_configured_tests.clone()
        } else {
            let narrowed =
                select_affected_js_tests(ws_root, cache_dir, changed_files, lexicon, true);
            if !narrowed.is_empty() {
                narrowed
            } else if mode == CompileMode::StopGate {
                // In StopGate mode, never expand an empty affected cone into a large full-repo suite
                if all_configured_tests.len() <= 6 {
                    all_configured_tests.clone()
                } else {
                    Vec::new()
                }
            } else {
                all_configured_tests.clone()
            }
        };

        if !target_tests.is_empty()
            || (had_bare_node_test && (changed_files.is_empty() || mode != CompileMode::StopGate))
        {
            let has_integration = target_tests.iter().any(|t| is_integration_test_path(t));
            let mut args = base_flags;
            if has_integration {
                args.retain(|a| !a.starts_with("--test-concurrency"));
                args.push("--test-concurrency=1".to_string());
            }
            args.extend(target_tests);
            parallel_tests.push(new_stage(
                "js:node_test".to_string(),
                ws_root.to_path_buf(),
                "node".to_string(),
                args,
                base_env,
                30_000,
                true,
            ));
        }
    }

    if !parallel_tests.is_empty() {
        layers.push(parallel_tests);
    }
    layers
}

fn try_narrow_rust_test(ws_root: &Path, changed_files: &[String]) -> Option<StageSpec> {
    if changed_files.len() != 1 {
        return None;
    }
    let rel = &changed_files[0];
    if !rel.ends_with(".rs") {
        return None;
    }
    let path = Path::new(rel);
    let stem = path.file_stem()?.to_string_lossy().to_string();
    let parent = path.parent()?;
    if parent.file_name().is_some_and(|n| n == "tests") {
        let crate_dir = parent.parent()?;
        let cargo_toml = ws_root.join(crate_dir).join("Cargo.toml");
        let pkg_name = fs::read_to_string(cargo_toml).ok().and_then(|raw| {
            toml::from_str::<toml::Value>(&raw)
                .ok()?
                .get("package")?
                .get("name")?
                .as_str()
                .map(str::to_string)
        })?;
        return Some(new_stage(
            format!("rust:test:{pkg_name}:{stem}"),
            ws_root.to_path_buf(),
            "cargo".to_string(),
            vec![
                "test".to_string(),
                "-p".to_string(),
                pkg_name,
                "--test".to_string(),
                stem,
            ],
            Vec::new(),
            60_000,
            true,
        ));
    }
    None
}

struct NodeTestInventory {
    base_env: Vec<(String, String)>,
    base_flags: Vec<String>,
    files: Vec<String>,
    had_bare_node_test: bool,
}

fn collect_node_test_inventory(ws_root: &Path, lexicon: &LocalLexicon) -> NodeTestInventory {
    let mut base_env: Vec<(String, String)> = Vec::new();
    let mut loader_flags = Vec::new();
    let mut runner_flags = vec!["--test".to_string()];
    let mut files = BTreeSet::new();
    let mut had_bare_node_test = false;

    for (sname, sbody) in &lexicon.script_entries {
        if !(sname == "test" || sname.starts_with("test:")) || sname.ends_with(":db") {
            continue;
        }
        for seg in sbody.split("&&") {
            let words = shell_words_split(seg);
            let mut seg_env = Vec::new();
            let mut prog_idx = 0usize;
            while prog_idx < words.len() {
                let tok = words[prog_idx].as_str();
                if tok == "env" {
                    prog_idx += 1;
                    continue;
                }
                if let Some((k, v)) = tok.split_once('=') {
                    if !k.is_empty()
                        && !k.starts_with('-')
                        && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                    {
                        seg_env.push((k.to_string(), v.to_string()));
                        prog_idx += 1;
                        continue;
                    }
                }
                break;
            }
            if words.get(prog_idx).map(|s| normalize_prog(s)) != Some("node")
                || !words[prog_idx + 1..].iter().any(|w| w == "--test")
            {
                continue;
            }
            for (ek, ev) in seg_env {
                if !base_env.iter().any(|(k, _)| k == &ek) {
                    base_env.push((ek, ev));
                }
            }
            let mut idx = prog_idx + 1;
            let mut saw_positional = false;
            while idx < words.len() {
                let w = words[idx].as_str();
                if w == "--test" {
                    idx += 1;
                } else if w == "--import" && idx + 1 < words.len() {
                    if !loader_flags.contains(&"--import".to_string()) {
                        loader_flags.push("--import".to_string());
                        loader_flags.push(words[idx + 1].clone());
                    }
                    idx += 2;
                } else if w.starts_with("--test-concurrency=") {
                    if !runner_flags
                        .iter()
                        .any(|f| f.starts_with("--test-concurrency="))
                    {
                        runner_flags.push(w.to_string());
                    }
                    idx += 1;
                } else if w.starts_with('-') {
                    idx += 1;
                } else {
                    saw_positional = true;
                    for expanded in expand_test_glob(ws_root, w) {
                        files.insert(escape_node_test_brackets(&expanded));
                    }
                    idx += 1;
                }
            }
            if !saw_positional {
                had_bare_node_test = true;
            }
        }
    }
    loader_flags.extend(runner_flags);
    NodeTestInventory {
        base_env,
        base_flags: loader_flags,
        files: files.into_iter().collect(),
        had_bare_node_test,
    }
}

fn select_affected_js_tests(
    ws_root: &Path,
    cache_dir: Option<&Path>,
    changed_files: &[String],
    lexicon: &LocalLexicon,
    for_node_test: bool,
) -> Vec<String> {
    if changed_files.is_empty() {
        return Vec::new();
    }
    let fmt_target = |disk_rel: &str| -> String {
        if for_node_test {
            escape_node_test_brackets(disk_rel)
        } else {
            unescape_picomatch_brackets(disk_rel)
        }
    };
    let mut selected = BTreeSet::new();

    for f in changed_files {
        let disk_rel = unescape_picomatch_brackets(f);
        if is_js_test_path(&disk_rel) && ws_root.join(&disk_rel).is_file() {
            selected.insert(fmt_target(&disk_rel));
        }
    }
    if !selected.is_empty() {
        return selected.into_iter().collect();
    }

    let per_repo_cache = cache_dir.map(|d| {
        let key = blake3::hash(ws_root.to_string_lossy().as_bytes()).to_hex();
        d.join(format!("causal-{}", &key[..16]))
    });
    let graph = CausalWorkspaceGraph::load_or_refresh(ws_root, per_repo_cache.as_deref());
    let cone = graph.transitive_affected_files(changed_files);
    for f in &cone {
        if is_js_test_path(f) && ws_root.join(f).is_file() {
            selected.insert(fmt_target(f));
        }
    }

    if selected.is_empty() {
        let inventory = collect_node_test_inventory(ws_root, lexicon).files;
        for changed in changed_files {
            // Only stem-match real JS/TS source files, never `.md` / docs!
            if !matches!(
                Path::new(changed).extension().and_then(|e| e.to_str()),
                Some("js" | "mjs" | "cjs" | "ts" | "tsx" | "jsx")
            ) {
                continue;
            }
            if let Some(stem) = Path::new(changed).file_stem().map(|s| s.to_string_lossy()) {
                for cand in &inventory {
                    let disk_cand = unescape_picomatch_brackets(cand);
                    if disk_cand.contains(stem.as_ref()) {
                        selected.insert(fmt_target(&disk_cand));
                    }
                }
            }
        }
    }

    selected.into_iter().collect()
}

fn unescape_picomatch_brackets(p: &str) -> String {
    p.replace("[[]", "[").replace("[]]", "]")
}

fn escape_node_test_brackets(p: &str) -> String {
    if p.contains('[') && !p.contains("[[]") {
        let mut out = String::with_capacity(p.len() + 4);
        for ch in p.chars() {
            match ch {
                '[' => out.push_str("[[]"),
                ']' => out.push_str("[]]"),
                _ => out.push(ch),
            }
        }
        out
    } else {
        p.to_string()
    }
}

fn match_wildcard_filename(name: &str, pat: &str) -> bool {
    if let Some((prefix, suffix)) = pat.split_once('*') {
        name.len() >= prefix.len() + suffix.len()
            && name.starts_with(prefix)
            && name.ends_with(suffix)
    } else {
        name == pat
    }
}

/// Expand workspace-relative glob patterns to real disk-relative file paths
/// (without runner-specific `[[]id[]]` escaping so ESLint/Python/Vitest receive valid filesystem paths).
pub fn expand_test_glob(ws_root: &Path, pattern: &str) -> Vec<String> {
    let clean = pattern.trim_matches(['\'', '"']);
    if !clean.contains('*') {
        let disk_rel = unescape_picomatch_brackets(clean);
        return if ws_root.join(&disk_rel).is_file() {
            vec![disk_rel]
        } else {
            Vec::new()
        };
    }

    // Support recursive `**` globs (e.g. `src/**/*.test.ts`, `packages/**/tests/*.test.mjs`, `src/**/exact.mjs`)
    if let Some((base_prefix, rest_pat)) = clean.split_once("**/") {
        let base_rel = base_prefix.trim_end_matches('/');
        let start_dir = if base_rel.is_empty() {
            ws_root.to_path_buf()
        } else {
            ws_root.join(base_rel)
        };
        let (req_subdir_suffix, file_pat) = match rest_pat.rsplit_once('/') {
            Some((sub, fp)) => (Some(sub.trim_matches('/')), fp),
            None => (None, rest_pat),
        };
        let mut matches = Vec::new();
        let mut budget = 4000usize;
        walk_recursive_glob(
            ws_root,
            &start_dir,
            req_subdir_suffix,
            file_pat,
            &mut budget,
            &mut matches,
        );
        matches.sort();
        return matches;
    }

    let (dir_rel, file_pat) = match clean.rsplit_once('/') {
        Some((d, fp)) => (d, fp),
        None => ("", clean),
    };
    let scan_dir = if dir_rel.is_empty() {
        ws_root.to_path_buf()
    } else {
        ws_root.join(dir_rel)
    };
    let mut matches = Vec::new();
    if let Ok(rd) = fs::read_dir(scan_dir) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if match_wildcard_filename(&name, file_pat) && e.path().is_file() {
                if dir_rel.is_empty() {
                    matches.push(name);
                } else {
                    matches.push(format!("{dir_rel}/{name}"));
                }
            }
        }
    }
    matches.sort();
    matches
}

fn walk_recursive_glob(
    ws_root: &Path,
    cur: &Path,
    req_subdir_suffix: Option<&str>,
    file_pat: &str,
    budget: &mut usize,
    out: &mut Vec<String>,
) {
    if *budget == 0 || !cur.is_dir() {
        return;
    }
    let Ok(rd) = fs::read_dir(cur) else {
        return;
    };
    for e in rd.flatten() {
        if *budget == 0 {
            break;
        }
        *budget = budget.saturating_sub(1);
        let name = e.file_name().to_string_lossy().to_string();
        if name.starts_with('.')
            || matches!(name.as_str(), "node_modules" | "target" | "dist" | "build")
        {
            continue;
        }
        let p = e.path();
        if p.is_dir() {
            walk_recursive_glob(ws_root, &p, req_subdir_suffix, file_pat, budget, out);
        } else if p.is_file() && match_wildcard_filename(&name, file_pat) {
            if let Ok(rel) = p.strip_prefix(ws_root) {
                let norm = rel.to_string_lossy().replace('\\', "/");
                if let Some(sub) = req_subdir_suffix {
                    let parent_norm = norm.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
                    if !(parent_norm == sub || parent_norm.ends_with(&format!("/{sub}"))) {
                        continue;
                    }
                }
                out.push(norm);
            }
        }
    }
}

fn extract_python_unittest_args(lexicon: &LocalLexicon) -> Option<Vec<String>> {
    for (sname, sbody) in &lexicon.script_entries {
        if sname == "test" {
            for seg in sbody.split("&&") {
                let words = shell_words_split(seg);
                if words.first().is_some_and(|p| p.starts_with("python"))
                    && words.iter().any(|w| w == "unittest")
                {
                    return Some(words[1..].to_vec());
                }
            }
        }
    }
    None
}

fn find_localization_test_file(ws_root: &Path, lexicon: &LocalLexicon) -> Option<String> {
    for candidate in [
        "tests/localization.test.mjs",
        "tests/localization.test.ts",
        "scripts/test-localization.mjs",
    ] {
        if ws_root.join(candidate).is_file() {
            return Some(candidate.to_string());
        }
    }
    let inv = collect_node_test_inventory(ws_root, lexicon).files;
    inv.into_iter()
        .find(|f| f.contains("localiz") || f.contains("locale"))
}

fn is_locale_rel_path(rel: &str) -> bool {
    rel.starts_with("locales/") || rel.starts_with("messages/") || rel.starts_with("i18n/")
}

fn is_js_test_path(rel: &str) -> bool {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    (name.ends_with(".mjs")
        || name.ends_with(".js")
        || name.ends_with(".ts")
        || name.ends_with(".tsx"))
        && (name.contains(".test.") || name.contains(".spec.") || name.starts_with("test-"))
}

fn is_integration_test_path(rel: &str) -> bool {
    rel.contains(".integration.test.")
        || rel.contains(".integration.spec.")
        || rel.contains(".db.test.")
}

fn is_guard_stage(st: &StageSpec) -> bool {
    st.stage_id.starts_with("guard:")
}

fn apply_genes_to_layers(
    _ws_root: &Path,
    intent: IntentKind,
    layers: &mut Vec<Vec<StageSpec>>,
    genes: &[MemoryAtom],
    ctx: &ContextVector,
    lexicon: &LocalLexicon,
) {
    let mut pre_stages = Vec::new();
    let mut overridden_stages: HashSet<String> = HashSet::new();

    // Two-phase application:
    // Phase 1 applies all verified/pinned/local genes (`Pinned`, `LocalOnly`, `GlobalVerified`) FIRST;
    // Phase 2 snapshots `fallback_args` / `fallback_env` AFTER Phase 1 and attaches at most 1 highest-ranked
    // `GlobalCandidate` speculative gene per stage so rollback never wipes verified genes or blames innocent bystanders!
    let ordered: Vec<&MemoryAtom> = genes
        .iter()
        .filter(|a| a.scope != AtomScope::GlobalCandidate)
        .chain(
            genes
                .iter()
                .filter(|a| a.scope == AtomScope::GlobalCandidate),
        )
        .collect();

    for atom in ordered {
        let AtomPayload::PipelineGene(ref op) = atom.payload else {
            continue;
        };
        let is_speculative = atom.scope == AtomScope::GlobalCandidate;

        match op {
            MutationOp::InjectPreStage {
                intent: op_intent,
                program,
                args,
            } if *op_intent == intent => {
                let bound_args = bind_slot_tokens(args, lexicon);
                if !pre_stages
                    .iter()
                    .any(|s: &StageSpec| s.program == *program && s.args == bound_args)
                {
                    let cwd = layers
                        .first()
                        .and_then(|l| l.first())
                        .map(|s| s.cwd.clone())
                        .unwrap_or_else(|| PathBuf::from("."));
                    let mut st = new_stage(
                        format!("gene:pre:{program}"),
                        cwd,
                        program.clone(),
                        bound_args,
                        Vec::new(),
                        20_000,
                        true,
                    );
                    st.applied_genes.push(atom.id);
                    if is_speculative {
                        st.speculative_genes.push(atom.id);
                        st.optional_speculative = true;
                    }
                    pre_stages.push(st);
                }
            }

            MutationOp::OverrideCommand {
                intent: op_intent,
                program,
                args,
            } if *op_intent == intent => {
                let bound_args = bind_slot_tokens(args, lexicon);
                if bound_args.is_empty() {
                    continue;
                }
                for layer in layers.iter_mut() {
                    for st in layer.iter_mut() {
                        if is_guard_stage(st) || overridden_stages.contains(&st.stage_id) {
                            continue;
                        }
                        if is_speculative && !st.speculative_genes.is_empty() {
                            continue;
                        }
                        if normalize_prog(&st.program) == normalize_prog(program) {
                            if is_speculative {
                                if st.fallback_args.is_none() {
                                    st.fallback_args = Some(st.args.clone());
                                }
                                st.speculative_genes.push(atom.id);
                            }
                            st.args = bound_args.clone();
                            st.applied_genes.push(atom.id);
                            overridden_stages.insert(st.stage_id.clone());
                        }
                    }
                }
            }

            MutationOp::SetEnv { tool, key, value } => {
                for layer in layers.iter_mut() {
                    for st in layer.iter_mut() {
                        if is_guard_stage(st) {
                            continue;
                        }
                        if is_speculative && !st.speculative_genes.is_empty() {
                            continue;
                        }
                        if stage_matches_tool_for_env(st, tool, intent, ctx)
                            && !st.env.iter().any(|(k, _)| k == key)
                        {
                            if is_speculative {
                                if st.fallback_env.is_none() {
                                    st.fallback_env = Some(st.env.clone());
                                }
                                st.speculative_genes.push(atom.id);
                            }
                            st.env.push((key.clone(), value.clone()));
                            st.applied_genes.push(atom.id);
                        }
                    }
                }
            }

            MutationOp::PatchArgs {
                tool,
                add,
                remove,
                integration_only,
            } => {
                let bound_add = bind_slot_tokens(add, lexicon);
                for layer in layers.iter_mut() {
                    for st in layer.iter_mut() {
                        if is_guard_stage(st) || !stage_matches_tool_for_args(st, tool) {
                            continue;
                        }
                        if is_speculative && !st.speculative_genes.is_empty() {
                            continue;
                        }
                        let st_has_integration =
                            st.args.iter().any(|a| is_integration_test_path(a));
                        if *integration_only != st_has_integration {
                            continue;
                        }
                        if is_speculative {
                            if st.fallback_args.is_none() {
                                st.fallback_args = Some(st.args.clone());
                            }
                            st.speculative_genes.push(atom.id);
                        }
                        st.args.retain(|existing| !remove.contains(existing));
                        insert_flags_before_targets(&mut st.args, &bound_add);
                        st.applied_genes.push(atom.id);
                    }
                }
            }

            _ => {}
        }
    }

    if !pre_stages.is_empty() {
        layers.insert(0, pre_stages);
    }
}

fn bind_slot_tokens(tokens: &[SlotToken], lexicon: &LocalLexicon) -> Vec<String> {
    let mut out = Vec::new();
    for tok in tokens {
        match tok {
            SlotToken::Lit(s) => out.push(s.clone()),
            SlotToken::LocalBin(kind) if kind == "preview-entry" => {
                if let Some(prev) = &lexicon.preview_command {
                    if prev.len() >= 2 {
                        out.extend(prev[1..].iter().cloned());
                    }
                }
            }
            SlotToken::ZonePkgName => {
                if let Some(pkg) = lexicon.package_names.first() {
                    out.push(pkg.clone());
                }
            }
            SlotToken::ZoneRelRoot => out.push(".".to_string()),
            SlotToken::AffectedTargets | SlotToken::LocalBin(_) => {}
        }
    }
    out
}

fn insert_flags_before_targets(args: &mut Vec<String>, add: &[String]) {
    let mut to_insert = Vec::new();
    for tok in add {
        if !args.contains(tok) {
            if let Some((prefix, _)) = tok.split_once('=') {
                if prefix.starts_with("--") {
                    let key_eq = format!("{prefix}=");
                    args.retain(|a| !a.starts_with(&key_eq));
                }
            }
            to_insert.push(tok.clone());
        }
    }
    if to_insert.is_empty() {
        return;
    }
    let pos = args
        .iter()
        .position(|a| {
            a == "--"
                || ((a.contains('/')
                    || a.ends_with(".mjs")
                    || a.ends_with(".cjs")
                    || a.ends_with(".js")
                    || a.ends_with(".ts")
                    || a.ends_with(".tsx")
                    || a.ends_with(".jsx")
                    || a.ends_with(".py")
                    || a.ends_with(".rs")
                    || a.ends_with(".go"))
                    && !a.starts_with('-'))
        })
        .unwrap_or(args.len());
    args.splice(pos..pos, to_insert);
}

fn normalize_prog(p: &str) -> &str {
    let base = p.rsplit(['/', '\\']).next().unwrap_or(p);
    base.strip_suffix(".exe")
        .or_else(|| base.strip_suffix(".cmd"))
        .unwrap_or(base)
}

fn stage_matches_tool_for_args(st: &StageSpec, tool: &str) -> bool {
    let prog = normalize_prog(&st.program);
    if prog == tool {
        if tool == "node" {
            return st.args.iter().any(|a| a == "--test");
        }
        if matches!(tool, "python" | "python3") {
            return st.args.iter().any(|a| a == "unittest");
        }
        return true;
    }
    false
}

fn stage_matches_tool_for_env(
    st: &StageSpec,
    tool: &str,
    intent: IntentKind,
    ctx: &ContextVector,
) -> bool {
    let prog = normalize_prog(&st.program);
    if prog == tool {
        return true;
    }
    if intent == IntentKind::Build
        && tool == "next"
        && (ctx.traits & TRAIT_NEXTJS) != 0
        && matches!(
            prog,
            "next" | "node" | "tsx" | "npm" | "pnpm" | "yarn" | "bun"
        )
    {
        return true;
    }
    if matches!(tool, "python" | "python3") && matches!(prog, "python" | "python3") {
        return true;
    }
    false
}

/// Execute a compiled `PipelineSpec` with concurrent pipe-draining (zero 64KB deadlock),
/// true idle-silence detection, and `<100ms` speculative rollback across args/env/pre-stages.
pub fn execute_pipeline(
    ws_root: &Path,
    muninn_home: &Path,
    cache_dir: Option<&Path>,
    spec: &PipelineSpec,
    injected_poison_flag: Option<(&str, &str)>,
) -> PipelineRunReport {
    let t0 = Instant::now();
    let git_repo = discover_git_repo(ws_root);
    let effective_cache = cache_dir
        .map(Path::to_path_buf)
        .or_else(|| git_repo.as_ref().map(|r| r.common_git_dir.join("muninn")));
    let local_cortex_dir = git_repo
        .as_ref()
        .map(|r| r.common_git_dir.join("muninn"))
        .filter(|d| cache_dir.is_none() || d.join("local-cortex-v2.bin").is_file())
        .or_else(|| cache_dir.map(|d| d.join("local-cortex")));

    let (ctx, lexicon) = extract_fingerprint_cached(ws_root, effective_cache.as_deref());
    let mut healed_stages = Vec::new();
    let mut combined_log = String::new();
    let mut any_timed_out = false;

    for layer in &spec.dag_layers {
        let outcomes: Vec<(String, bool, bool, bool, String)> = std::thread::scope(|s| {
            let handles: Vec<_> = layer
                .iter()
                .map(|stage| {
                    let ctx_ref = &ctx;
                    let lex_ref = &lexicon;
                    let ldir_ref = local_cortex_dir.as_deref();
                    s.spawn(move || {
                        execute_single_stage(
                            stage,
                            muninn_home,
                            ldir_ref,
                            ctx_ref,
                            lex_ref,
                            injected_poison_flag,
                        )
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| {
                    h.join().unwrap_or_else(|_| {
                        (
                            "panic".to_string(),
                            false,
                            false,
                            false,
                            "stage thread panicked\n".to_string(),
                        )
                    })
                })
                .collect()
        });

        let mut layer_failed = false;
        for (stage_id, ok, healed, timed_out, log) in outcomes {
            combined_log.push_str(&log);
            if timed_out {
                any_timed_out = true;
            }
            if healed {
                healed_stages.push(stage_id);
            }
            if !ok {
                layer_failed = true;
            }
        }
        if layer_failed {
            return PipelineRunReport {
                spec: spec.clone(),
                ok: false,
                any_timed_out,
                healed_stages,
                elapsed_ms: t0.elapsed().as_millis() as u64,
                output_log: combined_log,
            };
        }
    }

    PipelineRunReport {
        spec: spec.clone(),
        ok: true,
        any_timed_out,
        healed_stages,
        elapsed_ms: t0.elapsed().as_millis() as u64,
        output_log: combined_log,
    }
}

fn execute_single_stage(
    stage: &StageSpec,
    muninn_home: &Path,
    local_dir: Option<&Path>,
    ctx: &ContextVector,
    lexicon: &LocalLexicon,
    injected_poison_flag: Option<(&str, &str)>,
) -> (String, bool, bool, bool, String) {
    let base_clean_args = stage
        .fallback_args
        .clone()
        .unwrap_or_else(|| stage.args.clone());
    let base_clean_env = stage
        .fallback_env
        .clone()
        .unwrap_or_else(|| stage.env.clone());

    let mut run_args = stage.args.clone();
    let mut has_poison = false;
    if let Some((ptool, pflag)) = injected_poison_flag {
        if (normalize_prog(&stage.program) == ptool
            && (ptool != "node" || stage.args.iter().any(|a| a == "--test")))
            || (ptool == "vitest" && stage.program.contains("vitest"))
        {
            insert_flags_before_targets(&mut run_args, &[pflag.to_string()]);
            has_poison = true;
        }
    }

    let first = run_stage_process(
        &stage.cwd,
        &stage.program,
        &run_args,
        &stage.env,
        stage.idle_timeout_ms,
    );

    if first.timed_out
        && normalize_prog(&stage.program) == "vitest"
        && !run_args.iter().any(|a| a == "run")
    {
        let mut fixed_args = base_clean_args.clone();
        fixed_args.insert(0, "run".to_string());
        let retry = run_stage_process(&stage.cwd, &stage.program, &fixed_args, &stage.env, 15_000);
        if retry.ok {
            let mut fail_vec = vec!["vitest".to_string()];
            fail_vec.extend(stage.args.clone());
            let mut fix_vec = vec!["vitest".to_string()];
            fix_vec.extend(fixed_args);
            CortexStore::observe_transition(
                muninn_home,
                local_dir,
                ctx,
                lexicon,
                &fail_vec,
                "TIMEOUT: watch mode stalled",
                &fix_vec,
            );
            return (stage.stage_id.clone(), true, true, false, retry.output);
        }
    }

    if first.ok {
        CortexStore::record_gene_success(
            muninn_home,
            local_dir,
            &stage.applied_genes,
            ctx,
            first.elapsed_ms as u32,
        );
        return (stage.stage_id.clone(), true, false, false, first.output);
    }

    // If this entire pre-stage was speculative (`optional_speculative`) and failed (e.g. missing CLI),
    // skip it cleanly and quarantine only its `speculative_genes`!
    if stage.optional_speculative && !stage.speculative_genes.is_empty() {
        CortexStore::record_gene_rollback(muninn_home, local_dir, &stage.speculative_genes, ctx);
        return (stage.stage_id.clone(), true, true, false, first.output);
    }

    let can_fallback = has_poison || run_args != base_clean_args || stage.env != base_clean_env;
    if can_fallback {
        let mut fallback = base_clean_args;
        if first.output.contains("SQLITE_BUSY")
            || fallback.iter().any(|a| is_integration_test_path(a))
        {
            fallback.retain(|a| !a.starts_with("--test-concurrency"));
            if normalize_prog(&stage.program) == "node" {
                insert_flags_before_targets(&mut fallback, &["--test-concurrency=1".to_string()]);
            }
        }
        let second = run_stage_process(
            &stage.cwd,
            &stage.program,
            &fallback,
            &base_clean_env,
            stage.idle_timeout_ms.max(15_000),
        );
        if second.ok {
            if !has_poison && !stage.speculative_genes.is_empty() {
                CortexStore::record_gene_rollback(
                    muninn_home,
                    local_dir,
                    &stage.speculative_genes,
                    ctx,
                );
            }
            return (stage.stage_id.clone(), true, true, false, second.output);
        }
    }

    (
        stage.stage_id.clone(),
        false,
        false,
        first.timed_out,
        first.output,
    )
}

struct StageProcOutcome {
    ok: bool,
    timed_out: bool,
    elapsed_ms: u64,
    output: String,
}

fn kill_stage_process_group(child_pid: u32) {
    #[cfg(unix)]
    {
        let neg_pgid = format!("-{child_pid}");
        let _ = Command::new("kill")
            .args(["-9", "--", &neg_pgid])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(windows)]
    {
        let pid_str = child_pid.to_string();
        let _ = Command::new("taskkill")
            .args(["/T", "/F", "/PID", &pid_str])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

fn run_stage_process(
    cwd: &Path,
    program: &str,
    args: &[String],
    env: &[(String, String)],
    idle_timeout_ms: u32,
) -> StageProcOutcome {
    let t0 = Instant::now();
    let resolved_prog = resolve_project_binary(cwd, program);
    let augmented_path = build_augmented_path(cwd);

    let mut cmd = stage_command(cwd, &resolved_prog);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(p) = augmented_path {
        cmd.env("PATH", p);
    }
    cmd.envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())));

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return StageProcOutcome {
                ok: false,
                timed_out: false,
                elapsed_ms: t0.elapsed().as_millis() as u64,
                output: format!("spawn error `{program}`: {e}\n"),
            };
        }
    };

    let child_pid = child.id();
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let last_activity_ms = Arc::new(AtomicU64::new(0));
    let max_capture = 512 * 1024usize;

    let (out_tx, out_rx) = mpsc::channel();
    let (err_tx, err_rx) = mpsc::channel();
    {
        let act = Arc::clone(&last_activity_ms);
        let start = t0;
        std::thread::spawn(move || {
            let bytes = drain_pipe_tracking_activity(stdout_pipe, start, &act, max_capture);
            let _ = out_tx.send(bytes);
        });
    }
    {
        let act = Arc::clone(&last_activity_ms);
        let start = t0;
        std::thread::spawn(move || {
            let bytes = drain_pipe_tracking_activity(stderr_pipe, start, &act, max_capture);
            let _ = err_tx.send(bytes);
        });
    }

    let idle_limit_ms = if idle_timeout_ms == 0 {
        300_000u64
    } else {
        idle_timeout_ms as u64
    };
    let hard_cap_ms = idle_limit_ms.saturating_mul(4).max(idle_limit_ms);

    let status_opt = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                let now_ms = t0.elapsed().as_millis() as u64;
                let last_ms = last_activity_ms.load(Ordering::Relaxed);
                if now_ms.saturating_sub(last_ms) >= idle_limit_ms || now_ms >= hard_cap_ms {
                    kill_stage_process_group(child_pid);
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                std::thread::sleep(Duration::from_millis(8));
            }
            Err(_) => break None,
        }
    };

    // Bounded pipe drain: if an orphaned grandchild kept stdio open after `child` exited,
    // terminate the process group and never block indefinitely on reader threads!
    let out_bytes = match out_rx.recv_timeout(Duration::from_millis(150)) {
        Ok(b) => b,
        Err(_) => {
            kill_stage_process_group(child_pid);
            out_rx
                .recv_timeout(Duration::from_millis(150))
                .unwrap_or_default()
        }
    };
    let err_bytes = err_rx
        .recv_timeout(Duration::from_millis(150))
        .unwrap_or_default();

    let mut output = String::new();
    output.push_str(&String::from_utf8_lossy(&out_bytes));
    output.push_str(&String::from_utf8_lossy(&err_bytes));

    let Some(st) = status_opt else {
        output.push_str(&format!(
            "\nstage `{program}` timed out after {}ms idle\n",
            idle_timeout_ms
        ));
        return StageProcOutcome {
            ok: false,
            timed_out: true,
            elapsed_ms: t0.elapsed().as_millis() as u64,
            output,
        };
    };

    StageProcOutcome {
        ok: st.success(),
        timed_out: false,
        elapsed_ms: t0.elapsed().as_millis() as u64,
        output,
    }
}

fn drain_pipe_tracking_activity(
    pipe: Option<impl Read>,
    t0: Instant,
    last_activity_ms: &AtomicU64,
    cap_bytes: usize,
) -> Vec<u8> {
    let Some(mut reader) = pipe else {
        return Vec::new();
    };
    let mut kept = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                last_activity_ms.store(t0.elapsed().as_millis() as u64, Ordering::Relaxed);
                if kept.len() < cap_bytes {
                    let take = n.min(cap_bytes - kept.len());
                    kept.extend_from_slice(&buf[..take]);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    kept
}

fn stage_command(cwd: &Path, program: &str) -> Command {
    // Windows cannot launch a Node shebang directly. Preserve the Vitest
    // stage's arguments, including an injected flag and the clean retry.
    if cfg!(windows) && program == "./node_modules/.bin/vitest" {
        let mut head = [0; 21];
        if fs::File::open(cwd.join(program))
            .and_then(|mut file| file.read_exact(&mut head))
            .is_ok()
            && (head.starts_with(b"#!/usr/bin/env node\n") || &head == b"#!/usr/bin/env node\r\n")
        {
            let mut cmd = Command::new("node");
            cmd.arg(program);
            return cmd;
        }
    }
    Command::new(program)
}

fn resolve_project_binary(cwd: &Path, program: &str) -> String {
    if program.contains('/') || program.contains('\\') {
        return program.to_string();
    }
    for rel_dir in ["node_modules/.bin", ".venv/bin", "venv/bin"] {
        let cand = cwd.join(rel_dir).join(program);
        if cand.is_file() {
            return cand.to_string_lossy().into_owned();
        }
    }
    program.to_string()
}

fn build_augmented_path(cwd: &Path) -> Option<std::ffi::OsString> {
    let mut paths = Vec::new();
    for rel_dir in ["node_modules/.bin", ".venv/bin", "venv/bin"] {
        let dir = cwd.join(rel_dir);
        if dir.is_dir() {
            paths.push(dir);
        }
    }
    if paths.is_empty() {
        return None;
    }
    if let Some(existing) = std::env::var_os("PATH") {
        paths.extend(std::env::split_paths(&existing));
    }
    std::env::join_paths(paths).ok()
}

fn collect_git_staged_files(ws_root: &Path) -> Vec<String> {
    let Ok(out) = Command::new("git")
        .args([
            "-C",
            &ws_root.to_string_lossy(),
            "diff",
            "--cached",
            "--name-only",
            "-z",
        ])
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    out.stdout
        .split(|b| *b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).replace('\\', "/"))
        .collect()
}

/// CLI handler for `h [check|test|build|preview|ship] [--dry-run] [--quiet-on-pass] [--staged] [--json] [FILES...]`
pub fn handle_h_cli(
    ws_root: &Path,
    cwd: &Path,
    muninn_home: &Path,
    dirty_files: &[String],
    args: &[String],
) -> Result<i32> {
    let mut dry_run = false;
    let mut quiet_on_pass = false;
    let mut staged_only = false;
    let mut as_json = false;
    let mut intent = IntentKind::Auto;
    let mut explicit_files = Vec::new();
    let mut saw_intent = false;

    for arg in args {
        match arg.as_str() {
            "--dry-run" | "--plan" => dry_run = true,
            "--quiet-on-pass" => quiet_on_pass = true,
            "--staged" => staged_only = true,
            "--json" => as_json = true,
            "-h" | "--help" => {
                println!(
                    "h — Zero-config adaptive pipeline & cross-project memory runner\n\nUSAGE:\n  h                       Auto-detect dirty changes and run fast check + affected tests\n  h check [FILES...]      Run synthesized static/type/lint checks\n  h test [FILES...]       Run pre-guards + affected tests with auto-heal protection\n  h build                 Run synthesized project build with learned runtime flags\n  h preview               Start local preview server interactively\n  h ship                  Run pre-release read-only verification (dangerous scripts fenced)\n  h memory [list|search]  Recall, audit & curate cross-project memories\n  h --dry-run [--json]    Preview synthesized pipeline without executing"
                );
                return Ok(0);
            }
            tok if !saw_intent && IntentKind::parse(tok).is_some() => {
                intent = IntentKind::parse(tok).unwrap();
                saw_intent = true;
            }
            tok if !tok.starts_with('-') => {
                let norm = crate::verify::normalize_cli_path_to_ws_rel(cwd, ws_root, tok);
                if !norm.is_empty() {
                    explicit_files.push(norm);
                }
            }
            _ => {}
        }
    }

    let targets = if !explicit_files.is_empty() {
        explicit_files
    } else if staged_only {
        let staged = collect_git_staged_files(ws_root);
        if staged.is_empty() {
            return Ok(0);
        }
        staged
    } else {
        dirty_files.to_vec()
    };

    let spec = compile_pipeline(ws_root, muninn_home, None, intent, &targets);

    if dry_run {
        if as_json {
            println!("{}", serde_json::to_string_pretty(&spec)?);
        } else {
            print_pipeline_preview(&spec);
        }
        return Ok(0);
    }

    // Foreground interactive streaming for `h preview` (no 30s timeout kill!)
    if spec.intent == IntentKind::Preview {
        print_pipeline_preview(&spec);
        for layer in &spec.dag_layers {
            for st in layer {
                let resolved = resolve_project_binary(&st.cwd, &st.program);
                let mut cmd = Command::new(&resolved);
                cmd.args(&st.args)
                    .current_dir(&st.cwd)
                    .stdin(Stdio::inherit())
                    .stdout(Stdio::inherit())
                    .stderr(Stdio::inherit());
                if let Some(p) = build_augmented_path(&st.cwd) {
                    cmd.env("PATH", p);
                }
                cmd.envs(st.env.iter().map(|(k, v)| (k.as_str(), v.as_str())));
                let status = cmd.status()?;
                if !status.success() {
                    return Ok(status.code().unwrap_or(1));
                }
            }
        }
        return Ok(0);
    }

    let report = execute_pipeline(ws_root, muninn_home, None, &spec, None);
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": report.ok,
                "elapsed_ms": report.elapsed_ms,
                "healed_stages": report.healed_stages,
                "spec": report.spec,
            }))?
        );
    } else if !(quiet_on_pass && report.ok) {
        print_pipeline_preview(&report.spec);
        if !report.healed_stages.is_empty() {
            println!(
                "  self-healed: automatically stripped incompatible flags on [{}]",
                report.healed_stages.join(", ")
            );
        }
        println!(
            "h {}: finished in {}ms",
            if report.ok { "PASS" } else { "FAIL" },
            report.elapsed_ms
        );
        if !report.ok && !report.output_log.trim().is_empty() {
            eprintln!("{}", report.output_log.trim());
        }
    }
    Ok(if report.ok { 0 } else { 1 })
}

fn print_pipeline_preview(spec: &PipelineSpec) {
    let total_stages: usize = spec.dag_layers.iter().map(Vec::len).sum();
    let total_genes: usize = spec
        .dag_layers
        .iter()
        .flatten()
        .map(|s| s.applied_genes.len())
        .sum();
    println!(
        "h [{}] · {} stage(s) · {} cross-project memory gene(s) active",
        spec.intent.as_str(),
        total_stages,
        total_genes
    );
    for (idx, layer) in spec.dag_layers.iter().enumerate() {
        for st in layer {
            let env_prefix = if st.env.is_empty() {
                String::new()
            } else {
                format!(
                    "{} ",
                    st.env
                        .iter()
                        .map(|(k, v)| format!("{k}={v}"))
                        .collect::<Vec<_>>()
                        .join(" ")
                )
            };
            println!(
                "  [{}] {}{} {}",
                idx + 1,
                env_prefix,
                st.program,
                st.args.join(" ")
            );
        }
    }
}

pub struct RefactoredHuginMuninnEngine;

impl EvalEngine for RefactoredHuginMuninnEngine {
    fn label(&self) -> &'static str {
        "hugin-muninn-v2"
    }

    fn observe_failure_and_fix(
        &self,
        repo_root: &Path,
        muninn_home: &Path,
        failed_cmd: &[String],
        stderr_text: &str,
        fixed_cmd: &[String],
    ) {
        let local_dir = discover_git_repo(repo_root).map(|r| r.common_git_dir.join("muninn"));
        let (ctx, lexicon) = extract_fingerprint_cached(repo_root, local_dir.as_deref());
        CortexStore::observe_transition(
            muninn_home,
            local_dir.as_deref(),
            &ctx,
            &lexicon,
            failed_cmd,
            stderr_text,
            fixed_cmd,
        );
    }

    fn observe_success(&self, repo_root: &Path, muninn_home: &Path, cmd: &[String]) {
        let local_dir = discover_git_repo(repo_root).map(|r| r.common_git_dir.join("muninn"));
        let (ctx, lexicon) = extract_fingerprint_cached(repo_root, local_dir.as_deref());
        CortexStore::observe_clean_success(muninn_home, local_dir.as_deref(), &ctx, &lexicon, cmd);
    }

    fn synthesize_plan(
        &self,
        repo_root: &Path,
        muninn_home: &Path,
        cache_dir: &Path,
        intent: IntentKind,
        changed_files: &[String],
    ) -> SynthesizedOverview {
        let spec = compile_pipeline(
            repo_root,
            muninn_home,
            Some(cache_dir),
            intent,
            changed_files,
        );
        let stages = spec
            .dag_layers
            .into_iter()
            .flatten()
            .map(|st| SynthesizedStageView {
                program: st.program,
                args: st.args,
                env: st.env,
            })
            .collect();
        SynthesizedOverview {
            stages,
            blocked_dangerous: spec.blocked_dangerous_scripts,
        }
    }

    fn recall_failure_hint(
        &self,
        repo_root: &Path,
        muninn_home: &Path,
        tool: &str,
        stderr_text: &str,
    ) -> Option<String> {
        let local_dir = discover_git_repo(repo_root).map(|r| r.common_git_dir.join("muninn"));
        let (ctx, _) = extract_fingerprint_cached(repo_root, local_dir.as_deref());
        CortexStore::recall_prescription(muninn_home, local_dir.as_deref(), &ctx, tool, stderr_text)
    }

    fn execute_intent(
        &self,
        repo_root: &Path,
        muninn_home: &Path,
        cache_dir: &Path,
        intent: IntentKind,
        changed_files: &[String],
        injected_poison_flag: Option<(&str, &str)>,
    ) -> ExecutionOutcome {
        let spec = compile_pipeline(
            repo_root,
            muninn_home,
            Some(cache_dir),
            intent,
            changed_files,
        );
        let rep = execute_pipeline(
            repo_root,
            muninn_home,
            Some(cache_dir),
            &spec,
            injected_poison_flag,
        );
        ExecutionOutcome {
            ok: rep.ok,
            healed_poison: !rep.healed_stages.is_empty(),
            elapsed_ms: rep.elapsed_ms,
            combined_output: rep.output_log,
        }
    }
}
