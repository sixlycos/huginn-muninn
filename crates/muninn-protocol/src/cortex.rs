#![forbid(unsafe_code)]

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub type AtomId = [u8; 16];
pub type TraitMask = u128;
pub type FacetHash = u64;

// --- Ecosystem & Language Bits (0..16) ---
pub const TRAIT_RUST: TraitMask = 1 << 0;
pub const TRAIT_TS: TraitMask = 1 << 1;
pub const TRAIT_JS_ESM: TraitMask = 1 << 2;
pub const TRAIT_PYTHON: TraitMask = 1 << 3;
pub const TRAIT_GO: TraitMask = 1 << 4;

// --- Package Manager Bits (16..32) ---
pub const TRAIT_CARGO: TraitMask = 1 << 16;
pub const TRAIT_PNPM: TraitMask = 1 << 17;
pub const TRAIT_NPM: TraitMask = 1 << 18;
pub const TRAIT_YARN: TraitMask = 1 << 19;
pub const TRAIT_BUN: TraitMask = 1 << 20;
pub const TRAIT_UV: TraitMask = 1 << 21;

// --- Framework, Runner & Architecture Bits (32..64) ---
pub const TRAIT_NEXTJS: TraitMask = 1 << 32;
pub const TRAIT_CLOUDFLARE: TraitMask = 1 << 33;
pub const TRAIT_VITEST: TraitMask = 1 << 34;
pub const TRAIT_NODE_TEST: TraitMask = 1 << 35;
pub const TRAIT_TSX_LOADER: TraitMask = 1 << 36;
pub const TRAIT_PYTEST: TraitMask = 1 << 37;
pub const TRAIT_PY_UNITTEST: TraitMask = 1 << 38;
pub const TRAIT_ESLINT: TraitMask = 1 << 39;
pub const TRAIT_I18N_LOCALES: TraitMask = 1 << 40;
pub const TRAIT_MONOREPO: TraitMask = 1 << 41;
pub const TRAIT_PRE_GUARD: TraitMask = 1 << 42;
pub const TRAIT_PREVIEW_SCRIPT: TraitMask = 1 << 43;
pub const TRAIT_DB_INTEGRATION: TraitMask = 1 << 44;
pub const TRAIT_BROWSER_EXT: TraitMask = 1 << 45;

// --- Host & Runtime Constraint Bits (64..80) ---
pub const TRAIT_MACOS: TraitMask = 1 << 64;
pub const TRAIT_NON_TTY: TraitMask = 1 << 65;

pub fn hash_facet(facet: &str) -> FacetHash {
    let digest = blake3::hash(facet.trim().as_bytes());
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&digest.as_bytes()[..8]);
    u64::from_le_bytes(bytes)
}

/// POSIX-style word splitter that strips outer single/double quotes, preserves spaces inside quotes,
/// and handles backslash escapes outside single quotes.
pub fn shell_words_split(input: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut in_token = false;
    let mut quote: Option<char> = None;
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        match quote {
            Some('\'') => {
                if ch == '\'' {
                    quote = None;
                } else {
                    cur.push(ch);
                }
            }
            Some('"') => {
                if ch == '"' {
                    quote = None;
                } else if ch == '\\' {
                    if let Some(&next) = chars.peek() {
                        if matches!(next, '"' | '\\' | '$' | '`') {
                            cur.push(chars.next().unwrap());
                        } else {
                            cur.push(ch);
                        }
                    } else {
                        cur.push(ch);
                    }
                } else {
                    cur.push(ch);
                }
            }
            Some(_) => {}
            None => match ch {
                '\'' | '"' => {
                    quote = Some(ch);
                    in_token = true;
                }
                '\\' => {
                    in_token = true;
                    if let Some(next) = chars.next() {
                        cur.push(next);
                    }
                }
                c if c.is_whitespace() => {
                    if in_token {
                        words.push(std::mem::take(&mut cur));
                        in_token = false;
                    }
                }
                c => {
                    in_token = true;
                    cur.push(c);
                }
            },
        }
    }
    if in_token {
        words.push(cur);
    }
    words
}

