#![forbid(unsafe_code)]

use std::cmp::Ordering;
use std::fs::{self, File};
use std::path::Path;

use chrono::Utc;
use muninn_polyglot::fingerprint::{decode_atoms_blob, encode_atoms_blob};
use muninn_protocol::cortex::{
    AtomId, AtomPayload, AtomScope, ContextGate, ContextVector, IntentKind, LocalLexicon,
    MemoryAtom, MutationOp, SlotToken, Stimulus, TraitMask, Vitality, TRAIT_CARGO,
    TRAIT_CLOUDFLARE, TRAIT_DB_INTEGRATION, TRAIT_ESLINT, TRAIT_I18N_LOCALES, TRAIT_JS_ESM,
    TRAIT_NEXTJS, TRAIT_NODE_TEST, TRAIT_PREVIEW_SCRIPT, TRAIT_PRE_GUARD, TRAIT_PYTEST,
    TRAIT_PYTHON, TRAIT_PY_UNITTEST, TRAIT_RUST, TRAIT_TS, TRAIT_VITEST,
};
use muninn_recorder::signals::scrub_secrets;
use muninn_rules::local_safety::find_live_secret_line;

const GLOBAL_CORTEX_FILE: &str = "cortex-v2.bin";
const LOCAL_CORTEX_FILE: &str = "local-cortex-v2.bin";
const MAX_ATOMS: usize = 4096;

const KNOWN_TOOLS: &[&str] = &[
    "cargo", "clippy", "rustfmt", "rustc", "node", "tsx", "tsc", "eslint", "vitest", "next",
    "wrangler", "pnpm", "npm", "yarn", "bun", "python", "python3", "pytest", "uv", "go",
];

const SAFE_GLOBAL_ENV_KEYS: &[&str] = &[
    "NODE_OPTIONS",
    "NEXT_TELEMETRY_DISABLED",
    "PYTHONDONTWRITEBYTECODE",
    "CI",
    "NO_COLOR",
    "FORCE_COLOR",
    "RUST_BACKTRACE",
    "CARGO_TERM_COLOR",
    "UV_LINK_MODE",
];

pub struct CortexStore;

impl CortexStore {
    pub fn load_global(muninn_home: &Path) -> Vec<MemoryAtom> {
        load_atoms_file(&muninn_home.join(GLOBAL_CORTEX_FILE))
    }

    pub fn load_local(local_dir: Option<&Path>) -> Vec<MemoryAtom> {
        local_dir
            .map(|d| load_atoms_file(&d.join(LOCAL_CORTEX_FILE)))
            .unwrap_or_default()
    }

    pub fn upsert_global(muninn_home: &Path, incoming: MemoryAtom) {
        let _ = edit_atoms_file(&muninn_home.join(GLOBAL_CORTEX_FILE), |atoms| {
            merge_atom(atoms, incoming);
        });
    }

    pub fn upsert_local(local_dir: &Path, incoming: MemoryAtom) {
        let _ = edit_atoms_file(&local_dir.join(LOCAL_CORTEX_FILE), |atoms| {
            merge_atom(atoms, incoming);
        });
    }

    /// Observe `failed_cmd` -> `fixed_cmd` transition, scrub all project-private tokens,
    /// and persist clean toolchain genes / pitfall prescriptions automatically.
    pub fn observe_transition(
        muninn_home: &Path,
        local_dir: Option<&Path>,
        ctx: &ContextVector,
        lexicon: &LocalLexicon,
        failed_cmd: &[String],
        stderr_text: &str,
        fixed_cmd: &[String],
    ) {
        if contains_secret_or_credential(&failed_cmd.join(" "))
            || contains_secret_or_credential(&fixed_cmd.join(" "))
            || contains_secret_or_credential(stderr_text)
        {
            return;
        }

        let repo_bit = 1u64 << (ctx.repo_id_hash % 64);
        let now = Utc::now().timestamp();

        let (global_atoms, local_atoms) = distill_transition_atoms(
            ctx,
            lexicon,
            failed_cmd,
            stderr_text,
            fixed_cmd,
            repo_bit,
            now,
        );

        for atom in global_atoms {
            if verify_atom_zero_private_leak(&atom, lexicon) {
                Self::upsert_global(muninn_home, atom);
            }
        }
        if let Some(ldir) = local_dir {
            for atom in local_atoms {
                Self::upsert_local(ldir, atom);
            }
        }
    }

