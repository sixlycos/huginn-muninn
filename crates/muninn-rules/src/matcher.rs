#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::ops::Range;
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex};

use aho_corasick::AhoCorasick;
use globset::{Glob, GlobSet, GlobSetBuilder};
use muninn_polyglot::languages::{parse_and_mask, BuiltinLang, ParsedSource};
use muninn_protocol::{DiagSeverity, DiagnosticItem};
use regex::{Regex, RegexSet, RegexSetBuilder};

use crate::config::RuleSpec;
use crate::local_safety::{find_live_secret_line, is_env_secret_file};

const ALL_BUILTIN_LANGS: [BuiltinLang; 7] = [
    BuiltinLang::TypeScript,
    BuiltinLang::Tsx,
    BuiltinLang::JavaScript,
    BuiltinLang::WebSfc,
    BuiltinLang::Python,
    BuiltinLang::Rust,
    BuiltinLang::Go,
];
const LANG_BIT_NONE: u8 = 1 << 7;
const COMPILED_RULES_CACHE_CAP: usize = 64;

static COMPILED_RULES_CACHE: LazyLock<Mutex<HashMap<[u8; 32], Arc<CompiledRuleSet>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn lang_to_bit(lang: Option<BuiltinLang>) -> u8 {
    match lang {
        Some(BuiltinLang::TypeScript) => 1 << 0,
        Some(BuiltinLang::Tsx) => 1 << 1,
        Some(BuiltinLang::JavaScript) => 1 << 2,
        Some(BuiltinLang::WebSfc) => 1 << 3,
        Some(BuiltinLang::Python) => 1 << 4,
        Some(BuiltinLang::Rust) => 1 << 5,
        Some(BuiltinLang::Go) => 1 << 6,
        None => LANG_BIT_NONE,
    }
}

fn compile_code_pattern_str(template: &str) -> Option<String> {
    let trimmed = template.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut regex_buf = String::new();
    let chars: Vec<char> = trimmed.chars().collect();
    let len = chars.len();

    if chars
        .first()
        .is_some_and(|c| c.is_ascii_alphanumeric() || *c == '_')
    {
        regex_buf.push_str(r"\b");
    }

    let mut i = 0;
    while i < len {
        // Variadic wildcard `$$$`
        if i + 2 < len && chars[i] == '$' && chars[i + 1] == '$' && chars[i + 2] == '$' {
            regex_buf.push_str(r"[^\n)]*");
            i += 3;
            continue;
        }
        // Single expression metavariable `$IDENT`
        if chars[i] == '$'
            && i + 1 < len
            && (chars[i + 1].is_ascii_uppercase() || chars[i + 1] == '_')
        {
            i += 1;
            while i < len && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            regex_buf.push_str(r"[^,\n);]+");
            continue;
        }
        if chars[i].is_whitespace() {
            while i < len && chars[i].is_whitespace() {
                i += 1;
            }
            regex_buf.push_str(r"\s*");
            continue;
        }
        let ch = chars[i];
        if matches!(
            ch,
            '(' | ')' | '[' | ']' | '{' | '}' | '.' | '+' | '*' | '?' | '^' | '$' | '|' | '\\'
        ) {
            regex_buf.push('\\');
            regex_buf.push(ch);
            if matches!(ch, '(' | ',') {
                regex_buf.push_str(r"\s*");
            }
        } else {
            regex_buf.push(ch);
        }
        i += 1;
    }

    Some(regex_buf)
}

/// Compile an intuitive code snippet template (`os.replace($SRC, $DST)` or `db.update($$$)`)
/// into a safe whitespace-tolerant regex evaluated strictly on comment-masked AST code!
pub fn compile_code_pattern(template: &str) -> Option<Regex> {
    let regex_buf = compile_code_pattern_str(template)?;
    Regex::new(&regex_buf).ok()
}

struct LineOffsets {
    newlines: Vec<usize>,
}

impl LineOffsets {
    fn new(text: &str) -> Self {
        Self {
            newlines: memchr::memchr_iter(b'\n', text.as_bytes()).collect(),
        }
    }

    fn offset_to_line_col(&self, text: &str, byte_offset: usize) -> (usize, usize) {
        let clamped = byte_offset.min(text.len());
        let nl_count = self.newlines.partition_point(|&idx| idx < clamped);
        let line = nl_count + 1;
        let last_nl = if nl_count == 0 {
            0
        } else {
            self.newlines[nl_count - 1] + 1
        };
        let col = text[last_nl..clamped].chars().count() + 1;
        (line, col)
    }
}

