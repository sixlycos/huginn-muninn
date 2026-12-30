#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::UNIX_EPOCH;

use aho_corasick::{
    automaton::{Automaton, StateID},
    dfa::{Builder as DfaBuilder, DFA},
    AhoCorasick, Anchored, MatchKind,
};
use muninn_protocol::{canon_path, resolve_user_home};
use regex::{Regex, RegexSet};
use serde::{Deserialize, Serialize};

const SECRET_PREFIX_PATTERNS: &[&str] = &[
    "sk_",
    "rk_",
    concat!("whsec", "_"),
    "sk-",
    "ghp_",
    "gho_",
    "ghu_",
    "ghs_",
    "ghr_",
    concat!("github_pat", "_"),
    "xox",
    "aiza",
    "akia",
    "private key",
    "bearer",
    "postgres://",
    "postgresql://",
    "mysql://",
    "mongodb://",
    "mongodb+srv://",
    "redis://",
    "rediss://",
    "amqp://",
];

const POLICY_CACHE_MAX_ENTRIES: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct FileMetaStamp {
    pub exists: bool,
    pub mtime_ns: u128,
    pub len: u64,
}

/// Stat a config file into `(exists, mtime_ns, len)`.
/// Returns `None` on non-`NotFound` IO errors so callers bypass cache and fail closed with warnings.
pub(crate) fn stat_file_stamp(path: &Path) -> Option<FileMetaStamp> {
    match fs::metadata(path) {
        Ok(meta) => {
            let mtime_ns = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            Some(FileMetaStamp {
                exists: true,
                mtime_ns,
                len: meta.len(),
            })
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Some(FileMetaStamp {
            exists: false,
            mtime_ns: 0,
            len: 0,
        }),
        Err(_) => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct PolicyCacheKey {
    vault_root: Option<PathBuf>,
    home_dir: PathBuf,
    policy_stamp: FileMetaStamp,
    muninn_stamp: FileMetaStamp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InspectTag {
    SecretPrefix,
    ForbiddenDomain,
    PrivateDir,
}

struct InspectPrefilter {
    ac: AhoCorasick,
    tags: Vec<InspectTag>,
    non_ascii_domains: Vec<String>,
    non_ascii_dirs: Vec<String>,
}

impl InspectPrefilter {
    fn build(
        forbidden_domains: &[String],
        protected_private_dirs: &[String],
        private_rel_hints: &[String],
    ) -> Self {
        let mut patterns: Vec<String> = Vec::new();
        let mut tags: Vec<InspectTag> = Vec::new();
        let mut non_ascii_domains = Vec::new();
        let mut non_ascii_dirs = Vec::new();

        for &sp in SECRET_PREFIX_PATTERNS {
            patterns.push(sp.to_string());
            tags.push(InspectTag::SecretPrefix);
        }

        for dom in forbidden_domains {
            if !dom.is_empty() {
                if dom.is_ascii() {
                    patterns.push(dom.clone());
                    tags.push(InspectTag::ForbiddenDomain);
                } else {
                    non_ascii_domains.push(dom.clone());
                }
            }
        }

        for dir in protected_private_dirs {
            if !dir.is_empty() {
                if dir.is_ascii() {
                    patterns.push(dir.clone());
                    tags.push(InspectTag::PrivateDir);
                } else {
                    non_ascii_dirs.push(dir.clone());
                }
            }
        }
        for rel in private_rel_hints {
            if !rel.is_empty() {
                if rel.is_ascii() {
                    patterns.push(rel.clone());
                    tags.push(InspectTag::PrivateDir);
                } else {
                    non_ascii_dirs.push(rel.clone());
                }
            }
        }

        let ac = AhoCorasick::builder()
            .ascii_case_insensitive(true)
            .match_kind(MatchKind::Standard)
            .build(&patterns)
            .expect("valid inspect AhoCorasick prefilter");

        Self {
            ac,
            tags,
            non_ascii_domains,
            non_ascii_dirs,
        }
    }

    #[inline]
    fn has_any_hit(&self, text: &str) -> bool {
        if self.ac.is_match(text) {
            return true;
        }
        self.non_ascii_domains
            .iter()
            .any(|d| contains_ascii_ci(text, d))
            || self
                .non_ascii_dirs
                .iter()
                .any(|d| contains_ascii_ci(text, d))
    }

    fn inspect_candidate(&self, candidate: &str) -> Option<&'static str> {
        let mut saw_secret = false;
        let mut saw_dom = false;
        let mut saw_priv = false;

        for mat in self.ac.find_overlapping_iter(candidate) {
            match self.tags[mat.pattern().as_usize()] {
                InspectTag::SecretPrefix => saw_secret = true,
                InspectTag::ForbiddenDomain => saw_dom = true,
                InspectTag::PrivateDir => saw_priv = true,
            }
        }

        if saw_secret {
            let pats = secret_patterns();
            if let Some(idx) = pats.set.matches(candidate).into_iter().next() {
                return Some(pats.rule_ids[idx]);
            }
        }

        if saw_dom
            || self
                .non_ascii_domains
                .iter()
                .any(|d| contains_ascii_ci(candidate, d))
        {
            return Some("forbidden-domain-in-memory");
        }

        if saw_priv
            || self
                .non_ascii_dirs
                .iter()
                .any(|d| contains_ascii_ci(candidate, d))
        {
            return Some("private-dir-path-in-memory");
        }

        None
    }
}

struct CompiledPolicyMatchers {
    banned_words_ac: Option<AhoCorasick>,
    forbidden_domains_dfa: Option<(DFA, Vec<String>)>,
    non_ascii_forbidden_domains: Vec<String>,
    inspect_prefilter: InspectPrefilter,
}

impl std::fmt::Debug for CompiledPolicyMatchers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompiledPolicyMatchers").finish()
    }
}

impl CompiledPolicyMatchers {
    fn build(
        forbidden_domains: &[String],
        protected_private_dirs: &[String],
        private_rel_hints: &[String],
        banned_words: &[String],
    ) -> Self {
        let banned_words_ac = (!banned_words.is_empty()).then(|| {
            AhoCorasick::builder()
                .match_kind(MatchKind::Standard)
                .build(banned_words)
                .expect("valid banned_words AhoCorasick")
        });

        let mut ascii_domains = Vec::new();
        let mut non_ascii_forbidden_domains = Vec::new();
        for dom in forbidden_domains {
            if !dom.is_empty() {
                if dom.is_ascii() {
                    ascii_domains.push(dom.clone());
                } else {
                    non_ascii_forbidden_domains.push(dom.clone());
                }
            }
        }

        let forbidden_domains_dfa = (!ascii_domains.is_empty()).then(|| {
            let dfa = DfaBuilder::new()
                .ascii_case_insensitive(true)
                .prefilter(false)
                .match_kind(MatchKind::Standard)
                .build(&ascii_domains)
                .expect("valid forbidden_domains DFA");
            (dfa, ascii_domains)
        });

        let inspect_prefilter =
            InspectPrefilter::build(forbidden_domains, protected_private_dirs, private_rel_hints);

        Self {
            banned_words_ac,
            forbidden_domains_dfa,
            non_ascii_forbidden_domains,
            inspect_prefilter,
        }
    }
}

fn default_inspect_prefilter() -> &'static InspectPrefilter {
    static DEFAULT_PREFILTER: OnceLock<InspectPrefilter> = OnceLock::new();
    DEFAULT_PREFILTER.get_or_init(|| InspectPrefilter::build(&[], &[], &[]))
}

