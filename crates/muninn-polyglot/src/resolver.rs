#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

use muninn_protocol::PolyglotScanReport;
use serde_json::Value;

use crate::autosense::find_zone_for_rel_path;
use crate::languages::{is_ignored_workspace_dir, BuiltinLang};

/// Shared in-memory workspace filesystem index built in a single directory walk (`0` extra `stat`s).
#[derive(Debug, Clone)]
pub struct WorkspaceFsIndex {
    pub norm_ws: PathBuf,
    pub canon_ws: Option<PathBuf>,
    pub files_set: HashSet<String>,
    pub sorted_files: Vec<String>,
    pub dirs_set: HashSet<String>,
    pub probe_prefixes: HashSet<String>,
    pub has_symlinks: bool,
}

impl WorkspaceFsIndex {
    pub fn build(ws_root: &Path) -> Self {
        let mut all_files = Vec::new();
        let mut dirs_set = HashSet::new();
        dirs_set.insert(String::new());
        let mut has_symlinks = false;
        Self::walk_dir(
            ws_root,
            ws_root,
            &mut all_files,
            &mut dirs_set,
            &mut has_symlinks,
        );
        Self::from_parts(ws_root, all_files, dirs_set, has_symlinks)
    }

    fn walk_dir(
        base: &Path,
        cur: &Path,
        all_files: &mut Vec<String>,
        dirs_set: &mut HashSet<String>,
        has_symlinks: &mut bool,
    ) {
        let Ok(rd) = fs::read_dir(cur) else {
            return;
        };
        for entry in rd.flatten() {
            let name = entry.file_name();
            let ns = name.to_string_lossy();
            if is_ignored_workspace_dir(&ns) {
                continue;
            }
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                *has_symlinks = true;
                continue;
            }
            let p = entry.path();
            if ft.is_dir() {
                if let Ok(rel) = p.strip_prefix(base) {
                    dirs_set.insert(rel.to_string_lossy().replace('\\', "/"));
                }
                Self::walk_dir(base, &p, all_files, dirs_set, has_symlinks);
            } else if ft.is_file() {
                if let Ok(rel) = p.strip_prefix(base) {
                    all_files.push(rel.to_string_lossy().replace('\\', "/"));
                }
            }
        }
    }

    pub fn from_parts(
        ws_root: &Path,
        mut all_files: Vec<String>,
        mut dirs_set: HashSet<String>,
        has_symlinks: bool,
    ) -> Self {
        all_files.sort();
        all_files.dedup();
        dirs_set.insert(String::new());
        let mut files_set = HashSet::with_capacity(all_files.len());
        let mut probe_prefixes = HashSet::with_capacity(all_files.len() * 2 + 8);
        for rel in &all_files {
            files_set.insert(rel.clone());
            probe_prefixes.insert(rel.clone());
            let mut anc = rel.as_str();
            while let Some((parent, _)) = anc.rsplit_once('/') {
                if !dirs_set.insert(parent.to_string()) {
                    break;
                }
                anc = parent;
            }
            if let Some((without_ext, ext)) = rel.rsplit_once('.') {
                if matches!(
                    ext,
                    "ts" | "tsx"
                        | "mts"
                        | "cts"
                        | "js"
                        | "jsx"
                        | "mjs"
                        | "cjs"
                        | "vue"
                        | "svelte"
                        | "py"
                        | "rs"
                ) {
                    probe_prefixes.insert(without_ext.to_string());
                }
            }
            for barrel in [
                "/index.ts",
                "/index.tsx",
                "/index.js",
                "/index.mjs",
                "/index.cjs",
                "/__init__.py",
                "/mod.rs",
            ] {
                if let Some(parent) = rel.strip_suffix(barrel) {
                    probe_prefixes.insert(parent.to_string());
                }
            }
            if matches!(
                rel.as_str(),
                "index.ts"
                    | "index.tsx"
                    | "index.js"
                    | "index.mjs"
                    | "index.cjs"
                    | "__init__.py"
                    | "mod.rs"
            ) {
                probe_prefixes.insert(String::new());
            }
        }
        Self {
            norm_ws: normalize_lexically(ws_root),
            canon_ws: fs::canonicalize(ws_root).ok(),
            files_set,
            sorted_files: all_files,
            dirs_set,
            probe_prefixes,
            has_symlinks,
        }
    }

    #[inline]
    pub fn contains_file(&self, ws_root: &Path, rel: &str) -> bool {
        if self.files_set.contains(rel) {
            return true;
        }
        if !self.has_symlinks && !rel.split('/').any(is_ignored_workspace_dir) {
            return false;
        }
        ws_root.join(rel).is_file()
    }

    #[inline]
    pub fn contains_dir(&self, ws_root: &Path, rel: &str) -> bool {
        let clean = rel.trim_matches('/');
        if self.dirs_set.contains(clean) {
            return true;
        }
        if !self.has_symlinks && !clean.split('/').any(is_ignored_workspace_dir) {
            return false;
        }
        ws_root.join(clean).is_dir()
    }

    /// Return all indexed workspace-relative file paths strictly under `dir_rel` in `O(log N)` time (`0` syscalls).
    pub fn files_under_prefix(&self, dir_rel: &str) -> &[String] {
        let clean = dir_rel.trim().trim_matches('/');
        if clean.is_empty() || clean == "." {
            return &self.sorted_files;
        }
        let low = format!("{clean}/");
        // '/' is ASCII 0x2F; '0' is ASCII 0x30 (immediately following '/').
        let high = format!("{clean}0");
        let start = self
            .sorted_files
            .partition_point(|f| f.as_str() < low.as_str());
        let end = self
            .sorted_files
            .partition_point(|f| f.as_str() < high.as_str());
        &self.sorted_files[start..end]
    }

    /// Convert a normalized lexical candidate path into a workspace-relative `/`-separated string.
    pub fn path_to_rel_str(&self, norm_cand: &Path) -> Option<String> {
        norm_cand
            .strip_prefix(&self.norm_ws)
            .ok()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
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

fn collect_tsconfig_mappings_recursive(
    ws_root: &Path,
    ts_file: &Path,
    depth: usize,
    base_url_out: &mut Option<PathBuf>,
    mappings_out: &mut Vec<(String, PathBuf)>,
) {
    if depth > 5 || !ts_file.is_file() {
        return;
    }
    let norm_ws = normalize_lexically(ws_root);
    let norm_ts = normalize_lexically(ts_file);
    if !norm_ts.starts_with(&norm_ws) {
        return;
    }
    let Ok(raw) = fs::read_to_string(ts_file) else {
        return;
    };
    let clean = strip_jsonc_comments(&raw);
    let Ok(val) = serde_json::from_str::<Value>(&clean) else {
        return;
    };
    let ts_dir = ts_file.parent().unwrap_or(ws_root);

    let co = val.get("compilerOptions");
    let local_base = co
        .and_then(|c| c.get("baseUrl"))
        .and_then(Value::as_str)
        .map(|b| normalize_lexically(&ts_dir.join(b)));
    if base_url_out.is_none() {
        if let Some(lb) = &local_base {
            *base_url_out = Some(lb.clone());
        }
    }
    let effective_base = local_base
        .or_else(|| base_url_out.clone())
        .unwrap_or_else(|| normalize_lexically(ts_dir));

    if let Some(paths_obj) = co.and_then(|c| c.get("paths")).and_then(Value::as_object) {
        for (pat, targets) in paths_obj {
            let Some(arr) = targets.as_array() else {
                continue;
            };
            let pat_pref = pat.strip_suffix('*').unwrap_or(pat).to_string();
            for item in arr {
                let Some(tgt_str) = item.as_str() else {
                    continue;
                };
                let tgt_pref = tgt_str.strip_suffix('*').unwrap_or(tgt_str);
                let resolved_tgt = normalize_lexically(&effective_base.join(tgt_pref));
                let pair = (pat_pref.clone(), resolved_tgt);
                if !mappings_out.contains(&pair) {
                    mappings_out.push(pair);
                }
            }
        }
    }

    // Follow `"extends": "./tsconfig.base.json"` or `["./a.json", "./b.json"]`
    let mut ext_list = Vec::new();
    if let Some(s) = val.get("extends").and_then(Value::as_str) {
        ext_list.push(s.to_string());
    } else if let Some(arr) = val.get("extends").and_then(Value::as_array) {
        for x in arr.iter().filter_map(Value::as_str) {
            ext_list.push(x.to_string());
        }
    }
    for ext in ext_list {
        if ext.starts_with('.') {
            let mut cand = normalize_lexically(&ts_dir.join(&ext));
            if !cand.is_file() && cand.extension().is_none() {
                cand.set_extension("json");
            }
            collect_tsconfig_mappings_recursive(
                ws_root,
                &cand,
                depth + 1,
                base_url_out,
                mappings_out,
            );
        }
    }

    // Follow Vite/Monorepo `"references": [{ "path": "./tsconfig.app.json" }]`
    if let Some(refs) = val.get("references").and_then(Value::as_array) {
        for r in refs {
            if let Some(rp) = r.get("path").and_then(Value::as_str) {
                let mut cand = normalize_lexically(&ts_dir.join(rp));
                if cand.is_dir() {
                    cand = cand.join("tsconfig.json");
                } else if !cand.is_file() && cand.extension().is_none() {
                    cand.set_extension("json");
                }
                collect_tsconfig_mappings_recursive(
                    ws_root,
                    &cand,
                    depth + 1,
                    base_url_out,
                    mappings_out,
                );
            }
        }
    }
}

fn collect_workspace_package_mappings(
    ws_root: &Path,
    report: &PolyglotScanReport,
) -> Vec<(String, PathBuf)> {
    let mut pkg_mappings = Vec::new();
    for z in &report.zones {
        if !matches!(z.ecosystem.as_str(), "node/ts" | "typescript") {
            continue;
        }
        let zone_dir = if z.rel_root.is_empty() {
            ws_root.to_path_buf()
        } else {
            ws_root.join(&z.rel_root)
        };
        let pkg_json = zone_dir.join("package.json");
        let Ok(raw) = fs::read_to_string(&pkg_json) else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let Some(pkg_name) = val
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|n| !n.is_empty())
        else {
            continue;
        };
        // Map exact `@scope/pkg` -> entry point (`src/index`, `index`, `exports["."]` or `main`) and `@scope/pkg/` -> `src/` & package root!
        let mut entry_dirs = Vec::new();
        if let Some(main_s) = val
            .get("source")
            .or_else(|| val.get("module"))
            .or_else(|| val.get("main"))
            .and_then(Value::as_str)
        {
            entry_dirs.push(normalize_lexically(&zone_dir.join(main_s)));
        }
        if zone_dir.join("src").is_dir() {
            entry_dirs.push(normalize_lexically(&zone_dir.join("src/index")));
            pkg_mappings.push((
                format!("{pkg_name}/"),
                normalize_lexically(&zone_dir.join("src")),
            ));
        }
        entry_dirs.push(normalize_lexically(&zone_dir.join("index")));
        pkg_mappings.push((format!("{pkg_name}/"), normalize_lexically(&zone_dir)));
        for ed in entry_dirs {
            pkg_mappings.push((pkg_name.to_string(), ed));
        }
    }
    pkg_mappings
}

