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

fn is_valid_posix_env_name(key: &str) -> bool {
    let mut chars = key.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn is_shell_builtin_requiring_subshell(cmd: &str) -> bool {
    matches!(
        cmd,
        "cd" | "export"
            | "source"
            | "."
            | "eval"
            | "exec"
            | "unset"
            | "set"
            | "umask"
            | "ulimit"
            | "alias"
            | "unalias"
            | "trap"
            | "wait"
            | "shift"
            | "exit"
            | "return"
    )
}

/// Returns true if a script segment relies on shell operators, redirections, expansions, globs,
/// subshells, multiline commands, comments, bare variable assignments, or shell builtins (`cd`,
/// `export`, `source`, `.`, `eval`, `exec`, ...) that cannot be directly executed via `execve`
/// (after leading `KEY=VAL` extraction) without `sh -c`.
pub fn has_complex_shell_syntax(seg: &str) -> bool {
    let trimmed = seg.trim();
    if trimmed.is_empty() {
        return false;
    }

    let mut quote: Option<char> = None;
    let mut chars = trimmed.chars().peekable();
    let mut tokens: Vec<(String, Option<usize>)> = Vec::new();
    let mut cur = String::new();
    let mut in_token = false;
    let mut had_quote_in_word = false;
    let mut first_unquoted_eq: Option<usize> = None;

    while let Some(ch) = chars.next() {
        match quote {
            Some('\'') => {
                if ch == '\'' {
                    quote = None;
                } else {
                    cur.push(ch);
                }
            }
            Some('"') => match ch {
                '"' => quote = None,
                '\\' => {
                    let Some(next) = chars.next() else {
                        return true;
                    };
                    if matches!(next, '"' | '\\' | '$' | '`') {
                        cur.push(next);
                    } else if next == '\n' {
                        // Escaped newline inside double quotes is line continuation.
                    } else {
                        cur.push('\\');
                        cur.push(next);
                    }
                }
                '$' | '`' => return true,
                c => cur.push(c),
            },
            Some(_) => {}
            None => match ch {
                '\n' | '\r' => return true,
                '&' | '|' | ';' | '>' | '<' | '`' | '$' | '*' | '?' | '[' | '(' | ')' => {
                    return true;
                }
                '#' if !in_token => return true,
                '~' if !in_token => return true,
                '~' if in_token && first_unquoted_eq.is_some() && cur.ends_with(['=', ':']) => {
                    return true;
                }
                '\'' | '"' => {
                    quote = Some(ch);
                    in_token = true;
                    had_quote_in_word = true;
                }
                '\\' => {
                    let Some(next) = chars.next() else {
                        return true;
                    };
                    if next == '\n' {
                        continue;
                    }
                    if next == '\r' {
                        if chars.peek() == Some(&'\n') {
                            let _ = chars.next();
                        }
                        continue;
                    }
                    in_token = true;
                    cur.push(next);
                }
                c if c.is_whitespace() => {
                    if in_token {
                        tokens.push((std::mem::take(&mut cur), first_unquoted_eq.take()));
                        in_token = false;
                        had_quote_in_word = false;
                    }
                }
                '=' => {
                    if !in_token || (!had_quote_in_word && first_unquoted_eq.is_none()) {
                        first_unquoted_eq = Some(cur.len());
                    }
                    in_token = true;
                    cur.push('=');
                }
                c => {
                    in_token = true;
                    cur.push(c);
                }
            },
        }
    }

    if quote.is_some() {
        return true;
    }
    if in_token {
        tokens.push((cur, first_unquoted_eq));
    }
    if tokens.is_empty() {
        return false;
    }

    // Skip leading `env` and valid `KEY=VAL` assignments that `hugin_jit` extracts into `StageSpec.env`.
    let mut idx = 0;
    while idx < tokens.len() {
        let (word, eq_pos) = &tokens[idx];
        if word == "env" && eq_pos.is_none() {
            idx += 1;
            continue;
        }
        if let Some(pos) = *eq_pos {
            let key = &word[..pos];
            if is_valid_posix_env_name(key) {
                idx += 1;
                continue;
            }
        }
        // Guard against quoted `"FOO=bar"` or digit-prefixed `123=bar` in command position
        // being misparsed as an environment assignment by downstream word splitters.
        if let Some((k, _)) = word.split_once('=') {
            if !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                return true;
            }
        }
        break;
    }

    // Bare `KEY=VAL` assignment with no command after it requires a real shell.
    if idx >= tokens.len() {
        return tokens.iter().any(|(_, eq)| eq.is_some());
    }

    is_shell_builtin_requiring_subshell(tokens[idx].0.as_str())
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

#[cfg(test)]
mod tests {
    use super::{has_complex_shell_syntax, shell_words_split};

    #[test]
    fn complex_shell_syntax_detects_operators_expansions_globs_builtins_and_respects_quotes() {
        // Must detect unquoted operators, backgrounding, globs, expansions, subshells, comments, tilde, newlines
        for complex in [
            "cargo test && cargo build",
            "node server.js &",
            "npm test || true",
            "cat a | grep b",
            "echo a; echo b",
            "echo hi > out.txt",
            "cat < in.txt",
            "echo `uname`",
            "echo $HOME",
            "echo $1",
            "echo $(pwd)",
            "echo ${USER}",
            "ls src/*.rs",
            "ls src/?.rs",
            "ls src/[a-z].rs",
            "(cd sub && make)",
            "echo first\necho second",
            "echo first\recho second",
            "# full line comment",
            "echo ok # trailing comment",
            "~/bin/run.sh",
            "node ~/script.js",
            "PATH=~/bin next dev",
            "FOO=bar",
            "A=1 B=2",
            "cd packages/app",
            "cd",
            "FOO=1 cd packages/app",
            "export NODE_ENV=production",
            "source ./env.sh",
            ". ./env.sh",
            "eval 'echo 1'",
            "exec node server.js",
            "echo \"hello $USER\"",
            "echo \"hello ${USER}\"",
            "echo \"hello $(id)\"",
            "echo \"hello `id`\"",
            "echo \"unterminated",
            "echo 'unterminated",
            "echo \"escapedbs\\\\\" || true",
        ] {
            assert!(
                has_complex_shell_syntax(complex),
                "expected complex shell syntax for: {complex:?}"
            );
        }

        // Must NOT false-positive on single-quoted operators, escaped quotes/dollars in double quotes,
        // positional `.` arg, mid-word `#`, or leading `KEY=VAL` followed by an executable command
        for simple in [
            "cargo test --workspace",
            "eslint . --max-warnings=0",
            "PORT=3001 next dev",
            "NODE_OPTIONS='--no-warnings' node --test 'src/**/*.test.mjs'",
            "env RUST_BACKTRACE=1 cargo test",
            "node -e 'console.log(\"foo||bar && baz | $HOME `id` * ? [a]\")'",
            "echo 'foo||bar'",
            "echo \"foo||bar\"",
            "echo \"foo\\\"||bar\"",
            "echo \"literal \\$HOME and \\`ok\\`\"",
            "node scripts/run.mjs --tag=v1#anchor",
        ] {
            assert!(
                !has_complex_shell_syntax(simple),
                "expected simple execve-compatible command for: {simple:?}"
            );
        }

        assert_eq!(
            shell_words_split("PORT=3001 next dev"),
            vec!["PORT=3001", "next", "dev"]
        );
    }
}
