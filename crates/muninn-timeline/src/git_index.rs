use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use globset::GlobMatcher;
use muninn_recorder::git_store::GitRepoPaths;
use sha1::{Digest, Sha1};

use crate::gitignore::{
    build_git_wildmatch_glob, expand_tilde_path, has_unescaped_trailing_slash,
    strip_trailing_unescaped_spaces,
};

pub(crate) const GIT_MODE_DIR: u32 = 0o040000;
pub(crate) const GIT_MODE_FILE: u32 = 0o100644;
pub(crate) const GIT_MODE_EXEC: u32 = 0o100755;
pub(crate) const GIT_MODE_SYMLINK: u32 = 0o120000;
pub(crate) const GIT_MODE_GITLINK: u32 = 0o160000;

#[derive(Debug, Clone)]
pub(crate) struct IndexEntry {
    pub ctime_sec: u32,
    pub ctime_nsec: u32,
    pub mtime_sec: u32,
    pub mtime_nsec: u32,
    pub dev: u32,
    pub ino: u32,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub file_size: u32,
    pub oid: [u8; 20],
    pub path: String,
}

#[derive(Debug)]
pub(crate) struct ParsedGitIndex {
    pub index_mtime: Option<(u32, u32)>,
    pub entries: Vec<IndexEntry>,
    /// Map from directory relative path (`""` for root, `"src/foo"` for subdirs) to
    /// `(tracked_entry_count_in_subtree, raw_20_byte_tree_oid)`.
    pub cache_tree: HashMap<String, (usize, [u8; 20])>,
}

impl ParsedGitIndex {
    pub fn empty() -> Self {
        Self {
            index_mtime: None,
            entries: Vec::new(),
            cache_tree: HashMap::new(),
        }
    }
}

fn metadata_mtime_u32(meta: &fs::Metadata) -> Option<(u32, u32)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some((meta.mtime() as u32, meta.mtime_nsec() as u32))
    }
    #[cfg(not(unix))]
    {
        let dur = meta
            .modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?;
        Some((dur.as_secs() as u32, dur.subsec_nanos()))
    }
}

fn read_be_u16(buf: &[u8], off: usize) -> Option<u16> {
    let bytes: [u8; 2] = buf.get(off..off + 2)?.try_into().ok()?;
    Some(u16::from_be_bytes(bytes))
}

fn read_be_u32(buf: &[u8], off: usize) -> Option<u32> {
    let bytes: [u8; 4] = buf.get(off..off + 4)?.try_into().ok()?;
    Some(u32::from_be_bytes(bytes))
}

/// Parse `.git/index` v2 or v3 in 100% safe Rust, verifying the trailing 20-byte SHA-1 checksum
/// and extracting all stage-0 entries plus any valid `TREE` cache-tree subtree OIDs.
/// Returns `Ok(None)` if the index uses unsupported features (v4, conflict stages != 0,
/// submodules `0o160000`, split-index `link`, sparse-dir `sdir`, `FSMN`, assume-unchanged,
/// skip-worktree/intent-to-add, non-UTF-8 paths, or corrupt checksum) so callers fall back cleanly.
pub(crate) fn load_git_index(git_dir: &Path) -> Option<ParsedGitIndex> {
    let index_path = git_dir.join("index");
    let meta = match fs::symlink_metadata(&index_path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Some(ParsedGitIndex::empty());
        }
        Err(_) => return None,
    };
    if !meta.file_type().is_file() {
        return None;
    }
    let index_mtime = metadata_mtime_u32(&meta);
    let data = fs::read(&index_path).ok()?;
    parse_git_index_bytes(&data, index_mtime)
}

