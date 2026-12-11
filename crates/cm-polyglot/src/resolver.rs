#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::fs;
use std::path::{Component, Path, PathBuf};

use cm_protocol::PolyglotScanReport;
use serde_json::Value;

use crate::autosense::find_zone_for_rel_path;
use crate::languages::BuiltinLang;

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct TsPathAliases {
    pub zone_dir: PathBuf,
    pub base_url: PathBuf,
    /// Pairs of `(prefix_before_star, target_dir_before_star)` e.g. `("@/", "<zone>/src/")`
    pub mappings: Vec<(String, PathBuf)>,
}

/// Strip `//` and `/* */` comments + trailing commas from `tsconfig.json` / `jsconfig.json`.
pub fn strip_jsonc_comments(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let chars: Vec<char> = raw.chars().collect();
    let mut i = 0;
    let mut in_str = false;
    while i < chars.len() {
        let c = chars[i];
        if in_str {
            out.push(c);
            if c == '\\' && i + 1 < chars.len() {
                out.push(chars[i + 1]);
                i += 2;
                continue;
            }
            if c == '"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if c == '"' {
            in_str = true;
            out.push(c);
            i += 1;
            continue;
        }
        if c == '/' && i + 1 < chars.len() && chars[i + 1] == '/' {
            i += 2;
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if c == '/' && i + 1 < chars.len() && chars[i + 1] == '*' {
            i += 2;
            while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                i += 1;
            }
            i += 2;
            continue;
        }
        out.push(c);
        i += 1;
    }
    // Remove simple trailing commas before `}` or `]`
    let re = regex::Regex::new(r",(\s*[}\]])").unwrap();
    re.replace_all(&out, "$1").into_owned()
}

pub fn load_tsconfig_aliases(
    ws_root: &Path,
    report: &PolyglotScanReport,
) -> HashMap<String, TsPathAliases> {
    let mut map = HashMap::new();
    for z in &report.zones {
        let Some(ts_rel) = &z.tsconfig_path else {
            continue;
        };
        let ts_full = ws_root.join(ts_rel);
        let zone_dir = if z.rel_root.is_empty() {
            ws_root.to_path_buf()
        } else {
            ws_root.join(&z.rel_root)
        };
        if let Ok(raw) = fs::read_to_string(&ts_full) {
            let clean = strip_jsonc_comments(&raw);
            if let Ok(val) = serde_json::from_str::<Value>(&clean) {
                let co = val.get("compilerOptions");
                let base_rel = co
                    .and_then(|c| c.get("baseUrl"))
                    .and_then(Value::as_str)
                    .unwrap_or(".");
                let base_url = normalize_lexically(&zone_dir.join(base_rel));
                let mut mappings = Vec::new();
                if let Some(paths_obj) = co.and_then(|c| c.get("paths")).and_then(Value::as_object)
                {
                    for (pat, targets) in paths_obj {
                        let Some(first_target) = targets
                            .as_array()
                            .and_then(|a| a.first())
                            .and_then(Value::as_str)
                        else {
                            continue;
                        };
                        let pat_pref = pat.strip_suffix('*').unwrap_or(pat).to_string();
                        let tgt_pref = first_target.strip_suffix('*').unwrap_or(first_target);
                        let resolved_tgt = normalize_lexically(&base_url.join(tgt_pref));
                        mappings.push((pat_pref, resolved_tgt));
                    }
                }
                map.insert(
                    z.rel_root.clone(),
                    TsPathAliases {
                        zone_dir,
                        base_url,
                        mappings,
                    },
                );
            }
        }
    }
    map
}