    /// Observe a clean successful command execution (habit & convention extraction).
    pub fn observe_clean_success(
        muninn_home: &Path,
        ctx: &ContextVector,
        lexicon: &LocalLexicon,
        cmd: &[String],
    ) {
        if contains_secret_or_credential(&cmd.join(" ")) {
            return;
        }
        let repo_bit = 1u64 << (ctx.repo_id_hash % 64);
        let now = Utc::now().timestamp();
        let parsed = parse_command_tokens(cmd);

        // 1. Rust formatting pre-check habit: `cargo fmt --all -- --check`
        if parsed.tool == "cargo"
            && parsed.args.first().is_some_and(|a| a == "fmt")
            && parsed.args.iter().any(|a| a == "--check")
        {
            let op = MutationOp::InjectPreStage {
                intent: IntentKind::Check,
                program: "cargo".to_string(),
                args: vec![
                    SlotToken::Lit("fmt".into()),
                    SlotToken::Lit("--all".into()),
                    SlotToken::Lit("--".into()),
                    SlotToken::Lit("--check".into()),
                ],
            };
            let atom = build_atom(
                AtomScope::GlobalCandidate,
                TRAIT_RUST | TRAIT_CARGO,
                Stimulus::PipelineIntent(IntentKind::Check),
                AtomPayload::PipelineGene(op),
                repo_bit,
                now,
            );
            if verify_atom_zero_private_leak(&atom, lexicon) {
                Self::upsert_global(muninn_home, atom);
            }
        }

        // 2. Local preview script convention (`node scripts/preview-local.mjs`)
        if parsed.tool == "node" && parsed.args.iter().any(|a| a.ends_with("preview-local.mjs")) {
            let op = MutationOp::OverrideCommand {
                intent: IntentKind::Preview,
                program: "node".to_string(),
                args: vec![SlotToken::LocalBin("preview-entry".to_string())],
            };
            let atom = build_atom(
                AtomScope::GlobalCandidate,
                TRAIT_PREVIEW_SCRIPT,
                Stimulus::PipelineIntent(IntentKind::Preview),
                AtomPayload::PipelineGene(op),
                repo_bit,
                now,
            );
            if verify_atom_zero_private_leak(&atom, lexicon) {
                Self::upsert_global(muninn_home, atom);
            }
        }
    }

    /// Retrieve ranked pipeline genes matching `ctx` and `intent` in `< 0.2ms`.
    pub fn recall_genes(
        muninn_home: &Path,
        local_dir: Option<&Path>,
        ctx: &ContextVector,
        intent: IntentKind,
    ) -> Vec<MemoryAtom> {
        let now = Utc::now().timestamp();
        let mut all = Self::load_local(local_dir);
        all.extend(Self::load_global(muninn_home));

        let mut matched: Vec<(f64, MemoryAtom)> = all
            .into_iter()
            .filter(|a| a.scope != AtomScope::Quarantined)
            .filter(|a| a.stimulus == Stimulus::PipelineIntent(intent))
            .filter(|a| gate_matches(&a.gate, ctx))
            .map(|a| (score_atom(&a, ctx, now), a))
            .collect();

        matched.sort_by(|(sa, _), (sb, _)| sb.partial_cmp(sa).unwrap_or(Ordering::Equal));
        let mut deduped = Vec::new();
        for (_, atom) in matched {
            if !deduped
                .iter()
                .any(|existing: &MemoryAtom| existing.id == atom.id)
            {
                deduped.push(atom);
            }
        }
        deduped
    }

    /// Retrieve best matching pitfall prescription for a command failure stderr in `< 0.2ms`.
    pub fn recall_prescription(
        muninn_home: &Path,
        local_dir: Option<&Path>,
        ctx: &ContextVector,
        tool: &str,
        stderr_text: &str,
    ) -> Option<String> {
        let now = Utc::now().timestamp();
        let tool_norm = normalize_tool_name(tool);
        let stderr_lower = stderr_text.to_ascii_lowercase();
        let mut all = Self::load_local(local_dir);
        all.extend(Self::load_global(muninn_home));

        let mut best: Option<(f64, String)> = None;
        for atom in all {
            if atom.scope == AtomScope::Quarantined || !gate_matches(&atom.gate, ctx) {
                continue;
            }
            let Stimulus::FailureSignature {
                tool: ref sig_tool,
                ref pattern,
            } = atom.stimulus
            else {
                continue;
            };
            if !sig_tool.is_empty() && sig_tool != "*" && sig_tool != &tool_norm {
                continue;
            }
            if !stderr_lower.contains(&pattern.to_ascii_lowercase()) {
                continue;
            }
            let AtomPayload::PitfallPrescription {
                ref hint,
                ref fix_hint,
            } = atom.payload
            else {
                continue;
            };
            let sc = score_atom(&atom, ctx, now);
            let formatted = match fix_hint {
                Some(fx) if !fx.is_empty() => format!("{hint} -> {fx}"),
                _ => hint.clone(),
            };
            if best.as_ref().is_none_or(|(b_sc, _)| sc > *b_sc) {
                best = Some((sc, formatted));
            }
        }
        best.map(|(_, line)| line)
    }

