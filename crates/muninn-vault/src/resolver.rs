#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use muninn_protocol::canon_path;
use serde::{Deserialize, Serialize};

use crate::firewall::{path_has_prefix, stat_file_stamp, FileMetaStamp, VaultPolicy};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectLifecycle {
    Active,
    Paused,
    Retired,
    Private,
    Outer,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectConfigEntry {
    pub display: String,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub slug: Option<String>,
    pub dir: String,
    #[serde(default)]
    pub memory_dir: Option<String>,
    #[serde(default)]
    pub paused: bool,
    #[serde(default)]
    pub retired: bool,
    #[serde(default)]
    pub private: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProjectsRegistry {
    #[serde(default)]
    pub aliases: BTreeMap<String, String>,
    #[serde(default)]
    pub exclude_paths: Vec<String>,
    #[serde(default)]
    pub exclude_prefixes: Vec<String>,
    #[serde(default)]
    pub projects: Vec<ProjectConfigEntry>,
    #[serde(skip)]
    pub corrupt: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolvedProject {
    pub dir: String,
    pub display: String,
    pub safe_display: String,
    pub lifecycle: ProjectLifecycle,
    pub via: &'static str,
    pub configured_path: Option<String>,
}

const REGISTRY_CACHE_MAX_ENTRIES: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct RegistryCacheKey {
    projects_json_path: PathBuf,
    stamp: FileMetaStamp,
}

fn registry_cache() -> &'static Mutex<HashMap<RegistryCacheKey, Arc<ProjectsRegistry>>> {
    static CACHE: OnceLock<Mutex<HashMap<RegistryCacheKey, Arc<ProjectsRegistry>>>> =
        OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::with_capacity(16)))
}

pub fn clear_registry_cache() {
    if let Ok(mut guard) = registry_cache().lock() {
        guard.clear();
    }
}

impl ProjectsRegistry {
    pub fn load(vault_root: &Path) -> Self {
        (*Self::load_cached(vault_root)).clone()
    }

    pub fn load_cached(vault_root: &Path) -> Arc<Self> {
        let p = vault_root.join(".config/projects.json");
        let key_opt = stat_file_stamp(&p).map(|stamp| RegistryCacheKey {
            projects_json_path: p.clone(),
            stamp,
        });

        if let Some(ref key) = key_opt {
            if let Ok(guard) = registry_cache().lock() {
                if let Some(found) = guard.get(key) {
                    return Arc::clone(found);
                }
            }
        }

        let built = Arc::new(Self::load_uncached(&p));
        if !built.corrupt {
            if let Some(key) = key_opt {
                if let Ok(mut guard) = registry_cache().lock() {
                    if guard.len() >= REGISTRY_CACHE_MAX_ENTRIES {
                        guard.clear();
                    }
                    guard.insert(key, Arc::clone(&built));
                }
            }
        }
        built
    }

