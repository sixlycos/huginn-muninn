use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

use globset::{GlobBuilder, GlobMatcher};
use muninn_recorder::git_store::GitRepoPaths;

#[derive(Clone)]
pub(crate) struct CompiledIgnoreRule {
    pub negated: bool,
    pub dir_only: bool,
    pub anchored: bool,
    pub matcher: GlobMatcher,
}

#[derive(Clone)]
struct CachedIgnoreFile {
    mtime_sec: i64,
    mtime_nsec: i64,
    size: u64,
    rules: Arc<Vec<CompiledIgnoreRule>>,
}

static IGNORE_CACHE: LazyLock<Mutex<HashMap<PathBuf, CachedIgnoreFile>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn meta_fingerprint(meta: &fs::Metadata) -> (i64, i64, u64) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        (meta.mtime(), meta.mtime_nsec(), meta.len())
    }
    #[cfg(not(unix))]
    {
        let (sec, nsec) = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| (d.as_secs() as i64, d.subsec_nanos() as i64))
            .unwrap_or((0, 0));
        (sec, nsec, meta.len())
    }
}

pub(crate) fn strip_trailing_unescaped_spaces(mut s: &str) -> &str {
    loop {
        let bytes = s.as_bytes();
        if bytes.last() != Some(&b' ') {
            break;
        }
        let mut backslashes = 0usize;
        let mut idx = bytes.len() - 1;
        while idx > 0 && bytes[idx - 1] == b'\\' {
            backslashes += 1;
            idx -= 1;
        }
        if !backslashes.is_multiple_of(2) {
            break;
        }
        s = &s[..s.len() - 1];
    }
    s
}

pub(crate) fn has_unescaped_trailing_slash(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.last() != Some(&b'/') {
        return false;
    }
    let mut backslashes = 0usize;
    let mut idx = bytes.len() - 1;
    while idx > 0 && bytes[idx - 1] == b'\\' {
        backslashes += 1;
        idx -= 1;
    }
    backslashes.is_multiple_of(2)
}

/// Translate a Git wildmatch pattern into a `globset`-compatible glob string:
/// - `{` and `}` are literal in `.gitignore` / `.gitattributes`, so escape unescaped braces.
/// - Trailing `foo/**` matches strictly inside `foo/` (`foo/**/*`), not directory `foo` itself.
/// - Multi-star runs not bounded by `/` or pattern boundaries (e.g. `**.log`, `a**b`) behave as
///   single `*` in Git wildmatch rather than failing `globset` `**` validation.
pub(crate) fn build_git_wildmatch_glob(pat: &str) -> Option<GlobMatcher> {
    let normalized = normalize_wildmatch_for_globset(pat);
    if let Ok(glob) = GlobBuilder::new(&normalized)
        .literal_separator(true)
        .backslash_escape(true)
        .build()
    {
        return Some(glob.compile_matcher());
    }
    let escaped = normalized.replace('[', "\\[").replace(']', "\\]");
    GlobBuilder::new(&escaped)
        .literal_separator(true)
        .backslash_escape(true)
        .build()
        .ok()
        .map(|g| g.compile_matcher())
}

fn normalize_wildmatch_for_globset(pat: &str) -> String {
    let rewritten = if let Some(prefix) = pat.strip_suffix("/**") {
        if prefix.is_empty() {
            "**".to_string()
        } else {
            format!("{prefix}/**/*")
        }
    } else {
        pat.to_string()
    };

    // Normalize non-component `**+` runs to `*` and escape literal `{` / `}`.
    let bytes = rewritten.as_bytes();
    let mut out = String::with_capacity(rewritten.len() + 4);
    let mut i = 0usize;
    let mut escaped = false;
    while i < bytes.len() {
        let ch = rewritten[i..].chars().next().unwrap_or('\0');
        let ch_len = ch.len_utf8();
        if escaped {
            out.push(ch);
            escaped = false;
            i += ch_len;
            continue;
        }
        if ch == '\\' {
            out.push('\\');
            escaped = true;
            i += 1;
            continue;
        }
        if ch == '{' || ch == '}' {
            out.push('\\');
            out.push(ch);
            i += 1;
            continue;
        }
        if ch == '*' {
            let start = i;
            while i < bytes.len() && bytes[i] == b'*' {
                i += 1;
            }
            let star_count = i - start;
            if star_count == 1 {
                out.push('*');
            } else {
                let left_ok = start == 0 || bytes[start - 1] == b'/';
                let right_ok = i == bytes.len() || bytes[i] == b'/';
                if left_ok && right_ok {
                    out.push_str("**");
                } else {
                    out.push('*');
                }
            }
            continue;
        }
        out.push(ch);
        i += ch_len;
    }
    out
}