pub(crate) fn parse_git_index_bytes(
    data: &[u8],
    index_mtime: Option<(u32, u32)>,
) -> Option<ParsedGitIndex> {
    if data.len() < 32 || &data[0..4] != b"DIRC" {
        return None;
    }
    let version = read_be_u32(data, 4)?;
    if version != 2 && version != 3 {
        return None;
    }
    let num_entries = read_be_u32(data, 8)? as usize;
    let body_end = data.len() - 20;

    // Verify trailing 20-byte SHA-1 checksum
    let expected_sha: [u8; 20] = Sha1::digest(&data[..body_end]).into();
    if expected_sha != data[body_end..] {
        return None;
    }

    let mut entries = Vec::with_capacity(num_entries.min(65_536));
    let mut pos = 12usize;

    for _ in 0..num_entries {
        if pos.checked_add(62)? > body_end {
            return None;
        }
        let ctime_sec = read_be_u32(data, pos)?;
        let ctime_nsec = read_be_u32(data, pos + 4)?;
        let mtime_sec = read_be_u32(data, pos + 8)?;
        let mtime_nsec = read_be_u32(data, pos + 12)?;
        let dev = read_be_u32(data, pos + 16)?;
        let ino = read_be_u32(data, pos + 20)?;
        let mode = read_be_u32(data, pos + 24)?;
        if !matches!(mode, GIT_MODE_FILE | GIT_MODE_EXEC | GIT_MODE_SYMLINK) {
            // Includes `0o160000` submodule gitlinks & sparse dir entries -> fall back to git!
            return None;
        }
        let uid = read_be_u32(data, pos + 28)?;
        let gid = read_be_u32(data, pos + 32)?;
        let file_size = read_be_u32(data, pos + 36)?;
        let mut oid = [0u8; 20];
        oid.copy_from_slice(&data[pos + 40..pos + 60]);
        let flags = read_be_u16(data, pos + 60)?;

        // CE_VALID (`0x8000` assume-unchanged) or conflict stage != 0 -> fall back to git
        if (flags & 0x8000) != 0 || ((flags >> 12) & 0x03) != 0 {
            return None;
        }
        let extended = (flags & 0x4000) != 0;
        let hdr_len = if extended {
            if version < 3 || pos.checked_add(64)? > body_end {
                return None;
            }
            let ext_flags = read_be_u16(data, pos + 62)?;
            // CE_SKIP_WORKTREE (`0x4000`) or CE_INTENT_TO_ADD (`0x2000`) -> fall back to git
            if ext_flags != 0 {
                return None;
            }
            64usize
        } else {
            62usize
        };

        let path_start = pos + hdr_len;
        let nul_rel = memchr::memchr(0, &data[path_start..body_end])?;
        let name_len = (flags & 0x0fff) as usize;
        if name_len < 0x0fff && nul_rel != name_len {
            return None;
        }
        if nul_rel == 0 {
            return None;
        }
        let path_str = std::str::from_utf8(&data[path_start..path_start + nul_rel]).ok()?;
        let entry_len = (hdr_len.checked_add(nul_rel)?.checked_add(8)?) & !7;
        pos = pos.checked_add(entry_len)?;
        if pos > body_end {
            return None;
        }

        entries.push(IndexEntry {
            ctime_sec,
            ctime_nsec,
            mtime_sec,
            mtime_nsec,
            dev,
            ino,
            mode,
            uid,
            gid,
            file_size,
            oid,
            path: path_str.to_string(),
        });
    }

    let mut cache_tree = HashMap::new();
    while pos < body_end {
        if pos.checked_add(8)? > body_end {
            return None;
        }
        let sig = &data[pos..pos + 4];
        let ext_len = read_be_u32(data, pos + 4)? as usize;
        let ext_start = pos + 8;
        let ext_end = ext_start.checked_add(ext_len)?;
        if ext_end > body_end {
            return None;
        }
        if sig == b"TREE" {
            let mut parsed_tree = HashMap::new();
            let mut cursor = 0usize;
            let ext_buf = &data[ext_start..ext_end];
            if parse_cache_tree_node(ext_buf, &mut cursor, "", &mut parsed_tree).is_some()
                && cursor == ext_buf.len()
            {
                cache_tree = parsed_tree;
            }
        } else if sig == b"FSMN" || !sig[0].is_ascii_uppercase() {
            // Mandatory extensions (`link` split-index, `sdir` sparse-dir, etc.) or `FSMN` -> fallback
            return None;
        }
        pos = ext_end;
    }

    Some(ParsedGitIndex {
        index_mtime,
        entries,
        cache_tree,
    })
}

