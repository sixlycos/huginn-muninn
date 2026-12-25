#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::Result;
use muninn_polyglot::causal::CausalWorkspaceGraph;
use muninn_polyglot::fingerprint::{extract_fingerprint_cached, is_dangerous_side_effect_script};
use muninn_protocol::cortex::{
    AtomPayload, AtomScope, ContextVector, IntentKind, LocalLexicon, MemoryAtom, MutationOp,
    PipelineSpec, SlotToken, StageSpec, TRAIT_ESLINT, TRAIT_JS_ESM, TRAIT_NEXTJS, TRAIT_NODE_TEST,
    TRAIT_PYTHON, TRAIT_PY_UNITTEST, TRAIT_RUST, TRAIT_TS, TRAIT_VITEST,
};
use muninn_recorder::git_store::discover_git_repo;

use crate::cortex::CortexStore;
use crate::eval_bench::{EvalEngine, ExecutionOutcome, SynthesizedOverview, SynthesizedStageView};

#[derive(Debug, Clone)]
pub struct PipelineRunReport {
    pub spec: PipelineSpec,
    pub ok: bool,
    pub healed_stages: Vec<String>,
    pub elapsed_ms: u64,
    pub output_log: String,
}

/// Compile an intent (`h`, `h check`, `h test`, `h build`, `h preview`, `h ship`) into
/// a concrete, project-tailored `PipelineSpec` in `< 2ms` warm.
pub fn compile_pipeline(
    ws_root: &Path,
    muninn_home: &Path,
    cache_dir: Option<&Path>,
    intent: IntentKind,
    changed_files: &[String],
) -> PipelineSpec {
    let git_repo = discover_git_repo(ws_root);
    let effective_cache = cache_dir
        .map(Path::to_path_buf)
        .or_else(|| git_repo.as_ref().map(|r| r.common_git_dir.join("muninn")));
    let local_cortex_dir = cache_dir
        .map(|d| d.join("local-cortex"))
        .or_else(|| git_repo.as_ref().map(|r| r.common_git_dir.join("muninn")));

    let (ctx, lexicon) = extract_fingerprint_cached(ws_root, effective_cache.as_deref());

    // Sub-project isolation check: e.g. editing `adapters/orca-plugin/src/index.ts` inside a Rust workspace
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
    // Only isolate when root is a Rust workspace and ALL changed files live inside a non-Rust JS/TS sub-package
    if (ctx.traits & TRAIT_RUST) == 0 {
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
    if !sub_dir.join("tsconfig.json").is_file() && !sub_dir.join("package.json").is_file() {
        return None;
    }
    let tsc_prog = if sub_dir.join("node_modules/.bin/tsc").is_file() {
        "./node_modules/.bin/tsc".to_string()
    } else {
        "tsc".to_string()
    };
    let stage = StageSpec {
        stage_id: format!("subproject:{sub_rel}:typecheck"),
        cwd: sub_dir,
        program: tsc_prog,
        args: vec!["--noEmit".to_string()],
        env: Vec::new(),
        idle_timeout_ms: 15_000,
        focus_output: true,
        applied_genes: Vec::new(),
        fallback_args: None,
    };
    Some(PipelineSpec {
        intent,
        active_traits: ctx.traits,
        blocked_dangerous_scripts: lexicon.dangerous_scripts.clone(),
        dag_layers: vec![vec![stage]],
    })
}

fn build_base_layers_for_intent(
    ws_root: &Path,
    cache_dir: Option<&Path>,
    intent: IntentKind,
    changed_files: &[String],
    ctx: &ContextVector,
    lexicon: &LocalLexicon,
) -> Vec<Vec<StageSpec>> {
    match intent {
        IntentKind::Check => build_check_layers(ws_root, cache_dir, changed_files, ctx, lexicon),
        IntentKind::Build => build_build_layers(ws_root, ctx, lexicon),
        IntentKind::Preview => build_preview_layers(ws_root, lexicon),
        IntentKind::Test | IntentKind::Auto | IntentKind::ShipDry => {
            build_test_layers(ws_root, cache_dir, changed_files, ctx, lexicon)
        }
    }
}

fn build_check_layers(
    ws_root: &Path,
    cache_dir: Option<&Path>,
    changed_files: &[String],
    ctx: &ContextVector,
    lexicon: &LocalLexicon,
) -> Vec<Vec<StageSpec>> {
    let mut parallel = Vec::new();
    if (ctx.traits & TRAIT_RUST) != 0 {
        parallel.push(StageSpec {
            stage_id: "rust:check".to_string(),
            cwd: ws_root.to_path_buf(),
            program: "cargo".to_string(),
            args: vec!["check".to_string(), "--workspace".to_string()],
            env: Vec::new(),
            idle_timeout_ms: 60_000,
            focus_output: true,
            applied_genes: Vec::new(),
            fallback_args: None,
        });
    }
    if (ctx.traits & TRAIT_TS) != 0 && ws_root.join("tsconfig.json").is_file() {
        let prog = if ws_root.join("node_modules/.bin/tsc").is_file() {
            "./node_modules/.bin/tsc".to_string()
        } else {
            "tsc".to_string()
        };
        parallel.push(StageSpec {
            stage_id: "ts:typecheck".to_string(),
            cwd: ws_root.to_path_buf(),
            program: prog,
            args: vec!["--noEmit".to_string()],
            env: Vec::new(),
            idle_timeout_ms: 30_000,
            focus_output: true,
            applied_genes: Vec::new(),
            fallback_args: None,
        });
    }
    if (ctx.traits & TRAIT_ESLINT) != 0 {
        let prog = if ws_root.join("node_modules/.bin/eslint").is_file() {
            "./node_modules/.bin/eslint".to_string()
        } else {
            "eslint".to_string()
        };
        parallel.push(StageSpec {
            stage_id: "js:eslint".to_string(),
            cwd: ws_root.to_path_buf(),
            program: prog,
            args: vec![".".to_string()],
            env: Vec::new(),
            idle_timeout_ms: 30_000,
            focus_output: true,
            applied_genes: Vec::new(),
            fallback_args: None,
        });
    }
    if !parallel.is_empty() {
        return vec![parallel];
    }

    // Fallback for zero-framework ESM / Python sites (e.g. `starsea-tools` `guard`, `subtitlego.com` `verify`, `csv2catalog.com` `test`)
    for check_key in ["check", "verify", "guard", "lint"] {
        if let Some((_, body)) = lexicon.script_entries.iter().find(|(k, _)| k == check_key) {
            if !is_dangerous_side_effect_script(check_key, body) {
                let mut seq_layers = Vec::new();
                for (idx, seg) in body.split("&&").enumerate() {
                    let words: Vec<String> = seg.split_whitespace().map(str::to_string).collect();
                    if let Some((prog, rest)) = words.split_first() {
                        let mut expanded_args = Vec::new();
                        for tok in rest {
                            if tok.contains('*') {
                                let m = expand_test_glob(ws_root, tok);
                                if m.is_empty() {
                                    expanded_args.push(tok.clone());
                                } else {
                                    expanded_args.extend(m);
                                }
                            } else {
                                expanded_args.push(tok.clone());
                            }
                        }
                        seq_layers.push(vec![StageSpec {
                            stage_id: format!("{check_key}:{idx}"),
                            cwd: ws_root.to_path_buf(),
                            program: prog.clone(),
                            args: expanded_args,
                            env: Vec::new(),
                            idle_timeout_ms: 30_000,
                            focus_output: true,
                            applied_genes: Vec::new(),
                            fallback_args: None,
                        }]);
                    }
                }
                if !seq_layers.is_empty() {
                    return seq_layers;
                }
            }
        }
    }

    // Ultimate fallback: delegate to affected test layers so `h check` never succeeds vacuously with 0 stages
    build_test_layers(ws_root, cache_dir, changed_files, ctx, lexicon)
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
                let words: Vec<String> = seg.split_whitespace().map(str::to_string).collect();
                if let Some((prog, rest)) = words.split_first() {
                    layers.push(vec![StageSpec {
                        stage_id: format!("build:{idx}"),
                        cwd: ws_root.to_path_buf(),
                        program: prog.clone(),
                        args: rest.to_vec(),
                        env: Vec::new(),
                        idle_timeout_ms: 120_000,
                        focus_output: true,
                        applied_genes: Vec::new(),
                        fallback_args: None,
                    }]);
                }
            }
            return layers;
        }
    }
    if (ctx.traits & TRAIT_RUST) != 0 {
        layers.push(vec![StageSpec {
            stage_id: "rust:build".to_string(),
            cwd: ws_root.to_path_buf(),
            program: "cargo".to_string(),
            args: vec!["build".to_string(), "--workspace".to_string()],
            env: Vec::new(),
            idle_timeout_ms: 120_000,
            focus_output: true,
            applied_genes: Vec::new(),
            fallback_args: None,
        }]);
    }
    layers
}