    fn load_uncached(p: &Path) -> Self {
        match fs::read_to_string(p) {
            Ok(raw) if raw.trim().is_empty() => Self::default(),
            Ok(raw) => match serde_json::from_str::<ProjectsRegistry>(&raw) {
                Ok(reg) => reg,
                Err(err) => {
                    eprintln!(
                        "[muninn-vault] 警告：项目注册表 `{}` JSON 解析失败（{err}），已进入 fail-closed 保护模式",
                        p.display()
                    );
                    Self {
                        corrupt: true,
                        ..Self::default()
                    }
                }
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(err) => {
                eprintln!(
                    "[muninn-vault] 警告：项目注册表 `{}` 读取失败（{err}），已进入 fail-closed 保护模式",
                    p.display()
                );
                Self {
                    corrupt: true,
                    ..Self::default()
                }
            }
        }
    }

    pub fn find_by_dir_or_name(
        &self,
        query: &str,
        policy: &VaultPolicy,
    ) -> Option<ResolvedProject> {
        let q = query.trim();
        let q_low = q.to_ascii_lowercase();
        for ent in &self.projects {
            if ent.dir.eq_ignore_ascii_case(q)
                || ent.display.eq_ignore_ascii_case(q)
                || ent
                    .slug
                    .as_deref()
                    .is_some_and(|s| s.to_ascii_lowercase() == q_low)
            {
                return Some(self.to_resolved(ent, "direct", policy));
            }
        }
        if let Some(alias_target) = self.aliases.get(q) {
            for ent in &self.projects {
                if &ent.display == alias_target || &ent.dir == alias_target {
                    return Some(self.to_resolved(ent, "alias", policy));
                }
            }
        }
        None
    }

    pub fn lifecycle_for_dir(&self, dir: &str, policy: &VaultPolicy) -> ProjectLifecycle {
        if self.corrupt {
            return if policy.is_retired_slug(dir) {
                ProjectLifecycle::Retired
            } else if policy.is_outer_dir(dir) {
                ProjectLifecycle::Outer
            } else {
                ProjectLifecycle::Private
            };
        }
        if let Some(ent) = self.projects.iter().find(|e| e.dir == dir) {
            return self.to_resolved(ent, "direct", policy).lifecycle;
        }
        if policy.is_retired_slug(dir) {
            ProjectLifecycle::Retired
        } else if policy.is_outer_dir(dir) {
            ProjectLifecycle::Outer
        } else if policy.is_private_dir(dir) || policy.exclude_dirs.iter().any(|d| d == dir) {
            ProjectLifecycle::Private
        } else {
            ProjectLifecycle::Active
        }
    }

    fn to_resolved(
        &self,
        ent: &ProjectConfigEntry,
        via: &'static str,
        policy: &VaultPolicy,
    ) -> ResolvedProject {
        let dir = ent.dir.as_str();
        let lifecycle = if ent.retired || policy.is_retired_slug(dir) {
            ProjectLifecycle::Retired
        } else if policy.is_outer_dir(dir) {
            ProjectLifecycle::Outer
        } else if ent.private
            || policy.is_private_dir(dir)
            || policy.exclude_dirs.iter().any(|d| d == dir)
        {
            ProjectLifecycle::Private
        } else if ent.paused {
            ProjectLifecycle::Paused
        } else {
            ProjectLifecycle::Active
        };

        let safe_display =
            if ent.display.trim().is_empty() || policy.contains_banned_word(&ent.display) {
                ent.dir.clone()
            } else {
                ent.display.clone()
            };

        ResolvedProject {
            dir: ent.dir.clone(),
            display: ent.display.clone(),
            safe_display,
            lifecycle,
            via,
            configured_path: ent.path.clone(),
        }
    }
}

/// Pure lexical normalization (`0` kernel `realpath` syscalls) unifying macOS `/private/var` -> `/var`
/// and `/private/tmp` -> `/tmp` so 30+ configured paths compare in `< 0.01 ms`.
fn fast_lexical_norm(raw: &str) -> String {
    let trimmed = raw.trim();
    if !trimmed.contains("/.") && !trimmed.contains('\\') && !trimmed.contains("//") {
        let s = if trimmed.len() > 1 {
            trimmed.trim_end_matches('/')
        } else {
            trimmed
        };
        if let Some(rest) = s.strip_prefix("/private/var/") {
            return format!("/var/{rest}");
        }
        if s == "/private/var" {
            return "/var".to_string();
        }
        if let Some(rest) = s.strip_prefix("/private/tmp/") {
            return format!("/tmp/{rest}");
        }
        if s == "/private/tmp" {
            return "/tmp".to_string();
        }
        return s.to_string();
    }

    let mut clean = PathBuf::new();
    for comp in Path::new(raw).components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                let _ = clean.pop();
            }
            other => clean.push(other.as_os_str()),
        }
    }
    let mut s = clean.to_string_lossy().replace('\\', "/");
    while s.len() > 1 && s.ends_with('/') {
        s.pop();
    }
    if let Some(rest) = s.strip_prefix("/private/var/") {
        return format!("/var/{rest}");
    }
    if s == "/private/var" {
        return "/var".to_string();
    }
    if let Some(rest) = s.strip_prefix("/private/tmp/") {
        return format!("/tmp/{rest}");
    }
    if s == "/private/tmp" {
        return "/tmp".to_string();
    }
    s
}