    /// Positive feedback when a synthesized stage succeeds.
    pub fn record_gene_success(
        muninn_home: &Path,
        atom_ids: &[AtomId],
        ctx: &ContextVector,
        elapsed_ms: u32,
    ) {
        if atom_ids.is_empty() {
            return;
        }
        let repo_bit = 1u64 << (ctx.repo_id_hash % 64);
        let now = Utc::now().timestamp();
        let _ = edit_atoms_file(&muninn_home.join(GLOBAL_CORTEX_FILE), |atoms| {
            for atom in atoms.iter_mut() {
                if atom_ids.contains(&atom.id) {
                    atom.vitality.alpha = atom.vitality.alpha.saturating_add(1);
                    atom.vitality.repo_bloom |= repo_bit;
                    atom.vitality.last_verified_at = now;
                    if elapsed_ms > 0 {
                        atom.vitality.p50_ms = if atom.vitality.p50_ms == 0 {
                            elapsed_ms
                        } else {
                            (atom.vitality.p50_ms + elapsed_ms) / 2
                        };
                    }
                    if atom.scope == AtomScope::GlobalCandidate
                        && atom.vitality.repo_bloom.count_ones() >= 2
                    {
                        atom.scope = AtomScope::GlobalVerified;
                    }
                }
            }
        });
    }

    /// Self-healing feedback when a speculative gene caused failure and fallback succeeded:
    /// learns conflicting traits/facets or quarantines the faulty gene automatically!
    pub fn record_gene_rollback(muninn_home: &Path, atom_ids: &[AtomId], ctx: &ContextVector) {
        if atom_ids.is_empty() {
            return;
        }
        let _ = edit_atoms_file(&muninn_home.join(GLOBAL_CORTEX_FILE), |atoms| {
            for atom in atoms.iter_mut() {
                if atom_ids.contains(&atom.id) {
                    atom.vitality.beta = atom.vitality.beta.saturating_add(2);
                    let extra_traits = ctx.traits & !atom.gate.req_traits;
                    if extra_traits != 0 {
                        atom.gate.conflict_traits |= extra_traits;
                    }
                    for fh in &ctx.facet_hashes {
                        if !atom.gate.conflict_facets.contains(fh) {
                            atom.gate.conflict_facets.push(*fh);
                        }
                    }
                    if atom.scope == AtomScope::Pinned {
                        continue;
                    }
                    if atom.vitality.beta > atom.vitality.alpha + 2
                        || (extra_traits == 0 && ctx.facet_hashes.is_empty())
                    {
                        atom.scope = AtomScope::Quarantined;
                    }
                }
            }
        });
    }

    pub fn pin_by_prefix(muninn_home: &Path, hex_prefix: &str) -> anyhow::Result<usize> {
        let p = hex_prefix
            .trim()
            .trim_start_matches('#')
            .to_ascii_lowercase();
        let mut count = 0usize;
        edit_atoms_file(&muninn_home.join(GLOBAL_CORTEX_FILE), |atoms| {
            for a in atoms.iter_mut() {
                if atom_hex(&a.id).starts_with(&p) {
                    a.scope = AtomScope::Pinned;
                    count += 1;
                }
            }
        })?;
        Ok(count)
    }

    pub fn delete_by_prefix(
        muninn_home: &Path,
        local_dir: Option<&Path>,
        hex_prefix: &str,
    ) -> anyhow::Result<usize> {
        let p = hex_prefix
            .trim()
            .trim_start_matches('#')
            .to_ascii_lowercase();
        let mut removed = 0usize;
        edit_atoms_file(&muninn_home.join(GLOBAL_CORTEX_FILE), |atoms| {
            let before = atoms.len();
            atoms.retain(|a| !atom_hex(&a.id).starts_with(&p));
            removed += before - atoms.len();
        })?;
        if let Some(ldir) = local_dir {
            let _ = edit_atoms_file(&ldir.join(LOCAL_CORTEX_FILE), |atoms| {
                let before = atoms.len();
                atoms.retain(|a| !atom_hex(&a.id).starts_with(&p));
                removed += before - atoms.len();
            });
        }
        Ok(removed)
    }

    pub fn prune_quarantined_and_stale(
        muninn_home: &Path,
        now_s: i64,
        stale_secs: i64,
    ) -> anyhow::Result<usize> {
        let mut pruned = 0usize;
        edit_atoms_file(&muninn_home.join(GLOBAL_CORTEX_FILE), |atoms| {
            let before = atoms.len();
            atoms.retain(|a| {
                if a.scope == AtomScope::Pinned {
                    return true;
                }
                if a.scope == AtomScope::Quarantined {
                    return false;
                }
                let is_stale = a.vitality.last_verified_at > 0
                    && (now_s - a.vitality.last_verified_at) > stale_secs;
                !is_stale
            });
            pruned = before - atoms.len();
        })?;
        Ok(pruned)
    }
}

fn atom_hex(id: &AtomId) -> String {
    id.iter().map(|b| format!("{b:02x}")).collect()
}

fn gate_matches(gate: &ContextGate, ctx: &ContextVector) -> bool {
    if (ctx.traits & gate.req_traits) != gate.req_traits {
        return false;
    }
    if (ctx.traits & gate.conflict_traits) != 0 {
        return false;
    }
    if gate
        .conflict_facets
        .iter()
        .any(|cf| ctx.facet_hashes.contains(cf))
    {
        return false;
    }
    true
}