fn build_preview_layers(ws_root: &Path, lexicon: &LocalLexicon) -> Vec<Vec<StageSpec>> {
    if let Some(cmd) = &lexicon.preview_command {
        if let Some((prog, rest)) = cmd.split_first() {
            return vec![vec![StageSpec {
                stage_id: "preview:server".to_string(),
                cwd: ws_root.to_path_buf(),
                program: prog.clone(),
                args: rest.to_vec(),
                env: Vec::new(),
                idle_timeout_ms: 0,
                focus_output: false,
                applied_genes: Vec::new(),
                fallback_args: None,
            }]];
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
) -> Vec<Vec<StageSpec>> {
    let mut layers: Vec<Vec<StageSpec>> = Vec::new();

    // 1. Always preserve ordered pre-test guard scripts (e.g. `released-data.mjs` -> `leak-guard.mjs`, `verify-repo.py`)
    for (idx, guard_cmd) in lexicon.guard_commands.iter().enumerate() {
        if let Some((prog, rest)) = guard_cmd.split_first() {
            layers.push(vec![StageSpec {
                stage_id: format!("guard:{idx}"),
                cwd: ws_root.to_path_buf(),
                program: prog.clone(),
                args: rest.to_vec(),
                env: Vec::new(),
                idle_timeout_ms: 15_000,
                focus_output: true,
                applied_genes: Vec::new(),
                fallback_args: None,
            }]);
        }
    }

    // 2. Rust workspace test synthesis + single integration test narrowing
    if (ctx.traits & TRAIT_RUST) != 0 {
        if let Some(narrow_stage) = try_narrow_rust_test(ws_root, changed_files) {
            layers.push(vec![narrow_stage]);
        } else {
            layers.push(vec![StageSpec {
                stage_id: "rust:test".to_string(),
                cwd: ws_root.to_path_buf(),
                program: "cargo".to_string(),
                args: vec!["test".to_string(), "--workspace".to_string()],
                env: Vec::new(),
                idle_timeout_ms: 120_000,
                focus_output: true,
                applied_genes: Vec::new(),
                fallback_args: None,
            }]);
        }
        return layers;
    }

    // 3. Locale-only edit fast path: run localization parity test directly!
    if !changed_files.is_empty() && changed_files.iter().all(|f| is_locale_rel_path(f)) {
        if let Some(loc_test) = find_localization_test_file(ws_root, lexicon) {
            layers.push(vec![StageSpec {
                stage_id: "i18n:parity".to_string(),
                cwd: ws_root.to_path_buf(),
                program: "node".to_string(),
                args: vec!["--test".to_string(), loc_test],
                env: Vec::new(),
                idle_timeout_ms: 10_000,
                focus_output: true,
                applied_genes: Vec::new(),
                fallback_args: None,
            }]);
            return layers;
        }
    }

    let touch_py = changed_files.is_empty() || changed_files.iter().any(|f| f.ends_with(".py"));
    let touch_js = changed_files.is_empty()
        || changed_files.iter().any(|f| {
            f.ends_with(".mjs")
                || f.ends_with(".js")
                || f.ends_with(".ts")
                || f.ends_with(".tsx")
                || is_locale_rel_path(f)
        });

    let mut parallel_tests = Vec::new();

    // 4. Python unittest / pytest stages (e.g. `subtitlego.com`)
    if (ctx.traits & TRAIT_PYTHON) != 0 && touch_py && (ctx.traits & TRAIT_PY_UNITTEST) != 0 {
        if let Some(py_args) = extract_python_unittest_args(lexicon) {
            parallel_tests.push(StageSpec {
                stage_id: "python:unittest".to_string(),
                cwd: ws_root.to_path_buf(),
                program: "python3".to_string(),
                args: py_args,
                env: Vec::new(),
                idle_timeout_ms: 30_000,
                focus_output: true,
                applied_genes: Vec::new(),
                fallback_args: None,
            });
        }
    }

    // 5. Vitest runner (`calcweb` / `next_sibling`)
    if (ctx.traits & TRAIT_VITEST) != 0 && touch_js {
        let prog = if ws_root.join("node_modules/.bin/vitest").is_file() {
            "./node_modules/.bin/vitest".to_string()
        } else {
            "vitest".to_string()
        };
        let selected = select_affected_js_tests(ws_root, cache_dir, changed_files, lexicon);
        let mut v_args = vec!["run".to_string()];
        v_args.extend(selected);
        parallel_tests.push(StageSpec {
            stage_id: "js:vitest".to_string(),
            cwd: ws_root.to_path_buf(),
            program: prog,
            args: v_args,
            env: Vec::new(),
            // 1200ms idle timeout detects interactive watch-mode stalls immediately!
            idle_timeout_ms: 1_200,
            focus_output: true,
            applied_genes: Vec::new(),
            fallback_args: None,
        });
    } else if ((ctx.traits & TRAIT_NODE_TEST) != 0 || (ctx.traits & TRAIT_JS_ESM) != 0) && touch_js
    {
        // 6. Native `node --test` / `node --import tsx --test` (`mingli-global`, `starsea-tools`, `subtitlego.com`, `csv2catalog.com`)
        let (base_flags, all_configured_tests) = collect_node_test_inventory(ws_root, lexicon);
        let target_tests = if changed_files.is_empty() {
            all_configured_tests
        } else {
            let narrowed = select_affected_js_tests(ws_root, cache_dir, changed_files, lexicon);
            if narrowed.is_empty() {
                all_configured_tests
            } else {
                narrowed
            }
        };

        if !target_tests.is_empty() {
            let has_integration = target_tests.iter().any(|t| is_integration_test_path(t));
            let mut args = base_flags;
            if has_integration {
                // Replace any higher concurrency flag with serial `--test-concurrency=1` for DB safety
                args.retain(|a| !a.starts_with("--test-concurrency"));
                args.push("--test-concurrency=1".to_string());
            }
            args.extend(target_tests);
            parallel_tests.push(StageSpec {
                stage_id: "js:node_test".to_string(),
                cwd: ws_root.to_path_buf(),
                program: "node".to_string(),
                args,
                env: Vec::new(),
                idle_timeout_ms: 30_000,
                focus_output: true,
                applied_genes: Vec::new(),
                fallback_args: None,
            });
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
    // Check pattern `<crate_dir>/tests/<test_name>.rs`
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
        return Some(StageSpec {
            stage_id: format!("rust:test:{pkg_name}:{stem}"),
            cwd: ws_root.to_path_buf(),
            program: "cargo".to_string(),
            args: vec![
                "test".to_string(),
                "-p".to_string(),
                pkg_name,
                "--test".to_string(),
                stem,
            ],
            env: Vec::new(),
            idle_timeout_ms: 60_000,
            focus_output: true,
            applied_genes: Vec::new(),
            fallback_args: None,
        });
    }
    None
}

fn collect_node_test_inventory(
    ws_root: &Path,
    lexicon: &LocalLexicon,
) -> (Vec<String>, Vec<String>) {
    let mut loader_flags = Vec::new();
    let mut runner_flags = vec!["--test".to_string()];
    let mut files = BTreeSet::new();

    for (sname, sbody) in &lexicon.script_entries {
        if !(sname == "test" || sname.starts_with("test:")) || sname.ends_with(":db") {
            continue;
        }
        for seg in sbody.split("&&") {
            let words: Vec<&str> = seg.split_whitespace().collect();
            if words.first().copied() != Some("node") || !words.contains(&"--test") {
                continue;
            }
            let mut idx = 1;
            while idx < words.len() {
                let w = words[idx];
                if w == "--test" {
                    idx += 1;
                } else if w == "--import" && idx + 1 < words.len() {
                    if !loader_flags.contains(&"--import".to_string()) {
                        loader_flags.push("--import".to_string());
                        loader_flags.push(words[idx + 1].to_string());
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
                    for expanded in expand_test_glob(ws_root, w) {
                        files.insert(expanded);
                    }
                    idx += 1;
                }
            }
        }
    }
    loader_flags.extend(runner_flags);
    (loader_flags, files.into_iter().collect())
}

fn select_affected_js_tests(
    ws_root: &Path,
    cache_dir: Option<&Path>,
    changed_files: &[String],
    lexicon: &LocalLexicon,
) -> Vec<String> {
    if changed_files.is_empty() {
        return Vec::new();
    }
    let mut selected = BTreeSet::new();

    // 1. Direct test file edits
    for f in changed_files {
        if is_js_test_path(f) && ws_root.join(f).is_file() {
            selected.insert(f.clone());
        }
    }
    if !selected.is_empty() {
        return selected.into_iter().collect();
    }

    // 2. AST dependency cone via `CausalWorkspaceGraph` (per-repo scoped cache dir)
    let per_repo_cache = cache_dir.map(|d| {
        let key = blake3::hash(ws_root.to_string_lossy().as_bytes()).to_hex();
        d.join(format!("causal-{}", &key[..16]))
    });
    let graph = CausalWorkspaceGraph::load_or_refresh(ws_root, per_repo_cache.as_deref());
    let cone = graph.transitive_affected_files(changed_files);
    for f in &cone {
        if is_js_test_path(f) && ws_root.join(f).is_file() {
            selected.insert(f.clone());
        }
    }

    // 3. Stem heuristic fallback (e.g. `scripts/pricing.mjs` -> `scripts/test-pricing.mjs`)
    if selected.is_empty() {
        let (_, inventory) = collect_node_test_inventory(ws_root, lexicon);
        for changed in changed_files {
            if let Some(stem) = Path::new(changed).file_stem().map(|s| s.to_string_lossy()) {
                for cand in &inventory {
                    if cand.contains(stem.as_ref()) {
                        selected.insert(cand.clone());
                    }
                }
            }
        }
    }

    selected.into_iter().collect()
}

fn expand_test_glob(ws_root: &Path, pattern: &str) -> Vec<String> {
    let clean = pattern.trim_matches(['\'', '"']);
    if !clean.contains('*') {
        return if ws_root.join(clean).is_file() {
            vec![clean.to_string()]
        } else {
            Vec::new()
        };
    }
    let Some((dir_rel, file_pat)) = clean.rsplit_once('/') else {
        return Vec::new();
    };
    let (prefix, suffix) = file_pat.split_once('*').unwrap_or(("", ""));
    let mut matches = Vec::new();
    if let Ok(rd) = fs::read_dir(ws_root.join(dir_rel)) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with(prefix) && name.ends_with(suffix) && e.path().is_file() {
                matches.push(format!("{dir_rel}/{name}"));
            }
        }
    }
    matches.sort();
    matches
}

fn extract_python_unittest_args(lexicon: &LocalLexicon) -> Option<Vec<String>> {
    for (sname, sbody) in &lexicon.script_entries {
        if sname == "test" {
            for seg in sbody.split("&&") {
                let words: Vec<String> = seg
                    .split_whitespace()
                    .map(|w| w.trim_matches(['\'', '"']).to_string())
                    .collect();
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
    let (_, inv) = collect_node_test_inventory(ws_root, lexicon);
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

fn apply_genes_to_layers(
    _ws_root: &Path,
    intent: IntentKind,
    layers: &mut Vec<Vec<StageSpec>>,
    genes: &[MemoryAtom],
    ctx: &ContextVector,
    lexicon: &LocalLexicon,
) {
    let mut pre_stages = Vec::new();

    for atom in genes {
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
                    pre_stages.push(StageSpec {
                        stage_id: format!("gene:pre:{program}"),
                        cwd,
                        program: program.clone(),
                        args: bound_args,
                        env: Vec::new(),
                        idle_timeout_ms: 20_000,
                        focus_output: true,
                        applied_genes: vec![atom.id],
                        fallback_args: None,
                    });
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
                        if normalize_prog(&st.program) == normalize_prog(program) {
                            if is_speculative && st.fallback_args.is_none() {
                                st.fallback_args = Some(st.args.clone());
                            }
                            st.args = bound_args.clone();
                            st.applied_genes.push(atom.id);
                        }
                    }
                }
            }

            MutationOp::SetEnv { tool, key, value } => {
                for layer in layers.iter_mut() {
                    for st in layer.iter_mut() {
                        if stage_matches_tool_for_env(st, tool, intent, ctx)
                            && !st.env.iter().any(|(k, _)| k == key)
                        {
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
                        if !stage_matches_tool_for_args(st, tool) {
                            continue;
                        }
                        let st_has_integration =
                            st.args.iter().any(|a| is_integration_test_path(a));
                        if *integration_only != st_has_integration {
                            continue;
                        }
                        if is_speculative && st.fallback_args.is_none() {
                            st.fallback_args = Some(st.args.clone());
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
    // Insert after leading subcommand (`test`, `--test`, `check`, `--noEmit`, `.`), before file paths
    let pos = args
        .iter()
        .position(|a| {
            (a.contains('/') || a.ends_with(".mjs") || a.ends_with(".ts") || a.ends_with(".py"))
                && !a.starts_with('-')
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
    if intent == IntentKind::Build && tool == "next" && (ctx.traits & TRAIT_NEXTJS) != 0 {
        return true;
    }
    if matches!(tool, "python" | "python3") && matches!(prog, "python" | "python3") {
        return true;
    }
    false
}

/// Execute a compiled `PipelineSpec` with anti-hang watch-mode mitigation and `<100ms` speculative
/// poison-pill rollback + automatic `conflict_traits` mutation!
pub fn execute_pipeline(
    ws_root: &Path,
    muninn_home: &Path,
    cache_dir: Option<&Path>,
    spec: &PipelineSpec,
    injected_poison_flag: Option<(&str, &str)>,
) -> PipelineRunReport {
    let t0 = Instant::now();
    let (ctx, lexicon) = extract_fingerprint_cached(ws_root, cache_dir);
    let mut healed_stages = Vec::new();
    let mut combined_log = String::new();

    for layer in &spec.dag_layers {
        let outcomes: Vec<(String, bool, bool, String)> = std::thread::scope(|s| {
            let handles: Vec<_> = layer
                .iter()
                .map(|stage| {
                    let ctx_ref = &ctx;
                    let lex_ref = &lexicon;
                    s.spawn(move || {
                        execute_single_stage(
                            stage,
                            muninn_home,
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
                            "stage thread panicked\n".to_string(),
                        )
                    })
                })
                .collect()
        });

        let mut layer_failed = false;
        for (stage_id, ok, healed, log) in outcomes {
            combined_log.push_str(&log);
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
                healed_stages,
                elapsed_ms: t0.elapsed().as_millis() as u64,
                output_log: combined_log,
            };
        }
    }

    PipelineRunReport {
        spec: spec.clone(),
        ok: true,
        healed_stages,
        elapsed_ms: t0.elapsed().as_millis() as u64,
        output_log: combined_log,
    }
}

fn execute_single_stage(
    stage: &StageSpec,
    muninn_home: &Path,
    ctx: &ContextVector,
    lexicon: &LocalLexicon,
    injected_poison_flag: Option<(&str, &str)>,
) -> (String, bool, bool, String) {
    let base_clean_args = stage
        .fallback_args
        .clone()
        .unwrap_or_else(|| stage.args.clone());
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

    if first.timed_out && normalize_prog(&stage.program) == "vitest" {
        let mut fixed_args = base_clean_args.clone();
        if !fixed_args.iter().any(|a| a == "run") {
            fixed_args.insert(0, "run".to_string());
        }
        let retry = run_stage_process(&stage.cwd, &stage.program, &fixed_args, &stage.env, 15_000);
        if retry.ok {
            let mut fail_vec = vec!["vitest".to_string()];
            fail_vec.extend(stage.args.clone());
            let mut fix_vec = vec!["vitest".to_string()];
            fix_vec.extend(fixed_args);
            CortexStore::observe_transition(
                muninn_home,
                None,
                ctx,
                lexicon,
                &fail_vec,
                "TIMEOUT: watch mode stalled",
                &fix_vec,
            );
            return (stage.stage_id.clone(), true, true, retry.output);
        }
    }

    if first.ok {
        CortexStore::record_gene_success(
            muninn_home,
            &stage.applied_genes,
            ctx,
            first.elapsed_ms as u32,
        );
        return (stage.stage_id.clone(), true, false, first.output);
    }

    let can_fallback = has_poison || run_args != base_clean_args;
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
            &stage.env,
            stage.idle_timeout_ms.max(15_000),
        );
        if second.ok {
            if !has_poison {
                CortexStore::record_gene_rollback(muninn_home, &stage.applied_genes, ctx);
            }
            return (stage.stage_id.clone(), true, true, second.output);
        }
    }

    (stage.stage_id.clone(), false, false, first.output)
}

struct StageProcOutcome {
    ok: bool,
    timed_out: bool,
    elapsed_ms: u64,
    output: String,
}

fn run_stage_process(
    cwd: &Path,
    program: &str,
    args: &[String],
    env: &[(String, String)],
    idle_timeout_ms: u32,
) -> StageProcOutcome {
    let t0 = Instant::now();
    // Resolve local `./node_modules/.bin/<prog>` or `./.venv/bin/<prog>` automatically
    // and prepend them to PATH so project-local CLIs (`next`, `wrangler`, `tsx`, `eslint`, `pytest`) work out-of-the-box.
    let resolved_prog = resolve_project_binary(cwd, program);
    let augmented_path = build_augmented_path(cwd);

    let mut cmd = Command::new(&resolved_prog);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(p) = augmented_path {
        cmd.env("PATH", p);
    }
    cmd.envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())));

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

    let timeout = Duration::from_millis(if idle_timeout_ms == 0 {
        30_000
    } else {
        idle_timeout_ms as u64
    });
    let deadline = Instant::now() + timeout;

    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(8)),
            Err(_) => break None,
        }
    };

    let Some(st) = status else {
        return StageProcOutcome {
            ok: false,
            timed_out: true,
            elapsed_ms: t0.elapsed().as_millis() as u64,
            output: format!(
                "stage `{program}` timed out after {}ms\n",
                timeout.as_millis()
            ),
        };
    };

    let mut output = String::new();
    if let Ok(out) = child.wait_with_output() {
        output.push_str(&String::from_utf8_lossy(&out.stdout));
        output.push_str(&String::from_utf8_lossy(&out.stderr));
    }

    StageProcOutcome {
        ok: st.success(),
        timed_out: false,
        elapsed_ms: t0.elapsed().as_millis() as u64,
        output,
    }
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

/// CLI handler for `h [check|test|build|preview|ship] [--dry-run] [--json] [FILES...]`
pub fn handle_h_cli(
    ws_root: &Path,
    muninn_home: &Path,
    dirty_files: &[String],
    args: &[String],
) -> Result<i32> {
    let mut dry_run = false;
    let mut as_json = false;
    let mut intent = IntentKind::Auto;
    let mut explicit_files = Vec::new();
    let mut saw_intent = false;

    for arg in args {
        match arg.as_str() {
            "--dry-run" | "--plan" => dry_run = true,
            "--json" => as_json = true,
            "-h" | "--help" => {
                println!(
                    "h — Zero-config adaptive pipeline & cross-project memory runner\n\nUSAGE:\n  h                       Auto-detect dirty changes and run fast check + affected tests\n  h check [FILES...]      Run synthesized static/type/lint checks\n  h test [FILES...]       Run pre-guards + affected tests with auto-heal protection\n  h build                 Run synthesized project build with learned runtime flags\n  h preview               Start local preview server\n  h ship                  Run pre-release read-only verification (dangerous scripts fenced)\n  h --dry-run [--json]    Preview synthesized pipeline without executing"
                );
                return Ok(0);
            }
            tok if !saw_intent && IntentKind::parse(tok).is_some() => {
                intent = IntentKind::parse(tok).unwrap();
                saw_intent = true;
            }
            tok if !tok.starts_with('-') => explicit_files.push(tok.to_string()),
            _ => {}
        }
    }

    let targets = if !explicit_files.is_empty() {
        explicit_files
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
    } else {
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

/// Refactored Hugin x Muninn v2 adapter implementing `EvalEngine` for apples-to-apples benchmarking!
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
        CortexStore::observe_clean_success(muninn_home, &ctx, &lexicon, cmd);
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
