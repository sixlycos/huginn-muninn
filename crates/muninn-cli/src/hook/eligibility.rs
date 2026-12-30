//! Keep Codex edit targets inside the originating worktree, before ledger writes.
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{ErrorKind, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

use globset::{GlobBuilder, GlobMatcher};
use muninn_polyglot::causal::file_stat_tuple;
use muninn_protocol::NormalizedEvent;
use muninn_recorder::git_store::GitRepoPaths;
use muninn_rules::local_safety::{contains_secret, is_env_secret_file};
use serde_json::Value;

const MAX_BYTES: u64 = 300 * 1024;

pub(super) fn local_edit(payload: &Value, ev: &NormalizedEvent) -> bool {
    let response = &ev.tool_response;
    payload
        .get("tool_target_is_remote")
        .is_none_or(|v| v == false)
        && !ev.is_interrupt
        && ev.error.is_none()
        && response["success"] != false
        && response["is_error"] != true
        && response.get("exit_code").is_none_or(|code| code == 0)
        && response
            .as_str()
            .and_then(|s| s.lines().next())
            .is_none_or(|s| !s.starts_with("Exit code:") || s == "Exit code: 0")
}

pub(crate) fn private(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let name = lower.as_str();
    is_env_secret_file(name)
        || name.starts_with(".dev.vars.")
        || matches!(
            name,
            ".git"
                | ".ssh"
                | ".aws"
                | ".gnupg"
                | ".kube"
                | ".netrc"
                | ".envrc"
                | ".npmrc"
                | ".pypirc"
                | ".git-credentials"
                | ".docker"
                | ".codex"
                | "id_rsa"
                | "id_dsa"
                | "id_ecdsa"
                | "id_ed25519"
                | "auth.json"
                | "credentials"
                | "secrets"
                | ".secrets"
        )
        || [
            "credentials.",
            "secrets.",
            "secret.",
            "service-account.",
            ".secrets.",
        ]
        .iter()
        .any(|p| name.starts_with(p))
        || [".pfx", ".p12", ".jks", ".keystore", ".kdbx", ".tfstate"]
            .iter()
            .any(|s| name.ends_with(s))
}

fn candidate(root: &Path, path: &Path) -> Option<String> {
    let rel = path.strip_prefix(root).ok()?;
    let mut cursor = root.to_owned();
    for part in rel.components() {
        let Component::Normal(name) = part else {
            return None;
        };
        let name = name.to_str()?;
        if name.contains([':', '\\'])
            || name.ends_with(['.', ' '])
            || name.chars().any(char::is_control)
            || private(name)
        {
            return None;
        }
        cursor.push(name);
        let meta = match fs::symlink_metadata(&cursor) {
            Ok(meta) => meta,
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(_) => return None,
        };
        if meta.is_symlink() {
            return None;
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if meta.file_attributes() & 0x400 != 0 {
                return None; // FILE_ATTRIBUTE_REPARSE_POINT, including junctions
            }
        }
        if cursor == path {
            if !meta.is_file() || meta.len() > MAX_BYTES {
                return None;
            }
        } else if !meta.is_dir() || cursor.join(".git").try_exists().ok()? {
            return None;
        }
    }
    (!rel.as_os_str().is_empty()).then(|| rel.to_string_lossy().replace('\\', "/"))
}

// Reject linked parents before even probing for a related test.
pub(super) fn existing_candidate(root: &Path, path: &Path) -> bool {
    candidate(root, path).is_some() && path.symlink_metadata().is_ok_and(|m| m.is_file())
}

fn clean_text(path: &Path) -> std::io::Result<String> {
    let mut text = String::new();
    File::open(path)?
        .take(MAX_BYTES + 1)
        .read_to_string(&mut text)?;
    if text.len() > MAX_BYTES as usize || text.contains('\0') || contains_secret(&text) {
        return Err(ErrorKind::InvalidData.into());
    }
    Ok(text)
}

#[derive(Clone)]
struct CompiledIgnoreRule {
    negated: bool,
    dir_only: bool,
    anchored: bool,
    matcher: GlobMatcher,
}

#[derive(Clone)]
struct CachedIgnoreFile {
    mtime_ns: u64,
    ctime_ns: u64,
    size: u64,
    rules: Arc<Vec<CompiledIgnoreRule>>,
}

static IGNORE_FILE_CACHE: LazyLock<Mutex<HashMap<PathBuf, CachedIgnoreFile>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn strip_trailing_unescaped_spaces(mut s: &str) -> &str {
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

fn has_unescaped_trailing_slash(s: &str) -> bool {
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

fn build_glob_matcher(pat: &str) -> Option<GlobMatcher> {
    let effective = if let Some(prefix) = pat.strip_suffix("/**") {
        if prefix.is_empty() {
            "**".to_string()
        } else {
            format!("{prefix}/**/*")
        }
    } else {
        pat.to_string()
    };
    if let Ok(glob) = GlobBuilder::new(&effective)
        .literal_separator(true)
        .backslash_escape(true)
        .build()
    {
        return Some(glob.compile_matcher());
    }
    // Fallback for literal brackets like `foo[bar` that fail glob bracket parsing
    let escaped = effective.replace('[', "\\[").replace(']', "\\]");
    GlobBuilder::new(&escaped)
        .literal_separator(true)
        .backslash_escape(true)
        .build()
        .ok()
        .map(|g| g.compile_matcher())
}

fn compile_gitignore_line(raw_line: &str) -> Option<CompiledIgnoreRule> {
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
    let matcher = build_glob_matcher(pat)?;
    Some(CompiledIgnoreRule {
        negated,
        dir_only,
        anchored,
        matcher,
    })
}

fn load_compiled_ignore_file(path: &Path) -> Option<Arc<Vec<CompiledIgnoreRule>>> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let (mtime_ns, ctime_ns, _ino, size) = file_stat_tuple(&meta);
    if size > 2 * 1024 * 1024 {
        return None;
    }
    if let Ok(guard) = IGNORE_FILE_CACHE.lock() {
        if let Some(hit) = guard.get(path) {
            if hit.mtime_ns == mtime_ns && hit.ctime_ns == ctime_ns && hit.size == size {
                return Some(Arc::clone(&hit.rules));
            }
        }
    }
    let raw = fs::read_to_string(path).ok()?;
    let compiled: Vec<CompiledIgnoreRule> =
        raw.lines().filter_map(compile_gitignore_line).collect();
    let arc = Arc::new(compiled);
    if let Ok(mut guard) = IGNORE_FILE_CACHE.lock() {
        if guard.len() >= 256 {
            guard.clear();
        }
        guard.insert(
            path.to_path_buf(),
            CachedIgnoreFile {
                mtime_ns,
                ctime_ns,
                size,
                rules: Arc::clone(&arc),
            },
        );
    }
    Some(arc)
}

fn expand_tilde_path(raw: &str) -> PathBuf {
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

fn parse_excludesfile_from_gitconfig(config_path: &Path) -> Option<PathBuf> {
    let raw = fs::read_to_string(config_path).ok()?;
    let mut in_core = false;
    let mut found: Option<PathBuf> = None;
    for raw_line in raw.lines() {
        let line = raw_line.split(['#', ';']).next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if let Some(sec) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            let sec_name = sec.trim();
            in_core = sec_name.eq_ignore_ascii_case("core");
            continue;
        }
        if in_core {
            if let Some((k, v)) = line.split_once('=') {
                if k.trim().eq_ignore_ascii_case("excludesfile") {
                    let val = v.trim();
                    if !val.is_empty() {
                        found = Some(expand_tilde_path(val));
                    }
                }
            }
        }
    }
    found
}

fn resolve_global_excludes_file(repo: &GitRepoPaths) -> Option<PathBuf> {
    // 1. Repo-level `.git/config` `core.excludesfile`
    for cfg in [
        repo.git_dir.join("config"),
        repo.common_git_dir.join("config"),
    ] {
        if let Some(p) = parse_excludesfile_from_gitconfig(&cfg) {
            return Some(if p.is_relative() {
                repo.repo_top.join(p)
            } else {
                p
            });
        }
    }
    // 2. `GIT_CONFIG_GLOBAL` override (used in isolated tests like `tests/codex.rs`!)
    if let Some(global_cfg) = std::env::var_os("GIT_CONFIG_GLOBAL") {
        let cfg_path = PathBuf::from(global_cfg);
        return parse_excludesfile_from_gitconfig(&cfg_path);
    }
    // 3. Standard `$XDG_CONFIG_HOME/git/config` & `~/.gitconfig`, then XDG default ignore
    let xdg_base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .map(|h| PathBuf::from(h).join(".config"))
        });
    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        if let Some(p) = parse_excludesfile_from_gitconfig(&PathBuf::from(&home).join(".gitconfig"))
        {
            return Some(p);
        }
    }
    if let Some(xdg) = &xdg_base {
        if let Some(p) = parse_excludesfile_from_gitconfig(&xdg.join("git/config")) {
            return Some(p);
        }
        return Some(xdg.join("git/ignore"));
    }
    None
}