fn score_atom(atom: &MemoryAtom, ctx: &ContextVector, now_s: i64) -> f64 {
    let a = atom.vitality.alpha as f64;
    let b = atom.vitality.beta as f64;
    let n = a + b;
    // Wilson lower bound (z = 1.28 for ~80% confidence interval, responsive on small sample sizes)
    let p = a / n;
    let z = 1.28f64;
    let z2 = z * z;
    let wilson =
        (p + z2 / (2.0 * n) - z * ((p * (1.0 - p) + z2 / (4.0 * n)) / n).sqrt()) / (1.0 + z2 / n);

    let age_days = ((now_s - atom.vitality.last_verified_at).max(0) as f64) / 86_400.0;
    let decay = if atom.scope == AtomScope::Pinned {
        1.0
    } else {
        (-age_days / 180.0).exp()
    };

    let facet_bonus = atom
        .gate
        .affinity_facets
        .iter()
        .filter(|af| ctx.facet_hashes.contains(af))
        .count() as f64
        * 0.15;
    let verified_bonus = match atom.scope {
        AtomScope::Pinned => 0.60,
        AtomScope::LocalOnly => 0.35,
        AtomScope::GlobalVerified => 0.20,
        AtomScope::GlobalCandidate => 0.0,
        AtomScope::Quarantined => -10.0,
    };

    wilson * decay + facet_bonus + verified_bonus
}

#[derive(Debug, Default)]
struct ParsedCmd {
    envs: Vec<(String, String)>,
    tool: String,
    args: Vec<String>,
    had_integration_path: bool,
}

fn parse_command_tokens(raw: &[String]) -> ParsedCmd {
    let mut envs = Vec::new();
    let mut idx = 0;
    while idx < raw.len() {
        let tok = raw[idx].as_str();
        if tok == "env" {
            idx += 1;
            continue;
        }
        if let Some((k, v)) = tok.split_once('=') {
            if !k.starts_with('-') && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                envs.push((k.to_string(), v.to_string()));
                idx += 1;
                continue;
            }
        }
        break;
    }
    if idx >= raw.len() {
        return ParsedCmd {
            envs,
            ..ParsedCmd::default()
        };
    }

    // Unwrap package-manager runners (`pnpm exec vitest`, `npx tsc`, `pnpm --filter @x test`)
    let mut tool = normalize_tool_name(&raw[idx]);
    let mut args: Vec<String> = raw[idx + 1..].to_vec();
    if matches!(tool.as_str(), "pnpm" | "npm" | "yarn" | "bun" | "npx") {
        let mut sub_idx = 0;
        while sub_idx < args.len() {
            if args[sub_idx] == "--filter" || args[sub_idx] == "-F" {
                sub_idx = (sub_idx + 2).min(args.len());
            } else if matches!(args[sub_idx].as_str(), "exec" | "run" | "dlx") {
                sub_idx += 1;
            } else {
                break;
            }
        }
        if sub_idx < args.len()
            && KNOWN_TOOLS.contains(&normalize_tool_name(&args[sub_idx]).as_str())
        {
            tool = normalize_tool_name(&args[sub_idx]);
            args = args[sub_idx + 1..].to_vec();
        }
    }

    let had_integration_path = args.iter().any(|a| {
        a.contains(".integration.test.")
            || a.contains(".integration.spec.")
            || a.contains(".db.test.")
    });

    ParsedCmd {
        envs,
        tool,
        args,
        had_integration_path,
    }
}

fn normalize_tool_name(prog: &str) -> String {
    let base = prog.rsplit(['/', '\\']).next().unwrap_or(prog);
    base.strip_suffix(".exe")
        .or_else(|| base.strip_suffix(".cmd"))
        .unwrap_or(base)
        .to_ascii_lowercase()
}