struct CompiledRule {
    id: String,
    lang_mask: u8,
    has_path_filter: bool,
    glob_indices: Vec<usize>,
    has_when_mentions: bool,
    when_lit_indices: Vec<usize>,
    unless_lit_indices: Vec<usize>,
    always_excluded: bool,
    regex_set_range: Range<usize>,
    matchers: Vec<Regex>,
    severity: DiagSeverity,
    message: String,
    suggest_fix: Option<String>,
}

/// Precompiled single-DFA rules engine across `&[RuleSpec]`.
pub struct CompiledRuleSet {
    rules: Vec<CompiledRule>,
    union_lang_mask: u8,
    path_glob_count: usize,
    path_glob_set: GlobSet,
    literal_count: usize,
    literal_ac: Option<AhoCorasick>,
    regex_set: Option<RegexSet>,
}

impl CompiledRuleSet {
    pub fn compile(specs: &[RuleSpec]) -> Self {
        let mut glob_builder = GlobSetBuilder::new();
        let mut path_glob_count = 0usize;

        let mut lit_map: HashMap<String, usize> = HashMap::new();
        let mut lit_patterns: Vec<String> = Vec::new();

        let mut all_regex_strs: Vec<String> = Vec::new();
        let mut compiled_rules = Vec::with_capacity(specs.len());
        let mut union_lang_mask: u8 = 0;

        let mut intern_lit = |s: &str| -> usize {
            if let Some(&idx) = lit_map.get(s) {
                idx
            } else {
                let idx = lit_patterns.len();
                lit_patterns.push(s.to_string());
                lit_map.insert(s.to_string(), idx);
                idx
            }
        };

        for spec in specs {
            let lang_mask = if spec.languages.is_empty() {
                0xFF
            } else {
                let mut mask = 0u8;
                for (idx, variant) in ALL_BUILTIN_LANGS.iter().enumerate() {
                    if spec.languages.iter().any(|f| variant.matches_filter(f)) {
                        mask |= 1u8 << idx;
                    }
                }
                mask
            };

            let has_path_filter = !spec.paths.is_empty();
            let mut glob_indices = Vec::new();
            for g in &spec.paths {
                if let Ok(glob) = Glob::new(g) {
                    let idx = path_glob_count;
                    path_glob_count += 1;
                    glob_builder.add(glob);
                    glob_indices.push(idx);
                }
            }

            let mut has_when_mentions = !spec.when_file_mentions.is_empty();
            let mut when_lit_indices = Vec::new();
            if has_when_mentions {
                if spec.when_file_mentions.iter().any(String::is_empty) {
                    // `code.contains("")` is always true
                    has_when_mentions = false;
                } else {
                    for w in &spec.when_file_mentions {
                        let idx = intern_lit(w);
                        if !when_lit_indices.contains(&idx) {
                            when_lit_indices.push(idx);
                        }
                    }
                }
            }

            let mut always_excluded = false;
            let mut unless_lit_indices = Vec::new();
            for u in &spec.unless_file_contains {
                if u.is_empty() {
                    always_excluded = true;
                    break;
                }
                let idx = intern_lit(u);
                if !unless_lit_indices.contains(&idx) {
                    unless_lit_indices.push(idx);
                }
            }

            let start_re = all_regex_strs.len();
            let mut matchers = Vec::new();
            let mut push_re = |rx_str: String| {
                if let Ok(re) = Regex::new(&rx_str) {
                    all_regex_strs.push(rx_str);
                    matchers.push(re);
                }
            };

            if let Some(pat) = &spec.pattern {
                if let Some(rx_str) = compile_code_pattern_str(pat) {
                    push_re(rx_str);
                }
            }
            for pat in &spec.pattern_any {
                if let Some(rx_str) = compile_code_pattern_str(pat) {
                    push_re(rx_str);
                }
            }
            if let Some(raw_re) = &spec.regex {
                push_re(raw_re.clone());
            }
            let end_re = all_regex_strs.len();

            if !matchers.is_empty() && !always_excluded && lang_mask != 0 {
                union_lang_mask |= lang_mask;
            }

            let severity = if spec.severity.eq_ignore_ascii_case("error") {
                DiagSeverity::Error
            } else {
                DiagSeverity::Warning
            };

            compiled_rules.push(CompiledRule {
                id: spec.id.clone(),
                lang_mask,
                has_path_filter,
                glob_indices,
                has_when_mentions,
                when_lit_indices,
                unless_lit_indices,
                always_excluded,
                regex_set_range: start_re..end_re,
                matchers,
                severity,
                message: spec.message.clone(),
                suggest_fix: spec.suggest_fix.clone(),
            });
        }

        let path_glob_set = glob_builder
            .build()
            .unwrap_or_else(|_| GlobSetBuilder::new().build().expect("empty GlobSet"));

        let literal_count = lit_patterns.len();
        let literal_ac = if lit_patterns.is_empty() {
            None
        } else {
            AhoCorasick::new(&lit_patterns).ok()
        };

        let regex_set = if all_regex_strs.is_empty() {
            None
        } else {
            RegexSetBuilder::new(&all_regex_strs)
                .size_limit(64 * (1 << 20))
                .build()
                .ok()
        };

        Self {
            rules: compiled_rules,
            union_lang_mask,
            path_glob_count,
            path_glob_set,
            literal_count,
            literal_ac,
            regex_set,
        }
    }