pub(crate) fn compile_gitignore_line(raw_line: &str) -> Option<CompiledIgnoreRule> {
    let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
    if line.starts_with('#') {
        return None;
    }
    let trimmed = strip_trailing_unescaped_spaces(line);
    if trimmed.is_empty() {
        return None;
    }
    let (negated, mut pat) = if let Some(rest) = trimmed.strip_prefix('!') {
        (true, rest)
    } else {
        (false, trimmed)
    };
    let dir_only = if has_unescaped_trailing_slash(pat) {
        pat = &pat[..pat.len() - 1];
        true
    } else {
        false
    };
    if pat.is_empty() {
        return None;
    }
    let anchored = pat.contains('/');
    if let Some(rest) = pat.strip_prefix('/') {
        pat = rest;
    }
    if pat.is_empty() {
        return None;
    }
    let matcher = build_git_wildmatch_glob(pat)?;
    Some(CompiledIgnoreRule {
        negated,
        dir_only,
        anchored,
        matcher,
    })
}

pub(crate) fn load_compiled_ignore_file(path: &Path) -> Option<Arc<Vec<CompiledIgnoreRule>>> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    let (mtime_sec, mtime_nsec, size) = meta_fingerprint(&meta);
    if size > 2 * 1024 * 1024 {
        return None;
    }
    if let Ok(guard) = IGNORE_CACHE.lock() {
        if let Some(hit) = guard.get(path) {
            if hit.mtime_sec == mtime_sec && hit.mtime_nsec == mtime_nsec && hit.size == size {
                return Some(Arc::clone(&hit.rules));
            }
        }
    }
    let raw = fs::read_to_string(path).ok()?;
    let compiled: Vec<CompiledIgnoreRule> =
        raw.lines().filter_map(compile_gitignore_line).collect();
    let arc = Arc::new(compiled);
    if let Ok(mut guard) = IGNORE_CACHE.lock() {
        if guard.len() >= 256 {
            guard.clear();
        }
        guard.insert(
            path.to_path_buf(),
            CachedIgnoreFile {
                mtime_sec,
                mtime_nsec,
                size,
                rules: Arc::clone(&arc),
            },
        );
    }
    Some(arc)
}

pub(crate) fn expand_tilde_path(raw: &str) -> PathBuf {
    let trimmed = raw.trim().trim_matches('"');
    if let Some(rest) = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix("~\\"))
    {
        if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(trimmed)
}

fn parse_core_key_from_gitconfig(config_path: &Path, target_key: &str) -> Option<String> {
    let raw = fs::read_to_string(config_path).ok()?;
    let mut in_core = false;
    let mut found: Option<String> = None;
    for raw_line in raw.lines() {
        let line = raw_line.split(['#', ';']).next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if let Some(sec) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            in_core = sec.trim().eq_ignore_ascii_case("core");
            continue;
        }
        if in_core {
            if let Some((k, v)) = line.split_once('=') {
                if k.trim().eq_ignore_ascii_case(target_key) {
                    let val = v.trim();
                    if !val.is_empty() {
                        found = Some(val.to_string());
                    }
                }
            }
        }
    }
    found
}

pub(crate) fn resolve_global_excludes_file(repo: &GitRepoPaths) -> Option<PathBuf> {
    for cfg in [
        repo.git_dir.join("config.worktree"),
        repo.git_dir.join("config"),
        repo.common_git_dir.join("config"),
    ] {
        if let Some(val) = parse_core_key_from_gitconfig(&cfg, "excludesfile") {
            let p = expand_tilde_path(&val);
            return Some(if p.is_relative() {
                repo.repo_top.join(p)
            } else {
                p
            });
        }
    }
    if let Some(global_cfg) = std::env::var_os("GIT_CONFIG_GLOBAL") {
        return parse_core_key_from_gitconfig(&PathBuf::from(global_cfg), "excludesfile")
            .map(|v| expand_tilde_path(&v));
    }
    let xdg_base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .map(|h| PathBuf::from(h).join(".config"))
        });
    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        if let Some(val) =
            parse_core_key_from_gitconfig(&PathBuf::from(&home).join(".gitconfig"), "excludesfile")
        {
            return Some(expand_tilde_path(&val));
        }
    }
    if let Some(xdg) = &xdg_base {
        if let Some(val) = parse_core_key_from_gitconfig(&xdg.join("git/config"), "excludesfile") {
            return Some(expand_tilde_path(&val));
        }
        return Some(xdg.join("git/ignore"));
    }
    None
}