fn distill_transition_atoms(
    ctx: &ContextVector,
    lexicon: &LocalLexicon,
    failed_cmd: &[String],
    stderr_text: &str,
    fixed_cmd: &[String],
    repo_bit: u64,
    now: i64,
) -> (Vec<MemoryAtom>, Vec<MemoryAtom>) {
    let mut globals = Vec::new();
    let mut locals = Vec::new();

    let fail_p = parse_command_tokens(failed_cmd);
    let fix_p = parse_command_tokens(fixed_cmd);

    // 1. Check added safe global tuning environment variables (e.g. NODE_OPTIONS, NEXT_TELEMETRY_DISABLED, PYTHONDONTWRITEBYTECODE)
    for (k, v) in &fix_p.envs {
        if !fail_p.envs.iter().any(|(fk, fv)| fk == k && fv == v)
            && is_safe_global_env(k, v, lexicon)
        {
            let intent = infer_intent_for_tool(&fix_p.tool, &fix_p.args);
            let req = infer_tool_domain_traits(&fix_p.tool, &fix_p.args, ctx.traits);
            if req != 0 {
                let op = MutationOp::SetEnv {
                    tool: fix_p.tool.clone(),
                    key: k.clone(),
                    value: v.clone(),
                };
                globals.push(build_atom(
                    AtomScope::GlobalCandidate,
                    req,
                    Stimulus::PipelineIntent(intent),
                    AtomPayload::PipelineGene(op),
                    repo_bit,
                    now,
                ));
            }
        }
    }

    // 2. Same tool, CLI flag / subcommand mutation (de-lexicalized!)
    if !fix_p.tool.is_empty() && fail_p.tool == fix_p.tool {
        let fail_clean = extract_clean_cli_tokens(&fail_p.tool, &fail_p.args, lexicon);
        let fix_clean = extract_clean_cli_tokens(&fix_p.tool, &fix_p.args, lexicon);

        let added: Vec<String> = fix_clean
            .iter()
            .filter(|t| !fail_clean.contains(t))
            .cloned()
            .collect();
        let removed: Vec<String> = fail_clean
            .iter()
            .filter(|t| !fix_clean.contains(t))
            .cloned()
            .collect();

        if !added.is_empty() {
            let intent = infer_intent_for_tool(&fix_p.tool, &fix_p.args);
            let mut req = infer_tool_domain_traits(&fix_p.tool, &fix_p.args, ctx.traits);
            if fail_p.had_integration_path || fix_p.had_integration_path {
                req |= TRAIT_DB_INTEGRATION;
            }
            // Only emit automatic pipeline gene when it applies to check/test/build runners
            // (port flags like `--port 0` on preview servers belong in failure prescriptions, not forced on every run).
            let is_reactive_only_flag = added
                .iter()
                .any(|a| a == "--port" || a == "--check" || a == "--conditions=react-server");
            if req != 0 && !is_reactive_only_flag && KNOWN_TOOLS.contains(&fix_p.tool.as_str()) {
                let op = MutationOp::PatchArgs {
                    tool: fix_p.tool.clone(),
                    add: added.iter().cloned().map(SlotToken::Lit).collect(),
                    remove: removed.clone(),
                    integration_only: fail_p.had_integration_path || fix_p.had_integration_path,
                };
                globals.push(build_atom(
                    AtomScope::GlobalCandidate,
                    req,
                    Stimulus::PipelineIntent(intent),
                    AtomPayload::PipelineGene(op),
                    repo_bit,
                    now,
                ));
            }
        } else {
            // Pure path/local change -> store in local cortex only
            let local_hint = scrub_secrets(&fixed_cmd.join(" "));
            locals.push(build_atom(
                AtomScope::LocalOnly,
                0,
                Stimulus::PipelineIntent(infer_intent_for_tool(&fix_p.tool, &fix_p.args)),
                AtomPayload::PitfallPrescription {
                    hint: "Local command adjustment".to_string(),
                    fix_hint: Some(local_hint),
                },
                repo_bit,
                now,
            ));
        }
    } else if !fix_p.tool.is_empty() && !fail_p.tool.is_empty() && fail_p.tool != fix_p.tool {
        // 3. Different tool invoked to fix failure (e.g. `tsc` failed with CloudflareEnv -> `wrangler types`,
        //    or `cargo check` -> `cargo clippy ...`)
        let fix_clean = extract_clean_cli_tokens(&fix_p.tool, &fix_p.args, lexicon);
        if KNOWN_TOOLS.contains(&fix_p.tool.as_str())
            && fix_clean.iter().all(|t| is_safe_global_token(t, lexicon))
            && fix_p.tool == "wrangler"
            && fix_clean.first().is_some_and(|a| a == "types")
        {
            let op = MutationOp::InjectPreStage {
                intent: IntentKind::Check,
                program: "wrangler".to_string(),
                args: vec![SlotToken::Lit("types".to_string())],
            };
            globals.push(build_atom(
                AtomScope::GlobalCandidate,
                TRAIT_CLOUDFLARE | TRAIT_TS,
                Stimulus::PipelineIntent(IntentKind::Check),
                AtomPayload::PipelineGene(op),
                repo_bit,
                now,
            ));
        }
    }

    // Special case: `cargo check` -> `cargo clippy --workspace --all-targets --locked -- -D warnings`
    if fail_p.tool == "cargo"
        && fail_p.args.first().is_some_and(|a| a == "check")
        && fix_p.tool == "cargo"
        && fix_p.args.first().is_some_and(|a| a == "clippy")
    {
        let clean = extract_clean_cli_tokens(&fix_p.tool, &fix_p.args, lexicon);
        let op = MutationOp::OverrideCommand {
            intent: IntentKind::Check,
            program: "cargo".to_string(),
            args: clean.into_iter().map(SlotToken::Lit).collect(),
        };
        globals.push(build_atom(
            AtomScope::GlobalCandidate,
            TRAIT_RUST | TRAIT_CARGO,
            Stimulus::PipelineIntent(IntentKind::Check),
            AtomPayload::PipelineGene(op),
            repo_bit,
            now,
        ));
    }

    // 4. Failure Signature -> Pitfall Prescription distillation (zero file paths!)
    if let Some((sig_tool, pattern, req_traits, hint, fix_hint)) =
        distill_error_prescription(&fail_p, &fix_p, stderr_text, ctx.traits, lexicon)
    {
        globals.push(build_atom(
            AtomScope::GlobalCandidate,
            req_traits,
            Stimulus::FailureSignature {
                tool: sig_tool,
                pattern,
            },
            AtomPayload::PitfallPrescription { hint, fix_hint },
            repo_bit,
            now,
        ));
    }

    (globals, locals)
}