fn policy_cache() -> &'static Mutex<HashMap<PolicyCacheKey, Arc<VaultPolicy>>> {
    static CACHE: OnceLock<Mutex<HashMap<PolicyCacheKey, Arc<VaultPolicy>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::with_capacity(16)))
}

pub fn clear_policy_cache() {
    if let Ok(mut guard) = policy_cache().lock() {
        guard.clear();
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminologyAlias {
    #[serde(default)]
    pub triggers: Vec<String>,
    #[serde(default)]
    pub expansions: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RuleReasons {
    #[serde(default)]
    pub forbidden_domain: Option<String>,
    #[serde(default)]
    pub ssh_host_blocked: Option<String>,
    #[serde(default)]
    pub private_dir_blocked: Option<String>,
    #[serde(default)]
    pub port_blocked: Option<String>,
}

impl RuleReasons {
    fn format_or_default(template: Option<&str>, target: &str, default_msg: String) -> String {
        match template {
            Some(tpl) if !tpl.trim().is_empty() => tpl.replace("{target}", target),
            _ => default_msg,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct RawPolicyJson {
    #[serde(default)]
    forbidden_domains: Vec<String>,
    #[serde(default)]
    forbidden_ssh_hosts: Vec<String>,
    #[serde(default)]
    protected_private_dirs: Vec<String>,
    #[serde(default)]
    blocked_ports: Vec<u16>,
    #[serde(default)]
    retired_slugs: Vec<String>,
    #[serde(default)]
    outer_dirs: Vec<String>,
    #[serde(default)]
    private_dirs: Vec<String>,
    #[serde(default)]
    rule_reasons: RuleReasons,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct RawAgyRules {
    #[serde(default)]
    banned_words: Vec<String>,
    #[serde(default)]
    exclude_dirs: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct RawMuninnJson {
    #[serde(default)]
    agy_rules: RawAgyRules,
    #[serde(default)]
    terminology_aliases: Vec<TerminologyAlias>,
}

#[derive(Debug, Clone)]
pub struct VaultPolicy {
    pub forbidden_domains: Vec<String>,
    pub forbidden_ssh_hosts: Vec<String>,
    pub protected_private_dirs: Vec<String>,
    pub blocked_ports: Vec<u16>,
    pub retired_slugs: Vec<String>,
    pub outer_dirs: Vec<String>,
    pub private_dirs: Vec<String>,
    pub banned_words: Vec<String>,
    pub exclude_dirs: Vec<String>,
    pub terminology_aliases: Arc<Vec<TerminologyAlias>>,
    pub rule_reasons: RuleReasons,
    pub corrupt: bool,
    private_rel_hints: Vec<String>,
    compiled: Arc<CompiledPolicyMatchers>,
}

impl VaultPolicy {
    /// Policy loader for `SessionStart` / `PreInvocation` / `Stop` that loads full configured
    /// `policy.json` and `muninn.json` rules (`~1.5 µs` cached, 0 `realpath` syscalls) so cloud scrubbing
    /// never bypasses custom `forbidden_domains` or `protected_private_dirs`.
    pub fn load_cloud_only(vault_root: &Path) -> Self {
        Self::load(Some(vault_root))
    }

    pub fn load_cloud_only_cached(vault_root: &Path) -> Arc<Self> {
        Self::load_cached(Some(vault_root))
    }

    pub fn load(vault_root: Option<&Path>) -> Self {
        (*Self::load_cached(vault_root)).clone()
    }

    pub fn load_cached(vault_root: Option<&Path>) -> Arc<Self> {
        let home_dir = current_home_dir();
        let cache_key_opt = match vault_root {
            None => Some(PolicyCacheKey {
                vault_root: None,
                home_dir,
                policy_stamp: FileMetaStamp {
                    exists: false,
                    mtime_ns: 0,
                    len: 0,
                },
                muninn_stamp: FileMetaStamp {
                    exists: false,
                    mtime_ns: 0,
                    len: 0,
                },
            }),
            Some(root) => {
                let p_stamp = stat_file_stamp(&root.join(".config/policy.json"));
                let m_stamp = stat_file_stamp(&root.join(".config/muninn.json"));
                match (p_stamp, m_stamp) {
                    (Some(ps), Some(ms)) => Some(PolicyCacheKey {
                        vault_root: Some(root.to_path_buf()),
                        home_dir,
                        policy_stamp: ps,
                        muninn_stamp: ms,
                    }),
                    _ => None,
                }
            }
        };

        if let Some(ref key) = cache_key_opt {
            if let Ok(guard) = policy_cache().lock() {
                if let Some(found) = guard.get(key) {
                    return Arc::clone(found);
                }
            }
        }

        let built = Arc::new(Self::load_uncached(vault_root));
        if !built.corrupt {
            if let Some(key) = cache_key_opt {
                if let Ok(mut guard) = policy_cache().lock() {
                    if guard.len() >= POLICY_CACHE_MAX_ENTRIES {
                        guard.clear();
                    }
                    guard.insert(key, Arc::clone(&built));
                }
            }
        }
        built
    }

    fn load_uncached(vault_root: Option<&Path>) -> Self {
        let mut domains: BTreeSet<String> = BTreeSet::new();
        let mut ssh_hosts: BTreeSet<String> = BTreeSet::new();
        let mut private_dirs: BTreeSet<String> = BTreeSet::new();
        let mut private_rel_hints: BTreeSet<String> = BTreeSet::new();
        let mut homes = vec![resolve_user_home()];
        if let Ok(real_home) = env::var("HOME") {
            let hp = PathBuf::from(real_home);
            if !homes.contains(&hp) {
                homes.push(hp);
            }
        }

        let mut blocked_ports: BTreeSet<u16> = BTreeSet::new();
        let mut retired_slugs: BTreeSet<String> = BTreeSet::new();
        let mut outer_dirs: BTreeSet<String> = BTreeSet::new();
        let mut private_project_dirs: BTreeSet<String> = BTreeSet::new();
        let mut rule_reasons = RuleReasons::default();

        let mut banned_words: Vec<String> = Vec::new();
        let mut exclude_dirs: BTreeSet<String> = BTreeSet::new();
        let mut terminology_aliases: Vec<TerminologyAlias> = Vec::new();

        let mut corrupt = false;

        if let Some(root) = vault_root {
            let policy_p = root.join(".config/policy.json");
            match fs::read_to_string(&policy_p) {
                Ok(raw) if raw.trim().is_empty() => {}
                Ok(raw) => match serde_json::from_str::<RawPolicyJson>(&raw) {
                    Ok(parsed) => {
                        for d in parsed.forbidden_domains {
                            let t = d.trim().to_ascii_lowercase();
                            if !t.is_empty() {
                                domains.insert(t);
                            }
                        }
                        for h in parsed.forbidden_ssh_hosts {
                            let t = h.trim().to_string();
                            if !t.is_empty() {
                                ssh_hosts.insert(t);
                            }
                        }
                        for pd in parsed.protected_private_dirs {
                            let trimmed = pd.trim();
                            if trimmed.is_empty() {
                                continue;
                            }
                            if trimmed == "~" || trimmed.starts_with("~/") {
                                let rel =
                                    trimmed.strip_prefix("~/").unwrap_or("").trim_matches('/');
                                let norm_rel = normalize_prefix_path(Path::new(rel));
                                if !norm_rel.is_empty() && norm_rel != "." {
                                    private_rel_hints.insert(norm_rel.to_ascii_lowercase());
                                    for h in &homes {
                                        private_dirs
                                            .insert(normalize_prefix_path(&h.join(&norm_rel)));
                                    }
                                } else {
                                    let expanded = expand_tilde(trimmed);
                                    private_dirs.insert(normalize_prefix_path(&expanded));
                                }
                            } else if Path::new(trimmed).is_absolute() {
                                let norm = normalize_prefix_path(Path::new(trimmed));
                                if !norm.is_empty() {
                                    for h in &homes {
                                        let h_norm = normalize_prefix_path(h);
                                        if let Some(rest) = norm
                                            .strip_prefix(&h_norm)
                                            .and_then(|r| r.strip_prefix('/'))
                                        {
                                            if !rest.is_empty() {
                                                private_rel_hints.insert(rest.to_ascii_lowercase());
                                            }
                                        }
                                    }
                                    private_dirs.insert(norm);
                                }
                            } else {
                                let norm_rel = normalize_prefix_path(Path::new(trimmed));
                                if !norm_rel.is_empty() && norm_rel != "." {
                                    private_rel_hints.insert(norm_rel.to_ascii_lowercase());
                                    for h in &homes {
                                        private_dirs
                                            .insert(normalize_prefix_path(&h.join(&norm_rel)));
                                    }
                                    private_dirs.insert(norm_rel);
                                }
                            }
                        }
                        for port in parsed.blocked_ports {
                            blocked_ports.insert(port);
                        }
                        for slug in parsed.retired_slugs {
                            let t = slug.trim().to_string();
                            if !t.is_empty() {
                                retired_slugs.insert(t);
                            }
                        }
                        for d in parsed.outer_dirs {
                            let t = d.trim().to_string();
                            if !t.is_empty() {
                                outer_dirs.insert(t);
                            }
                        }
                        for d in parsed.private_dirs {
                            let t = d.trim().to_string();
                            if !t.is_empty() {
                                private_project_dirs.insert(t);
                            }
                        }
                        rule_reasons = parsed.rule_reasons;
                    }
                    Err(err) => {
                        eprintln!(
                            "[muninn-vault] warning: failed to parse policy file `{}` ({err}); fail-closed mode enabled",
                            policy_p.display()
                        );
                        corrupt = true;
                    }
                },
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => {
                    eprintln!(
                        "[muninn-vault] warning: failed to read policy file `{}` ({err}); fail-closed mode enabled",
                        policy_p.display()
                    );
                    corrupt = true;
                }
            }

            let mj_p = root.join(".config/muninn.json");
            match fs::read_to_string(&mj_p) {
                Ok(raw) if raw.trim().is_empty() => {}
                Ok(raw) => match serde_json::from_str::<RawMuninnJson>(&raw) {
                    Ok(parsed) => {
                        for w in parsed.agy_rules.banned_words {
                            let t = w.trim().to_string();
                            if !t.is_empty() && !banned_words.contains(&t) {
                                banned_words.push(t);
                            }
                        }
                        for ed in parsed.agy_rules.exclude_dirs {
                            let t = ed.trim().to_string();
                            if !t.is_empty() {
                                exclude_dirs.insert(t);
                            }
                        }
                        for alias in parsed.terminology_aliases {
                            let triggers: Vec<String> = alias
                                .triggers
                                .into_iter()
                                .map(|s| s.trim().to_string())
                                .filter(|s| !s.is_empty())
                                .collect();
                            let expansions: Vec<String> = alias
                                .expansions
                                .into_iter()
                                .map(|s| s.trim().to_string())
                                .filter(|s| !s.is_empty())
                                .collect();
                            if !triggers.is_empty() && !expansions.is_empty() {
                                terminology_aliases.push(TerminologyAlias {
                                    triggers,
                                    expansions,
                                });
                            }
                        }
                    }
                    Err(err) => {
                        eprintln!(
                            "[muninn-vault] warning: failed to parse config file `{}` ({err}); fail-closed mode enabled",
                            mj_p.display()
                        );
                        corrupt = true;
                    }
                },
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => {
                    eprintln!(
                        "[muninn-vault] warning: failed to read config file `{}` ({err}); fail-closed mode enabled",
                        mj_p.display()
                    );
                    corrupt = true;
                }
            }
        }

        let forbidden_domains: Vec<String> = domains.into_iter().collect();
        let forbidden_ssh_hosts: Vec<String> = ssh_hosts.into_iter().collect();
        let protected_private_dirs: Vec<String> = private_dirs.into_iter().collect();
        let blocked_ports: Vec<u16> = blocked_ports.into_iter().collect();
        let retired_slugs: Vec<String> = retired_slugs.into_iter().collect();
        let outer_dirs: Vec<String> = outer_dirs.into_iter().collect();
        let private_project_dirs: Vec<String> = private_project_dirs.into_iter().collect();
        let exclude_dirs: Vec<String> = exclude_dirs.into_iter().collect();
        let private_rel_hints: Vec<String> = private_rel_hints.into_iter().collect();

        let compiled = Arc::new(CompiledPolicyMatchers::build(
            &forbidden_domains,
            &protected_private_dirs,
            &private_rel_hints,
            &banned_words,
        ));

        Self {
            forbidden_domains,
            forbidden_ssh_hosts,
            protected_private_dirs,
            blocked_ports,
            retired_slugs,
            outer_dirs,
            private_dirs: private_project_dirs,
            banned_words,
            exclude_dirs,
            terminology_aliases: Arc::new(terminology_aliases),
            rule_reasons,
            corrupt,
            private_rel_hints,
            compiled,
        }
    }

    #[inline]
    pub fn is_retired_slug(&self, dir: &str) -> bool {
        self.retired_slugs
            .iter()
            .any(|s| s.eq_ignore_ascii_case(dir))
    }

    #[inline]
    pub fn is_outer_dir(&self, dir: &str) -> bool {
        self.outer_dirs.iter().any(|d| d == dir)
    }

    #[inline]
    pub fn is_private_dir(&self, dir: &str) -> bool {
        self.private_dirs.iter().any(|d| d == dir)
    }

    pub fn format_private_dir_reason(&self, target: &str) -> String {
        RuleReasons::format_or_default(
            self.rule_reasons.private_dir_blocked.as_deref(),
            target,
            format!("Blocked by policy: protected private directory `{target}`."),
        )
    }

    pub fn format_forbidden_domain_reason(&self, dom: &str) -> String {
        RuleReasons::format_or_default(
            self.rule_reasons.forbidden_domain.as_deref(),
            dom,
            format!("Blocked by policy: forbidden domain `{dom}`."),
        )
    }

    pub fn format_ssh_host_reason(&self, host: &str) -> String {
        RuleReasons::format_or_default(
            self.rule_reasons.ssh_host_blocked.as_deref(),
            host,
            format!("Blocked by policy: SSH host `{host}` is restricted."),
        )
    }

    pub fn format_port_reason(&self, port: u16) -> String {
        let port_str = port.to_string();
        RuleReasons::format_or_default(
            self.rule_reasons.port_blocked.as_deref(),
            &port_str,
            format!("Blocked by policy: port `{port}` is blocked."),
        )
    }

    #[inline]
    pub fn contains_banned_word(&self, text: &str) -> bool {
        self.compiled
            .banned_words_ac
            .as_ref()
            .is_some_and(|ac| ac.is_match(text))
    }

    fn may_contain_sensitive_content(&self, text: &str) -> bool {
        if needs_deobfuscation_fast(text)
            || text.contains("''")
            || text.contains("\"\"")
            || text.contains("..")
        {
            return true;
        }
        self.compiled.inspect_prefilter.has_any_hit(text)
    }

    /// Inspect raw, 2-pass de-obfuscated, and shell/path-normalized text against all secret patterns
    /// AND custom `VaultPolicy` `forbidden_domains` / `protected_private_dirs`.
    pub fn inspect_text(&self, text: &str) -> Option<&'static str> {
        inspect_text_internal(text, Some(self))
    }

    /// Zero-allocation streaming DFA forbidden-domain check for prose/code payloads (`Content`, `Replacement`, `apply_patch`).
    /// Catches plain, mixed-case, quote-split (`''`/`""`), backslash-escaped, URL-encoded (`%XX` & 2-pass `%25XX`),
    /// `\xXX`, `\uXXXX`, numeric HTML entity (`&#...;`), and zero-width char obfuscated forbidden domains in `< 15 µs` for 60 KB.
    pub fn check_forbidden_domain_only(&self, text: &str) -> Option<(&'static str, String)> {
        if text.is_empty() {
            return None;
        }

        if let Some((ref dfa, ref ascii_domains)) = self.compiled.forbidden_domains_dfa {
            match scan_forbidden_domains_streaming(dfa, text.as_bytes()) {
                Ok(Some(pid)) => {
                    let dom = &ascii_domains[pid];
                    return Some((
                        "policy-forbidden-domain",
                        self.format_forbidden_domain_reason(dom),
                    ));
                }
                Ok(None) => {}
                Err(()) => {
                    let deobf = deobfuscate_two_pass(text);
                    if let Some(pid) = scan_forbidden_domains_unquoted_only(dfa, deobf.as_bytes()) {
                        let dom = &ascii_domains[pid];
                        return Some((
                            "policy-forbidden-domain",
                            self.format_forbidden_domain_reason(dom),
                        ));
                    }
                }
            }
        }

        if !self.compiled.non_ascii_forbidden_domains.is_empty() {
            let deobf = deobfuscate_two_pass_cow(text);
            let stripped = strip_empty_quotes(&deobf);
            for cand in [text, deobf.as_ref(), stripped.as_str()] {
                for dom in &self.compiled.non_ascii_forbidden_domains {
                    if contains_ascii_ci(cand, dom) {
                        return Some((
                            "policy-forbidden-domain",
                            self.format_forbidden_domain_reason(dom),
                        ));
                    }
                }
            }
        }

        None
    }

    pub fn scrub_for_cloud(&self, text: &str, filter_banned_lines: bool) -> String {
        let has_banned = filter_banned_lines && self.contains_banned_word(text);
        let maybe_secret = self.may_contain_sensitive_content(text);
        if !has_banned && !maybe_secret {
            return text.to_string();
        }

        let mut out = Vec::new();
        let mut active_pem_end_marker: Option<String> = None;

        for line in text.lines() {
            if let Some(ref end_marker) = active_pem_end_marker {
                if line_matches_pem_end(line, end_marker) {
                    active_pem_end_marker = None;
                }
                continue;
            }

            if maybe_secret {
                if let Some((end_marker, closed_on_same_line)) = detect_pem_private_key_begin(line)
                {
                    if !closed_on_same_line {
                        active_pem_end_marker = Some(end_marker);
                    }
                    continue;
                }
            }

            if has_banned && self.contains_banned_word(line) {
                continue;
            }
            if maybe_secret && self.inspect_text(line).is_some() {
                continue;
            }
            out.push(line);
        }
        out.join("\n")
    }

    /// Check whether a candidate filesystem path falls inside any protected private directory.
    /// Collapses `..` lexically AND canonicalizes the nearest existing ancestor directory so
    /// non-existent write targets cannot bypass configured `protected_private_dirs`.
    pub fn check_protected_path(&self, raw_path: &Path) -> Option<String> {
        let expanded = expand_tilde(&raw_path.to_string_lossy());
        let (lex_norm, anc_canon) = resolve_path_variants_for_prefix(&expanded);
        for priv_dir in &self.protected_private_dirs {
            if priv_dir.starts_with('/') {
                if path_has_prefix(&lex_norm, priv_dir) || path_has_prefix(&anc_canon, priv_dir) {
                    return Some(priv_dir.clone());
                }
            } else if path_contains_relative_dir(&lex_norm, priv_dir)
                || path_contains_relative_dir(&anc_canon, priv_dir)
            {
                return Some(priv_dir.clone());
            }
        }
        None
    }

    /// Check shell command or arbitrary tool text against configured forbidden domains, private dirs, SSH hosts, and blocked ports.
    pub fn check_command_or_arg_text(&self, text: &str) -> Option<(&'static str, String)> {
        self.check_command_or_arg_text_with_cwd(text, None)
    }

    /// Check shell command or tool argument text, stripping adjacent empty quotes (`''`, `""`)
    /// and folding lexical `..` segments (optionally resolving relative traversals against `cwd`).
    pub fn check_command_or_arg_text_with_cwd(
        &self,
        text: &str,
        cwd: Option<&Path>,
    ) -> Option<(&'static str, String)> {
        if text.is_empty() {
            return None;
        }

        let deobf = deobfuscate_two_pass_cow(text);
        let needs_shell_norm = deobf
            .bytes()
            .any(|b| matches!(b, b'\'' | b'"' | b'\\' | b'/' | b'~' | b'$'))
            || deobf.contains("..");

        let norm_pair =
            needs_shell_norm.then(|| normalize_shell_text_and_paths(deobf.as_ref(), cwd));

        if let Some((_, ref cwd_paths)) = norm_pair {
            for cp in cwd_paths {
                if let Some(priv_dir) = self.check_protected_path(Path::new(cp)) {
                    return Some((
                        "policy-private-dir",
                        self.format_private_dir_reason(&priv_dir),
                    ));
                }
            }
        }

        if let Some(dom_hit) = self.check_forbidden_domain_only(text) {
            return Some(dom_hit);
        }

        let mut candidates: [&str; 3] = [text, "", ""];
        let mut cand_len = 1usize;
        if deobf.as_ref() != text {
            candidates[cand_len] = deobf.as_ref();
            cand_len += 1;
        }
        if let Some((ref norm_shell, _)) = norm_pair {
            if norm_shell.as_str() != text && norm_shell.as_str() != deobf.as_ref() {
                candidates[cand_len] = norm_shell.as_str();
                cand_len += 1;
            }
        }

        for &candidate in &candidates[..cand_len] {
            let low = candidate.to_ascii_lowercase();
            for dom in &self.forbidden_domains {
                if !dom.is_empty() && low.contains(dom.as_str()) {
                    return Some((
                        "policy-forbidden-domain",
                        self.format_forbidden_domain_reason(dom),
                    ));
                }
            }
            for priv_dir in &self.protected_private_dirs {
                let p_low = priv_dir.to_ascii_lowercase();
                if p_low.is_empty() {
                    continue;
                }
                let hit = if p_low.starts_with('/') {
                    low.contains(&p_low)
                } else {
                    contains_relative_dir_token(&low, &p_low)
                };
                if hit {
                    return Some((
                        "policy-private-dir",
                        self.format_private_dir_reason(priv_dir),
                    ));
                }
            }
            for rel in &self.private_rel_hints {
                if matches_home_prefixed_rel(&low, rel) {
                    let target = format!("~/{rel}");
                    return Some((
                        "policy-private-dir",
                        self.format_private_dir_reason(&target),
                    ));
                }
            }
            for host in &self.forbidden_ssh_hosts {
                let h_low = host.to_ascii_lowercase();
                if !h_low.is_empty() && low.contains(&h_low) && low.contains("claude") {
                    return Some(("policy-ssh-host-blocked", self.format_ssh_host_reason(host)));
                }
            }
            for &port in &self.blocked_ports {
                if contains_blocked_port(&low, port) {
                    return Some(("policy-blocked-port", self.format_port_reason(port)));
                }
            }
        }
        None
    }
}

#[inline(always)]
fn step_dfa_byte(dfa: &DFA, sid: &mut StateID, b: u8) -> Option<usize> {
    *sid = dfa.next_state(Anchored::No, *sid, b);
    if dfa.is_special(*sid) && dfa.is_match(*sid) {
        Some(dfa.match_pattern(*sid, 0).as_usize())
    } else {
        None
    }
}

#[inline]
fn zero_width_utf8_len(slice: &[u8]) -> Option<usize> {
    match slice {
        [0xC2, 0xAD, ..] => Some(2),
        [0xE2, 0x80, 0x8B..=0x8F, ..] => Some(3),
        [0xE2, 0x81, 0xA0, ..] => Some(3),
        [0xEF, 0xBB, 0xBF, ..] => Some(3),
        _ => None,
    }
}

fn parse_html_entity_bytes(slice: &[u8]) -> Option<char> {
    if slice.is_empty() {
        return None;
    }
    let code = if slice[0] == b'x' || slice[0] == b'X' {
        let hex = &slice[1..];
        if hex.is_empty() || hex.len() > 6 {
            return None;
        }
        let mut val = 0u32;
        for &b in hex {
            val = (val << 4) | (hex_val(b)? as u32);
        }
        val
    } else {
        if slice.len() > 7 {
            return None;
        }
        let mut val = 0u32;
        for &b in slice {
            if !b.is_ascii_digit() {
                return None;
            }
            val = val.checked_mul(10)?.checked_add((b - b'0') as u32)?;
        }
        val
    };
    char::from_u32(code)
}

/// Single-pass zero-allocation streaming DFA scanner for forbidden domains.
/// Returns `Ok(Some(pattern_idx))` on match, `Ok(None)` on clean scan, or `Err(())` if a nested/2-pass
/// escape marker was encountered and requires a 2-pass deobfuscation fallback.
fn scan_forbidden_domains_streaming(dfa: &DFA, bytes: &[u8]) -> Result<Option<usize>, ()> {
    let Ok(mut sid) = dfa.start_state(Anchored::No) else {
        return Ok(None);
    };
    let mut saw_compound_obf = false;
    let mut i = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        if b < 0x80 && b != b'%' && b != b'\\' && b != b'&' && b != b'\'' && b != b'"' {
            if let Some(pid) = step_dfa_byte(dfa, &mut sid, b) {
                return Ok(Some(pid));
            }
            i += 1;
            continue;
        }

        match b {
            b'\'' | b'"' => {
                i += 1;
            }
            b'%' => {
                if i + 2 < bytes.len() {
                    if let (Some(h1), Some(h2)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                        let decoded = (h1 << 4) | h2;
                        if matches!(decoded, b'%' | b'\\' | b'&') || decoded >= 0x80 {
                            saw_compound_obf = true;
                        } else if decoded != b'\'' && decoded != b'"' {
                            if let Some(pid) = step_dfa_byte(dfa, &mut sid, decoded) {
                                return Ok(Some(pid));
                            }
                        }
                        i += 3;
                        continue;
                    }
                }
                if i + 1 < bytes.len() && bytes[i + 1] >= 0xC2 {
                    saw_compound_obf = true;
                }
                if let Some(pid) = step_dfa_byte(dfa, &mut sid, b'%') {
                    return Ok(Some(pid));
                }
                i += 1;
            }
            b'\\' => {
                if i + 3 < bytes.len() && (bytes[i + 1] == b'x' || bytes[i + 1] == b'X') {
                    if let (Some(h1), Some(h2)) = (hex_val(bytes[i + 2]), hex_val(bytes[i + 3])) {
                        let decoded = (h1 << 4) | h2;
                        if matches!(decoded, b'%' | b'\\' | b'&') || decoded >= 0x80 {
                            saw_compound_obf = true;
                        } else if decoded != b'\'' && decoded != b'"' {
                            if let Some(pid) = step_dfa_byte(dfa, &mut sid, decoded) {
                                return Ok(Some(pid));
                            }
                        }
                        i += 4;
                        continue;
                    }
                }
                if i + 5 < bytes.len() && (bytes[i + 1] == b'u' || bytes[i + 1] == b'U') {
                    if let Some(code) = parse_hex4(&bytes[i + 2..i + 6]) {
                        if let Some(ch) = char::from_u32(code) {
                            if !is_zero_width_or_soft_char(ch) {
                                if matches!(ch, '%' | '\\' | '&') {
                                    saw_compound_obf = true;
                                } else if ch != '\'' && ch != '"' {
                                    let mut buf = [0u8; 4];
                                    for &ub in ch.encode_utf8(&mut buf).as_bytes() {
                                        if let Some(pid) = step_dfa_byte(dfa, &mut sid, ub) {
                                            return Ok(Some(pid));
                                        }
                                    }
                                }
                            }
                            i += 6;
                            continue;
                        }
                    }
                }
                if i + 1 < bytes.len() && bytes[i + 1] >= 0xC2 {
                    saw_compound_obf = true;
                }
                i += 1;
            }
            b'&' => {
                if i + 3 < bytes.len() && bytes[i + 1] == b'#' {
                    if let Some(semi_rel) = bytes[i + 2..].iter().take(8).position(|&x| x == b';') {
                        if let Some(ch) = parse_html_entity_bytes(&bytes[i + 2..i + 2 + semi_rel]) {
                            if !is_zero_width_or_soft_char(ch) {
                                if matches!(ch, '%' | '\\' | '&') {
                                    saw_compound_obf = true;
                                } else if ch != '\'' && ch != '"' {
                                    let mut buf = [0u8; 4];
                                    for &ub in ch.encode_utf8(&mut buf).as_bytes() {
                                        if let Some(pid) = step_dfa_byte(dfa, &mut sid, ub) {
                                            return Ok(Some(pid));
                                        }
                                    }
                                }
                            }
                            i += 3 + semi_rel;
                            continue;
                        }
                    } else {
                        saw_compound_obf = true;
                    }
                } else if i + 1 < bytes.len() && bytes[i + 1] >= 0xC2 {
                    saw_compound_obf = true;
                }
                if let Some(pid) = step_dfa_byte(dfa, &mut sid, b'&') {
                    return Ok(Some(pid));
                }
                i += 1;
            }
            _ => {
                if let Some(zw_len) = zero_width_utf8_len(&bytes[i..]) {
                    if i > 0
                        && matches!(
                            bytes[i - 1],
                            b'%' | b'\\'
                                | b'&'
                                | b'#'
                                | b'x'
                                | b'X'
                                | b'u'
                                | b'U'
                                | b'0'..=b'9'
                                | b'a'..=b'f'
                                | b'A'..=b'F'
                        )
                    {
                        saw_compound_obf = true;
                    }
                    i += zw_len;
                } else {
                    if let Some(pid) = step_dfa_byte(dfa, &mut sid, b) {
                        return Ok(Some(pid));
                    }
                    i += 1;
                }
            }
        }
    }

    if saw_compound_obf {
        Err(())
    } else {
        Ok(None)
    }
}

fn scan_forbidden_domains_unquoted_only(dfa: &DFA, bytes: &[u8]) -> Option<usize> {
    let mut sid = dfa.start_state(Anchored::No).ok()?;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if matches!(b, b'\'' | b'"' | b'\\') {
            i += 1;
            continue;
        }
        if b >= 0xC2 {
            if let Some(zw_len) = zero_width_utf8_len(&bytes[i..]) {
                i += zw_len;
                continue;
            }
        }
        if let Some(pid) = step_dfa_byte(dfa, &mut sid, b) {
            return Some(pid);
        }
        i += 1;
    }
    None
}

fn matches_home_prefixed_rel(low: &str, rel: &str) -> bool {
    let rel_low = rel.to_ascii_lowercase();
    let tilde_form = format!("~/{rel_low}");
    let home_var_form = format!("$home/{rel_low}");
    let home_brace_form = format!("${{home}}/{rel_low}");
    low.contains(&tilde_form) || low.contains(&home_var_form) || low.contains(&home_brace_form)
}

fn path_contains_relative_dir(path: &str, rel_dir: &str) -> bool {
    if rel_dir.is_empty() {
        return false;
    }
    if path == rel_dir {
        return true;
    }
    if let Some(rest) = path.strip_prefix(rel_dir) {
        if rest.starts_with('/') {
            return true;
        }
    }
    let mid = format!("/{rel_dir}/");
    if path.contains(&mid) {
        return true;
    }
    let tail = format!("/{rel_dir}");
    path.ends_with(&tail)
}

fn contains_relative_dir_token(low: &str, rel_low: &str) -> bool {
    if rel_low.is_empty() || low.len() < rel_low.len() {
        return false;
    }
    let is_name_byte = |b: u8| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.';
    let bytes = low.as_bytes();
    let nlen = rel_low.len();
    let mut from = 0usize;
    while let Some(rel) = low[from..].find(rel_low) {
        let pos = from + rel;
        let end = pos + nlen;
        let prev_ok = pos == 0 || !is_name_byte(bytes[pos - 1]);
        let next_ok = end == bytes.len() || !is_name_byte(bytes[end]);
        if prev_ok && next_ok {
            return true;
        }
        from = pos + 1;
        while from < bytes.len() && !low.is_char_boundary(from) {
            from += 1;
        }
    }
    false
}

fn strip_empty_quotes(input: &str) -> String {
    if !input.contains("''") && !input.contains("\"\"") && !input.contains("\\\"\\\"") {
        return input.to_string();
    }
    let mut cur = input.to_string();
    while cur.contains("''") || cur.contains("\"\"") || cur.contains("\\\"\\\"") {
        cur = cur
            .replace("\\\"\\\"", "")
            .replace("''", "")
            .replace("\"\"", "");
    }
    cur
}

fn current_home_dir() -> PathBuf {
    env::var("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| resolve_user_home())
}

fn expand_home_prefix_str(raw: &str, home: &Path) -> Option<PathBuf> {
    let t = raw.trim();
    if t == "~" || t.eq_ignore_ascii_case("$home") || t.eq_ignore_ascii_case("${home}") {
        return Some(home.to_path_buf());
    }
    if let Some(rest) = t.strip_prefix("~/") {
        return Some(home.join(rest));
    }
    if t.len() >= 6 && t.as_bytes()[..6].eq_ignore_ascii_case(b"$home/") {
        return Some(home.join(&t[6..]));
    }
    if t.len() >= 8 && t.as_bytes()[..8].eq_ignore_ascii_case(b"${home}/") {
        return Some(home.join(&t[8..]));
    }
    None
}

/// Unquotes concatenated shell words (stripping `''` / `""` and keeping quoted paths with spaces intact)
/// and lexically folds `..` segments so traversals like `dir/../protected_dir/file` or `bad''domain`
/// cannot bypass domain or protected-directory checks.
fn normalize_shell_text_and_paths(input: &str, cwd: Option<&Path>) -> (String, Vec<String>) {
    let stripped = strip_empty_quotes(input);
    let mut tokens: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut chars = input.chars().peekable();
    let mut in_single = false;
    let mut in_double = false;

    let flush_word = |buf: &mut String, out: &mut Vec<String>| {
        if !buf.is_empty() {
            out.push(std::mem::take(buf));
        }
    };

    while let Some(ch) = chars.next() {
        if in_single {
            if ch == '\'' {
                in_single = false;
            } else {
                cur.push(ch);
            }
            continue;
        }
        if in_double {
            if ch == '"' {
                in_double = false;
            } else if ch == '\\' {
                if let Some(&nxt) = chars.peek() {
                    if matches!(nxt, '"' | '\\' | '$' | '`') {
                        cur.push(nxt);
                        let _ = chars.next();
                    } else {
                        cur.push(ch);
                    }
                } else {
                    cur.push(ch);
                }
            } else {
                cur.push(ch);
            }
            continue;
        }

        match ch {
            '\'' => in_single = true,
            '"' => in_double = true,
            '\\' => {
                if let Some(&nxt) = chars.peek() {
                    if !matches!(nxt, 'n' | 'r' | 't') {
                        cur.push(nxt);
                        let _ = chars.next();
                    } else {
                        cur.push(ch);
                    }
                } else {
                    cur.push(ch);
                }
            }
            c if c.is_whitespace()
                || matches!(c, ';' | '|' | '&' | '(' | ')' | '<' | '>' | '`') =>
            {
                flush_word(&mut cur, &mut tokens);
            }
            other => cur.push(other),
        }
    }
    flush_word(&mut cur, &mut tokens);

    let home = current_home_dir();
    let mut norm_parts: Vec<String> = Vec::with_capacity(tokens.len() * 2 + 1);
    norm_parts.push(stripped);
    let mut cwd_paths: Vec<String> = Vec::new();

    for word in &tokens {
        norm_parts.push(word.clone());

        let mut sub_candidates: Vec<&str> = vec![word.as_str()];
        if let Some((_, rhs)) = word.split_once('=') {
            if !rhs.is_empty() {
                sub_candidates.push(rhs);
            }
        }
        if !word.contains("://") && word.contains(':') {
            for seg in word.split(':') {
                if seg.contains('/') || seg.contains("..") {
                    sub_candidates.push(seg);
                }
            }
        }

        for cand in sub_candidates {
            if let Some(home_expanded) = expand_home_prefix_str(cand, &home) {
                let folded = normalize_prefix_path(&home_expanded);
                norm_parts.push(folded.clone());
                if cwd.is_some() {
                    cwd_paths.push(folded);
                }
            } else if cand.contains("..") || cand.contains("./") || cand.contains("//") {
                let folded = normalize_prefix_path(Path::new(cand));
                if !folded.is_empty() {
                    norm_parts.push(folded);
                }
                if let Some(cwd_p) = cwd {
                    if !Path::new(cand).is_absolute() {
                        cwd_paths.push(normalize_prefix_path(&cwd_p.join(cand)));
                    }
                }
            } else if let Some(cwd_p) = cwd {
                if cand.contains('/') && !cand.contains("://") && !Path::new(cand).is_absolute() {
                    cwd_paths.push(normalize_prefix_path(&cwd_p.join(cand)));
                }
            }
        }
    }

    (norm_parts.join(" "), cwd_paths)
}

fn contains_blocked_port(low: &str, port: u16) -> bool {
    let needle = port.to_string();
    let bytes = low.as_bytes();
    let nlen = needle.len();
    if bytes.len() < nlen {
        return false;
    }
    let mut search_from = 0usize;
    while let Some(rel) = low[search_from..].find(&needle) {
        let pos = search_from + rel;
        let end = pos + nlen;
        let prev_is_digit = pos > 0 && bytes[pos - 1].is_ascii_digit();
        let next_is_digit = end < bytes.len() && bytes[end].is_ascii_digit();
        if !prev_is_digit && !next_is_digit {
            let mut ctx_start = pos.saturating_sub(28);
            while ctx_start < pos && !low.is_char_boundary(ctx_start) {
                ctx_start += 1;
            }
            let before = &low[ctx_start..pos];
            let has_port_context = before.ends_with(':')
                || [
                    "port",
                    "proxy",
                    "127.0.0.1",
                    "localhost",
                    "0.0.0.0",
                    "socks",
                    "http",
                    "pfctl",
                    "ufw",
                    "iptables",
                    "lsof",
                    "nc ",
                ]
                .iter()
                .any(|kw| before.contains(kw));
            if has_port_context {
                return true;
            }
        }
        search_from = end;
    }
    false
}

pub fn expand_tilde(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if trimmed == "~" {
        return current_home_dir();
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        return current_home_dir().join(rest);
    }
    PathBuf::from(trimmed)
}

pub fn normalize_prefix_path(p: &Path) -> String {
    let mut clean = PathBuf::new();
    for comp in p.components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                let _ = clean.pop();
            }
            other => clean.push(other.as_os_str()),
        }
    }
    let mut s = clean.to_string_lossy().replace('\\', "/");
    while s.len() > 1 && s.ends_with('/') {
        s.pop();
    }
    s
}

fn resolve_path_variants_for_prefix(expanded: &Path) -> (String, String) {
    let lex_norm = normalize_prefix_path(expanded);
    let lex_path = Path::new(&lex_norm);
    let mut cur = lex_path;
    let mut tail_parts: Vec<&std::ffi::OsStr> = Vec::new();
    while !cur.exists() {
        if let (Some(parent), Some(name)) = (cur.parent(), cur.file_name()) {
            tail_parts.push(name);
            cur = parent;
        } else {
            break;
        }
    }
    let mut base = PathBuf::from(canon_path(cur));
    for part in tail_parts.into_iter().rev() {
        base.push(part);
    }
    (lex_norm, normalize_prefix_path(&base))
}

pub fn path_has_prefix(path: &str, prefix: &str) -> bool {
    if path == prefix {
        return true;
    }
    if let Some(rest) = path.strip_prefix(prefix) {
        return rest.starts_with('/');
    }
    false
}

fn is_zero_width_or_soft_char(c: char) -> bool {
    matches!(
        c,
        '\u{200b}'
            | '\u{200c}'
            | '\u{200d}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{2060}'
            | '\u{feff}'
            | '\u{00ad}'
    )
}

/// SIMD `memchr`-backed fast check (`0` heap allocations, `0` `.chars()` UTF-8 decodes):
/// ignores ordinary `%` signs (e.g. `"100% 正式上线"`), ordinary `&` (`&&`), and ordinary CJK bytes,
/// returning `true` ONLY when an actual `%XX`, `\xXX`, `\uXXXX`, `&#`, or zero-width UTF-8 sequence is present.
#[inline]
pub fn needs_deobfuscation_fast(s: &str) -> bool {
    let bytes = s.as_bytes();
    for pos in memchr::memchr3_iter(b'%', b'\\', b'&', bytes) {
        match bytes[pos] {
            b'%' => {
                if pos + 2 < bytes.len()
                    && hex_val(bytes[pos + 1]).is_some()
                    && hex_val(bytes[pos + 2]).is_some()
                {
                    return true;
                }
            }
            b'\\' => {
                if pos + 3 < bytes.len()
                    && matches!(bytes[pos + 1], b'x' | b'X' | b'u' | b'U')
                    && hex_val(bytes[pos + 2]).is_some()
                    && hex_val(bytes[pos + 3]).is_some()
                {
                    return true;
                }
            }
            b'&' => {
                if pos + 3 < bytes.len() && bytes[pos + 1] == b'#' {
                    return true;
                }
            }
            _ => {}
        }
    }
    for pos in memchr::memchr3_iter(0xC2, 0xE2, 0xEF, bytes) {
        if zero_width_utf8_len(&bytes[pos..]).is_some() {
            return true;
        }
    }
    false
}

fn decode_single_pass(input: &str) -> String {
    let cleaned: Cow<'_, str> = if memchr::memchr3(0xC2, 0xE2, 0xEF, input.as_bytes()).is_some()
        && input.chars().any(is_zero_width_or_soft_char)
    {
        Cow::Owned(
            input
                .chars()
                .filter(|c| !is_zero_width_or_soft_char(*c))
                .collect(),
        )
    } else {
        Cow::Borrowed(input)
    };

    let bytes = cleaned.as_bytes();
    let mut out_bytes: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        // 1. URL %XX hex escape
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h1), Some(h2)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out_bytes.push((h1 << 4) | h2);
                i += 3;
                continue;
            }
        }
        // 2. \xXX escape
        if bytes[i] == b'\\'
            && i + 3 < bytes.len()
            && (bytes[i + 1] == b'x' || bytes[i + 1] == b'X')
        {
            if let (Some(h1), Some(h2)) = (hex_val(bytes[i + 2]), hex_val(bytes[i + 3])) {
                out_bytes.push((h1 << 4) | h2);
                i += 4;
                continue;
            }
        }
        // 3. \uXXXX unicode escape
        if bytes[i] == b'\\'
            && i + 5 < bytes.len()
            && (bytes[i + 1] == b'u' || bytes[i + 1] == b'U')
        {
            if let Some(code) = parse_hex4(&bytes[i + 2..i + 6]) {
                if let Some(ch) = char::from_u32(code) {
                    if !is_zero_width_or_soft_char(ch) {
                        let mut buf = [0u8; 4];
                        out_bytes.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                    }
                    i += 6;
                    continue;
                }
            }
        }
        // 4. HTML numeric entity &#xXX; or &#DDD;
        if bytes[i] == b'&' && i + 3 < bytes.len() && bytes[i + 1] == b'#' {
            if let Some(semi_rel) = bytes[i + 2..].iter().take(8).position(|&b| b == b';') {
                if let Some(code) = parse_html_entity_bytes(&bytes[i + 2..i + 2 + semi_rel]) {
                    if !is_zero_width_or_soft_char(code) {
                        let mut buf = [0u8; 4];
                        out_bytes.extend_from_slice(code.encode_utf8(&mut buf).as_bytes());
                    }
                    i += 3 + semi_rel;
                    continue;
                }
            }
        }

        out_bytes.push(bytes[i]);
        i += 1;
    }

    let decoded = String::from_utf8_lossy(&out_bytes);
    if memchr::memchr3(0xC2, 0xE2, 0xEF, decoded.as_bytes()).is_some()
        && decoded.chars().any(is_zero_width_or_soft_char)
    {
        decoded
            .chars()
            .filter(|c| !is_zero_width_or_soft_char(*c))
            .collect()
    } else {
        decoded.into_owned()
    }
}