fn rule_matches(rule: &CompiledIgnoreRule, rel_to_base: &str, is_dir: bool) -> bool {
    if rule.dir_only && !is_dir {
        return false;
    }
    if rule.anchored {
        rule.matcher.is_match(rel_to_base)
    } else {
        let basename = rel_to_base.rsplit('/').next().unwrap_or(rel_to_base);
        rule.matcher.is_match(basename)
    }
}

struct RepoIgnoreEvaluator<'a> {
    repo_top: &'a Path,
    base_layers: Vec<Arc<Vec<CompiledIgnoreRule>>>,
    dir_layers: HashMap<String, Option<Arc<Vec<CompiledIgnoreRule>>>>,
}

impl<'a> RepoIgnoreEvaluator<'a> {
    fn new(repo: &'a GitRepoPaths) -> Self {
        let mut base_layers = Vec::new();
        if let Some(global_ignore) = resolve_global_excludes_file(repo) {
            if let Some(rules) = load_compiled_ignore_file(&global_ignore) {
                if !rules.is_empty() {
                    base_layers.push(rules);
                }
            }
        }
        let common_exclude = repo.common_git_dir.join("info/exclude");
        if let Some(rules) = load_compiled_ignore_file(&common_exclude) {
            if !rules.is_empty() {
                base_layers.push(rules);
            }
        }
        if repo.git_dir != repo.common_git_dir {
            let wt_exclude = repo.git_dir.join("info/exclude");
            if let Some(rules) = load_compiled_ignore_file(&wt_exclude) {
                if !rules.is_empty() {
                    base_layers.push(rules);
                }
            }
        }
        if let Some(root_rules) = load_compiled_ignore_file(&repo.repo_top.join(".gitignore")) {
            if !root_rules.is_empty() {
                base_layers.push(root_rules);
            }
        }
        Self {
            repo_top: &repo.repo_top,
            base_layers,
            dir_layers: HashMap::new(),
        }
    }