    pub fn cached(rules: &[RuleSpec]) -> Arc<Self> {
        let key = hash_rule_specs(rules);
        if let Ok(guard) = COMPILED_RULES_CACHE.lock() {
            if let Some(hit) = guard.get(&key) {
                return Arc::clone(hit);
            }
        }
        let compiled = Arc::new(Self::compile(rules));
        if let Ok(mut guard) = COMPILED_RULES_CACHE.lock() {
            if guard.len() >= COMPILED_RULES_CACHE_CAP {
                guard.clear();
            }
            guard.insert(key, Arc::clone(&compiled));
        }
        compiled
    }

    pub fn check_file_with_parsed(
        &self,
        rel_path: &str,
        raw_source: &str,
        parsed: &ParsedSource,
    ) -> Vec<DiagnosticItem> {
        let mut diags = Vec::new();
        let norm_rel = if rel_path.contains('\\') {
            rel_path.replace('\\', "/")
        } else {
            rel_path.to_string()
        };

        // 1. Always check live production secrets accidentally pasted into non-.env source files
        if !is_env_secret_file(&norm_rel) {
            if let Some((sec_line, kind)) = find_live_secret_line(&parsed.comment_masked_code) {
                diags.push(DiagnosticItem {
                    file: norm_rel.clone(),
                    line: sec_line,
                    col: 1,
                    end_line: sec_line,
                    end_col: 20,
                    severity: DiagSeverity::Error,
                    code: "live-secret-in-source".to_string(),
                    message: format!(
                        "Live secret/private key ({kind}) detected in source file. Move secrets to `.env` or secret manager."
                    ),
                    suggest_fix: Some(
                        "Load from `process.env` / `std::env::var` instead of hardcoding."
                            .to_string(),
                    ),
                });
            }
        }

        // 2. Check AST syntax completeness
        if !parsed.syntax_ok {
            let ln = parsed.syntax_error_line.unwrap_or(1);
            diags.push(DiagnosticItem {
                file: norm_rel.clone(),
                line: ln,
                col: 1,
                end_line: ln,
                end_col: 12,
                severity: DiagSeverity::Error,
                code: "syntax-error".to_string(),
                message: "Syntax error detected by tree-sitter parser.".to_string(),
                suggest_fix: None,
            });
        }

        // 3. Evaluate precompiled TOML rules strictly against comment-masked code
        let file_lang_bit = lang_to_bit(parsed.lang);
        if (self.union_lang_mask & file_lang_bit) == 0 || self.rules.is_empty() {
            return diags;
        }

        let code = &parsed.comment_masked_code;
        let set_matches = match &self.regex_set {
            Some(rset) => {
                let m = rset.matches(code);
                if !m.matched_any() {
                    return diags;
                }
                Some(m)
            }
            None => None,
        };

        let mut glob_hits: Option<Vec<bool>> = None;
        let mut lit_hits: Option<Vec<bool>> = None;
        let mut line_offsets: Option<LineOffsets> = None;

        for rule in &self.rules {
            if (rule.lang_mask & file_lang_bit) == 0
                || rule.always_excluded
                || rule.matchers.is_empty()
            {
                continue;
            }

            if let Some(ref sm) = set_matches {
                if !rule.regex_set_range.clone().any(|idx| sm.matched(idx)) {
                    continue;
                }
            }

            if rule.has_path_filter {
                if rule.glob_indices.is_empty() {
                    continue;
                }
                let gh = glob_hits.get_or_insert_with(|| {
                    let mut mask = vec![false; self.path_glob_count];
                    for idx in self.path_glob_set.matches(&norm_rel) {
                        mask[idx] = true;
                    }
                    mask
                });
                if !rule.glob_indices.iter().any(|&idx| gh[idx]) {
                    continue;
                }
            }

            if rule.has_when_mentions || !rule.unless_lit_indices.is_empty() {
                if let Some(ref ac) = self.literal_ac {
                    let lh = lit_hits.get_or_insert_with(|| {
                        let mut mask = vec![false; self.literal_count];
                        for mat in ac.find_overlapping_iter(code) {
                            mask[mat.pattern().as_usize()] = true;
                        }
                        mask
                    });
                    if rule.has_when_mentions && !rule.when_lit_indices.iter().any(|&idx| lh[idx]) {
                        continue;
                    }
                    if rule.unless_lit_indices.iter().any(|&idx| lh[idx]) {
                        continue;
                    }
                }
            }

            for (re_offset, re) in rule.matchers.iter().enumerate() {
                if let Some(ref sm) = set_matches {
                    if !sm.matched(rule.regex_set_range.start + re_offset) {
                        continue;
                    }
                }
                if let Some(m) = re.find(code) {
                    let offsets = line_offsets.get_or_insert_with(|| LineOffsets::new(raw_source));
                    let (line, col) = offsets.offset_to_line_col(raw_source, m.start());
                    let (end_line, end_col) = offsets.offset_to_line_col(raw_source, m.end());
                    diags.push(DiagnosticItem {
                        file: norm_rel.clone(),
                        line,
                        col,
                        end_line,
                        end_col,
                        severity: rule.severity,
                        code: rule.id.clone(),
                        message: rule.message.clone(),
                        suggest_fix: rule.suggest_fix.clone(),
                    });
                    break;
                }
            }
        }

        diags
    }