/// Resolve a working directory (including Orca / `.claude/worktrees` git worktrees and monorepo subdirs)
/// to its canonical memory project using at most ONE `canonicalize()` syscall (`< 0.04 ms`).
pub fn resolve_project_for_cwd(
    vault_root: &Path,
    cwd: &Path,
    policy: &VaultPolicy,
) -> Option<ResolvedProject> {
    let reg = ProjectsRegistry::load_cached(vault_root);
    if reg.projects.is_empty() {
        return None;
    }

    let raw_cwd = fast_lexical_norm(&cwd.to_string_lossy());

    for ex in &reg.exclude_prefixes {
        let ex_norm = fast_lexical_norm(ex);
        if !ex_norm.is_empty() && path_has_prefix(&raw_cwd, &ex_norm) {
            return None;
        }
    }
    for ex in &reg.exclude_paths {
        let ex_norm = fast_lexical_norm(ex);
        if !ex_norm.is_empty() && path_has_prefix(&raw_cwd, &ex_norm) {
            return None;
        }
    }

    // Fast path: 0 `realpath` syscalls using lexical norm (`/private/var` <-> `/var`, `/private/tmp` <-> `/tmp`).
    if let Some(hit) = resolve_with_norm(&reg, cwd, &raw_cwd, policy) {
        return Some(hit);
    }

    // Fallback: resolve arbitrary custom symlinks via a single `canon_path(cwd)` call only if lexical match missed.
    let canon_cwd = fast_lexical_norm(&canon_path(cwd));
    if canon_cwd != raw_cwd {
        return resolve_with_norm(&reg, cwd, &canon_cwd, policy);
    }
    None
}

fn resolve_with_norm(
    reg: &ProjectsRegistry,
    cwd: &Path,
    norm_cwd: &str,
    policy: &VaultPolicy,
) -> Option<ResolvedProject> {
    // 1. Direct longest-prefix match against configured project paths and full-path aliases.
    if let Some(hit) = match_longest_path(reg, norm_cwd, norm_cwd, "direct", policy) {
        if hit.lifecycle != ProjectLifecycle::Outer {
            return Some(hit);
        }
        if let Some((main_repo_norm, rel_inside)) = resolve_git_worktree_main_repo(cwd, norm_cwd) {
            let mapped = if rel_inside.is_empty() {
                main_repo_norm.clone()
            } else {
                format!("{main_repo_norm}/{rel_inside}")
            };
            if let Some(wt_hit) = match_longest_path(reg, &mapped, &mapped, "worktree", policy) {
                if wt_hit.lifecycle != ProjectLifecycle::Outer {
                    return Some(wt_hit);
                }
            }
            if let Some(alias_hit) =
                match_repo_basename_alias(reg, &main_repo_norm, "worktree", policy)
            {
                return Some(alias_hit);
            }
        }
        return Some(hit);
    }

    // 2. Git worktree -> main repository path resolution (pure Rust `.git` + `commondir` read).
    if let Some((main_repo_norm, rel_inside)) = resolve_git_worktree_main_repo(cwd, norm_cwd) {
        let mapped = if rel_inside.is_empty() {
            main_repo_norm.clone()
        } else {
            format!("{main_repo_norm}/{rel_inside}")
        };
        if let Some(wt_hit) = match_longest_path(reg, &mapped, &mapped, "worktree", policy) {
            return Some(wt_hit);
        }
        if let Some(alias_hit) = match_repo_basename_alias(reg, &main_repo_norm, "worktree", policy)
        {
            return Some(alias_hit);
        }
    }

    // 3. Direct repo basename alias fallback.
    if let Some(git_top) = find_git_top(cwd) {
        let top_norm = fast_lexical_norm(&git_top.to_string_lossy());
        if let Some(alias_hit) = match_repo_basename_alias(reg, &top_norm, "alias", policy) {
            return Some(alias_hit);
        }
    }

    None
}