    fn subdir_rules(&mut self, dir_rel: &str) -> Option<Arc<Vec<CompiledIgnoreRule>>> {
        if let Some(cached) = self.dir_layers.get(dir_rel) {
            return cached.clone();
        }
        let gi_path = self.repo_top.join(dir_rel).join(".gitignore");
        // Reject symlinked `.gitignore` files inside subdirectories
        let loaded = load_compiled_ignore_file(&gi_path).filter(|r| !r.is_empty());
        self.dir_layers.insert(dir_rel.to_string(), loaded.clone());
        loaded
    }

    fn evaluate_single_step(
        &mut self,
        target_rel: &str,
        is_dir: bool,
        ancestor_dirs: &[&str],
    ) -> bool {
        let mut ignored = false;
        for rules in &self.base_layers {
            for rule in rules.iter() {
                if rule_matches(rule, target_rel, is_dir) {
                    ignored = !rule.negated;
                }
            }
        }
        let anc_copy: Vec<String> = ancestor_dirs.iter().map(|s| (*s).to_string()).collect();
        for anc in anc_copy {
            let Some(sub_rel) = target_rel
                .strip_prefix(anc.as_str())
                .and_then(|r| r.strip_prefix('/'))
            else {
                continue;
            };
            if let Some(rules) = self.subdir_rules(&anc) {
                for rule in rules.iter() {
                    if rule_matches(rule, sub_rel, is_dir) {
                        ignored = !rule.negated;
                    }
                }
            }
        }
        ignored
    }

    /// Evaluate `git check-ignore --no-index` semantics for a workspace-relative file path.
    /// Once any ancestor directory is excluded (and not re-included at the directory level),
    /// Git never re-includes files underneath it.
    fn is_ignored_file(&mut self, rel: &str) -> bool {
        let mut ancestor_prefixes: Vec<&str> = Vec::new();
        for (idx, ch) in rel.char_indices() {
            if ch == '/' {
                let dir_prefix = &rel[..idx];
                if self.evaluate_single_step(dir_prefix, true, &ancestor_prefixes) {
                    return true;
                }
                ancestor_prefixes.push(dir_prefix);
            }
        }
        self.evaluate_single_step(rel, false, &ancestor_prefixes)
    }
}