/// Zero-allocation `Cow::Borrowed` fast path when no obfuscation escapes or zero-width chars exist.
pub fn deobfuscate_two_pass_cow(input: &str) -> Cow<'_, str> {
    if !needs_deobfuscation_fast(input) {
        return Cow::Borrowed(input);
    }
    let pass1 = decode_single_pass(input);
    if !needs_deobfuscation_fast(&pass1) {
        return Cow::Owned(pass1);
    }
    Cow::Owned(decode_single_pass(&pass1))
}

/// Two-pass de-obfuscation stripping zero-width chars, URL `%XX`, `\uXXXX`, `\xXX`, and HTML entities.
pub fn deobfuscate_two_pass(input: &str) -> String {
    deobfuscate_two_pass_cow(input).into_owned()
}

#[inline]
fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[inline]
fn parse_hex4(slice: &[u8]) -> Option<u32> {
    if slice.len() != 4 {
        return None;
    }
    let mut val = 0u32;
    for &b in slice {
        val = (val << 4) | (hex_val(b)? as u32);
    }
    Some(val)
}

struct SecretPatterns {
    set: RegexSet,
    rule_ids: Vec<&'static str>,
}

fn secret_patterns() -> &'static SecretPatterns {
    static PATS: OnceLock<SecretPatterns> = OnceLock::new();
    PATS.get_or_init(|| {
        let specs: &[(&str, &str)] = &[
            (
                "stripe-secret-key",
                concat!(r"(?:sk|rk)_", r"(?:live|test)_[A-Za-z0-9]{12,}"),
            ),
            (
                "stripe-webhook-secret",
                concat!("whsec", r"_[A-Za-z0-9]{16,}"),
            ),
            ("anthropic-api-key", concat!("sk-ant", r"-[A-Za-z0-9_-]{16,}")),
            (
                "openai-api-key",
                concat!("sk-", r"(?:proj-|svcacct-)?[A-Za-z0-9_-]{24,}"),
            ),
            (
                "github-token",
                concat!(
                    r"(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{20,}|",
                    "github_pat",
                    r"_[A-Za-z0-9_]{20,}"
                ),
            ),
            ("slack-token", r"xox[baprs]-[A-Za-z0-9-]{16,}"),
            ("google-api-key", r"AIza[0-9A-Za-z_-]{30,}"),
            ("aws-access-key", r"AKIA[0-9A-Z]{16}"),
            (
                "pem-private-key",
                concat!(
                    "(?i)",
                    "---",
                    "--BEGIN ",
                    r"[A-Z0-9 ]*",
                    "PRIVATE",
                    " KEY(?: BLOCK)?---",
                    "--"
                ),
            ),
            (
                "credentialed-connection-uri",
                r"(?:postgres|postgresql|mysql|mongodb(?:\+srv)?|redis|rediss|amqp)://[^/\s:@]+:[^/\s@]{4,}@[^\s]+",
            ),
            ("bearer-token", r"(?i)\bBearer\s+[A-Za-z0-9._~+/=\-]{24,}"),
        ];
        let set = RegexSet::new(specs.iter().map(|(_, pat)| *pat)).expect("valid secret regex set");
        let rule_ids = specs.iter().map(|(name, _)| *name).collect();
        SecretPatterns { set, rule_ids }
    })
}