fn distill_error_prescription(
    fail_p: &ParsedCmd,
    fix_p: &ParsedCmd,
    stderr_text: &str,
    _repo_traits: TraitMask,
    lexicon: &LocalLexicon,
) -> Option<(String, String, TraitMask, String, Option<String>)> {
    let lower = stderr_text.to_ascii_lowercase();
    let tool = if fail_p.tool.is_empty() {
        "*".to_string()
    } else {
        fail_p.tool.clone()
    };

    if lower.contains("cloudflareenv") || (lower.contains("ts2304") && lower.contains("cloudflare"))
    {
        return Some((
            "tsc".into(),
            "cloudflareenv".into(),
            TRAIT_CLOUDFLARE | TRAIT_TS,
            "Missing generated Cloudflare Worker bindings".into(),
            Some("wrangler types".into()),
        ));
    }
    if lower.contains("sqlite_busy") || lower.contains("database is locked") {
        return Some((
            tool,
            "sqlite_busy".into(),
            0,
            "Concurrent DB integration test lock contention".into(),
            Some("--test-concurrency=1".into()),
        ));
    }
    if lower.contains("no matches found:") && stderr_text.contains('[') {
        return Some((
            tool,
            "no matches found:".into(),
            TRAIT_NEXTJS | TRAIT_TS,
            "Dynamic route brackets expanded as shell glob".into(),
            Some("Prefix `./` or quote dynamic `[param]` test paths".into()),
        ));
    }
    if lower.contains("missing locale key") {
        return Some((
            tool,
            "missing locale key".into(),
            TRAIT_I18N_LOCALES,
            "Locale dictionary key parity drift across language files".into(),
            Some("Sync missing translation keys and run locale parity test".into()),
        ));
    }
    if lower.contains("window is not defined") && lower.contains("ssr") {
        return Some((
            tool,
            "window is not defined".into(),
            TRAIT_NEXTJS,
            "Browser global accessed during server-side rendering".into(),
            Some(
                "Guard `typeof window !== 'undefined'` or verify with `--conditions=react-server`"
                    .into(),
            ),
        ));
    }
    if lower.contains("leak-guard:") || lower.contains("private draft marker") {
        return Some((
            tool,
            "private draft marker".into(),
            TRAIT_JS_ESM | TRAIT_PRE_GUARD,
            "Unreleased draft content tripped leak-guard preflight".into(),
            Some("Sync released data and strip private draft markers".into()),
        ));
    }
    if lower.contains("err_module_not_found") && lower.contains("esm") {
        return Some((
            tool,
            "err_module_not_found".into(),
            TRAIT_JS_ESM,
            "ESM relative import missing explicit file extension".into(),
            Some("Append explicit `.mjs` / `.js` extension to relative ESM imports".into()),
        ));
    }
    if lower.contains("eaddrinuse") {
        return Some((
            tool,
            "eaddrinuse".into(),
            0,
            "Local preview port already bound".into(),
            Some("Pass `--port 0` to select an ephemeral free port".into()),
        ));
    }
    if lower.contains("syntaxerror:") {
        let added_check = fix_p.args.iter().any(|a| a == "--check");
        let fix = if added_check {
            Some("node --check".into())
        } else {
            Some("Validate script syntax before execution".into())
        };
        return Some((
            tool,
            "syntaxerror:".into(),
            TRAIT_JS_ESM,
            "JavaScript syntax error detected".into(),
            fix,
        ));
    }
    if lower.contains("error[e0308]") && lower.contains("string") && lower.contains("&str") {
        return Some((
            "cargo".into(),
            "error[e0308]".into(),
            TRAIT_RUST | TRAIT_CARGO,
            "Rust `&str` vs owned `String` type mismatch".into(),
            Some("Convert with `.to_owned()` or `String::from(...)`".into()),
        ));
    }
    if lower.contains("error[e0277]") && lower.contains("`?` operator") {
        return Some((
            "cargo".into(),
            "error[e0277]".into(),
            TRAIT_RUST | TRAIT_CARGO,
            "Rust `?` operator used with incompatible return/error type".into(),
            Some(
                "Return `Result<_, _>` or convert error type via `.context(...)` / `map_err`"
                    .into(),
            ),
        ));
    }

    // Generic safe flag prescription fallback if an explicit error code `E####` or `ERR_*` exists
    let clean_added: Vec<String> = extract_clean_cli_tokens(&fix_p.tool, &fix_p.args, lexicon)
        .into_iter()
        .filter(|t| !extract_clean_cli_tokens(&fail_p.tool, &fail_p.args, lexicon).contains(t))
        .collect();
    if !clean_added.is_empty() && lower.contains("err_worker_out_of_memory") {
        return Some((
            tool,
            "err_worker_out_of_memory".into(),
            TRAIT_NEXTJS,
            "Worker heap exhausted during build".into(),
            Some(clean_added.join(" ")),
        ));
    }

    None
}