fn checked_paths(repo: &GitRepoPaths, paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let paths: Vec<_> = paths
        .into_iter()
        .filter_map(|path| {
            let rel = candidate(&repo.repo_top, &path)?;
            Some((path, rel))
        })
        .collect();
    if paths.is_empty() {
        return Vec::new();
    }
    let mut evaluator = RepoIgnoreEvaluator::new(repo);
    paths
        .into_iter()
        .filter(|(_, rel)| !evaluator.is_ignored_file(rel))
        .map(|(path, _)| path)
        .collect()
}

pub(crate) fn eligible_texts(
    repo: &GitRepoPaths,
    paths: Vec<PathBuf>,
) -> impl Iterator<Item = (PathBuf, Option<String>)> {
    checked_paths(repo, paths).into_iter().filter_map(|path| {
        match clean_text(&path) {
            Ok(text) => Some((path, Some(text))),
            // Ledger snapshots can include paths about to be created.
            Err(e) if e.kind() == ErrorKind::NotFound => Some((path, None)),
            Err(_) => None,
        }
    })
}

pub(super) fn eligible(repo: &GitRepoPaths, paths: Vec<PathBuf>) -> Vec<PathBuf> {
    eligible_texts(repo, paths).map(|(path, _)| path).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use muninn_recorder::git_store::discover_git_repo;
    use tempfile::TempDir;

    #[test]
    fn pure_rust_gitignore_matches_git_wildmatch_negation_parent_exclusion_and_nested_rules() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join(".git/info")).unwrap();
        fs::create_dir_all(root.join("src/private")).unwrap();
        fs::create_dir_all(root.join("src/gen")).unwrap();
        fs::create_dir_all(root.join("packages/app/sub")).unwrap();
        fs::create_dir_all(root.join("dist_glob")).unwrap();

        fs::write(root.join(".git/info/exclude"), "*.bak\n").unwrap();
        fs::write(
            root.join(".gitignore"),
            concat!(
                "# root comment\n",
                "\\#literal.txt\n",
                "trailing_space.txt   \n",
                "src/private/\n",
                "!src/private/data.rs\n",
                "dist_glob/**\n",
                "!dist_glob/keep.ts\n",
                "*.gen.ts\n",
                "!src/gen/allow.gen.ts\n",
                "/root_only.log\n",
                "**/deep_skip.js\n",
            ),
        )
        .unwrap();
        fs::write(
            root.join("packages/app/.gitignore"),
            "local_cache/\n*.tmp\n!important.tmp\n",
        )
        .unwrap();

        let repo = discover_git_repo(root).unwrap();
        let mut ev = RepoIgnoreEvaluator::new(&repo);

        // Info exclude
        assert!(ev.is_ignored_file("notes.bak"));
        assert!(ev.is_ignored_file("src/notes.bak"));

        // Escaped `#` and trailing unescaped spaces
        assert!(ev.is_ignored_file("#literal.txt"));
        assert!(ev.is_ignored_file("trailing_space.txt"));

        // Parent directory exclusion (`src/private/`) CANNOT be overridden by `!src/private/data.rs`
        assert!(ev.is_ignored_file("src/private/data.rs"));

        // `dist_glob/**` only ignores children, NOT `dist_glob` directory itself, so `!dist_glob/keep.ts` works!
        assert!(ev.is_ignored_file("dist_glob/drop.ts"));
        assert!(!ev.is_ignored_file("dist_glob/keep.ts"));

        // Unanchored `*.gen.ts` + negation `!src/gen/allow.gen.ts`
        assert!(ev.is_ignored_file("src/gen/schema.gen.ts"));
        assert!(!ev.is_ignored_file("src/gen/allow.gen.ts"));

        // Leading `/` anchors to `.gitignore` directory only
        assert!(ev.is_ignored_file("root_only.log"));
        assert!(!ev.is_ignored_file("src/root_only.log"));

        // `**/` matches at root and arbitrarily deep
        assert!(ev.is_ignored_file("deep_skip.js"));
        assert!(ev.is_ignored_file("packages/app/sub/deep_skip.js"));

        // Nested `packages/app/.gitignore`
        assert!(ev.is_ignored_file("packages/app/sub/scratch.tmp"));
        assert!(!ev.is_ignored_file("packages/app/sub/important.tmp"));
        assert!(ev.is_ignored_file("packages/app/local_cache/item.json"));
        assert!(!ev.is_ignored_file("src/scratch.tmp"));
    }
}