    pub fn check_file(&self, path: &Path, rel_path: &str, raw_source: &str) -> Vec<DiagnosticItem> {
        let parsed = parse_and_mask(path, raw_source);
        self.check_file_with_parsed(rel_path, raw_source, &parsed)
    }
}

fn hash_str_framed(hasher: &mut blake3::Hasher, s: &str) {
    hasher.update(&(s.len() as u64).to_le_bytes());
    hasher.update(s.as_bytes());
}

fn hash_opt_str_framed(hasher: &mut blake3::Hasher, opt: &Option<String>) {
    match opt {
        Some(s) => {
            hasher.update(&[1]);
            hash_str_framed(hasher, s);
        }
        None => {
            hasher.update(&[0]);
        }
    }
}

fn hash_vec_str_framed(hasher: &mut blake3::Hasher, items: &[String]) {
    hasher.update(&(items.len() as u64).to_le_bytes());
    for item in items {
        hash_str_framed(hasher, item);
    }
}

fn hash_rule_specs(rules: &[RuleSpec]) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(&(rules.len() as u64).to_le_bytes());
    for r in rules {
        hash_str_framed(&mut hasher, &r.id);
        hash_vec_str_framed(&mut hasher, &r.languages);
        hash_vec_str_framed(&mut hasher, &r.paths);
        hash_opt_str_framed(&mut hasher, &r.pattern);
        hash_vec_str_framed(&mut hasher, &r.pattern_any);
        hash_opt_str_framed(&mut hasher, &r.regex);
        hash_vec_str_framed(&mut hasher, &r.when_file_mentions);
        hash_vec_str_framed(&mut hasher, &r.unless_file_contains);
        hash_str_framed(&mut hasher, &r.severity);
        hash_str_framed(&mut hasher, &r.message);
        hash_opt_str_framed(&mut hasher, &r.suggest_fix);
        hasher.update(&[u8::from(r.enabled)]);
    }
    *hasher.finalize().as_bytes()
}

