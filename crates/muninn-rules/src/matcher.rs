#![forbid(unsafe_code)]

use std::path::Path;

use globset::Glob;
use muninn_polyglot::languages::{parse_and_mask, ParsedSource};
use muninn_protocol::{DiagSeverity, DiagnosticItem};
use regex::Regex;

use crate::config::RuleSpec;
use crate::local_safety::{find_live_secret_line, is_env_secret_file};

/// Compile an intuitive code snippet template (`os.replace($SRC, $DST)` or `db.update($$$)`)
/// into a safe whitespace-tolerant regex evaluated strictly on comment-masked AST code!
pub fn compile_code_pattern(template: &str) -> Option<Regex> {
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

    Regex::new(&regex_buf).ok()
}

fn path_matches_globs(globs: &[String], rel_path: &str) -> bool {
    if globs.is_empty() {
        return true;
    }
    let norm = rel_path.replace('\\', "/");
    globs.iter().any(|g| {
        Glob::new(g)
            .ok()
            .map(|glob| glob.compile_matcher().is_match(&norm))
            .unwrap_or(false)
    })
}

fn offset_to_line_col(text: &str, byte_offset: usize) -> (usize, usize) {
    let clamped = byte_offset.min(text.len());
    let prefix = &text[..clamped];
    let line = prefix.bytes().filter(|&b| b == b'\n').count() + 1;
    let last_nl = prefix.rfind('\n').map(|idx| idx + 1).unwrap_or(0);
    let col = prefix[last_nl..].chars().count() + 1;
    (line, col)
}

pub fn check_file_with_parsed(
    rel_path: &str,
    raw_source: &str,
    parsed: &ParsedSource,
    rules: &[RuleSpec],
) -> Vec<DiagnosticItem> {
    let mut diags = Vec::new();
    let norm_rel = rel_path.replace('\\', "/");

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
                suggest_fix: Some("Load from `process.env` / `std::env::var` instead of hardcoding.".to_string()),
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

    // 3. Evaluate TOML rules strictly against comment-masked code (0 comment false positives!)
    let code = &parsed.comment_masked_code;
    for rule in rules {
        if !rule.languages.is_empty() {
            let Some(lang) = parsed.lang else {
                continue;
            };
            if !rule.languages.iter().any(|f| lang.matches_filter(f)) {
                continue;
            }
        }
        if !path_matches_globs(&rule.paths, &norm_rel) {
            continue;
        }
        if !rule.when_file_mentions.is_empty()
            && !rule.when_file_mentions.iter().any(|w| code.contains(w))
        {
            continue;
        }
        if !rule.unless_file_contains.is_empty()
            && rule.unless_file_contains.iter().any(|g| code.contains(g))
        {
            continue;
        }

        let mut matchers: Vec<Regex> = Vec::new();
        if let Some(pat) = &rule.pattern {
            if let Some(re) = compile_code_pattern(pat) {
                matchers.push(re);
            }
        }
        for pat in &rule.pattern_any {
            if let Some(re) = compile_code_pattern(pat) {
                matchers.push(re);
            }
        }
        if let Some(raw_re) = &rule.regex {
            if let Ok(re) = Regex::new(raw_re) {
                matchers.push(re);
            }
        }

        for re in matchers {
            if let Some(m) = re.find(code) {
                let (line, col) = offset_to_line_col(raw_source, m.start());
                let (end_line, end_col) = offset_to_line_col(raw_source, m.end());
                let sev = if rule.severity.eq_ignore_ascii_case("error") {
                    DiagSeverity::Error
                } else {
                    DiagSeverity::Warning
                };
                diags.push(DiagnosticItem {
                    file: norm_rel.clone(),
                    line,
                    col,
                    end_line,
                    end_col,
                    severity: sev,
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

pub fn check_file(
    path: &Path,
    rel_path: &str,
    raw_source: &str,
    rules: &[RuleSpec],
) -> Vec<DiagnosticItem> {
    let parsed = parse_and_mask(path, raw_source);
    check_file_with_parsed(rel_path, raw_source, &parsed, rules)
}