fn parse_cache_tree_node(
    buf: &[u8],
    cursor: &mut usize,
    parent_prefix: &str,
    out: &mut HashMap<String, (usize, [u8; 20])>,
) -> Option<()> {
    let nul_rel = memchr::memchr(0, buf.get(*cursor..)?)?;
    let name = std::str::from_utf8(&buf[*cursor..*cursor + nul_rel]).ok()?;
    *cursor += nul_rel + 1;

    let sp_rel = memchr::memchr(b' ', buf.get(*cursor..)?)?;
    let entry_count_str = std::str::from_utf8(&buf[*cursor..*cursor + sp_rel]).ok()?;
    let entry_count: i64 = entry_count_str.parse().ok()?;
    *cursor += sp_rel + 1;

    let nl_rel = memchr::memchr(b'\n', buf.get(*cursor..)?)?;
    let subtrees_str = std::str::from_utf8(&buf[*cursor..*cursor + nl_rel]).ok()?;
    let subtrees_count: usize = subtrees_str.parse().ok()?;
    *cursor += nl_rel + 1;

    let rel = if parent_prefix.is_empty() {
        name.to_string()
    } else if name.is_empty() {
        parent_prefix.to_string()
    } else {
        format!("{parent_prefix}/{name}")
    };

    if entry_count >= 0 {
        let end_oid = cursor.checked_add(20)?;
        let oid_slice = buf.get(*cursor..end_oid)?;
        let mut oid = [0u8; 20];
        oid.copy_from_slice(oid_slice);
        *cursor = end_oid;
        out.insert(rel.clone(), (entry_count as usize, oid));
    }

    for _ in 0..subtrees_count {
        parse_cache_tree_node(buf, cursor, &rel, out)?;
    }
    Some(())
}

/// Normalize live filesystem `symlink_metadata` into canonical Git mode (`0o120000`, `0o100755`,
/// or `0o100644`). When `trust_filemode` is `false` (e.g. `core.filemode = false` or non-Unix),
/// tracked regular files preserve `fallback_file_mode`.
pub(crate) fn normalized_git_mode(
    meta: &fs::Metadata,
    fallback_file_mode: u32,
    trust_filemode: bool,
) -> Option<u32> {
    let ft = meta.file_type();
    if ft.is_symlink() {
        return Some(GIT_MODE_SYMLINK);
    }
    if !ft.is_file() {
        return None;
    }
    if !trust_filemode {
        return Some(if fallback_file_mode == GIT_MODE_EXEC {
            GIT_MODE_EXEC
        } else {
            GIT_MODE_FILE
        });
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some(if (meta.mode() & 0o111) != 0 {
            GIT_MODE_EXEC
        } else {
            GIT_MODE_FILE
        })
    }
    #[cfg(not(unix))]
    {
        Some(if fallback_file_mode == GIT_MODE_EXEC {
            GIT_MODE_EXEC
        } else {
            GIT_MODE_FILE
        })
    }
}

/// Strict stat-cache + racy-Git guard matching Git's `ie_match_stat`.
/// Returns `true` ONLY when `meta` matches all recorded `.git/index` stat fields AND the entry's
/// `mtime` is strictly older than `.git/index`'s own `mtime` (preventing same-tick racy clean hits).
pub(crate) fn index_entry_matches_stat(
    entry: &IndexEntry,
    meta: &fs::Metadata,
    index_mtime: Option<(u32, u32)>,
    trust_filemode: bool,
) -> bool {
    let Some((idx_sec, idx_nsec)) = index_mtime else {
        return false;
    };
    if entry.mtime_sec == 0 {
        return false;
    }
    // Non-racy guard: entry timestamp must be strictly older than `.git/index` mtime
    if (entry.mtime_sec, entry.mtime_nsec) >= (idx_sec, idx_nsec) {
        return false;
    }
    let Some(live_mode) = normalized_git_mode(meta, entry.mode, trust_filemode) else {
        return false;
    };
    if live_mode != entry.mode {
        return false;
    }
    let len = meta.len();
    if len > u32::MAX as u64 || (len as u32) != entry.file_size {
        return false;
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        (meta.mtime() as u32) == entry.mtime_sec
            && (meta.mtime_nsec() as u32) == entry.mtime_nsec
            && (meta.ctime() as u32) == entry.ctime_sec
            && (meta.ctime_nsec() as u32) == entry.ctime_nsec
            && (entry.ino == 0 || (meta.ino() as u32) == entry.ino)
            && (entry.dev == 0 || (meta.dev() as u32) == entry.dev)
            && (entry.uid == 0 || meta.uid() == entry.uid)
            && (entry.gid == 0 || meta.gid() == entry.gid)
    }
    #[cfg(not(unix))]
    {
        let Some((m_sec, m_nsec)) = metadata_mtime_u32(meta) else {
            return false;
        };
        m_sec == entry.mtime_sec && m_nsec == entry.mtime_nsec
    }
}

// ============================================================================
// Git Config & `.gitattributes` Filter / CRLF Equivalence Inspector
// ============================================================================