pub fn normalize_lexically(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in p.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn to_ws_rel(ws_root: &Path, cand: &Path) -> Option<String> {
    if !cand.is_file() {
        return None;
    }
    let norm_ws = normalize_lexically(ws_root);
    let norm_c = normalize_lexically(cand);
    norm_c
        .strip_prefix(&norm_ws)
        .ok()
        .map(|p| p.to_string_lossy().replace('\\', "/"))
}

const JS_TS_PROBES: &[&str] = &[
    "",
    ".ts",
    ".tsx",
    ".mts",
    ".js",
    ".jsx",
    ".mjs",
    ".vue",
    ".svelte",
    "/index.ts",
    "/index.tsx",
    "/index.js",
];

fn probe_js_ts_candidate(ws_root: &Path, base_cand: &Path) -> Option<String> {
    let base_str = base_cand.to_string_lossy();
    // Handle ESM TypeScript `import './foo.js'` -> `foo.ts` / `foo.tsx`
    if let Some(stem) = base_str.strip_suffix(".js") {
        for ext in [".ts", ".tsx", ".js"] {
            let p = PathBuf::from(format!("{stem}{ext}"));
            if let Some(rel) = to_ws_rel(ws_root, &p) {
                return Some(rel);
            }
        }
    }
    for suffix in JS_TS_PROBES {
        let p = PathBuf::from(format!("{base_str}{suffix}"));
        if let Some(rel) = to_ws_rel(ws_root, &p) {
            return Some(rel);
        }
    }
    None
}

/// Resolve an import specifier to an exact workspace-relative file path (or directory for Go packages).
/// Returns `None` whenever uncertain (external package, stdlib, dynamic) — enforcing **0% false positives**!
pub fn resolve_import_target(
    ws_root: &Path,
    caller_rel_path: &str,
    lang: BuiltinLang,
    specifier: &str,
    report: &PolyglotScanReport,
    ts_aliases: &HashMap<String, TsPathAliases>,
) -> Option<String> {
    let spec = specifier
        .trim()
        .trim_matches(|c| c == '"' || c == '\'' || c == '`');
    if spec.is_empty() {
        return None;
    }
    let caller_full = ws_root.join(caller_rel_path);
    let caller_dir = caller_full.parent().unwrap_or(ws_root);
    let zone = find_zone_for_rel_path(report, caller_rel_path);
    let zone_root = zone
        .map(|z| {
            if z.rel_root.is_empty() {
                ws_root.to_path_buf()
            } else {
                ws_root.join(&z.rel_root)
            }
        })
        .unwrap_or_else(|| ws_root.to_path_buf());

    match lang {
        BuiltinLang::TypeScript
        | BuiltinLang::Tsx
        | BuiltinLang::JavaScript
        | BuiltinLang::WebSfc => {
            if spec.starts_with("./") || spec.starts_with("../") || spec == "." || spec == ".." {
                let cand = normalize_lexically(&caller_dir.join(spec));
                return probe_js_ts_candidate(ws_root, &cand);
            }
            if let Some(z) = zone {
                if let Some(aliases) = ts_aliases.get(&z.rel_root) {
                    for (pref, target_base) in &aliases.mappings {
                        if let Some(rest) = spec.strip_prefix(pref) {
                            let cand = if rest.is_empty() {
                                target_base.clone()
                            } else {
                                let base_s = target_base.to_string_lossy();
                                if target_base.is_dir() {
                                    target_base.join(rest)
                                } else {
                                    PathBuf::from(format!("{base_s}{rest}"))
                                }
                            };
                            if let Some(hit) = probe_js_ts_candidate(ws_root, &cand) {
                                return Some(hit);
                            }
                        }
                    }
                    // Also check tsconfig `baseUrl` direct resolution (only if file exists inside workspace!)
                    let base_cand = normalize_lexically(&aliases.base_url.join(spec));
                    if let Some(hit) = probe_js_ts_candidate(ws_root, &base_cand) {
                        return Some(hit);
                    }
                }
            }
            None
        }
        BuiltinLang::Python => {
            let leading_dots = spec.chars().take_while(|&c| c == '.').count();
            if leading_dots > 0 {
                let mut base = caller_dir.to_path_buf();
                for _ in 1..leading_dots {
                    base.pop();
                }
                let rest = spec[leading_dots..].replace('.', "/");
                let target_base = if rest.is_empty() {
                    base
                } else {
                    base.join(rest)
                };
                for cand in [
                    target_base.with_extension("py"),
                    target_base.join("__init__.py"),
                ] {
                    if let Some(rel) = to_ws_rel(ws_root, &cand) {
                        return Some(rel);
                    }
                }
                return None;
            }
            let rel_mod = spec.replace('.', "/");
            for root_cand in [&zone_root, &zone_root.join("src"), ws_root] {
                for cand in [
                    root_cand.join(format!("{rel_mod}.py")),
                    root_cand.join(&rel_mod).join("__init__.py"),
                ] {
                    if let Some(rel) = to_ws_rel(ws_root, &cand) {
                        return Some(rel);
                    }
                }
            }
            None
        }
        BuiltinLang::Rust => {
            // Expect module prefix e.g. `crate::foo::bar` or `super::foo`
            let src_dir = if zone_root.join("src").is_dir() {
                zone_root.join("src")
            } else {
                caller_dir.to_path_buf()
            };
            let base = if let Some(rest) = spec.strip_prefix("crate::") {
                src_dir.join(rest.replace("::", "/"))
            } else if let Some(rest) = spec.strip_prefix("super::") {
                caller_dir
                    .parent()
                    .unwrap_or(caller_dir)
                    .join(rest.replace("::", "/"))
            } else if let Some(rest) = spec.strip_prefix("self::") {
                caller_dir.join(rest.replace("::", "/"))
            } else {
                return None;
            };
            for cand in [base.with_extension("rs"), base.join("mod.rs")] {
                if let Some(rel) = to_ws_rel(ws_root, &cand) {
                    return Some(rel);
                }
            }
            None
        }
        BuiltinLang::Go => {
            let z = zone?;
            let go_mod = z.go_module.as_deref()?;
            let sub = spec.strip_prefix(go_mod)?.trim_start_matches('/');
            let pkg_dir = if sub.is_empty() {
                zone_root
            } else {
                zone_root.join(sub)
            };
            if pkg_dir.is_dir() {
                let norm_ws = normalize_lexically(ws_root);
                let norm_p = normalize_lexically(&pkg_dir);
                return norm_p
                    .strip_prefix(&norm_ws)
                    .ok()
                    .map(|p| format!("dir:{}", p.to_string_lossy().replace('\\', "/")));
            }
            None
        }
        BuiltinLang::C | BuiltinLang::Cpp => {
            for base in [
                caller_dir.to_path_buf(),
                zone_root.join("include"),
                zone_root.join("src"),
            ] {
                let cand = normalize_lexically(&base.join(spec));
                if let Some(rel) = to_ws_rel(ws_root, &cand) {
                    return Some(rel);
                }
            }
            None
        }
        BuiltinLang::Java => {
            let rel_java = format!("{}.java", spec.replace('.', "/"));
            for base in [
                zone_root.join("src/main/java"),
                zone_root.join("src"),
                zone_root,
            ] {
                let cand = base.join(&rel_java);
                if let Some(rel) = to_ws_rel(ws_root, &cand) {
                    return Some(rel);
                }
            }
            None
        }
        BuiltinLang::CSharp => None,
    }
}