pub fn check_file_with_parsed(
    rel_path: &str,
    raw_source: &str,
    parsed: &ParsedSource,
    rules: &[RuleSpec],
) -> Vec<DiagnosticItem> {
    CompiledRuleSet::cached(rules).check_file_with_parsed(rel_path, raw_source, parsed)
}

pub fn check_file(
    path: &Path,
    rel_path: &str,
    raw_source: &str,
    rules: &[RuleSpec],
) -> Vec<DiagnosticItem> {
    let parsed = parse_and_mask(path, raw_source);
    check_file_with_parsed(rel_path, raw_source, &parsed, rules)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use muninn_polyglot::languages::parse_and_mask;

    use super::{check_file, check_file_with_parsed, CompiledRuleSet, LineOffsets};
    use crate::config::{builtin_default_rules, RuleSpec};

    #[test]
    fn compiled_rule_set_preserves_exact_diagnostics_overlapping_literals_and_utf8_columns() {
        let mut rules = builtin_default_rules();
        // Overlapping `when_file_mentions` substrings ("sqlite3" vs "lite") + UTF-8 line/col test
        rules.push(RuleSpec {
            id: "overlapping-lit-rule".to_string(),
            languages: vec!["python".to_string()],
            paths: vec!["src/**/*.py".to_string()],
            pattern: Some("danger_call($X)".to_string()),
            pattern_any: Vec::new(),
            regex: None,
            when_file_mentions: vec!["lite".to_string()],
            unless_file_contains: vec!["SAFE_GUARD".to_string()],
            severity: "warning".to_string(),
            message: "Overlapping literal triggered".to_string(),
            suggest_fix: None,
            enabled: true,
        });
        // Non-matching language filter `["ruby"]` must NEVER be treated as wildcard!
        rules.push(RuleSpec {
            id: "unknown-lang-never-wildcards".to_string(),
            languages: vec!["ruby".to_string()],
            paths: Vec::new(),
            pattern: Some("danger_call($X)".to_string()),
            pattern_any: Vec::new(),
            regex: None,
            when_file_mentions: Vec::new(),
            unless_file_contains: Vec::new(),
            severity: "error".to_string(),
            message: "Should never match python".to_string(),
            suggest_fix: None,
            enabled: true,
        });

        let py_src = "import sqlite3\nlabel = '双鸦' ; os.replace(a, b)\ndanger_call(42)\n";
        let parsed = parse_and_mask(Path::new("src/store.py"), py_src);
        let compiled = CompiledRuleSet::compile(&rules);

        let d1 = compiled.check_file_with_parsed("src/store.py", py_src, &parsed);
        let d2 = check_file_with_parsed("src/store.py", py_src, &parsed, &rules);
        assert_eq!(d1.len(), 2);
        assert_eq!(d1[0].code, "win-sqlite-no-os-replace");
        assert_eq!(d1[0].line, 2);
        // `'双鸦'` has 2 multi-byte chars: `label = '双鸦' ; ` is 15 Unicode scalar values -> col 16!
        assert_eq!(d1[0].col, 16);
        assert_eq!(d1[1].code, "overlapping-lit-rule");
        assert_eq!(d1[1].line, 3);
        assert_eq!(d1[1].col, 1);
        assert_eq!(d1.len(), d2.len());
        for (a, b) in d1.iter().zip(&d2) {
            assert_eq!(
                (&a.code, a.line, a.col, a.end_line, a.end_col, a.severity),
                (&b.code, b.line, b.col, b.end_line, b.end_col, b.severity)
            );
        }

        // Clean file matching 0 rules exits after single RegexSet pass
        let clean = "def add(x: int, y: int) -> int:\n    return x + y\n";
        assert!(check_file(Path::new("src/math.py"), "src/math.py", clean, &rules).is_empty());

        // Verify LineOffsets matches naive byte-by-byte calculation at every offset
        let offsets = LineOffsets::new(py_src);
        for (idx, _) in py_src.char_indices() {
            let prefix = &py_src[..idx];
            let expected_line = prefix.bytes().filter(|&b| b == b'\n').count() + 1;
            let last_nl = prefix.rfind('\n').map(|i| i + 1).unwrap_or(0);
            let expected_col = prefix[last_nl..].chars().count() + 1;
            assert_eq!(
                offsets.offset_to_line_col(py_src, idx),
                (expected_line, expected_col),
                "mismatch at byte offset {idx}"
            );
        }
    }
}