#[derive(Debug, Clone)]
pub(crate) struct RepoGitConfig {
    pub autocrlf_true: bool,
    pub eol_crlf: bool,
    pub filemode: bool,
    pub ignorecase: bool,
    pub partial_clone_or_alternates: bool,
    pub attributes_file: Option<PathBuf>,
}

impl RepoGitConfig {
    pub fn load(repo: &GitRepoPaths) -> Self {
        let mut autocrlf: Option<String> = None;
        let mut eol: Option<String> = None;
        let mut filemode: Option<bool> = None;
        let mut ignorecase: Option<bool> = None;
        let mut attributes_file: Option<PathBuf> = None;
        let mut has_promisor = false;

        let mut config_files = Vec::with_capacity(5);
        let xdg_base = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .or_else(|| std::env::var_os("USERPROFILE"))
                    .map(|h| PathBuf::from(h).join(".config"))
            });
        if let Some(global_override) = std::env::var_os("GIT_CONFIG_GLOBAL") {
            config_files.push((PathBuf::from(global_override), false));
        } else {
            if let Some(xdg) = &xdg_base {
                config_files.push((xdg.join("git/config"), false));
            }
            if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))
            {
                config_files.push((PathBuf::from(home).join(".gitconfig"), false));
            }
        }
        config_files.push((repo.common_git_dir.join("config"), true));
        if repo.git_dir != repo.common_git_dir {
            config_files.push((repo.git_dir.join("config"), true));
        }
        config_files.push((repo.git_dir.join("config.worktree"), true));

        for (cfg_path, is_repo_local) in config_files {
            let Ok(raw) = fs::read_to_string(&cfg_path) else {
                continue;
            };
            let mut section = String::new();
            for raw_line in raw.lines() {
                let line = raw_line.split(['#', ';']).next().unwrap_or("").trim();
                if line.is_empty() {
                    continue;
                }
                if let Some(sec) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
                    section = sec.trim().to_ascii_lowercase();
                    continue;
                }
                if section == "core" {
                    let Some((k, v)) = line.split_once('=') else {
                        // Bare boolean key in `[core]` like `filemode` means `true`
                        let bare = line.trim();
                        if bare.eq_ignore_ascii_case("autocrlf") {
                            autocrlf = Some("true".to_string());
                        } else if bare.eq_ignore_ascii_case("filemode") {
                            filemode = Some(true);
                        } else if bare.eq_ignore_ascii_case("ignorecase") {
                            ignorecase = Some(true);
                        }
                        continue;
                    };
                    let key = k.trim();
                    let val = v.trim().trim_matches('"');
                    if key.eq_ignore_ascii_case("autocrlf") {
                        autocrlf = Some(val.to_ascii_lowercase());
                    } else if key.eq_ignore_ascii_case("eol") {
                        eol = Some(val.to_ascii_lowercase());
                    } else if key.eq_ignore_ascii_case("filemode") {
                        filemode = parse_git_bool(val);
                    } else if key.eq_ignore_ascii_case("ignorecase") {
                        ignorecase = parse_git_bool(val);
                    } else if key.eq_ignore_ascii_case("attributesfile") && !val.is_empty() {
                        let p = expand_tilde_path(val);
                        attributes_file = Some(if is_repo_local && p.is_relative() {
                            repo.repo_top.join(p)
                        } else {
                            p
                        });
                    }
                } else if is_repo_local
                    && (section.starts_with("remote ") || section == "extensions")
                {
                    if let Some((k, v)) = line.split_once('=') {
                        let key = k.trim();
                        let val = v.trim().trim_matches('"');
                        if (key.eq_ignore_ascii_case("promisor")
                            && parse_git_bool(val) == Some(true))
                            || key.eq_ignore_ascii_case("partialclonefilter")
                            || (key.eq_ignore_ascii_case("objectformat")
                                && !val.eq_ignore_ascii_case("sha1"))
                        {
                            has_promisor = true;
                        }
                    }
                }
            }
        }

        if attributes_file.is_none() {
            if let Some(xdg) = &xdg_base {
                let candidate = xdg.join("git/attributes");
                if candidate.is_file() {
                    attributes_file = Some(candidate);
                }
            }
        }

        let has_alternates = repo
            .common_git_dir
            .join("objects/info/alternates")
            .is_file();

        Self {
            autocrlf_true: matches!(autocrlf.as_deref(), Some("true" | "yes" | "1" | "on")),
            eol_crlf: matches!(eol.as_deref(), Some("crlf")),
            filemode: filemode.unwrap_or(cfg!(unix)),
            ignorecase: ignorecase.unwrap_or(false),
            partial_clone_or_alternates: has_promisor || has_alternates,
            attributes_file,
        }
    }
}