fn match_longest_path(
    reg: &ProjectsRegistry,
    canon_target: &str,
    raw_target: &str,
    via: &'static str,
    policy: &VaultPolicy,
) -> Option<ResolvedProject> {
    let mut best: Option<(usize, &ProjectConfigEntry, &'static str)> = None;

    for ent in &reg.projects {
        let Some(cfg_p) = ent.path.as_deref() else {
            continue;
        };
        if cfg_p.trim().is_empty() {
            continue;
        }
        let cfg_norm = fast_lexical_norm(cfg_p);
        let matched_len =
            if path_has_prefix(canon_target, &cfg_norm) || path_has_prefix(raw_target, &cfg_norm) {
                Some(cfg_norm.len())
            } else {
                None
            };
        if let Some(len) = matched_len {
            if best.as_ref().is_none_or(|(b_len, _, _)| len > *b_len) {
                best = Some((len, ent, via));
            }
        }
    }

    for (alias_key, target_display) in &reg.aliases {
        if !alias_key.starts_with('/') {
            continue;
        }
        let ak_norm = fast_lexical_norm(alias_key);
        let matched_len =
            if path_has_prefix(canon_target, &ak_norm) || path_has_prefix(raw_target, &ak_norm) {
                Some(ak_norm.len())
            } else {
                None
            };
        if let Some(len) = matched_len {
            if let Some(ent) = reg
                .projects
                .iter()
                .find(|e| &e.display == target_display || &e.dir == target_display)
            {
                let effective_via = if via == "worktree" {
                    "worktree"
                } else {
                    "alias"
                };
                if best.as_ref().is_none_or(|(b_len, _, _)| len > *b_len) {
                    best = Some((len, ent, effective_via));
                }
            }
        }
    }

    best.map(|(_, ent, v)| reg.to_resolved(ent, v, policy))
}

fn match_repo_basename_alias(
    reg: &ProjectsRegistry,
    repo_norm: &str,
    via: &'static str,
    policy: &VaultPolicy,
) -> Option<ResolvedProject> {
    let base = repo_norm.rsplit('/').next()?;
    let target_display = reg.aliases.get(base)?;
    let ent = reg
        .projects
        .iter()
        .find(|e| &e.display == target_display || &e.dir == target_display)?;
    Some(reg.to_resolved(ent, via, policy))
}

fn find_git_top(start: &Path) -> Option<PathBuf> {
    let mut cur = Some(start);
    while let Some(dir) = cur {
        if dir.join(".git").exists() {
            return Some(dir.to_path_buf());
        }
        cur = dir.parent();
    }
    None
}

fn resolve_git_worktree_main_repo(cwd: &Path, cwd_norm: &str) -> Option<(String, String)> {
    let wt_top = find_git_top(cwd)?;
    let dot_git = wt_top.join(".git");
    if !dot_git.is_file() {
        return None;
    }
    let raw = fs::read_to_string(&dot_git).ok()?;
    let gitdir_line = raw
        .lines()
        .find_map(|l| l.trim().strip_prefix("gitdir:"))?
        .trim();
    let gitdir_path = {
        let p = PathBuf::from(gitdir_line);
        if p.is_absolute() {
            p
        } else {
            wt_top.join(p)
        }
    };
    let commondir_file = gitdir_path.join("commondir");
    let common_git_dir = if let Ok(cd_raw) = fs::read_to_string(&commondir_file) {
        let rel = cd_raw.trim();
        let p = PathBuf::from(rel);
        if p.is_absolute() {
            p
        } else {
            gitdir_path.join(p)
        }
    } else {
        gitdir_path.parent()?.parent()?.to_path_buf()
    };

    let common_norm = fast_lexical_norm(&common_git_dir.to_string_lossy());
    let main_repo_norm = common_norm
        .strip_suffix("/.git")
        .unwrap_or(&common_norm)
        .to_string();

    let wt_top_norm = fast_lexical_norm(&wt_top.to_string_lossy());
    let rel_inside = cwd_norm
        .strip_prefix(&wt_top_norm)
        .unwrap_or("")
        .trim_start_matches('/')
        .to_string();

    Some((main_repo_norm, rel_inside))
}