fn pem_begin_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(concat!(
            "(?i)",
            "---",
            "--BEGIN ",
            r"([A-Z0-9 ]*",
            "PRIVATE",
            r" KEY(?: BLOCK)?)",
            "---",
            "--"
        ))
        .expect("valid PEM begin regex")
    })
}

fn detect_pem_private_key_begin(line: &str) -> Option<(String, bool)> {
    let deobf = deobfuscate_two_pass_cow(line);
    let cands: [&str; 2] = [line, deobf.as_ref()];
    let n = if deobf.as_ref() == line { 1 } else { 2 };
    for &cand in &cands[..n] {
        if !contains_ascii_ci(cand, "private key") {
            continue;
        }
        if let Some(caps) = pem_begin_regex().captures(cand) {
            let full = caps.get(0)?;
            let label = caps.get(1)?.as_str().to_ascii_uppercase();
            let end_marker = format!(
                "{}{label}{}",
                concat!("---", "--END "),
                concat!("---", "--")
            );
            let closed_on_same_line = contains_ascii_ci(&cand[full.end()..], &end_marker);
            return Some((end_marker, closed_on_same_line));
        }
    }
    None
}

fn line_matches_pem_end(line: &str, expected_end_upper: &str) -> bool {
    if contains_ascii_ci(line, expected_end_upper) {
        return true;
    }
    let deobf = deobfuscate_two_pass_cow(line);
    deobf.as_ref() != line && contains_ascii_ci(&deobf, expected_end_upper)
}