#[derive(Clone)]
struct ScopedIgnoreLayer {
    /// `""` for root/global/info-exclude layers; `"a/b"` for nested `a/b/.gitignore`.
    dir_prefix: String,
    rules: Arc<Vec<CompiledIgnoreRule>>,
}

/// Hierarchical `.gitignore` stack for single-pass top-down working-tree traversal.
pub(crate) struct IgnoreStack {
    layers: Vec<ScopedIgnoreLayer>,
}

impl IgnoreStack {
    pub fn new_root(repo: &GitRepoPaths, root_has_gitignore_file: bool) -> Self {
        let mut layers = Vec::with_capacity(6);
        if let Some(global_ignore) = resolve_global_excludes_file(repo) {
            if let Some(rules) = load_compiled_ignore_file(&global_ignore) {
                if !rules.is_empty() {
                    layers.push(ScopedIgnoreLayer {
                        dir_prefix: String::new(),
                        rules,
                    });
                }
            }
        }
        let common_exclude = repo.common_git_dir.join("info/exclude");
        if let Some(rules) = load_compiled_ignore_file(&common_exclude) {
            if !rules.is_empty() {
                layers.push(ScopedIgnoreLayer {
                    dir_prefix: String::new(),
                    rules,
                });
            }
        }
        if repo.git_dir != repo.common_git_dir {
            let wt_exclude = repo.git_dir.join("info/exclude");
            if let Some(rules) = load_compiled_ignore_file(&wt_exclude) {
                if !rules.is_empty() {
                    layers.push(ScopedIgnoreLayer {
                        dir_prefix: String::new(),
                        rules,
                    });
                }
            }
        }
        if root_has_gitignore_file {
            if let Some(rules) = load_compiled_ignore_file(&repo.repo_top.join(".gitignore")) {
                if !rules.is_empty() {
                    layers.push(ScopedIgnoreLayer {
                        dir_prefix: String::new(),
                        rules,
                    });
                }
            }
        }
        Self { layers }
    }

    pub fn layer_depth(&self) -> usize {
        self.layers.len()
    }

    pub fn truncate_layers(&mut self, depth: usize) {
        self.layers.truncate(depth);
    }

    pub fn push_subdir_gitignore(&mut self, repo_top: &Path, dir_rel: &str) {
        let gi_path = repo_top.join(dir_rel).join(".gitignore");
        if let Some(rules) = load_compiled_ignore_file(&gi_path) {
            if !rules.is_empty() {
                self.layers.push(ScopedIgnoreLayer {
                    dir_prefix: dir_rel.to_string(),
                    rules,
                });
            }
        }
    }

    /// Evaluate whether `rel_path` (with basename `basename`) is ignored under currently active
    /// ancestor layers. Caller must only descend into non-ignored directories so Git's parent-dir
    /// exclusion rule holds automatically in O(active rules).
    pub fn is_ignored(&self, rel_path: &str, basename: &str, is_dir: bool) -> bool {
        let mut ignored = false;
        for layer in &self.layers {
            let rel_to_layer = if layer.dir_prefix.is_empty() {
                rel_path
            } else {
                match rel_path
                    .strip_prefix(layer.dir_prefix.as_str())
                    .and_then(|r| r.strip_prefix('/'))
                {
                    Some(sub) => sub,
                    None => continue,
                }
            };
            for rule in layer.rules.iter() {
                if rule.dir_only && !is_dir {
                    continue;
                }
                let matched = if rule.anchored {
                    rule.matcher.is_match(rel_to_layer)
                } else {
                    rule.matcher.is_match(basename)
                };
                if matched {
                    ignored = !rule.negated;
                }
            }
        }
        ignored
    }
}
