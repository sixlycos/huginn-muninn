#![forbid(unsafe_code)]

use std::cmp::Ordering;
use std::fs::{self, File};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

use anyhow::{bail, ensure, Result};
use chrono::Utc;
use muninn_polyglot::fingerprint::{decode_atoms_blob, encode_atoms_blob};
use muninn_protocol::cortex::{
    shell_words_split, AtomId, AtomPayload, AtomScope, ContextGate, ContextVector, IntentKind,
    LocalLexicon, MemoryAtom, MutationOp, SlotToken, Stimulus, TraitMask, Vitality, TRAIT_CARGO,
    TRAIT_CLOUDFLARE, TRAIT_DB_INTEGRATION, TRAIT_ESLINT, TRAIT_I18N_LOCALES, TRAIT_JS_ESM,
    TRAIT_MACOS, TRAIT_NEXTJS, TRAIT_NODE_TEST, TRAIT_NON_TTY, TRAIT_PREVIEW_SCRIPT,
    TRAIT_PRE_GUARD, TRAIT_PYTEST, TRAIT_PYTHON, TRAIT_PY_UNITTEST, TRAIT_RUST, TRAIT_TS,
    TRAIT_VITEST,
};
use muninn_recorder::signals::scrub_secrets;
use muninn_rules::local_safety::find_live_secret_line;

const GLOBAL_CORTEX_FILE: &str = "cortex-v2.bin";
const LOCAL_CORTEX_FILE: &str = "local-cortex-v2.bin";
const MAX_ATOMS: usize = 4096;
static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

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