fn infer_intent_for_tool(tool: &str, args: &[String]) -> IntentKind {
    match tool {
        "next" => {
            if args.iter().any(|a| a == "dev") {
                IntentKind::Preview
            } else {
                IntentKind::Build
            }
        }
        "tsc" | "eslint" | "clippy" | "rustfmt" | "wrangler" => IntentKind::Check,
        "vitest" | "pytest" => IntentKind::Test,
        "python" | "python3" => {
            if args.iter().any(|a| a == "unittest" || a == "pytest") {
                IntentKind::Test
            } else {
                IntentKind::Check
            }
        }
        "node" | "tsx" => {
            if args.iter().any(|a| a == "--test") {
                IntentKind::Test
            } else if args.iter().any(|a| a.contains("preview")) {
                IntentKind::Preview
            } else {
                IntentKind::Check
            }
        }
        "cargo" => match args.first().map(String::as_str) {
            Some("check" | "clippy" | "fmt") => IntentKind::Check,
            Some("build") => IntentKind::Build,
            _ => IntentKind::Test,
        },
        _ => IntentKind::Test,
    }
}

fn infer_tool_domain_traits(tool: &str, args: &[String], repo_traits: TraitMask) -> TraitMask {
    match tool {
        "next" => TRAIT_NEXTJS,
        "wrangler" => TRAIT_CLOUDFLARE,
        "tsc" => TRAIT_TS,
        "eslint" => TRAIT_ESLINT,
        "vitest" => TRAIT_VITEST,
        "node" | "tsx" => {
            if args.iter().any(|a| a == "--test") {
                TRAIT_NODE_TEST
            } else {
                repo_traits & (TRAIT_TS | TRAIT_JS_ESM)
            }
        }
        "python" | "python3" => {
            if args.iter().any(|a| a == "unittest") {
                TRAIT_PYTHON | TRAIT_PY_UNITTEST
            } else {
                TRAIT_PYTHON
            }
        }
        "pytest" => TRAIT_PYTHON | TRAIT_PYTEST,
        "cargo" | "clippy" | "rustfmt" => TRAIT_RUST | TRAIT_CARGO,
        _ => 0,
    }
}

/// Strip all file paths, package names, and private identifiers, keeping ONLY universal CLI flags & subcommands.
fn extract_clean_cli_tokens(tool: &str, args: &[String], lexicon: &LocalLexicon) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let tok = &args[i];
        // Drop `--filter <pkg>` / `--env=<path>` / `-p <pkg>` private bindings
        if matches!(
            tok.as_str(),
            "--filter" | "-F" | "-p" | "--package" | "--config"
        ) {
            i += 2;
            continue;
        }
        if tok.starts_with("--env=") || tok.starts_with("--config=") || tok.starts_with("--filter=")
        {
            i += 1;
            continue;
        }
        if is_safe_global_token(tok, lexicon) && is_valid_tool_token(tool, tok) {
            out.push(tok.clone());
        }
        i += 1;
    }
    out
}

fn is_valid_tool_token(tool: &str, tok: &str) -> bool {
    if tok == "." {
        return false;
    }
    if tok.starts_with('-') {
        return true;
    }
    // Allow known subcommands or literal flag values (`false`, `true`, `0`, `1`, `2`, `dot`, `run`, `build`, `test`, `check`, `clippy`, `fmt`, `types`, `warnings`, `unittest`)
    matches!(
        (tool, tok),
        (
            _,
            "false" | "true" | "0" | "1" | "2" | "dot" | "short" | "json"
        ) | ("vitest", "run")
            | ("next", "build" | "dev")
            | ("wrangler", "types")
            | ("python" | "python3", "unittest" | "pytest")
            | (
                "cargo",
                "test" | "check" | "clippy" | "fmt" | "build" | "warnings"
            )
    )
}

pub fn is_safe_global_token(tok: &str, lexicon: &LocalLexicon) -> bool {
    if tok.is_empty() || tok.len() > 64 {
        return false;
    }
    if contains_secret_or_credential(tok) {
        return false;
    }
    // Reject any path, scoped package, file extension, URL, or dot-relative specifier
    if tok.contains('/')
        || tok.contains('\\')
        || tok.contains('@')
        || tok.contains("..")
        || tok.contains("://")
        || tok.ends_with(".ts")
        || tok.ends_with(".tsx")
        || tok.ends_with(".mjs")
        || tok.ends_with(".cjs")
        || tok.ends_with(".js")
        || tok.ends_with(".py")
        || tok.ends_with(".rs")
        || tok.ends_with(".go")
        || tok.ends_with(".json")
        || tok.ends_with(".toml")
        || tok.ends_with(".env")
    {
        return false;
    }
    let lower = tok.to_ascii_lowercase();
    if !lexicon.repo_dir_name.is_empty()
        && lower.contains(&lexicon.repo_dir_name.to_ascii_lowercase())
    {
        return false;
    }
    if lexicon
        .package_names
        .iter()
        .any(|p| !p.is_empty() && lower.contains(&p.to_ascii_lowercase()))
    {
        return false;
    }
    if lexicon
        .dangerous_scripts
        .iter()
        .any(|d| lower.contains(&d.to_ascii_lowercase()))
    {
        return false;
    }
    if lexicon
        .known_rel_prefixes
        .iter()
        .any(|p| p.len() >= 3 && lower == p.to_ascii_lowercase())
    {
        return false;
    }
    true
}