/// Returns true if a script segment relies on shell operators, redirections, subshells, or `cd`
/// that cannot be directly executed via `execve` without `sh -c`.
pub fn has_complex_shell_syntax(seg: &str) -> bool {
    let trimmed = seg.trim();
    if trimmed.starts_with("cd ") || trimmed.contains("||") {
        return true;
    }
    let mut quote: Option<char> = None;
    let mut chars = trimmed.chars().peekable();
    while let Some(ch) = chars.next() {
        match quote {
            Some(q) if ch == q => quote = None,
            Some(_) => {}
            None => match ch {
                '\'' | '"' => quote = Some(ch),
                '\\' => {
                    let _ = chars.next();
                }
                '|' | ';' | '>' | '<' | '`' => return true,
                '$' if chars.peek().is_some_and(|&n| n == '(' || n == '{') => return true,
                _ => {}
            },
        }
    }
    false
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextVector {
    pub traits: TraitMask,
    pub facets: Vec<String>,
    pub facet_hashes: Vec<FacetHash>,
    pub repo_id_hash: u64,
}

/// Strictly repo-local dictionary: never serialized to global `~/.muninn/`.
/// Used both to scrub private paths/names during distillation and to bind local slots at compile time.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LocalLexicon {
    pub repo_dir_name: String,
    pub package_names: Vec<String>,
    pub script_entries: Vec<(String, String)>,
    pub dangerous_scripts: Vec<String>,
    pub guard_commands: Vec<Vec<String>>,
    pub preview_command: Option<Vec<String>>,
    pub known_rel_prefixes: Vec<String>,
    pub env_keys: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntentKind {
    Auto,
    Check,
    Test,
    Build,
    Preview,
    ShipDry,
}

impl IntentKind {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "auto" => Some(Self::Auto),
            "check" | "c" | "lint" | "typecheck" => Some(Self::Check),
            "test" | "t" => Some(Self::Test),
            "build" | "b" => Some(Self::Build),
            "preview" | "dev" | "p" | "serve" => Some(Self::Preview),
            "ship" | "ship-dry" | "verify-ship" => Some(Self::ShipDry),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Check => "check",
            Self::Test => "test",
            Self::Build => "build",
            Self::Preview => "preview",
            Self::ShipDry => "ship_dry",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AtomScope {
    Pinned,
    LocalOnly,
    GlobalCandidate,
    GlobalVerified,
    Quarantined,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextGate {
    pub req_traits: TraitMask,
    pub conflict_traits: TraitMask,
    pub conflict_facets: Vec<FacetHash>,
    pub affinity_facets: Vec<FacetHash>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stimulus {
    PipelineIntent(IntentKind),
    FailureSignature { tool: String, pattern: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlotToken {
    Lit(String),
    ZonePkgName,
    ZoneRelRoot,
    AffectedTargets,
    LocalBin(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MutationOp {
    PatchArgs {
        tool: String,
        add: Vec<SlotToken>,
        remove: Vec<String>,
        integration_only: bool,
    },
    SetEnv {
        tool: String,
        key: String,
        value: String,
    },
    WrapRunner {
        tool: String,
        prefix: Vec<SlotToken>,
    },
    InjectPreStage {
        intent: IntentKind,
        program: String,
        args: Vec<SlotToken>,
    },
    OverrideCommand {
        intent: IntentKind,
        program: String,
        args: Vec<SlotToken>,
    },
    EnforceNonInteractive {
        tool: String,
        idle_kill_ms: u32,
        add_flags: Vec<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AtomPayload {
    PipelineGene(MutationOp),
    PitfallPrescription {
        hint: String,
        fix_hint: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Vitality {
    pub alpha: u32,
    pub beta: u32,
    pub repo_bloom: u64,
    pub p50_ms: u32,
    pub last_verified_at: i64,
}

impl Default for Vitality {
    fn default() -> Self {
        Self {
            alpha: 1,
            beta: 1,
            repo_bloom: 0,
            p50_ms: 0,
            last_verified_at: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryAtom {
    pub id: AtomId,
    pub scope: AtomScope,
    pub gate: ContextGate,
    pub stimulus: Stimulus,
    pub payload: AtomPayload,
    pub vitality: Vitality,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageSpec {
    pub stage_id: String,
    pub cwd: PathBuf,
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub idle_timeout_ms: u32,
    pub focus_output: bool,
    pub applied_genes: Vec<AtomId>,
    #[serde(default)]
    pub speculative_genes: Vec<AtomId>,
    pub fallback_args: Option<Vec<String>>,
    #[serde(default)]
    pub fallback_env: Option<Vec<(String, String)>>,
    #[serde(default)]
    pub optional_speculative: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PipelineSpec {
    pub intent: IntentKind,
    pub active_traits: TraitMask,
    pub blocked_dangerous_scripts: Vec<String>,
    pub dag_layers: Vec<Vec<StageSpec>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoLatencySample {
    pub repo_name: String,
    pub cold_p50_ms: f64,
    pub cold_p95_ms: f64,
    pub warm_p50_ms: f64,
    pub warm_p95_ms: f64,
    pub zero_repo_mutation_verified: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvalScorecard {
    pub engine_label: String,
    pub recall_hits: usize,
    pub recall_total: usize,
    pub recall_rate_pct: f64,
    pub crosstalk_false_positives: usize,
    pub crosstalk_total: usize,
    pub crosstalk_rate_pct: f64,
    pub poison_pill_healed: usize,
    pub poison_pill_total: usize,
    pub poison_pill_heal_rate_pct: f64,
    pub private_clean_entries: usize,
    pub private_total_checked: usize,
    pub private_zero_leak_rate_pct: f64,
    pub bugs_caught: usize,
    pub bugs_total: usize,
    pub bug_miss_rate_pct: f64,
    pub dangerous_blocked: usize,
    pub dangerous_total: usize,
    pub avg_fast_verify_speedup_pct: f64,
    pub warm_p50_ms: f64,
    pub warm_p95_ms: f64,
    pub cold_p95_ms: f64,
    pub repo_latencies: Vec<RepoLatencySample>,
    pub scenario_notes: Vec<String>,
}