/// Strictly curated universal CLI flags that can never filter out tests into a 0-test false green
/// or leak business identifiers across repositories.
const ALLOWED_GLOBAL_EXACT_FLAGS: &[&str] = &[
    "--",
    "--locked",
    "--offline",
    "--workspace",
    "--all",
    "--all-targets",
    "--all-features",
    "--check",
    "--noEmit",
    "--bail",
    "--bail=1",
    "--max-warnings=0",
    "--test-concurrency=1",
    "--test-concurrency=2",
    "--test-reporter=dot",
    "--test-reporter=spec",
    "--reporter=dot",
    "--pool=forks",
    "--pool=threads",
    "--no-file-parallelism",
    "--watch=false",
    "--no-watch",
    "--tb=short",
    "--maxfail=1",
    "-q",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CortexLearnMode {
    Off,
    ProjectOnly,
    Shared,
}

pub fn cortex_learn_mode() -> CortexLearnMode {
    match std::env::var("MUNINN_LEARN").as_deref() {
        Ok(v) if v.eq_ignore_ascii_case("off") || v == "0" => CortexLearnMode::Off,
        Ok(v) if v.eq_ignore_ascii_case("project") => CortexLearnMode::ProjectOnly,
        _ => CortexLearnMode::Shared,
    }
}

pub struct CortexStore;

impl CortexStore {
    pub fn load_global(muninn_home: &Path) -> Vec<MemoryAtom> {
        if cortex_learn_mode() != CortexLearnMode::Shared {
            return Vec::new();
        }
        load_atoms_file(&muninn_home.join(GLOBAL_CORTEX_FILE))
    }

    pub fn load_local(local_dir: Option<&Path>) -> Vec<MemoryAtom> {
        if cortex_learn_mode() == CortexLearnMode::Off {
            return Vec::new();
        }
        local_dir
            .map(|d| load_atoms_file(&d.join(LOCAL_CORTEX_FILE)))
            .unwrap_or_default()
    }

    pub fn upsert_global(muninn_home: &Path, incoming: MemoryAtom) {
        if cortex_learn_mode() != CortexLearnMode::Shared {
            return;
        }
        let _ = edit_atoms_file(&muninn_home.join(GLOBAL_CORTEX_FILE), |atoms| {
            merge_atom(atoms, incoming);
            Ok(())
        });
    }

    pub fn upsert_local(local_dir: &Path, incoming: MemoryAtom) {
        if cortex_learn_mode() == CortexLearnMode::Off {
            return;
        }
        let _ = edit_atoms_file(&local_dir.join(LOCAL_CORTEX_FILE), |atoms| {
            merge_atom(atoms, incoming);
            Ok(())
        });
    }

    /// Unwrap leading `env`, `KEY=VAL`, and `npx`/`pnpm exec` wrappers to extract the canonical primary tool name.
    pub fn extract_primary_tool(cmd: &str) -> String {
        let words = shell_words_split(cmd);
        parse_command_tokens(&words).tool
    }

    /// Check whether `tool` is a known build/test/runtime toolchain binary (excluding read-only shell diagnostics like `git`/`ls`/`rg`).
    pub fn is_known_build_or_test_tool(tool: &str) -> bool {
        KNOWN_TOOLS.contains(&tool)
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
        let mode = cortex_learn_mode();
        if mode == CortexLearnMode::Off {
            return;
        }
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

        match mode {
            CortexLearnMode::Shared => {
                for atom in global_atoms {
                    if verify_atom_zero_private_leak(&atom, lexicon) {
                        Self::upsert_global(muninn_home, atom);
                    }
                }
            }
            CortexLearnMode::ProjectOnly => {
                if let Some(ldir) = local_dir {
                    for mut atom in global_atoms {
                        atom.scope = AtomScope::LocalOnly;
                        Self::upsert_local(ldir, atom);
                    }
                }
            }
            CortexLearnMode::Off => {}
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
        local_dir: Option<&Path>,
        ctx: &ContextVector,
        lexicon: &LocalLexicon,
        cmd: &[String],
    ) {
        let mode = cortex_learn_mode();
        if mode == CortexLearnMode::Off || contains_secret_or_credential(&cmd.join(" ")) {
            return;
        }
        let repo_bit = 1u64 << (ctx.repo_id_hash % 64);
        let now = Utc::now().timestamp();
        let parsed = parse_command_tokens(cmd);

        let mut candidates = Vec::new();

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
            candidates.push(build_atom(
                AtomScope::GlobalCandidate,
                TRAIT_RUST | TRAIT_CARGO,
                Stimulus::PipelineIntent(IntentKind::Check),
                AtomPayload::PipelineGene(op),
                repo_bit,
                now,
            ));
        }

        // 2. Local preview script convention (`node scripts/preview-local.mjs`)
        if parsed.tool == "node" && parsed.args.iter().any(|a| a.ends_with("preview-local.mjs")) {
            let op = MutationOp::OverrideCommand {
                intent: IntentKind::Preview,
                program: "node".to_string(),
                args: vec![SlotToken::LocalBin("preview-entry".to_string())],
            };
            candidates.push(build_atom(
                AtomScope::GlobalCandidate,
                TRAIT_PREVIEW_SCRIPT,
                Stimulus::PipelineIntent(IntentKind::Preview),
                AtomPayload::PipelineGene(op),
                repo_bit,
                now,
            ));
        }

        for mut atom in candidates {
            if !verify_atom_zero_private_leak(&atom, lexicon) {
                continue;
            }
            if mode == CortexLearnMode::ProjectOnly {
                if let Some(ldir) = local_dir {
                    atom.scope = AtomScope::LocalOnly;
                    Self::upsert_local(ldir, atom);
                }
            } else {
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
        if cortex_learn_mode() == CortexLearnMode::Off {
            return Vec::new();
        }
        let now = Utc::now().timestamp();
        let mut all = Self::load_local(local_dir);
        all.extend(Self::load_global(muninn_home));

        let mut matched: Vec<(f64, MemoryAtom)> = all
            .into_iter()
            .filter(|a| a.scope != AtomScope::Quarantined)
            .filter(|a| a.stimulus == Stimulus::PipelineIntent(intent))
            .filter(|a| matches!(a.payload, AtomPayload::PipelineGene(_)))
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
        if cortex_learn_mode() == CortexLearnMode::Off {
            return None;
        }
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
        local_dir: Option<&Path>,
        atom_ids: &[AtomId],
        ctx: &ContextVector,
        elapsed_ms: u32,
    ) {
        let mode = cortex_learn_mode();
        if mode == CortexLearnMode::Off || atom_ids.is_empty() {
            return;
        }
        let repo_bit = 1u64 << (ctx.repo_id_hash % 64);
        let now = Utc::now().timestamp();
        let apply = |atoms: &mut Vec<MemoryAtom>| -> Result<()> {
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
            Ok(())
        };
        if mode == CortexLearnMode::Shared {
            let _ = edit_atoms_file(&muninn_home.join(GLOBAL_CORTEX_FILE), apply);
        }
        if let Some(ldir) = local_dir {
            let _ = edit_atoms_file(&ldir.join(LOCAL_CORTEX_FILE), apply);
        }
    }

    /// Self-healing feedback when a speculative gene caused failure and fallback succeeded:
    /// ONLY penalizes `speculative_atom_ids`, protects `Pinned` atoms first, and masks out host constants!
    pub fn record_gene_rollback(
        muninn_home: &Path,
        local_dir: Option<&Path>,
        speculative_atom_ids: &[AtomId],
        ctx: &ContextVector,
    ) {
        let mode = cortex_learn_mode();
        if mode == CortexLearnMode::Off || speculative_atom_ids.is_empty() {
            return;
        }
        let host_constant_mask = !(TRAIT_NON_TTY | TRAIT_MACOS);
        let apply = |atoms: &mut Vec<MemoryAtom>| -> Result<()> {
            for atom in atoms.iter_mut() {
                if !speculative_atom_ids.contains(&atom.id) {
                    continue;
                }
                if atom.scope == AtomScope::Pinned {
                    continue;
                }
                atom.vitality.beta = atom.vitality.beta.saturating_add(2);
                let extra_traits = (ctx.traits & !atom.gate.req_traits) & host_constant_mask;
                if extra_traits != 0 {
                    atom.gate.conflict_traits |= extra_traits;
                }
                for fh in &ctx.facet_hashes {
                    if !atom.gate.conflict_facets.contains(fh) {
                        atom.gate.conflict_facets.push(*fh);
                    }
                }
                if atom.vitality.beta > atom.vitality.alpha + 2
                    || (extra_traits == 0 && ctx.facet_hashes.is_empty())
                {
                    atom.scope = AtomScope::Quarantined;
                }
            }
            Ok(())
        };
        if mode == CortexLearnMode::Shared {
            let _ = edit_atoms_file(&muninn_home.join(GLOBAL_CORTEX_FILE), apply);
        }
        if let Some(ldir) = local_dir {
            let _ = edit_atoms_file(&ldir.join(LOCAL_CORTEX_FILE), apply);
        }
    }

    pub fn pin_by_prefix(
        muninn_home: &Path,
        local_dir: Option<&Path>,
        hex_prefix: &str,
    ) -> Result<usize> {
        let p = validate_hex_prefix(hex_prefix)?;
        let include_global = cortex_learn_mode() == CortexLearnMode::Shared;
        ensure_unambiguous_prefix(muninn_home, local_dir, include_global, &p)?;

        let mut count = 0usize;
        let pin_fn = |atoms: &mut Vec<MemoryAtom>, cnt: &mut usize| -> Result<()> {
            for a in atoms.iter_mut() {
                if atom_hex(&a.id).starts_with(&p) {
                    if a.scope == AtomScope::Quarantined {
                        bail!("该记忆处于冲突隔离态（Quarantined），禁止直接钉为铁律；请先删除或重新验证。");
                    }
                    a.scope = AtomScope::Pinned;
                    *cnt += 1;
                }
            }
            Ok(())
        };

        if include_global {
            edit_atoms_file(&muninn_home.join(GLOBAL_CORTEX_FILE), |atoms| {
                pin_fn(atoms, &mut count)
            })?;
        }
        if let Some(ldir) = local_dir {
            edit_atoms_file(&ldir.join(LOCAL_CORTEX_FILE), |atoms| {
                pin_fn(atoms, &mut count)
            })?;
        }
        ensure!(count > 0, "未找到编号前缀为 `{p}` 的记忆条目");
        Ok(count)
    }

    pub fn delete_by_prefix(
        muninn_home: &Path,
        local_dir: Option<&Path>,
        hex_prefix: &str,
    ) -> Result<usize> {
        let p = validate_hex_prefix(hex_prefix)?;
        let include_global = cortex_learn_mode() == CortexLearnMode::Shared;
        ensure_unambiguous_prefix(muninn_home, local_dir, include_global, &p)?;

        let mut removed = 0usize;
        if include_global {
            edit_atoms_file(&muninn_home.join(GLOBAL_CORTEX_FILE), |atoms| {
                let before = atoms.len();
                atoms.retain(|a| !atom_hex(&a.id).starts_with(&p));
                removed += before - atoms.len();
                Ok(())
            })?;
        }
        if let Some(ldir) = local_dir {
            edit_atoms_file(&ldir.join(LOCAL_CORTEX_FILE), |atoms| {
                let before = atoms.len();
                atoms.retain(|a| !atom_hex(&a.id).starts_with(&p));
                removed += before - atoms.len();
                Ok(())
            })?;
        }
        ensure!(removed > 0, "未找到编号前缀为 `{p}` 的记忆条目");
        Ok(removed)
    }

    pub fn prune_quarantined_and_stale(
        muninn_home: &Path,
        local_dir: Option<&Path>,
        now_s: i64,
        stale_secs: i64,
    ) -> Result<usize> {
        let include_global = cortex_learn_mode() == CortexLearnMode::Shared;
        let mut pruned = 0usize;
        let retain_active = |a: &MemoryAtom| -> bool {
            if a.scope == AtomScope::Pinned {
                return true;
            }
            if a.scope == AtomScope::Quarantined {
                return false;
            }
            let is_stale = a.vitality.last_verified_at > 0
                && (now_s - a.vitality.last_verified_at) > stale_secs;
            !is_stale
        };

        if include_global {
            edit_atoms_file(&muninn_home.join(GLOBAL_CORTEX_FILE), |atoms| {
                let before = atoms.len();
                atoms.retain(retain_active);
                pruned += before - atoms.len();
                Ok(())
            })?;
        }
        if let Some(ldir) = local_dir {
            edit_atoms_file(&ldir.join(LOCAL_CORTEX_FILE), |atoms| {
                let before = atoms.len();
                atoms.retain(retain_active);
                pruned += before - atoms.len();
                Ok(())
            })?;
        }
        Ok(pruned)
    }
}

fn validate_hex_prefix(raw: &str) -> Result<String> {
    let p = raw.trim().trim_start_matches('#').to_ascii_lowercase();
    ensure!(
        p.len() >= 4 && p.chars().all(|c| c.is_ascii_hexdigit()),
        "记忆短编号至少需提供 4 位十六进制字符（如 `7f3a`），以防误操作整库"
    );
    Ok(p)
}

fn ensure_unambiguous_prefix(
    muninn_home: &Path,
    local_dir: Option<&Path>,
    include_global: bool,
    prefix: &str,
) -> Result<()> {
    let mut matched_ids = std::collections::BTreeSet::new();
    if include_global {
        for a in load_atoms_file(&muninn_home.join(GLOBAL_CORTEX_FILE)) {
            let h = atom_hex(&a.id);
            if h.starts_with(prefix) {
                matched_ids.insert(h);
            }
        }
    }
    if let Some(ldir) = local_dir {
        for a in load_atoms_file(&ldir.join(LOCAL_CORTEX_FILE)) {
            let h = atom_hex(&a.id);
            if h.starts_with(prefix) {
                matched_ids.insert(h);
            }
        }
    }
    if matched_ids.len() > 1 {
        bail!(
            "编号前缀 `{prefix}` 同时匹配了 {} 条不同记忆，请提供更长的编号前缀消歧",
            matched_ids.len()
        );
    }
    Ok(())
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
    if atom.vitality.alpha == 0 && atom.vitality.beta == 0 {
        return 0.0;
    }
    let a = atom.vitality.alpha as f64;
    let b = atom.vitality.beta as f64;
    let n = a + b;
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
            if !k.is_empty()
                && !k.starts_with('-')
                && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            {
                let clean_val = strip_matching_outer_quotes(v);
                envs.push((k.to_string(), clean_val.to_string()));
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

    let mut tool = normalize_tool_name(&raw[idx]);
    let mut args: Vec<String> = raw[idx + 1..]
        .iter()
        .map(|s| strip_matching_outer_quotes(s).to_string())
        .collect();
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

fn strip_matching_outer_quotes(s: &str) -> &str {
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

fn normalize_tool_name(prog: &str) -> String {
    let trimmed = strip_matching_outer_quotes(prog);
    let base = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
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

    // 1. Check added safe global tuning environment variables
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

    // 2. Same tool, CLI flag / subcommand mutation (de-lexicalized via strict allowlist!)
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
            if req != 0 && KNOWN_TOOLS.contains(&fix_p.tool.as_str()) {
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
        } else if !stderr_text.trim().is_empty() {
            // Pure path/local change -> store sanitized recallable FailureSignature in local cortex only
            let local_hint = sanitize_local_command_hint(fixed_cmd);
            let sig_pat: String = scrub_secrets(stderr_text)
                .lines()
                .next()
                .unwrap_or("error")
                .trim()
                .chars()
                .take(48)
                .collect();
            if !sig_pat.is_empty() && !local_hint.is_empty() {
                locals.push(build_atom(
                    AtomScope::LocalOnly,
                    0,
                    Stimulus::FailureSignature {
                        tool: fix_p.tool.clone(),
                        pattern: sig_pat,
                    },
                    AtomPayload::PitfallPrescription {
                        hint: "Local command adjustment".to_string(),
                        fix_hint: Some(local_hint),
                    },
                    repo_bit,
                    now,
                ));
            }
        }
    } else if !fix_p.tool.is_empty() && !fail_p.tool.is_empty() && fail_p.tool != fix_p.tool {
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

    // Failure Signature -> Pitfall Prescription distillation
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
            "Dynamic route brackets expanded as shell/picomatch glob".into(),
            Some(
                "Escape brackets for `node --test` (e.g. `'src/app/[[]id[]]/route.test.ts'`) or quote path"
                    .into(),
            ),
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

/// Strip all file paths, package names, test-filter arguments, and private identifiers,
/// keeping ONLY allowlisted universal CLI flags & position-validated subcommands.
fn extract_clean_cli_tokens(tool: &str, args: &[String], lexicon: &LocalLexicon) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let tok = args[i].as_str();
        let next = args.get(i + 1).map(String::as_str);

        // 1. Explicitly paired universal two-word flags
        if let Some(n) = next {
            let valid_pair = match (tok, n) {
                ("--pretty", "false" | "true") => true,
                ("-D", "warnings") => true,
                ("--reporter" | "--test-reporter", "dot" | "spec") => true,
                ("--bail", "1") => true,
                ("-m", "unittest" | "pytest") if matches!(tool, "python" | "python3") => true,
                _ => false,
            };
            if valid_pair && is_safe_global_token(tok, lexicon) && is_safe_global_token(n, lexicon)
            {
                out.push(tok.to_string());
                out.push(n.to_string());
                i += 2;
                continue;
            }
        }

        // 2. Drop two-word selector/filter/path/unknown flags TOGETHER with their non-flag value
        // so orphan values (like `"json"` after `--format json` or `"foo"` after `--grep foo`) never enter global memory!
        if matches!(
            tok,
            "--filter"
                | "-F"
                | "-p"
                | "--package"
                | "--config"
                | "-c"
                | "-k"
                | "-t"
                | "--grep"
                | "--test-name-pattern"
                | "--testNamePattern"
                | "--port"
                | "--env-file"
                | "--format"
                | "--incremental"
        ) {
            i += 2;
            continue;
        }
        if tok.starts_with('-')
            && tok != "--"
            && !tok.contains('=')
            && !ALLOWED_GLOBAL_EXACT_FLAGS.contains(&tok)
        {
            if next.is_some_and(|n| !n.starts_with('-')) {
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }

        if is_safe_global_token(tok, lexicon) && is_valid_tool_token(tool, tok, i) {
            out.push(tok.to_string());
        }
        i += 1;
    }
    out
}

fn is_valid_tool_token(tool: &str, tok: &str, pos: usize) -> bool {
    if ALLOWED_GLOBAL_EXACT_FLAGS.contains(&tok) {
        return true;
    }
    // Subcommands are ONLY valid at position 0 (never as trailing test-name filter arguments!)
    if pos == 0 {
        return matches!(
            (tool, tok),
            ("vitest", "run")
                | ("next", "build" | "dev")
                | ("wrangler", "types")
                | ("cargo", "test" | "check" | "clippy" | "fmt" | "build")
                | ("go", "test" | "vet" | "build")
        );
    }
    false
}

/// Returns true for compile-time static CLI binaries, universal flags, safe env keys, and
/// subcommands so repos named `test`, `check`, or `run` never self-censor standard tool invocations.
fn is_compile_time_cli_token(tok: &str) -> bool {
    KNOWN_TOOLS.contains(&tok)
        || ALLOWED_GLOBAL_EXACT_FLAGS.contains(&tok)
        || SAFE_GLOBAL_ENV_KEYS.contains(&tok)
        || matches!(
            tok,
            "run"
                | "test"
                | "check"
                | "clippy"
                | "fmt"
                | "build"
                | "dev"
                | "types"
                | "vet"
                | "unittest"
                | "pytest"
                | "warnings"
                | "-D"
                | "--pretty"
                | "true"
                | "false"
                | "dot"
                | "spec"
                | "1"
        )
}

pub fn is_safe_global_token(tok: &str, lexicon: &LocalLexicon) -> bool {
    if tok.is_empty() || tok.len() > 64 {
        return false;
    }
    if contains_secret_or_credential(tok) {
        return false;
    }
    if tok.contains('/')
        || tok.contains('\\')
        || tok.contains('@')
        || tok.contains('"')
        || tok.contains('\'')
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
    if lexicon
        .dangerous_scripts
        .iter()
        .any(|d| lower.contains(&d.to_ascii_lowercase()))
    {
        return false;
    }
    if !is_compile_time_cli_token(tok) {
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
            .known_rel_prefixes
            .iter()
            .any(|p| p.len() >= 3 && lower == p.to_ascii_lowercase())
        {
            return false;
        }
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
    if val.is_empty()
        || val.len() > 64
        || contains_secret_or_credential(val)
        || val.contains('/')
        || val.contains('\\')
        || val.contains('@')
        || val.contains('"')
        || val.contains('\'')
        || val.contains(';')
        || val.contains('$')
    {
        return false;
    }
    if key == "NODE_OPTIONS" {
        return val
            .split_whitespace()
            .all(|part| part.starts_with("--max-old-space-size=") || part == "--no-warnings");
    }
    true
}

fn contains_secret_or_credential(text: &str) -> bool {
    if scrub_secrets(text) != text || find_live_secret_line(text).is_some() {
        return true;
    }
    let lower = text.to_ascii_lowercase();
    if lower.contains("secret")
        || lower.contains("password")
        || lower.contains("passwd")
        || lower.contains("api_key")
        || lower.contains("api-key")
        || lower.contains("_token")
        || lower.contains("bearer")
        || lower.contains("authorization")
        || lower.contains("cookie=")
        || lower.contains("--env-file")
        || lower.contains("--env=")
        || lower.contains("sk_live_")
        || lower.contains("sk_test_")
        || lower.contains("cf_tok_")
        || lower.contains("ghp_")
        || lower.contains("github_pat_")
        || lower.contains("xoxb-")
        || lower.contains("xoxp-")
        || lower.contains("://")
        || text.contains("eyJhbG")
        || text.contains("AIza")
    {
        return true;
    }
    // Check `KEY=VAL` tokens for any sensitive env key suffix (`_KEY=`, `_AUTH=`, `_PASS=`, `_PWD=`, `_TOKEN=`)
    for word in text.split_whitespace() {
        if let Some((k, v)) = word.split_once('=') {
            let ku = k.trim_start_matches('-').to_ascii_uppercase();
            if !v.is_empty()
                && !SAFE_GLOBAL_ENV_KEYS.contains(&ku.as_str())
                && (ku.ends_with("_KEY")
                    || ku == "KEY"
                    || ku.ends_with("_AUTH")
                    || ku.ends_with("_TOKEN")
                    || ku.ends_with("_SECRET")
                    || ku.ends_with("_PASS")
                    || ku.ends_with("_PWD")
                    || ku.ends_with("_CREDENTIAL"))
            {
                return true;
            }
        }
    }
    false
}

fn sanitize_local_command_hint(tokens: &[String]) -> String {
    let mut clean = Vec::with_capacity(tokens.len());
    for tok in tokens {
        if tok.starts_with("--env-file") || tok.starts_with("--env=") {
            clean.push("--env-file=[REDACTED]".to_string());
            continue;
        }
        if let Some((k, _v)) = tok.split_once('=') {
            if !k.is_empty()
                && !k.starts_with('-')
                && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            {
                if SAFE_GLOBAL_ENV_KEYS.contains(&k) {
                    clean.push(scrub_secrets(tok));
                } else {
                    clean.push(format!("{k}=[REDACTED]"));
                }
                continue;
            }
        }
        // Redact absolute host paths (`/Users/...`, `/home/...`, `C:\Users\...`, `/private/...`)
        let norm = tok.replace('\\', "/");
        if norm.starts_with("/Users/")
            || norm.starts_with("/home/")
            || norm.starts_with("/private/")
            || norm.starts_with("/var/")
            || (norm.len() > 3 && norm.as_bytes()[1] == b':' && norm.as_bytes()[2] == b'/')
        {
            let base = norm.rsplit('/').next().unwrap_or("file");
            clean.push(format!("<local-path>/{base}"));
            continue;
        }
        clean.push(scrub_secrets(tok));
    }
    clean.join(" ")
}

fn collect_atom_user_strings<'a>(atom: &'a MemoryAtom, out: &mut Vec<&'a str>) {
    let push_slot = |slot: &'a SlotToken, out: &mut Vec<&'a str>| match slot {
        SlotToken::Lit(s) | SlotToken::LocalBin(s) => out.push(s.as_str()),
        SlotToken::ZonePkgName | SlotToken::ZoneRelRoot | SlotToken::AffectedTargets => {}
    };
    match &atom.stimulus {
        Stimulus::PipelineIntent(_) => {}
        Stimulus::FailureSignature { tool, pattern } => {
            out.push(tool.as_str());
            out.push(pattern.as_str());
        }
    }
    match &atom.payload {
        AtomPayload::PipelineGene(op) => match op {
            MutationOp::PatchArgs {
                tool, add, remove, ..
            } => {
                out.push(tool.as_str());
                for slot in add {
                    push_slot(slot, out);
                }
                for r in remove {
                    out.push(r.as_str());
                }
            }
            MutationOp::SetEnv { tool, key, value } => {
                out.push(tool.as_str());
                out.push(key.as_str());
                out.push(value.as_str());
            }
            MutationOp::WrapRunner { tool, prefix } => {
                out.push(tool.as_str());
                for slot in prefix {
                    push_slot(slot, out);
                }
            }
            MutationOp::InjectPreStage { program, args, .. }
            | MutationOp::OverrideCommand { program, args, .. } => {
                out.push(program.as_str());
                for slot in args {
                    push_slot(slot, out);
                }
            }
            MutationOp::EnforceNonInteractive {
                tool, add_flags, ..
            } => {
                out.push(tool.as_str());
                for f in add_flags {
                    out.push(f.as_str());
                }
            }
        },
        AtomPayload::PitfallPrescription { hint, fix_hint } => {
            out.push(hint.as_str());
            if let Some(fh) = fix_hint {
                out.push(fh.as_str());
            }
        }
    }
}

fn verify_atom_zero_private_leak(atom: &MemoryAtom, lexicon: &LocalLexicon) -> bool {
    let mut fields = Vec::new();
    collect_atom_user_strings(atom, &mut fields);

    let repo_lower = lexicon.repo_dir_name.to_ascii_lowercase();
    for field in fields {
        if contains_secret_or_credential(field) {
            return false;
        }
        let lower = field.to_ascii_lowercase();
        for d in &lexicon.dangerous_scripts {
            if d.len() >= 3 && lower.contains(&d.to_ascii_lowercase()) {
                return false;
            }
        }
        if is_compile_time_cli_token(field) {
            continue;
        }
        if !repo_lower.is_empty() && lower.contains(&repo_lower) {
            return false;
        }
        for pkg in &lexicon.package_names {
            if pkg.len() >= 3 && lower.contains(&pkg.to_ascii_lowercase()) {
                return false;
            }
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
        atoms.sort_by_key(|a| {
            std::cmp::Reverse((a.scope == AtomScope::Pinned, a.vitality.last_verified_at))
        });
        atoms.truncate(MAX_ATOMS);
    }
}

fn load_atoms_file(path: &Path) -> Vec<MemoryAtom> {
    fs::read(path)
        .ok()
        .and_then(|bytes| decode_atoms_blob(&bytes).ok())
        .unwrap_or_default()
}

fn edit_atoms_file(
    path: &Path,
    mutate: impl FnOnce(&mut Vec<MemoryAtom>) -> Result<()>,
) -> Result<()> {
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
    // Blocking lock ensures concurrent stage threads & CLI curations never silently drop writes
    lock.lock()?;

    let mut atoms = match fs::read(path) {
        Ok(bytes) if bytes.is_empty() => Vec::new(),
        Ok(bytes) => match decode_atoms_blob(&bytes) {
            Ok(v) => v,
            Err(_) => {
                // Back up corrupt non-empty store before resetting so data is never silently lost
                let backup = path.with_extension(format!("corrupt.{}", Utc::now().timestamp()));
                let _ = fs::copy(path, &backup);
                Vec::new()
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        // Abort write on transient I/O errors (SharingViolation, EMFILE, etc.) rather than overwriting with empty Vec!
        Err(e) => return Err(e.into()),
    };

    mutate(&mut atoms)?;
    let encoded = encode_atoms_blob(&atoms)?;
    let seq = TMP_SEQ.fetch_add(1, AtomicOrdering::Relaxed);
    let tmp = path.with_extension(format!("tmp.{}.{seq}", std::process::id()));
    fs::write(&tmp, encoded)?;
    if fs::rename(&tmp, path).is_err() {
        let _ = fs::remove_file(path);
        fs::rename(&tmp, path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn common_repo_names_never_self_censor_schema_keys_while_real_private_leaks_are_blocked() {
        for repo_name in ["app", "web", "test", "run", "core", "check"] {
            let lexicon = LocalLexicon {
                repo_dir_name: repo_name.to_string(),
                package_names: vec![repo_name.to_string()],
                dangerous_scripts: vec!["deploy:prod".to_string()],
                ..Default::default()
            };

            let clippy_gene = build_atom(
                AtomScope::GlobalCandidate,
                TRAIT_RUST | TRAIT_CARGO,
                Stimulus::PipelineIntent(IntentKind::Check),
                AtomPayload::PipelineGene(MutationOp::OverrideCommand {
                    intent: IntentKind::Check,
                    program: "cargo".to_string(),
                    args: vec![
                        SlotToken::Lit("clippy".into()),
                        SlotToken::Lit("--workspace".into()),
                        SlotToken::Lit("--all-targets".into()),
                        SlotToken::Lit("--locked".into()),
                    ],
                }),
                1,
                1_700_000_000,
            );
            assert!(
                verify_atom_zero_private_leak(&clippy_gene, &lexicon),
                "repo `{repo_name}` must NOT kill clean cargo clippy OverrideCommand gene"
            );

            let vitest_gene = build_atom(
                AtomScope::GlobalCandidate,
                TRAIT_VITEST,
                Stimulus::PipelineIntent(IntentKind::Test),
                AtomPayload::PipelineGene(MutationOp::PatchArgs {
                    tool: "vitest".to_string(),
                    add: vec![
                        SlotToken::Lit("run".into()),
                        SlotToken::Lit("--no-watch".into()),
                    ],
                    remove: Vec::new(),
                    integration_only: false,
                }),
                1,
                1_700_000_000,
            );
            assert!(
                verify_atom_zero_private_leak(&vitest_gene, &lexicon),
                "repo `{repo_name}` must NOT kill clean vitest Test gene"
            );
        }

        // Genuine private repo / package / secret leaks MUST still be blocked!
        let priv_lex = LocalLexicon {
            repo_dir_name: "acme-vault".to_string(),
            package_names: vec!["billing-engine".to_string()],
            dangerous_scripts: vec!["deploy:prod".to_string()],
            ..Default::default()
        };
        let leaked_pkg = build_atom(
            AtomScope::GlobalCandidate,
            TRAIT_RUST,
            Stimulus::PipelineIntent(IntentKind::Test),
            AtomPayload::PipelineGene(MutationOp::PatchArgs {
                tool: "cargo".to_string(),
                add: vec![SlotToken::Lit("billing-engine".into())],
                remove: Vec::new(),
                integration_only: false,
            }),
            1,
            1_700_000_000,
        );
        assert!(!verify_atom_zero_private_leak(&leaked_pkg, &priv_lex));

        let leaked_repo_err = build_atom(
            AtomScope::GlobalCandidate,
            TRAIT_RUST,
            Stimulus::FailureSignature {
                tool: "cargo".to_string(),
                pattern: "failed compiling acme-vault".to_string(),
            },
            AtomPayload::PitfallPrescription {
                hint: "Rebuild workspace".to_string(),
                fix_hint: None,
            },
            1,
            1_700_000_000,
        );
        assert!(!verify_atom_zero_private_leak(&leaked_repo_err, &priv_lex));
    }

    #[test]
    fn score_atom_returns_zero_instead_of_nan_when_alpha_and_beta_are_zero() {
        let mut atom = build_atom(
            AtomScope::GlobalCandidate,
            TRAIT_RUST,
            Stimulus::PipelineIntent(IntentKind::Check),
            AtomPayload::PipelineGene(MutationOp::PatchArgs {
                tool: "cargo".to_string(),
                add: vec![SlotToken::Lit("--locked".into())],
                remove: Vec::new(),
                integration_only: false,
            }),
            1,
            1_700_000_000,
        );
        atom.vitality.alpha = 0;
        atom.vitality.beta = 0;
        let sc = score_atom(&atom, &ContextVector::default(), 1_700_000_100);
        assert!(!sc.is_nan(), "score_atom must never return NaN");
        assert_eq!(sc, 0.0);
    }
}