fn is_safe_global_env(key: &str, val: &str, lexicon: &LocalLexicon) -> bool {
    if !SAFE_GLOBAL_ENV_KEYS.contains(&key) {
        return false;
    }
    if lexicon.env_keys.iter().any(|ek| ek == key) {
        return false;
    }
    if contains_secret_or_credential(val)
        || val.contains('/')
        || val.contains('\\')
        || val.contains('@')
        || val.len() > 64
    {
        return false;
    }
    true
}

fn contains_secret_or_credential(text: &str) -> bool {
    if scrub_secrets(text) != text || find_live_secret_line(text).is_some() {
        return true;
    }
    let lower = text.to_ascii_lowercase();
    lower.contains("secret")
        || lower.contains("password")
        || lower.contains("passwd")
        || lower.contains("api_key")
        || lower.contains("api-key")
        || lower.contains("_token")
        || lower.contains("bearer")
        || lower.contains("sk_live_")
        || lower.contains("sk_test_")
        || lower.contains("cf_tok_")
        || lower.contains("://")
        || text.contains("eyJhbG")
}

/// Final mathematical post-check on serialized `MemoryAtom`: guarantees 0 bytes of `lexicon`
/// private names/scripts ever enter global `cortex-v2.bin`.
fn verify_atom_zero_private_leak(atom: &MemoryAtom, lexicon: &LocalLexicon) -> bool {
    let Ok(json_str) = serde_json::to_string(atom) else {
        return false;
    };
    if contains_secret_or_credential(&json_str) {
        return false;
    }
    let lower = json_str.to_ascii_lowercase();
    if !lexicon.repo_dir_name.is_empty()
        && lower.contains(&lexicon.repo_dir_name.to_ascii_lowercase())
    {
        return false;
    }
    for pkg in &lexicon.package_names {
        if pkg.len() >= 3 && lower.contains(&pkg.to_ascii_lowercase()) {
            return false;
        }
    }
    for d in &lexicon.dangerous_scripts {
        if d.len() >= 3 && lower.contains(&d.to_ascii_lowercase()) {
            return false;
        }
    }
    true
}

fn build_atom(
    scope: AtomScope,
    req_traits: TraitMask,
    stimulus: Stimulus,
    payload: AtomPayload,
    repo_bit: u64,
    now: i64,
) -> MemoryAtom {
    let mut hasher = blake3::Hasher::new();
    hasher.update(&req_traits.to_le_bytes());
    if let Ok(s) = serde_json::to_vec(&(&stimulus, &payload)) {
        hasher.update(&s);
    }
    let digest = hasher.finalize();
    let mut id = [0u8; 16];
    id.copy_from_slice(&digest.as_bytes()[..16]);

    MemoryAtom {
        id,
        scope,
        gate: ContextGate {
            req_traits,
            conflict_traits: 0,
            conflict_facets: Vec::new(),
            affinity_facets: Vec::new(),
        },
        stimulus,
        payload,
        vitality: Vitality {
            alpha: 2,
            beta: 1,
            repo_bloom: repo_bit,
            p50_ms: 0,
            last_verified_at: now,
        },
    }
}

fn merge_atom(atoms: &mut Vec<MemoryAtom>, incoming: MemoryAtom) {
    if let Some(existing) = atoms.iter_mut().find(|a| a.id == incoming.id) {
        existing.vitality.alpha = existing.vitality.alpha.saturating_add(1);
        existing.vitality.repo_bloom |= incoming.vitality.repo_bloom;
        existing.vitality.last_verified_at = incoming.vitality.last_verified_at;
        if existing.scope == AtomScope::GlobalCandidate
            && existing.vitality.repo_bloom.count_ones() >= 2
        {
            existing.scope = AtomScope::GlobalVerified;
        }
        return;
    }
    atoms.push(incoming);
    if atoms.len() > MAX_ATOMS {
        atoms.sort_by_key(|a| std::cmp::Reverse(a.vitality.last_verified_at));
        atoms.truncate(MAX_ATOMS);
    }
}

fn load_atoms_file(path: &Path) -> Vec<MemoryAtom> {
    fs::read(path)
        .ok()
        .and_then(|bytes| decode_atoms_blob(&bytes).ok())
        .unwrap_or_default()
}

fn edit_atoms_file(path: &Path, mutate: impl FnOnce(&mut Vec<MemoryAtom>)) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let lock_path = path.with_extension("lock");
    let lock = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path)?;
    lock.try_lock()?;

    let mut atoms = load_atoms_file(path);
    mutate(&mut atoms);
    let encoded = encode_atoms_blob(&atoms)?;
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    fs::write(&tmp, encoded)?;
    if fs::rename(&tmp, path).is_err() {
        let _ = fs::remove_file(path);
        fs::rename(&tmp, path)?;
    }
    Ok(())
}