fn contains_ascii_ci(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    if !needle.is_ascii() {
        let low_h = haystack.to_lowercase();
        let low_n = needle.to_lowercase();
        return low_h.contains(&low_n);
    }
    let hb = haystack.as_bytes();
    let nb = needle.as_bytes();
    if hb.len() < nb.len() {
        return false;
    }
    hb.windows(nb.len())
        .any(|w| w.iter().zip(nb).all(|(a, b)| a.eq_ignore_ascii_case(b)))
}

fn inspect_text_internal(text: &str, policy: Option<&VaultPolicy>) -> Option<&'static str> {
    if text.is_empty() {
        return None;
    }
    let prefilter = match policy {
        Some(pol) => &pol.compiled.inspect_prefilter,
        None => default_inspect_prefilter(),
    };

    let deobf = deobfuscate_two_pass_cow(text);
    let base = deobf.as_ref();
    let needs_shell_fold = base.contains("''")
        || base.contains("\"\"")
        || base.contains("..")
        || base.contains("~/")
        || contains_ascii_ci(base, "$home/")
        || contains_ascii_ci(base, "${home}/");
    let norm_opt = needs_shell_fold.then(|| normalize_shell_text_and_paths(base, None).0);

    if let Some(hit) = prefilter.inspect_candidate(text) {
        return Some(hit);
    }
    if base != text {
        if let Some(hit) = prefilter.inspect_candidate(base) {
            return Some(hit);
        }
    }
    if let Some(ref norm) = norm_opt {
        if norm.as_str() != text && norm.as_str() != base {
            if let Some(hit) = prefilter.inspect_candidate(norm) {
                return Some(hit);
            }
        }
    }
    None
}

/// Inspect raw and 2-pass de-obfuscated text for credentials, private keys, or forbidden private paths.
/// Returns `Some(rule_id)` if a violation is detected (0 bytes may be written to disk).
/// Explicitly allows Git commit SHAs (`[0-9a-f]{7,40}`) and public Stripe `price_` / `prod_` IDs.
pub fn inspect_text_for_secrets(text: &str) -> Option<&'static str> {
    inspect_text_internal(text, None)
}