fn parse_git_bool(val: &str) -> Option<bool> {
    if matches!(
        val.to_ascii_lowercase().as_str(),
        "true" | "yes" | "1" | "on"
    ) {
        Some(true)
    } else if matches!(
        val.to_ascii_lowercase().as_str(),
        "false" | "no" | "0" | "off"
    ) {
        Some(false)
    } else {
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EolAttr {
    Lf,
    Crlf,
}

#[derive(Clone)]
struct CompiledAttrRule {
    anchored: bool,
    matcher: GlobMatcher,
    set_filter: Option<bool>,
    set_text_norm: Option<bool>,
    set_eol: Option<Option<EolAttr>>,
}

#[derive(Clone)]
struct ScopedAttrLayer {
    dir_prefix: String,
    rules: Vec<CompiledAttrRule>,
}

/// Evaluates `.gitattributes` rules to guarantee 100% smudge/clean/CRLF fidelity.
/// Repos with standard `* text=auto eol=lf` + `*.bat text eol=crlf` stay on the 100% pure-Rust
/// fast path for normal LF source/binary files while falling back to `git` if any modified or
/// restored file hits `filter=`, `working-tree-encoding=`, `ident`, `eol=crlf`, or CRLF clean.
#[derive(Clone, Default)]
pub(crate) struct AttributeEvaluator {
    pub force_git_fallback: bool,
    global_and_root_layers: Vec<ScopedAttrLayer>,
    info_layers: Vec<ScopedAttrLayer>,
}

impl AttributeEvaluator {
    pub fn load_base(repo: &GitRepoPaths, cfg: &RepoGitConfig) -> Self {
        let mut ev = Self::default();
        if let Some(global_attr) = &cfg.attributes_file {
            ev.load_layer_file(global_attr, "", false);
        }
        let root_attr = repo.repo_top.join(".gitattributes");
        if root_attr.symlink_metadata().is_ok_and(|m| m.is_file()) {
            ev.load_layer_file(&root_attr, "", false);
        }
        let common_info = repo.common_git_dir.join("info/attributes");
        if common_info.is_file() {
            ev.load_layer_file(&common_info, "", true);
        }
        if repo.git_dir != repo.common_git_dir {
            let wt_info = repo.git_dir.join("info/attributes");
            if wt_info.is_file() {
                ev.load_layer_file(&wt_info, "", true);
            }
        }
        ev
    }

    pub fn add_subdir_gitattributes(&mut self, repo_top: &Path, dir_rel: &str) {
        let path = repo_top.join(dir_rel).join(".gitattributes");
        if path.symlink_metadata().is_ok_and(|m| m.is_file()) {
            self.load_layer_file(&path, dir_rel, false);
        }
    }

    pub fn add_in_memory_gitattributes(&mut self, dir_rel: &str, bytes: &[u8]) {
        let Ok(raw) = std::str::from_utf8(bytes) else {
            self.force_git_fallback = true;
            return;
        };
        if let Some(rules) = parse_gitattributes_str(raw, &mut self.force_git_fallback) {
            if !rules.is_empty() {
                self.global_and_root_layers.push(ScopedAttrLayer {
                    dir_prefix: dir_rel.to_string(),
                    rules,
                });
            }
        }
    }

    fn load_layer_file(&mut self, path: &Path, dir_prefix: &str, is_info: bool) {
        let Ok(raw) = fs::read_to_string(path) else {
            return;
        };
        if let Some(rules) = parse_gitattributes_str(&raw, &mut self.force_git_fallback) {
            if !rules.is_empty() {
                let layer = ScopedAttrLayer {
                    dir_prefix: dir_prefix.to_string(),
                    rules,
                };
                if is_info {
                    self.info_layers.push(layer);
                } else {
                    self.global_and_root_layers.push(layer);
                }
            }
        }
    }

    fn evaluate_path(&self, rel_path: &str) -> (bool, bool, Option<EolAttr>) {
        let basename = rel_path.rsplit('/').next().unwrap_or(rel_path);
        let mut has_filter = false;
        let mut text_norm = false;
        let mut eol: Option<EolAttr> = None;

        for layer in self
            .global_and_root_layers
            .iter()
            .chain(self.info_layers.iter())
        {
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
            for rule in &layer.rules {
                let matched = if rule.anchored {
                    rule.matcher.is_match(rel_to_layer)
                } else {
                    rule.matcher.is_match(basename)
                };
                if matched {
                    if let Some(f) = rule.set_filter {
                        has_filter = f;
                    }
                    if let Some(t) = rule.set_text_norm {
                        text_norm = t;
                    }
                    if let Some(e) = rule.set_eol {
                        eol = e;
                    }
                }
            }
        }
        (has_filter, text_norm, eol)
    }

    /// Returns `true` if staging `rel_path` with `disk_bytes` requires Git's clean/filter pipeline.
    pub fn needs_checkin_git_fallback(&self, rel_path: &str, disk_bytes: &[u8]) -> bool {
        if self.force_git_fallback {
            return true;
        }
        if self.global_and_root_layers.is_empty() && self.info_layers.is_empty() {
            return false;
        }
        let (has_filter, text_norm, eol) = self.evaluate_path(rel_path);
        if has_filter || eol == Some(EolAttr::Crlf) {
            return true;
        }
        text_norm && memchr::memchr(b'\r', disk_bytes).is_some()
    }

    /// Returns `true` if writing `rel_path` to disk requires Git's smudge/CRLF checkout pipeline.
    pub fn needs_checkout_git_fallback(&self, rel_path: &str) -> bool {
        if self.force_git_fallback {
            return true;
        }
        if self.global_and_root_layers.is_empty() && self.info_layers.is_empty() {
            return false;
        }
        let (has_filter, text_norm, eol) = self.evaluate_path(rel_path);
        if has_filter || eol == Some(EolAttr::Crlf) {
            return true;
        }
        // On Windows, native `text` without explicit `eol=lf` writes CRLF on checkout
        cfg!(windows) && text_norm && eol != Some(EolAttr::Lf)
    }
}

fn parse_gitattributes_str(
    raw: &str,
    force_git_fallback: &mut bool,
) -> Option<Vec<CompiledAttrRule>> {
    let mut rules = Vec::new();
    for raw_line in raw.lines() {
        let line = strip_trailing_unescaped_spaces(raw_line.strip_suffix('\r').unwrap_or(raw_line))
            .trim_start();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with("[attr]") || line.starts_with('"') {
            *force_git_fallback = true;
            return None;
        }
        let mut parts = line.split_ascii_whitespace();
        let mut pat = parts.next()?;
        if has_unescaped_trailing_slash(pat) {
            continue;
        }
        let anchored = pat.contains('/');
        if let Some(rest) = pat.strip_prefix('/') {
            pat = rest;
        }
        if pat.is_empty() {
            continue;
        }

        let mut set_filter: Option<bool> = None;
        let mut set_text_norm: Option<bool> = None;
        let mut set_eol: Option<Option<EolAttr>> = None;

        for attr in parts {
            let lower = attr.to_ascii_lowercase();
            match lower.as_str() {
                "binary" | "-text" | "!text" | "-crlf" | "!crlf" => {
                    set_text_norm = Some(false);
                    set_eol = Some(None);
                }
                "text" | "text=auto" | "crlf" => {
                    set_text_norm = Some(true);
                }
                "crlf=input" | "eol=lf" => {
                    set_text_norm = Some(true);
                    set_eol = Some(Some(EolAttr::Lf));
                }
                "eol=crlf" => {
                    set_text_norm = Some(true);
                    set_eol = Some(Some(EolAttr::Crlf));
                }
                "-eol" | "!eol" => {
                    set_eol = Some(None);
                }
                "ident" => {
                    set_filter = Some(true);
                }
                "-ident"
                | "!ident"
                | "-filter"
                | "!filter"
                | "-working-tree-encoding"
                | "!working-tree-encoding" => {
                    if set_filter.is_none() {
                        set_filter = Some(false);
                    }
                }
                _ if lower.starts_with("filter=")
                    || lower.starts_with("working-tree-encoding=") =>
                {
                    set_filter = Some(true);
                }
                _ => {}
            }
        }

        if set_filter.is_none() && set_text_norm.is_none() && set_eol.is_none() {
            continue;
        }
        let Some(matcher) = build_git_wildmatch_glob(pat) else {
            *force_git_fallback = true;
            return None;
        };
        rules.push(CompiledAttrRule {
            anchored,
            matcher,
            set_filter,
            set_text_norm,
            set_eol,
        });
    }
    Some(rules)
}