pub fn load_tsconfig_aliases(
    ws_root: &Path,
    report: &PolyglotScanReport,
) -> HashMap<String, TsPathAliases> {
    let mut map = HashMap::new();
    let ws_pkg_mappings = collect_workspace_package_mappings(ws_root, report);

    for z in &report.zones {
        if !matches!(z.ecosystem.as_str(), "node/ts" | "typescript") && z.tsconfig_path.is_none() {
            continue;
        }
        let zone_dir = if z.rel_root.is_empty() {
            ws_root.to_path_buf()
        } else {
            ws_root.join(&z.rel_root)
        };
        let mut base_url_opt = None;
        let mut mappings = Vec::new();
        if let Some(ts_rel) = &z.tsconfig_path {
            let ts_full = ws_root.join(ts_rel);
            collect_tsconfig_mappings_recursive(
                ws_root,
                &ts_full,
                0,
                &mut base_url_opt,
                &mut mappings,
            );
        }
        for wm in &ws_pkg_mappings {
            if !mappings.contains(wm) {
                mappings.push(wm.clone());
            }
        }
        if base_url_opt.is_some() || !mappings.is_empty() {
            let base_url = base_url_opt.unwrap_or_else(|| normalize_lexically(&zone_dir));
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
    if !map.contains_key("") && !ws_pkg_mappings.is_empty() {
        map.insert(
            String::new(),
            TsPathAliases {
                zone_dir: ws_root.to_path_buf(),
                base_url: normalize_lexically(ws_root),
                mappings: ws_pkg_mappings,
            },
        );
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

fn to_ws_rel_with_fs(
    ws_root: &Path,
    cand: &Path,
    fs_idx: Option<&WorkspaceFsIndex>,
) -> Option<String> {
    if let Some(idx) = fs_idx {
        let norm_c = normalize_lexically(cand);
        let rel = idx.path_to_rel_str(&norm_c)?;
        return idx.contains_file(ws_root, &rel).then_some(rel);
    }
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

/// Normalize `base_rel` + `spec` purely on `/`-separated workspace-relative strings when `spec`
/// is a simple POSIX relative/bare specifier, returning `None` if `..` escapes workspace root.
fn join_and_normalize_rel_str(base_rel: &str, spec: &str) -> Option<String> {
    if spec.starts_with('/') || spec.contains('\\') || spec.contains(':') {
        return None;
    }
    let mut stack: Vec<&str> = if base_rel.is_empty() || base_rel == "." {
        Vec::new()
    } else {
        base_rel.split('/').filter(|s| !s.is_empty()).collect()
    };
    for part in spec.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                stack.pop()?;
            }
            seg => stack.push(seg),
        }
    }
    Some(stack.join("/"))
}

const JS_TS_PROBES: &[&str] = &[
    "",
    ".ts",
    ".tsx",
    ".mts",
    ".cts",
    ".js",
    ".jsx",
    ".mjs",
    ".cjs",
    ".vue",
    ".svelte",
    "/index.ts",
    "/index.tsx",
    "/index.js",
    "/index.mjs",
    "/index.cjs",
];

fn probe_js_ts_rel_with_fs(
    ws_root: &Path,
    cand_rel: &str,
    fs_idx: &WorkspaceFsIndex,
) -> Option<String> {
    let stripped = cand_rel
        .strip_suffix(".js")
        .or_else(|| cand_rel.strip_suffix(".mjs"))
        .or_else(|| cand_rel.strip_suffix(".cjs"));
    if !fs_idx.has_symlinks
        && !cand_rel.split('/').any(is_ignored_workspace_dir)
        && !fs_idx.probe_prefixes.contains(cand_rel)
        && !stripped.is_some_and(|s| fs_idx.probe_prefixes.contains(s))
    {
        return None;
    }

    if let Some(stem) = cand_rel.strip_suffix(".js") {
        for ext in [".ts", ".tsx", ".js"] {
            let rel = format!("{stem}{ext}");
            if fs_idx.contains_file(ws_root, &rel) {
                return Some(rel);
            }
        }
    } else if let Some(stem) = cand_rel.strip_suffix(".mjs") {
        for ext in [".mts", ".mjs"] {
            let rel = format!("{stem}{ext}");
            if fs_idx.contains_file(ws_root, &rel) {
                return Some(rel);
            }
        }
    } else if let Some(stem) = cand_rel.strip_suffix(".cjs") {
        for ext in [".cts", ".cjs"] {
            let rel = format!("{stem}{ext}");
            if fs_idx.contains_file(ws_root, &rel) {
                return Some(rel);
            }
        }
    }
    for &suffix in JS_TS_PROBES {
        let rel = if cand_rel.is_empty() {
            suffix.trim_start_matches('/').to_string()
        } else {
            format!("{cand_rel}{suffix}")
        };
        if !rel.is_empty() && fs_idx.contains_file(ws_root, &rel) {
            return Some(rel);
        }
    }
    None
}

fn probe_js_ts_candidate_with_fs(
    ws_root: &Path,
    base_cand: &Path,
    fs_idx: Option<&WorkspaceFsIndex>,
) -> Option<String> {
    if let Some(idx) = fs_idx {
        let norm_cand = normalize_lexically(base_cand);
        let cand_rel = idx.path_to_rel_str(&norm_cand)?;
        return probe_js_ts_rel_with_fs(ws_root, &cand_rel, idx);
    }
    let base_str = base_cand.to_string_lossy();
    // Handle ESM TypeScript `import './foo.js'` -> `foo.ts` / `foo.tsx` and `.mjs`/`.cjs` -> `.mts`/`.cts`
    if let Some(stem) = base_str.strip_suffix(".js") {
        for ext in [".ts", ".tsx", ".js"] {
            let p = PathBuf::from(format!("{stem}{ext}"));
            if let Some(rel) = to_ws_rel_with_fs(ws_root, &p, None) {
                return Some(rel);
            }
        }
    } else if let Some(stem) = base_str.strip_suffix(".mjs") {
        for ext in [".mts", ".mjs"] {
            let p = PathBuf::from(format!("{stem}{ext}"));
            if let Some(rel) = to_ws_rel_with_fs(ws_root, &p, None) {
                return Some(rel);
            }
        }
    } else if let Some(stem) = base_str.strip_suffix(".cjs") {
        for ext in [".cts", ".cjs"] {
            let p = PathBuf::from(format!("{stem}{ext}"));
            if let Some(rel) = to_ws_rel_with_fs(ws_root, &p, None) {
                return Some(rel);
            }
        }
    }
    for suffix in JS_TS_PROBES {
        let p = PathBuf::from(format!("{base_str}{suffix}"));
        if let Some(rel) = to_ws_rel_with_fs(ws_root, &p, None) {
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
    resolve_import_target_with_fs(
        ws_root,
        caller_rel_path,
        lang,
        specifier,
        report,
        ts_aliases,
        None,
    )
}

pub fn resolve_import_target_with_fs(
    ws_root: &Path,
    caller_rel_path: &str,
    lang: BuiltinLang,
    specifier: &str,
    report: &PolyglotScanReport,
    ts_aliases: &HashMap<String, TsPathAliases>,
    fs_idx: Option<&WorkspaceFsIndex>,
) -> Option<String> {
    let spec = specifier
        .trim()
        .trim_matches(|c| c == '"' || c == '\'' || c == '`');
    if spec.is_empty() {
        return None;
    }
    let caller_norm_rel = caller_rel_path.replace('\\', "/");
    let caller_dir_rel = caller_norm_rel.rsplit_once('/').map_or("", |(d, _)| d);
    let zone = find_zone_for_rel_path(report, &caller_norm_rel);

    match lang {
        BuiltinLang::TypeScript
        | BuiltinLang::Tsx
        | BuiltinLang::JavaScript
        | BuiltinLang::WebSfc => {
            if spec.starts_with("./") || spec.starts_with("../") || spec == "." || spec == ".." {
                if let Some(idx) = fs_idx {
                    if let Some(cand_rel) = join_and_normalize_rel_str(caller_dir_rel, spec) {
                        return probe_js_ts_rel_with_fs(ws_root, &cand_rel, idx);
                    }
                    if !spec.starts_with('/') && !spec.contains('\\') && !spec.contains(':') {
                        return None;
                    }
                }
                let caller_full = ws_root.join(caller_rel_path);
                let caller_dir = caller_full.parent().unwrap_or(ws_root);
                let cand = normalize_lexically(&caller_dir.join(spec));
                return probe_js_ts_candidate_with_fs(ws_root, &cand, fs_idx);
            }
            let mut alias_keys: [&str; 2] = ["", ""];
            let mut alias_len = 0usize;
            if let Some(z) = zone {
                alias_keys[alias_len] = z.rel_root.as_str();
                alias_len += 1;
            }
            if alias_len == 0 || !alias_keys[0].is_empty() {
                alias_keys[alias_len] = "";
                alias_len += 1;
            }
            for &key in &alias_keys[..alias_len] {
                if let Some(aliases) = ts_aliases.get(key) {
                    for (pref, target_base) in &aliases.mappings {
                        if pref == spec {
                            if let Some(hit) =
                                probe_js_ts_candidate_with_fs(ws_root, target_base, fs_idx)
                            {
                                return Some(hit);
                            }
                        } else if pref.ends_with('/') || pref.ends_with('@') || !pref.is_empty() {
                            if let Some(rest) = spec.strip_prefix(pref) {
                                if !rest.is_empty()
                                    && (pref.ends_with('/') || rest.starts_with('/'))
                                {
                                    let clean_rest = rest.trim_start_matches('/');
                                    let target_is_dir = if let Some(idx) = fs_idx {
                                        idx.path_to_rel_str(target_base)
                                            .is_some_and(|rel| idx.contains_dir(ws_root, &rel))
                                    } else {
                                        target_base.is_dir()
                                    };
                                    if let Some(idx) = fs_idx {
                                        let cand_rel_opt = if target_is_dir {
                                            idx.path_to_rel_str(target_base).and_then(|tb_rel| {
                                                join_and_normalize_rel_str(&tb_rel, clean_rest)
                                            })
                                        } else {
                                            let joined = PathBuf::from(format!(
                                                "{}{}",
                                                target_base.to_string_lossy(),
                                                rest
                                            ));
                                            idx.path_to_rel_str(&normalize_lexically(&joined))
                                        };
                                        if let Some(cand_rel) = cand_rel_opt {
                                            if let Some(hit) =
                                                probe_js_ts_rel_with_fs(ws_root, &cand_rel, idx)
                                            {
                                                return Some(hit);
                                            }
                                            continue;
                                        }
                                    }
                                    let cand = if target_is_dir {
                                        target_base.join(clean_rest)
                                    } else {
                                        PathBuf::from(format!(
                                            "{}{}",
                                            target_base.to_string_lossy(),
                                            rest
                                        ))
                                    };
                                    if let Some(hit) =
                                        probe_js_ts_candidate_with_fs(ws_root, &cand, fs_idx)
                                    {
                                        return Some(hit);
                                    }
                                } else if !rest.is_empty() && !pref.contains('/') {
                                    // Prefix like `~` mapped to `./src/`
                                    let cand = PathBuf::from(format!(
                                        "{}{}",
                                        target_base.to_string_lossy(),
                                        rest
                                    ));
                                    if let Some(hit) =
                                        probe_js_ts_candidate_with_fs(ws_root, &cand, fs_idx)
                                    {
                                        return Some(hit);
                                    }
                                }
                            }
                        }
                    }
                    // Also check tsconfig `baseUrl` direct resolution (only if file exists inside workspace!)
                    if let Some(idx) = fs_idx {
                        if let Some(base_rel) = idx.path_to_rel_str(&aliases.base_url) {
                            if let Some(cand_rel) = join_and_normalize_rel_str(&base_rel, spec) {
                                if let Some(hit) = probe_js_ts_rel_with_fs(ws_root, &cand_rel, idx)
                                {
                                    return Some(hit);
                                }
                                continue;
                            }
                        }
                    }
                    let base_cand = normalize_lexically(&aliases.base_url.join(spec));
                    if let Some(hit) = probe_js_ts_candidate_with_fs(ws_root, &base_cand, fs_idx) {
                        return Some(hit);
                    }
                }
            }
            None
        }
        BuiltinLang::Python => {
            let caller_full = ws_root.join(caller_rel_path);
            let caller_dir = caller_full.parent().unwrap_or(ws_root);
            let zone_root = zone
                .map(|z| {
                    if z.rel_root.is_empty() {
                        ws_root.to_path_buf()
                    } else {
                        ws_root.join(&z.rel_root)
                    }
                })
                .unwrap_or_else(|| ws_root.to_path_buf());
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
                    if let Some(rel) = to_ws_rel_with_fs(ws_root, &cand, fs_idx) {
                        return Some(rel);
                    }
                }
                return None;
            }
            let rel_mod = spec.replace('.', "/");
            if let Some(idx) = fs_idx {
                let zone_rel = zone.map_or("", |z| z.rel_root.as_str());
                let zone_src_rel = if zone_rel.is_empty() {
                    "src".to_string()
                } else {
                    format!("{zone_rel}/src")
                };
                for root_rel in [caller_dir_rel, zone_rel, zone_src_rel.as_str(), ""] {
                    let base_rel = if root_rel.is_empty() {
                        rel_mod.clone()
                    } else {
                        format!("{root_rel}/{rel_mod}")
                    };
                    if !idx.has_symlinks
                        && !base_rel.split('/').any(is_ignored_workspace_dir)
                        && !idx.probe_prefixes.contains(&base_rel)
                    {
                        continue;
                    }
                    for cand_rel in [format!("{base_rel}.py"), format!("{base_rel}/__init__.py")] {
                        if idx.contains_file(ws_root, &cand_rel) {
                            return Some(cand_rel);
                        }
                    }
                }
                return None;
            }
            let caller_dir_buf = caller_dir.to_path_buf();
            for root_cand in [&caller_dir_buf, &zone_root, &zone_root.join("src"), ws_root] {
                for cand in [
                    root_cand.join(format!("{rel_mod}.py")),
                    root_cand.join(&rel_mod).join("__init__.py"),
                ] {
                    if let Some(rel) = to_ws_rel_with_fs(ws_root, &cand, None) {
                        return Some(rel);
                    }
                }
            }
            None
        }
        BuiltinLang::Rust => {
            let caller_full = ws_root.join(caller_rel_path);
            let caller_dir = caller_full.parent().unwrap_or(ws_root);
            let zone_root = zone
                .map(|z| {
                    if z.rel_root.is_empty() {
                        ws_root.to_path_buf()
                    } else {
                        ws_root.join(&z.rel_root)
                    }
                })
                .unwrap_or_else(|| ws_root.to_path_buf());
            let zone_has_src = if let Some(idx) = fs_idx {
                let zrel = zone.map_or("", |z| z.rel_root.as_str());
                let src_rel = if zrel.is_empty() {
                    "src".to_string()
                } else {
                    format!("{zrel}/src")
                };
                idx.contains_dir(ws_root, &src_rel)
            } else {
                zone_root.join("src").is_dir()
            };
            let src_dir = if zone_has_src {
                zone_root.join("src")
            } else {
                caller_dir.to_path_buf()
            };
            let caller_fname = caller_full
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("");
            let is_mod_root = matches!(caller_fname, "mod.rs" | "lib.rs" | "main.rs");
            let self_mod_dir = if is_mod_root {
                caller_dir.to_path_buf()
            } else {
                caller_full.with_extension("")
            };
            let super_mod_dir = if is_mod_root {
                caller_dir.parent().unwrap_or(caller_dir).to_path_buf()
            } else {
                caller_dir.to_path_buf()
            };

            let base = if let Some(rest) = spec.strip_prefix("crate::") {
                src_dir.join(rest.replace("::", "/"))
            } else if let Some(rest) = spec.strip_prefix("super::") {
                super_mod_dir.join(rest.replace("::", "/"))
            } else if let Some(rest) = spec.strip_prefix("self::") {
                self_mod_dir.join(rest.replace("::", "/"))
            } else if let Some((first_seg, rest)) = spec.split_once("::") {
                // Check sibling/child module or cross-workspace Rust crate (`use muninn_polyglot::causal::...`)
                let child_cand = self_mod_dir.join(first_seg).join(rest.replace("::", "/"));
                for cand in [child_cand.with_extension("rs"), child_cand.join("mod.rs")] {
                    if let Some(rel) = to_ws_rel_with_fs(ws_root, &cand, fs_idx) {
                        return Some(rel);
                    }
                }
                let child_direct = self_mod_dir.join(format!("{first_seg}.rs"));
                if let Some(rel) = to_ws_rel_with_fs(ws_root, &child_direct, fs_idx) {
                    return Some(rel);
                }
                let hyph = first_seg.replace('_', "-");
                let mut crate_src = None;
                for rz in report.zones.iter().filter(|z| z.ecosystem == "rust") {
                    let cdir = if rz.rel_root.is_empty() {
                        ws_root.to_path_buf()
                    } else {
                        ws_root.join(&rz.rel_root)
                    };
                    let dir_name = cdir.file_name().and_then(|s| s.to_str()).unwrap_or("");
                    if dir_name == first_seg || dir_name == hyph {
                        crate_src = Some(cdir.join("src"));
                        break;
                    }
                }
                let cs = crate_src?;
                let sub = cs.join(rest.replace("::", "/"));
                for cand in [
                    sub.with_extension("rs"),
                    sub.join("mod.rs"),
                    cs.join("lib.rs"),
                ] {
                    if let Some(rel) = to_ws_rel_with_fs(ws_root, &cand, fs_idx) {
                        return Some(rel);
                    }
                }
                return None;
            } else {
                let child = self_mod_dir.join(spec);
                for cand in [child.with_extension("rs"), child.join("mod.rs")] {
                    if let Some(rel) = to_ws_rel_with_fs(ws_root, &cand, fs_idx) {
                        return Some(rel);
                    }
                }
                return None;
            };
            for cand in [
                base.with_extension("rs"),
                base.join("mod.rs"),
                base.parent().unwrap_or(&src_dir).with_extension("rs"),
                src_dir.join("lib.rs"),
            ] {
                if let Some(rel) = to_ws_rel_with_fs(ws_root, &cand, fs_idx) {
                    if rel != caller_norm_rel {
                        return Some(rel);
                    }
                }
            }
            None
        }
        BuiltinLang::Go => {
            // Support both single-module and multi-module / `go.work` workspaces
            for gz in report.zones.iter().filter(|z| z.ecosystem == "go") {
                let Some(go_mod) = gz.go_module.as_deref() else {
                    continue;
                };
                let Some(raw_sub) = spec.strip_prefix(go_mod) else {
                    continue;
                };
                if !raw_sub.is_empty() && !raw_sub.starts_with('/') {
                    continue;
                }
                let sub = raw_sub.trim_start_matches('/');
                if let Some(idx) = fs_idx {
                    let pkg_rel = match (gz.rel_root.is_empty(), sub.is_empty()) {
                        (true, true) => String::new(),
                        (true, false) => sub.to_string(),
                        (false, true) => gz.rel_root.clone(),
                        (false, false) => format!("{}/{sub}", gz.rel_root),
                    };
                    if idx.contains_dir(ws_root, &pkg_rel) {
                        return Some(format!("dir:{pkg_rel}"));
                    }
                    continue;
                }
                let gz_root = if gz.rel_root.is_empty() {
                    ws_root.to_path_buf()
                } else {
                    ws_root.join(&gz.rel_root)
                };
                let pkg_dir = if sub.is_empty() {
                    gz_root
                } else {
                    gz_root.join(sub)
                };
                if pkg_dir.is_dir() {
                    let norm_ws = normalize_lexically(ws_root);
                    let norm_p = normalize_lexically(&pkg_dir);
                    return norm_p
                        .strip_prefix(&norm_ws)
                        .ok()
                        .map(|p| format!("dir:{}", p.to_string_lossy().replace('\\', "/")));
                }
            }
            None
        }
    }
}
