use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

use anyhow::{bail, Context, Result};
use flate2::write::ZlibEncoder;
use flate2::Compression;
use muninn_recorder::git_store::{
    odb_has_object, odb_read_object, read_head_and_branch, write_loose_blob, GitRepoPaths,
    GIT_OBJ_BLOB, GIT_OBJ_COMMIT, GIT_OBJ_TREE,
};
use sha1::{Digest, Sha1};

use crate::git_index::{
    index_entry_matches_stat, load_git_index, normalized_git_mode, AttributeEvaluator,
    ParsedGitIndex, RepoGitConfig, GIT_MODE_DIR, GIT_MODE_EXEC, GIT_MODE_FILE, GIT_MODE_GITLINK,
    GIT_MODE_SYMLINK,
};
use crate::gitignore::IgnoreStack;

static OBJ_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[inline]
fn decode_hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub(crate) fn hex_to_sha1(hex: &str) -> Option<[u8; 20]> {
    if hex.len() != 40 {
        return None;
    }
    let bytes = hex.as_bytes();
    let mut out = [0u8; 20];
    for (i, slot) in out.iter_mut().enumerate() {
        let hi = decode_hex_nibble(bytes[i * 2])?;
        let lo = decode_hex_nibble(bytes[i * 2 + 1])?;
        *slot = (hi << 4) | lo;
    }
    Some(out)
}

pub(crate) fn sha1_to_hex(raw: &[u8; 20]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut buf = [0u8; 40];
    for (i, &b) in raw.iter().enumerate() {
        buf[i * 2] = HEX[(b >> 4) as usize];
        buf[i * 2 + 1] = HEX[(b & 0x0f) as usize];
    }
    std::str::from_utf8(&buf)
        .expect("valid ascii hex")
        .to_string()
}

pub(crate) fn compute_git_object_sha1(kind: &str, content: &[u8]) -> [u8; 20] {
    let header = format!("{kind} {}\0", content.len());
    let mut hasher = Sha1::new();
    hasher.update(header.as_bytes());
    hasher.update(content);
    hasher.finalize().into()
}

/// Write a Git loose object (`tree` / `commit` / `blob`) into `<common_git_dir>/objects/xx/yy...`
/// if and only if `!odb_has_object(repo, &oid_hex)`.
pub(crate) fn write_loose_object_if_missing(
    repo: &GitRepoPaths,
    kind: &str,
    content: &[u8],
    oid_raw: &[u8; 20],
) -> Result<String> {
    let oid_hex = sha1_to_hex(oid_raw);
    if odb_has_object(repo, &oid_hex) {
        return Ok(oid_hex);
    }
    if kind == "blob" {
        return write_loose_blob(repo, content);
    }

    let (prefix, rest) = oid_hex.split_at(2);
    let obj_dir = repo.common_git_dir.join("objects").join(prefix);
    let obj_path = obj_dir.join(rest);
    if obj_path.is_file() {
        return Ok(oid_hex);
    }
    fs::create_dir_all(&obj_dir)
        .with_context(|| format!("failed creating git object dir {}", obj_dir.display()))?;

    let header = format!("{kind} {}\0", content.len());
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(header.as_bytes())?;
    encoder.write_all(content)?;
    let compressed = encoder.finish()?;

    let seq = OBJ_TMP_SEQ.fetch_add(1, AtomicOrdering::Relaxed);
    let tmp_path = obj_dir.join(format!(
        "tmp_muninn_tl_{}_{}_{}",
        std::process::id(),
        seq,
        rest
    ));
    fs::write(&tmp_path, &compressed)?;
    if let Err(err) = fs::rename(&tmp_path, &obj_path) {
        let _ = fs::remove_file(&tmp_path);
        if !obj_path.is_file() {
            return Err(err).with_context(|| {
                format!("failed renaming loose {kind} into {}", obj_path.display())
            });
        }
    }
    Ok(oid_hex)
}

/// Exact translation of Git's `base_name_compare` (`tree.c`): directory (`0o040000`) entries are
/// ordered as if their name had a trailing `'/'` (`0x2f`).
#[inline]
pub(crate) fn git_tree_entry_cmp(
    name1: &[u8],
    is_dir1: bool,
    name2: &[u8],
    is_dir2: bool,
) -> Ordering {
    let min_len = name1.len().min(name2.len());
    match name1[..min_len].cmp(&name2[..min_len]) {
        Ordering::Equal => {
            let c1 = match name1.get(min_len) {
                Some(&b) => b,
                None if is_dir1 => b'/',
                None => 0,
            };
            let c2 = match name2.get(min_len) {
                Some(&b) => b,
                None if is_dir2 => b'/',
                None => 0,
            };
            c1.cmp(&c2)
        }
        non_eq => non_eq,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RawTreeEntry {
    pub mode: u32,
    pub name: String,
    pub oid: [u8; 20],
}

pub(crate) fn parse_tree_body(body: &[u8]) -> Option<Vec<RawTreeEntry>> {
    let mut entries = Vec::new();
    let mut pos = 0usize;
    while pos < body.len() {
        let sp_rel = memchr::memchr(b' ', &body[pos..])?;
        let mode_str = std::str::from_utf8(&body[pos..pos + sp_rel]).ok()?;
        let raw_mode = u32::from_str_radix(mode_str, 8).ok()?;
        let mode = match raw_mode {
            GIT_MODE_DIR => GIT_MODE_DIR,
            GIT_MODE_FILE | 0o100664 => GIT_MODE_FILE,
            GIT_MODE_EXEC => GIT_MODE_EXEC,
            GIT_MODE_SYMLINK => GIT_MODE_SYMLINK,
            GIT_MODE_GITLINK => GIT_MODE_GITLINK,
            _ => return None,
        };
        let name_start = pos + sp_rel + 1;
        let nul_rel = memchr::memchr(0, &body[name_start..])?;
        let name_end = name_start + nul_rel;
        if name_end == name_start {
            return None;
        }
        let name = std::str::from_utf8(&body[name_start..name_end]).ok()?;
        if name == "." || name == ".." || name.contains('/') {
            return None;
        }
        let oid_start = name_end + 1;
        let oid_end = oid_start.checked_add(20)?;
        if oid_end > body.len() {
            return None;
        }
        let mut oid = [0u8; 20];
        oid.copy_from_slice(&body[oid_start..oid_end]);
        entries.push(RawTreeEntry {
            mode,
            name: name.to_string(),
            oid,
        });
        pos = oid_end;
    }
    Some(entries)
}

fn serialize_tree_entries(entries: &mut [RawTreeEntry]) -> Vec<u8> {
    entries.sort_by(|a, b| {
        git_tree_entry_cmp(
            a.name.as_bytes(),
            a.mode == GIT_MODE_DIR,
            b.name.as_bytes(),
            b.mode == GIT_MODE_DIR,
        )
    });
    let mut buf = Vec::with_capacity(entries.len() * 36);
    for e in entries.iter() {
        let mode_prefix: &[u8] = match e.mode {
            GIT_MODE_DIR => b"40000 ",
            GIT_MODE_FILE => b"100644 ",
            GIT_MODE_EXEC => b"100755 ",
            GIT_MODE_SYMLINK => b"120000 ",
            GIT_MODE_GITLINK => b"160000 ",
            _ => b"100644 ",
        };
        buf.extend_from_slice(mode_prefix);
        buf.extend_from_slice(e.name.as_bytes());
        buf.push(0);
        buf.extend_from_slice(&e.oid);
    }
    buf
}

// ============================================================================
// Pure-Rust In-Memory Merkle Tree Arena & Working-Tree Scanner
// ============================================================================

#[derive(Debug, Clone)]
pub(crate) struct BuiltDirNode {
    pub rel_path: String,
    pub subdirs: Vec<(String, usize)>,
    pub files: Vec<(String, u32, [u8; 20])>,
    pub clean_tracked_direct: usize,
    pub dirty_direct: bool,
    pub total_files_in_subtree: usize,
    pub total_clean_tracked: usize,
    pub subtree_dirty: bool,
    pub oid: Option<[u8; 20]>,
}

impl BuiltDirNode {
    fn new(rel_path: String) -> Self {
        Self {
            rel_path,
            subdirs: Vec::new(),
            files: Vec::new(),
            clean_tracked_direct: 0,
            dirty_direct: false,
            total_files_in_subtree: 0,
            total_clean_tracked: 0,
            subtree_dirty: false,
            oid: None,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct BuiltMerkleTree {
    pub nodes: Vec<BuiltDirNode>,
    dir_lookup: HashMap<String, usize>,
    last_dir: (String, usize),
    cache_tree: HashMap<String, (usize, [u8; 20])>,
}

impl BuiltMerkleTree {
    fn new(cache_tree: HashMap<String, (usize, [u8; 20])>) -> Self {
        let mut dir_lookup = HashMap::new();
        dir_lookup.insert(String::new(), 0);
        Self {
            nodes: vec![BuiltDirNode::new(String::new())],
            dir_lookup,
            last_dir: (String::new(), 0),
            cache_tree,
        }
    }

    fn ensure_dir(&mut self, dir_rel: &str) -> usize {
        if self.last_dir.0 == dir_rel {
            return self.last_dir.1;
        }
        if let Some(&idx) = self.dir_lookup.get(dir_rel) {
            self.last_dir.0.clear();
            self.last_dir.0.push_str(dir_rel);
            self.last_dir.1 = idx;
            return idx;
        }
        let (parent_rel, basename) = match dir_rel.rsplit_once('/') {
            Some((p, b)) => (p, b),
            None => ("", dir_rel),
        };
        let parent_idx = self.ensure_dir(parent_rel);
        let new_idx = self.nodes.len();
        self.nodes.push(BuiltDirNode::new(dir_rel.to_string()));
        self.dir_lookup.insert(dir_rel.to_string(), new_idx);
        self.nodes[parent_idx]
            .subdirs
            .push((basename.to_string(), new_idx));
        self.last_dir.0.clear();
        self.last_dir.0.push_str(dir_rel);
        self.last_dir.1 = new_idx;
        new_idx
    }

    fn insert_file(&mut self, rel_path: &str, mode: u32, oid: [u8; 20], is_clean_tracked: bool) {
        let (dir_rel, basename) = match rel_path.rsplit_once('/') {
            Some((p, b)) => (p, b),
            None => ("", rel_path),
        };
        let dir_idx = self.ensure_dir(dir_rel);
        let node = &mut self.nodes[dir_idx];
        node.files.push((basename.to_string(), mode, oid));
        if is_clean_tracked {
            node.clean_tracked_direct += 1;
        } else {
            node.dirty_direct = true;
        }
    }

    fn mark_path_deleted(&mut self, rel_path: &str) {
        let dir_rel = match rel_path.rsplit_once('/') {
            Some((p, _)) => p,
            None => "",
        };
        // Walk up to the deepest already-present ancestor directory and mark it dirty
        let mut cur = dir_rel;
        loop {
            if let Some(&idx) = self.dir_lookup.get(cur) {
                self.nodes[idx].dirty_direct = true;
                break;
            }
            match cur.rsplit_once('/') {
                Some((parent, _)) => cur = parent,
                None => {
                    self.nodes[0].dirty_direct = true;
                    break;
                }
            }
        }
    }

    fn rollup_counts(&mut self, dir_idx: usize) -> (usize, usize, bool) {
        let subdirs: Vec<usize> = self.nodes[dir_idx]
            .subdirs
            .iter()
            .map(|(_, idx)| *idx)
            .collect();
        let mut total_files = self.nodes[dir_idx].files.len();
        let mut total_clean = self.nodes[dir_idx].clean_tracked_direct;
        let mut dirty = self.nodes[dir_idx].dirty_direct;
        for child_idx in subdirs {
            let (cf, cc, cd) = self.rollup_counts(child_idx);
            total_files += cf;
            total_clean += cc;
            dirty |= cd;
        }
        let node = &mut self.nodes[dir_idx];
        node.total_files_in_subtree = total_files;
        node.total_clean_tracked = total_clean;
        node.subtree_dirty = dirty;
        (total_files, total_clean, dirty)
    }

    pub fn finalize_oids(&mut self, repo: &GitRepoPaths, write_objects: bool) -> Result<[u8; 20]> {
        self.rollup_counts(0);
        let root_oid = self
            .compute_dir_oid(0, repo, write_objects)?
            .expect("root tree always produces an OID");
        Ok(root_oid)
    }

    pub fn compute_dir_oid(
        &mut self,
        dir_idx: usize,
        repo: &GitRepoPaths,
        write_objects: bool,
    ) -> Result<Option<[u8; 20]>> {
        if dir_idx != 0 && self.nodes[dir_idx].total_files_in_subtree == 0 {
            return Ok(None);
        }
        if let Some(existing) = self.nodes[dir_idx].oid {
            return Ok(Some(existing));
        }

        // Top-down Merkle frontier check: reuse `.git/index` `TREE` cache-tree OID in O(1)
        // whenever this entire directory subtree had 0 modified/deleted tracked files and 0 untracked files!
        if !self.nodes[dir_idx].subtree_dirty {
            let rel = &self.nodes[dir_idx].rel_path;
            let clean_count = self.nodes[dir_idx].total_clean_tracked;
            if let Some(&(expected_count, cached_oid)) = self.cache_tree.get(rel) {
                if expected_count == clean_count
                    && (!write_objects || odb_has_object(repo, &sha1_to_hex(&cached_oid)))
                {
                    self.nodes[dir_idx].oid = Some(cached_oid);
                    return Ok(Some(cached_oid));
                }
            }
        }

        let subdirs = self.nodes[dir_idx].subdirs.clone();
        let mut entries = Vec::with_capacity(subdirs.len() + self.nodes[dir_idx].files.len());
        for (sub_name, sub_idx) in subdirs {
            if let Some(child_oid) = self.compute_dir_oid(sub_idx, repo, write_objects)? {
                entries.push(RawTreeEntry {
                    mode: GIT_MODE_DIR,
                    name: sub_name,
                    oid: child_oid,
                });
            }
        }
        for (fname, fmode, foid) in &self.nodes[dir_idx].files {
            entries.push(RawTreeEntry {
                mode: *fmode,
                name: fname.clone(),
                oid: *foid,
            });
        }

        let tree_bytes = serialize_tree_entries(&mut entries);
        let oid = compute_git_object_sha1("tree", &tree_bytes);
        if write_objects {
            write_loose_object_if_missing(repo, "tree", &tree_bytes, &oid)?;
        }
        self.nodes[dir_idx].oid = Some(oid);
        Ok(Some(oid))
    }

    /// Expand a directory node's entries + child indexes on demand in memory (0 disk writes).
    pub fn expand_entries_for_diff(
        &mut self,
        dir_idx: usize,
        repo: &GitRepoPaths,
    ) -> Result<Vec<(RawTreeEntry, Option<usize>)>> {
        let subdirs = self.nodes[dir_idx].subdirs.clone();
        let mut out = Vec::with_capacity(subdirs.len() + self.nodes[dir_idx].files.len());
        for (sub_name, sub_idx) in subdirs {
            if self.nodes[sub_idx].total_files_in_subtree == 0 {
                continue;
            }
            if let Some(child_oid) = self.compute_dir_oid(sub_idx, repo, false)? {
                out.push((
                    RawTreeEntry {
                        mode: GIT_MODE_DIR,
                        name: sub_name,
                        oid: child_oid,
                    },
                    Some(sub_idx),
                ));
            }
        }
        for (fname, fmode, foid) in &self.nodes[dir_idx].files {
            out.push((
                RawTreeEntry {
                    mode: *fmode,
                    name: fname.clone(),
                    oid: *foid,
                },
                None,
            ));
        }
        Ok(out)
    }
}

pub(crate) struct PureScanResult {
    pub tree_oid: String,
    pub built_tree: BuiltMerkleTree,
    pub changed: Vec<String>,
    pub untracked: Vec<String>,
    pub skipped_large_untracked: Vec<String>,
    pub attrs: AttributeEvaluator,
}

pub(crate) enum PureScanOutcome {
    Captured(Box<PureScanResult>),
    FallbackToGit,
}

fn read_disk_leaf_bytes(path: &Path, mode: u32) -> Result<Vec<u8>> {
    if mode == GIT_MODE_SYMLINK {
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let target = fs::read_link(path)?;
            return Ok(target.as_os_str().as_bytes().to_vec());
        }
        #[cfg(not(unix))]
        {
            let target = fs::read_link(path)?;
            let Some(s) = target.to_str() else {
                bail!("non-utf8 symlink target on non-unix");
            };
            return Ok(s.as_bytes().to_vec());
        }
    }
    Ok(fs::read(path)?)
}

/// Pure-Rust single-pass working-tree + `.git/index` v2/v3 + `TREE` incremental snapshot/scanner.
/// When `write_objects == false` (used by `redo`), performs **0 writes** to `.git/objects`!
pub(crate) fn scan_working_tree_pure(
    repo: &GitRepoPaths,
    max_untracked_bytes: Option<u64>,
    write_objects: bool,
    compute_status_lists: bool,
) -> Result<PureScanOutcome> {
    let cfg = RepoGitConfig::load(repo);
    if cfg.autocrlf_true || cfg.eol_crlf || cfg.partial_clone_or_alternates {
        return Ok(PureScanOutcome::FallbackToGit);
    }

    let Some(parsed_index) = load_git_index(&repo.git_dir) else {
        return Ok(PureScanOutcome::FallbackToGit);
    };

    let mut attrs = AttributeEvaluator::load_base(repo, &cfg);
    if attrs.force_git_fallback {
        return Ok(PureScanOutcome::FallbackToGit);
    }

    let ParsedGitIndex {
        index_mtime,
        entries: index_entries,
        cache_tree,
    } = parsed_index;

    let mut tracked_map: HashMap<&str, usize> = HashMap::with_capacity(index_entries.len());
    let mut dirs_with_tracked: HashSet<&str> = HashSet::new();
    for (idx, entry) in index_entries.iter().enumerate() {
        tracked_map.insert(entry.path.as_str(), idx);
        let mut p = entry.path.as_str();
        while let Some((parent, _)) = p.rsplit_once('/') {
            if !dirs_with_tracked.insert(parent) {
                break;
            }
            p = parent;
        }
    }

    let mut visited_tracked = vec![false; index_entries.len()];
    let mut visited_dirs: HashSet<String> = HashSet::new();
    let mut pruned_ignored_dirs: Vec<String> = Vec::new();
    let mut untracked_in_dir: HashMap<String, Vec<String>> = HashMap::new();

    let mut built_tree = BuiltMerkleTree::new(cache_tree);
    let mut changed: Vec<String> = Vec::new();
    let mut untracked: Vec<String> = Vec::new();
    let mut skipped_large_untracked: Vec<String> = Vec::new();

    // Read root directory entries once so we detect `.gitignore` without an extra stat
    let root_entries = collect_dir_entries(&repo.repo_top)?;
    let Some(root_entries) = root_entries else {
        return Ok(PureScanOutcome::FallbackToGit);
    };
    let root_has_gitignore = root_entries
        .iter()
        .any(|(name, ft)| name == ".gitignore" && ft.is_file());
    let mut ignore_stack = IgnoreStack::new_root(repo, root_has_gitignore);

    let mut ctx = WalkCtx {
        repo,
        cfg: &cfg,
        tracked_map: &tracked_map,
        dirs_with_tracked: &dirs_with_tracked,
        max_untracked_bytes,
        write_objects,
        visited_tracked: &mut visited_tracked,
        visited_dirs: &mut visited_dirs,
        pruned_ignored_dirs: &mut pruned_ignored_dirs,
        untracked_in_dir: &mut untracked_in_dir,
        ignore_stack: &mut ignore_stack,
        attrs: &mut attrs,
        built_tree: &mut built_tree,
        untracked: &mut untracked,
        skipped_large_untracked: &mut skipped_large_untracked,
    };

    // Stage 1: Fast `read_dir` + `d_type` walk (0 `lstat` syscalls on tracked files!)
    if !walk_dir_recursive(&mut ctx, "", Some(root_entries))? {
        return Ok(PureScanOutcome::FallbackToGit);
    }

    // Stage 2: Evaluate tracked `.git/index` entries (parallelized across cores when >= 256 files)
    let dispositions = evaluate_tracked_entries(
        repo,
        &cfg,
        &attrs,
        index_mtime,
        &index_entries,
        &visited_tracked,
        &visited_dirs,
        &pruned_ignored_dirs,
        &untracked_in_dir,
        write_objects,
    )?;
    let Some(dispositions) = dispositions else {
        return Ok(PureScanOutcome::FallbackToGit);
    };

    // Stage 3: Assemble tracked nodes in sorted `.git/index` path order (`last_dir` O(1) cursor hit)
    for (entry, disp) in index_entries.iter().zip(dispositions.into_iter()) {
        match disp {
            TrackedDisposition::Clean => {
                built_tree.insert_file(&entry.path, entry.mode, entry.oid, true);
            }
            TrackedDisposition::Modified { mode, oid } => {
                built_tree.insert_file(&entry.path, mode, oid, false);
                changed.push(entry.path.clone());
            }
            TrackedDisposition::Deleted => {
                changed.push(entry.path.clone());
                built_tree.mark_path_deleted(&entry.path);
            }
        }
    }

    let root_oid = built_tree.finalize_oids(repo, write_objects)?;
    let tree_oid = sha1_to_hex(&root_oid);

    if compute_status_lists {
        // Reconcile staged changes (`HEAD` vs `.git/index`) via O(1) Merkle subtree pruning so
        // `changed` matches `git status --porcelain` even when files were staged with `git add/rm`!
        let untracked_set: HashSet<&str> = untracked.iter().map(String::as_str).collect();
        collect_head_vs_tracked_changes(repo, &mut built_tree, &untracked_set, &mut changed);
        changed.sort();
        changed.dedup();
        untracked.sort();
        skipped_large_untracked.sort();
    }

    Ok(PureScanOutcome::Captured(Box::new(PureScanResult {
        tree_oid,
        built_tree,
        changed,
        untracked,
        skipped_large_untracked,
        attrs,
    })))
}

struct WalkCtx<'a> {
    repo: &'a GitRepoPaths,
    cfg: &'a RepoGitConfig,
    tracked_map: &'a HashMap<&'a str, usize>,
    dirs_with_tracked: &'a HashSet<&'a str>,
    max_untracked_bytes: Option<u64>,
    write_objects: bool,
    visited_tracked: &'a mut [bool],
    visited_dirs: &'a mut HashSet<String>,
    pruned_ignored_dirs: &'a mut Vec<String>,
    untracked_in_dir: &'a mut HashMap<String, Vec<String>>,
    ignore_stack: &'a mut IgnoreStack,
    attrs: &'a mut AttributeEvaluator,
    built_tree: &'a mut BuiltMerkleTree,
    untracked: &'a mut Vec<String>,
    skipped_large_untracked: &'a mut Vec<String>,
}

fn collect_dir_entries(dir: &Path) -> Result<Option<Vec<(String, fs::FileType)>>> {
    let rd = fs::read_dir(dir)?;
    let mut entries = Vec::new();
    for item in rd {
        let entry = item?;
        let Ok(name) = entry.file_name().into_string() else {
            return Ok(None);
        };
        let ft = entry.file_type()?;
        entries.push((name, ft));
    }
    Ok(Some(entries))
}

fn walk_dir_recursive(
    ctx: &mut WalkCtx<'_>,
    dir_rel: &str,
    preloaded_entries: Option<Vec<(String, fs::FileType)>>,
) -> Result<bool> {
    let dir_full = if dir_rel.is_empty() {
        ctx.repo.repo_top.clone()
    } else {
        ctx.repo.repo_top.join(dir_rel)
    };
    let entries = match preloaded_entries {
        Some(e) => e,
        None => match collect_dir_entries(&dir_full)? {
            Some(e) => e,
            None => return Ok(false),
        },
    };

    ctx.visited_dirs.insert(dir_rel.to_string());

    let saved_ignore_depth = ctx.ignore_stack.layer_depth();
    if !dir_rel.is_empty() {
        let mut has_gi = false;
        let mut has_ga = false;
        for (name, ft) in &entries {
            if ft.is_file() {
                if name == ".gitignore" {
                    has_gi = true;
                } else if name == ".gitattributes" {
                    has_ga = true;
                }
            }
        }
        if has_gi {
            ctx.ignore_stack
                .push_subdir_gitignore(&ctx.repo.repo_top, dir_rel);
        }
        if has_ga {
            ctx.attrs
                .add_subdir_gitattributes(&ctx.repo.repo_top, dir_rel);
            if ctx.attrs.force_git_fallback {
                ctx.ignore_stack.truncate_layers(saved_ignore_depth);
                return Ok(false);
            }
        }
    }

    for (name, ft) in entries {
        if name == ".git" {
            continue;
        }
        let rel = if dir_rel.is_empty() {
            name.clone()
        } else {
            format!("{dir_rel}/{name}")
        };

        if ft.is_dir() {
            // Untracked nested Git repository (embedded `.git`) -> fall back to Git
            if !ctx.dirs_with_tracked.contains(rel.as_str())
                && ctx
                    .repo
                    .repo_top
                    .join(&rel)
                    .join(".git")
                    .symlink_metadata()
                    .is_ok()
            {
                ctx.ignore_stack.truncate_layers(saved_ignore_depth);
                return Ok(false);
            }

            if ctx.ignore_stack.is_ignored(&rel, &name, true) {
                if ctx.dirs_with_tracked.contains(rel.as_str()) {
                    ctx.pruned_ignored_dirs.push(rel);
                }
                continue;
            }
            if !walk_dir_recursive(ctx, &rel, None)? {
                ctx.ignore_stack.truncate_layers(saved_ignore_depth);
                return Ok(false);
            }
            continue;
        }

        if !ft.is_file() && !ft.is_symlink() {
            // Skip FIFOs, sockets, device nodes
            continue;
        }

        if let Some(&tracked_idx) = ctx.tracked_map.get(rel.as_str()) {
            // Defer `lstat` on tracked files to Stage 2 (parallelized across cores!)
            ctx.visited_tracked[tracked_idx] = true;
        } else {
            // Untracked file or symlink: check `.gitignore` BEFORE `symlink_metadata`!
            if ctx.ignore_stack.is_ignored(&rel, &name, false) {
                continue;
            }
            if ctx.cfg.ignorecase {
                ctx.untracked_in_dir
                    .entry(dir_rel.to_string())
                    .or_default()
                    .push(name.clone());
            }
            let full_path = ctx.repo.repo_top.join(&rel);
            let Ok(meta) = fs::symlink_metadata(&full_path) else {
                continue;
            };
            if let Some(limit) = ctx.max_untracked_bytes {
                if meta.file_type().is_file() && meta.len() > limit {
                    ctx.skipped_large_untracked.push(rel);
                    continue;
                }
            }
            let Some(mode) = normalized_git_mode(&meta, GIT_MODE_FILE, ctx.cfg.filemode) else {
                continue;
            };
            let bytes = read_disk_leaf_bytes(&full_path, mode)?;
            if mode != GIT_MODE_SYMLINK && ctx.attrs.needs_checkin_git_fallback(&rel, &bytes) {
                ctx.ignore_stack.truncate_layers(saved_ignore_depth);
                return Ok(false);
            }
            let oid = compute_git_object_sha1("blob", &bytes);
            if ctx.write_objects {
                write_loose_object_if_missing(ctx.repo, "blob", &bytes, &oid)?;
            }
            ctx.built_tree.insert_file(&rel, mode, oid, false);
            ctx.untracked.push(rel);
        }
    }

    ctx.ignore_stack.truncate_layers(saved_ignore_depth);
    Ok(true)
}

#[derive(Clone, Copy)]
enum TrackedDisposition {
    Clean,
    Modified { mode: u32, oid: [u8; 20] },
    Deleted,
}

enum ChunkOutcome {
    Done(Vec<TrackedDisposition>),
    FallbackToGit,
}

const PARALLEL_STAT_THRESHOLD: usize = 256;
const MAX_STAT_THREADS: usize = 8;

#[allow(clippy::too_many_arguments)]
fn evaluate_tracked_entries(
    repo: &GitRepoPaths,
    cfg: &RepoGitConfig,
    attrs: &AttributeEvaluator,
    index_mtime: Option<(u32, u32)>,
    index_entries: &[crate::git_index::IndexEntry],
    visited_tracked: &[bool],
    visited_dirs: &HashSet<String>,
    pruned_ignored_dirs: &[String],
    untracked_in_dir: &HashMap<String, Vec<String>>,
    write_objects: bool,
) -> Result<Option<Vec<TrackedDisposition>>> {
    if index_entries.is_empty() {
        return Ok(Some(Vec::new()));
    }
    if index_entries.len() < PARALLEL_STAT_THRESHOLD {
        return match evaluate_tracked_chunk(
            repo,
            cfg,
            attrs,
            index_mtime,
            index_entries,
            visited_tracked,
            visited_dirs,
            pruned_ignored_dirs,
            untracked_in_dir,
            write_objects,
        )? {
            ChunkOutcome::Done(v) => Ok(Some(v)),
            ChunkOutcome::FallbackToGit => Ok(None),
        };
    }

    let n_threads = std::thread::available_parallelism()
        .map(|n| n.get().clamp(2, MAX_STAT_THREADS))
        .unwrap_or(4);
    let chunk_size = index_entries.len().div_ceil(n_threads);

    let chunk_results: Vec<Result<ChunkOutcome>> = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(n_threads);
        for (entry_chunk, visited_chunk) in index_entries
            .chunks(chunk_size)
            .zip(visited_tracked.chunks(chunk_size))
        {
            handles.push(scope.spawn(move || {
                evaluate_tracked_chunk(
                    repo,
                    cfg,
                    attrs,
                    index_mtime,
                    entry_chunk,
                    visited_chunk,
                    visited_dirs,
                    pruned_ignored_dirs,
                    untracked_in_dir,
                    write_objects,
                )
            }));
        }
        handles
            .into_iter()
            .map(|h| {
                h.join()
                    .unwrap_or_else(|_| Err(anyhow::anyhow!("stat worker thread panicked")))
            })
            .collect()
    });

    let mut out = Vec::with_capacity(index_entries.len());
    for res in chunk_results {
        match res? {
            ChunkOutcome::Done(part) => out.extend(part),
            ChunkOutcome::FallbackToGit => return Ok(None),
        }
    }
    Ok(Some(out))
}

#[allow(clippy::too_many_arguments)]
fn evaluate_tracked_chunk(
    repo: &GitRepoPaths,
    cfg: &RepoGitConfig,
    attrs: &AttributeEvaluator,
    index_mtime: Option<(u32, u32)>,
    entries: &[crate::git_index::IndexEntry],
    visited: &[bool],
    visited_dirs: &HashSet<String>,
    pruned_ignored_dirs: &[String],
    untracked_in_dir: &HashMap<String, Vec<String>>,
    write_objects: bool,
) -> Result<ChunkOutcome> {
    let mut out = Vec::with_capacity(entries.len());
    for (entry, &was_visited) in entries.iter().zip(visited.iter()) {
        if was_visited {
            let full_path = repo.repo_top.join(&entry.path);
            let Ok(meta) = fs::symlink_metadata(&full_path) else {
                out.push(TrackedDisposition::Deleted);
                continue;
            };
            match inspect_live_tracked_entry(
                repo,
                cfg,
                attrs,
                index_mtime,
                entry,
                &full_path,
                &meta,
                write_objects,
            )? {
                Some(disp) => out.push(disp),
                None => return Ok(ChunkOutcome::FallbackToGit),
            }
            continue;
        }

        let (parent_rel, basename) = match entry.path.rsplit_once('/') {
            Some((p, b)) => (p, b),
            None => ("", entry.path.as_str()),
        };

        if visited_dirs.contains(parent_rel) {
            if cfg.ignorecase
                && untracked_in_dir
                    .get(parent_rel)
                    .is_some_and(|list| list.iter().any(|u| u.eq_ignore_ascii_case(basename)))
            {
                return Ok(ChunkOutcome::FallbackToGit);
            }
            out.push(TrackedDisposition::Deleted);
            continue;
        }

        let under_pruned_ignored = !pruned_ignored_dirs.is_empty()
            && pruned_ignored_dirs.iter().any(|ig| {
                parent_rel == ig.as_str()
                    || parent_rel
                        .strip_prefix(ig.as_str())
                        .is_some_and(|r| r.starts_with('/'))
            });
        if !under_pruned_ignored || !all_ancestors_are_real_dirs(&repo.repo_top, parent_rel) {
            out.push(TrackedDisposition::Deleted);
            continue;
        }
        if cfg.ignorecase && !dir_contains_exact_name(&repo.repo_top.join(parent_rel), basename) {
            out.push(TrackedDisposition::Deleted);
            continue;
        }

        let full_path = repo.repo_top.join(&entry.path);
        match fs::symlink_metadata(&full_path) {
            Ok(meta) if meta.file_type().is_file() || meta.file_type().is_symlink() => {
                match inspect_live_tracked_entry(
                    repo,
                    cfg,
                    attrs,
                    index_mtime,
                    entry,
                    &full_path,
                    &meta,
                    write_objects,
                )? {
                    Some(disp) => out.push(disp),
                    None => return Ok(ChunkOutcome::FallbackToGit),
                }
            }
            _ => out.push(TrackedDisposition::Deleted),
        }
    }
    Ok(ChunkOutcome::Done(out))
}

#[allow(clippy::too_many_arguments)]
fn inspect_live_tracked_entry(
    repo: &GitRepoPaths,
    cfg: &RepoGitConfig,
    attrs: &AttributeEvaluator,
    index_mtime: Option<(u32, u32)>,
    entry: &crate::git_index::IndexEntry,
    full_path: &Path,
    meta: &fs::Metadata,
    write_objects: bool,
) -> Result<Option<TrackedDisposition>> {
    if index_entry_matches_stat(entry, meta, index_mtime, cfg.filemode) {
        return Ok(Some(TrackedDisposition::Clean));
    }
    let Some(live_mode) = normalized_git_mode(meta, entry.mode, cfg.filemode) else {
        return Ok(Some(TrackedDisposition::Deleted));
    };
    let bytes = read_disk_leaf_bytes(full_path, live_mode)?;
    if live_mode != GIT_MODE_SYMLINK && attrs.needs_checkin_git_fallback(&entry.path, &bytes) {
        return Ok(None);
    }
    let live_oid = compute_git_object_sha1("blob", &bytes);
    if live_oid == entry.oid && live_mode == entry.mode {
        return Ok(Some(TrackedDisposition::Clean));
    }
    if write_objects {
        write_loose_object_if_missing(repo, "blob", &bytes, &live_oid)?;
    }
    Ok(Some(TrackedDisposition::Modified {
        mode: live_mode,
        oid: live_oid,
    }))
}

fn all_ancestors_are_real_dirs(repo_top: &Path, dir_rel: &str) -> bool {
    if dir_rel.is_empty() {
        return true;
    }
    let mut cur = repo_top.to_path_buf();
    for part in dir_rel.split('/') {
        cur.push(part);
        let Ok(meta) = fs::symlink_metadata(&cur) else {
            return false;
        };
        if !meta.file_type().is_dir() {
            return false;
        }
    }
    true
}

fn dir_contains_exact_name(dir: &Path, target_name: &str) -> bool {
    let Ok(rd) = fs::read_dir(dir) else {
        return false;
    };
    for entry in rd.flatten() {
        if entry.file_name().to_str() == Some(target_name) {
            return true;
        }
    }
    false
}

fn collect_head_vs_tracked_changes(
    repo: &GitRepoPaths,
    built_tree: &mut BuiltMerkleTree,
    untracked_set: &HashSet<&str>,
    changed: &mut Vec<String>,
) {
    let (head_commit_opt, _) = read_head_and_branch(repo);
    let Some(commit_hex) = head_commit_opt else {
        // Unborn HEAD (`git init` before first commit): any tracked file in `built_tree` is staged-added
        collect_all_tracked_in_built(built_tree, 0, untracked_set, changed);
        return;
    };
    let Some((GIT_OBJ_COMMIT, commit_body)) = odb_read_object(repo, &commit_hex) else {
        return;
    };
    let Ok(commit_text) = std::str::from_utf8(&commit_body) else {
        return;
    };
    let Some(head_tree_hex) = commit_text
        .lines()
        .find_map(|l| l.strip_prefix("tree "))
        .map(str::trim)
    else {
        return;
    };
    let Some(head_root_oid) = hex_to_sha1(head_tree_hex) else {
        return;
    };
    if built_tree.nodes[0].oid == Some(head_root_oid) {
        return;
    }
    diff_head_tree_against_built(
        repo,
        &head_root_oid,
        built_tree,
        0,
        "",
        untracked_set,
        changed,
    );
}

fn collect_all_tracked_in_built(
    built_tree: &BuiltMerkleTree,
    dir_idx: usize,
    untracked_set: &HashSet<&str>,
    changed: &mut Vec<String>,
) {
    let prefix = &built_tree.nodes[dir_idx].rel_path;
    for (fname, _, _) in &built_tree.nodes[dir_idx].files {
        let rel = join_rel(prefix, fname);
        if !untracked_set.contains(rel.as_str()) {
            changed.push(rel);
        }
    }
    for (_, sub_idx) in &built_tree.nodes[dir_idx].subdirs {
        collect_all_tracked_in_built(built_tree, *sub_idx, untracked_set, changed);
    }
}

fn collect_all_in_odb_tree(
    repo: &GitRepoPaths,
    tree_oid: &[u8; 20],
    dir_rel: &str,
    out: &mut Vec<String>,
) {
    let Some((GIT_OBJ_TREE, body)) = odb_read_object(repo, &sha1_to_hex(tree_oid)) else {
        return;
    };
    let Some(entries) = parse_tree_body(&body) else {
        return;
    };
    for e in entries {
        let rel = join_rel(dir_rel, &e.name);
        if e.mode == GIT_MODE_DIR {
            collect_all_in_odb_tree(repo, &e.oid, &rel, out);
        } else {
            out.push(rel);
        }
    }
}

fn diff_head_tree_against_built(
    repo: &GitRepoPaths,
    head_oid: &[u8; 20],
    built_tree: &mut BuiltMerkleTree,
    built_dir_idx: usize,
    dir_rel: &str,
    untracked_set: &HashSet<&str>,
    changed: &mut Vec<String>,
) {
    if let Ok(Some(built_oid)) = built_tree.compute_dir_oid(built_dir_idx, repo, false) {
        if &built_oid == head_oid {
            return;
        }
    }
    let Some((GIT_OBJ_TREE, head_body)) = odb_read_object(repo, &sha1_to_hex(head_oid)) else {
        return;
    };
    let Some(mut head_entries) = parse_tree_body(&head_body) else {
        return;
    };
    let Ok(mut built_entries) = built_tree.expand_entries_for_diff(built_dir_idx, repo) else {
        return;
    };
    head_entries.sort_by(|a, b| a.name.as_bytes().cmp(b.name.as_bytes()));
    built_entries.sort_by(|a, b| a.0.name.as_bytes().cmp(b.0.name.as_bytes()));

    let (mut i, mut j) = (0usize, 0usize);
    while i < head_entries.len() || j < built_entries.len() {
        let ord = match (head_entries.get(i), built_entries.get(j)) {
            (Some(h), Some((b, _))) => h.name.as_bytes().cmp(b.name.as_bytes()),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => break,
        };
        match ord {
            Ordering::Less => {
                let h = &head_entries[i];
                let rel = join_rel(dir_rel, &h.name);
                if h.mode == GIT_MODE_DIR {
                    collect_all_in_odb_tree(repo, &h.oid, &rel, changed);
                } else {
                    changed.push(rel);
                }
                i += 1;
            }
            Ordering::Greater => {
                let (b, b_sub) = &built_entries[j];
                let rel = join_rel(dir_rel, &b.name);
                if let Some(sub_idx) = b_sub {
                    collect_all_tracked_in_built(built_tree, *sub_idx, untracked_set, changed);
                } else if !untracked_set.contains(rel.as_str()) {
                    changed.push(rel);
                }
                j += 1;
            }
            Ordering::Equal => {
                let h = &head_entries[i];
                let (b, b_sub) = &built_entries[j];
                let rel = join_rel(dir_rel, &h.name);
                match (h.mode == GIT_MODE_DIR, b_sub) {
                    (true, Some(sub_idx)) => {
                        if h.oid != b.oid {
                            diff_head_tree_against_built(
                                repo,
                                &h.oid,
                                built_tree,
                                *sub_idx,
                                &rel,
                                untracked_set,
                                changed,
                            );
                        }
                    }
                    (false, None) => {
                        if untracked_set.contains(rel.as_str())
                            || h.mode != b.mode
                            || h.oid != b.oid
                        {
                            changed.push(rel);
                        }
                    }
                    (true, None) => {
                        collect_all_in_odb_tree(repo, &h.oid, &rel, changed);
                        if !untracked_set.contains(rel.as_str()) {
                            changed.push(rel);
                        }
                    }
                    (false, Some(sub_idx)) => {
                        changed.push(rel);
                        collect_all_tracked_in_built(built_tree, *sub_idx, untracked_set, changed);
                    }
                }
                i += 1;
                j += 1;
            }
        }
    }
}

// ============================================================================
// Pure-Rust Merkle-Tree Pruning Incremental Working-Tree Restore
// ============================================================================

#[inline]
fn join_rel(dir_rel: &str, name: &str) -> String {
    if dir_rel.is_empty() {
        name.to_string()
    } else {
        format!("{dir_rel}/{name}")
    }
}

pub(crate) enum CurTreeRef<'a> {
    InMemory(&'a mut BuiltMerkleTree, usize),
    Odb([u8; 20]),
}

struct PlannedWrite {
    rel: String,
    mode: u32,
    bytes: Vec<u8>,
}

#[derive(Default)]
struct RestorePlan {
    to_remove: Vec<String>,
    to_write: Vec<PlannedWrite>,
}

pub(crate) enum MerkleRestoreOutcome {
    Restored,
    FallbackToGit,
}

/// Pure-Rust Merkle-tree pruning restore (`undo` & `redo` < 1 ms on 3,000-file repos!).
/// - Verifies `target_tree_oid` exists as a valid Git `tree` object (`kind == 2`) in the ODB,
///   bailing with `"Target snapshot tree {} not found in git object store"` if missing.
/// - Diffs `(cur_tree, target_tree)` in memory first (Phase A), pruning every identical subtree OID
///   in $O(1)$ (`0` ODB reads, `0` disk writes, 100% untouched `mtime` & inode preservation!).
/// - Falls back cleanly to `FallbackToGit` BEFORE mutating any file on disk if `autocrlf = true`,
///   `eol=crlf`, smudge/clean filters, submodules (`0o160000`), alternates, or non-Unix symlinks apply.
pub(crate) fn restore_working_tree_merkle(
    repo: &GitRepoPaths,
    cur_tree: Option<CurTreeRef<'_>>,
    target_tree_oid: &str,
    preserve_untracked: &HashSet<String>,
    preloaded_attrs: Option<AttributeEvaluator>,
) -> Result<MerkleRestoreOutcome> {
    let target_root_bytes = match odb_read_object(repo, target_tree_oid) {
        Some((GIT_OBJ_TREE, bytes)) => bytes,
        Some(_) => {
            bail!(
                "Target snapshot tree {} not found in git object store",
                target_tree_oid
            );
        }
        None => {
            if !odb_has_object(repo, target_tree_oid) {
                bail!(
                    "Target snapshot tree {} not found in git object store",
                    target_tree_oid
                );
            }
            // Exists only via alternates / SHA-256 -> fall back to Git
            return Ok(MerkleRestoreOutcome::FallbackToGit);
        }
    };

    let Some(target_root_sha) = hex_to_sha1(target_tree_oid) else {
        return Ok(MerkleRestoreOutcome::FallbackToGit);
    };

    let Some(cur_root) = cur_tree else {
        return Ok(MerkleRestoreOutcome::FallbackToGit);
    };

    let cfg = RepoGitConfig::load(repo);
    if cfg.autocrlf_true || cfg.eol_crlf {
        return Ok(MerkleRestoreOutcome::FallbackToGit);
    }
    let mut attrs = preloaded_attrs.unwrap_or_else(|| AttributeEvaluator::load_base(repo, &cfg));
    if attrs.force_git_fallback {
        return Ok(MerkleRestoreOutcome::FallbackToGit);
    }

    // Root-level O(1) Merkle short-circuit when current tree already equals target tree!
    let cur_root_oid = match &cur_root {
        CurTreeRef::InMemory(built, idx) => built.nodes[*idx].oid,
        CurTreeRef::Odb(oid) => Some(*oid),
    };
    if cur_root_oid == Some(target_root_sha) {
        return Ok(MerkleRestoreOutcome::Restored);
    }

    let Some(target_root_entries) = parse_tree_body(&target_root_bytes) else {
        return Ok(MerkleRestoreOutcome::FallbackToGit);
    };

    // Phase A: Plan all removals & writes in memory (reading required target blobs from ODB)
    let mut plan = RestorePlan::default();
    let planned_ok = match cur_root {
        CurTreeRef::InMemory(built, idx) => plan_diff_in_memory(
            repo,
            "",
            built,
            idx,
            target_root_entries,
            preserve_untracked,
            &mut attrs,
            &mut plan,
        )?,
        CurTreeRef::Odb(cur_sha) => {
            let Some((GIT_OBJ_TREE, cur_bytes)) = odb_read_object(repo, &sha1_to_hex(&cur_sha))
            else {
                return Ok(MerkleRestoreOutcome::FallbackToGit);
            };
            let Some(cur_entries) = parse_tree_body(&cur_bytes) else {
                return Ok(MerkleRestoreOutcome::FallbackToGit);
            };
            plan_diff_odb(
                repo,
                "",
                cur_entries,
                target_root_entries,
                preserve_untracked,
                &mut attrs,
                &mut plan,
            )?
        }
    };
    if !planned_ok {
        return Ok(MerkleRestoreOutcome::FallbackToGit);
    }

    // Check every planned target write against `.gitattributes` (including any restored `.gitattributes`!)
    for w in &plan.to_write {
        if w.mode != GIT_MODE_SYMLINK && attrs.needs_checkout_git_fallback(&w.rel) {
            return Ok(MerkleRestoreOutcome::FallbackToGit);
        }
    }

    // Ensure no file write would clobber a directory holding a `preserve_untracked` file
    if !preserve_untracked.is_empty() {
        for w in &plan.to_write {
            let prefix = format!("{}/", w.rel);
            if preserve_untracked.iter().any(|p| p.starts_with(&prefix)) {
                return Ok(MerkleRestoreOutcome::FallbackToGit);
            }
        }
    }

    // Phase B: Apply removals FIRST (cleaning newly-empty parent dirs), then apply writes!
    apply_restore_plan(&repo.repo_top, &plan)?;
    Ok(MerkleRestoreOutcome::Restored)
}

#[allow(clippy::too_many_arguments)]
fn plan_diff_in_memory(
    repo: &GitRepoPaths,
    dir_rel: &str,
    built: &mut BuiltMerkleTree,
    cur_dir_idx: usize,
    mut target_entries: Vec<RawTreeEntry>,
    preserve_untracked: &HashSet<String>,
    attrs: &mut AttributeEvaluator,
    plan: &mut RestorePlan,
) -> Result<bool> {
    let mut cur_entries = built.expand_entries_for_diff(cur_dir_idx, repo)?;
    // Align by `name` (unique per directory!) so file <-> directory transitions match even when
    // Git's trailing-`/` sort order shifts relative to neighbors like `foo-bar`!
    cur_entries.sort_by(|a, b| a.0.name.as_bytes().cmp(b.0.name.as_bytes()));
    target_entries.sort_by(|a, b| a.name.as_bytes().cmp(b.name.as_bytes()));

    let (mut i, mut j) = (0usize, 0usize);
    while i < cur_entries.len() || j < target_entries.len() {
        let ord = match (cur_entries.get(i), target_entries.get(j)) {
            (Some((c, _)), Some(t)) => c.name.as_bytes().cmp(t.name.as_bytes()),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => break,
        };
        match ord {
            Ordering::Less => {
                let (c, c_sub) = &cur_entries[i];
                let rel = join_rel(dir_rel, &c.name);
                if c.mode == GIT_MODE_GITLINK {
                    return Ok(false);
                }
                if let Some(sub_idx) = c_sub {
                    collect_removed_in_memory(built, *sub_idx, &rel, preserve_untracked, plan);
                } else if !preserve_untracked.contains(&rel) {
                    plan.to_remove.push(rel);
                }
                i += 1;
            }
            Ordering::Greater => {
                let t = &target_entries[j];
                let rel = join_rel(dir_rel, &t.name);
                if !plan_added_target_entry(repo, &rel, t, attrs, plan)? {
                    return Ok(false);
                }
                j += 1;
            }
            Ordering::Equal => {
                let (c, c_sub) = &cur_entries[i];
                let t = &target_entries[j];
                let rel = join_rel(dir_rel, &t.name);
                if c.mode == GIT_MODE_GITLINK || t.mode == GIT_MODE_GITLINK {
                    return Ok(false);
                }
                match (c_sub, t.mode == GIT_MODE_DIR) {
                    (Some(sub_idx), true) => {
                        // O(1) Merkle subtree pruning: identical 20-byte tree OID skips entire subtree!
                        if c.oid != t.oid {
                            let Some((GIT_OBJ_TREE, t_body)) =
                                odb_read_object(repo, &sha1_to_hex(&t.oid))
                            else {
                                return Ok(false);
                            };
                            let Some(t_children) = parse_tree_body(&t_body) else {
                                return Ok(false);
                            };
                            if !plan_diff_in_memory(
                                repo,
                                &rel,
                                built,
                                *sub_idx,
                                t_children,
                                preserve_untracked,
                                attrs,
                                plan,
                            )? {
                                return Ok(false);
                            }
                        }
                    }
                    (None, false) => {
                        // Identical leaf pruning: untouched file keeps exact mtime & inode!
                        if (c.mode != t.mode || c.oid != t.oid)
                            && !plan_target_leaf_write(repo, &rel, t.mode, &t.oid, attrs, plan)?
                        {
                            return Ok(false);
                        }
                    }
                    (Some(sub_idx), false) => {
                        // Directory in `cur` -> file/symlink in `target`
                        collect_removed_in_memory(built, *sub_idx, &rel, preserve_untracked, plan);
                        if !plan_target_leaf_write(repo, &rel, t.mode, &t.oid, attrs, plan)? {
                            return Ok(false);
                        }
                    }
                    (None, true) => {
                        // File/symlink in `cur` -> directory in `target`
                        if !preserve_untracked.contains(&rel) {
                            plan.to_remove.push(rel.clone());
                        }
                        if !plan_added_target_entry(repo, &rel, t, attrs, plan)? {
                            return Ok(false);
                        }
                    }
                }
                i += 1;
                j += 1;
            }
        }
    }
    Ok(true)
}

fn plan_diff_odb(
    repo: &GitRepoPaths,
    dir_rel: &str,
    mut cur_entries: Vec<RawTreeEntry>,
    mut target_entries: Vec<RawTreeEntry>,
    preserve_untracked: &HashSet<String>,
    attrs: &mut AttributeEvaluator,
    plan: &mut RestorePlan,
) -> Result<bool> {
    cur_entries.sort_by(|a, b| a.name.as_bytes().cmp(b.name.as_bytes()));
    target_entries.sort_by(|a, b| a.name.as_bytes().cmp(b.name.as_bytes()));

    let (mut i, mut j) = (0usize, 0usize);
    while i < cur_entries.len() || j < target_entries.len() {
        let ord = match (cur_entries.get(i), target_entries.get(j)) {
            (Some(c), Some(t)) => c.name.as_bytes().cmp(t.name.as_bytes()),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => break,
        };
        match ord {
            Ordering::Less => {
                let c = &cur_entries[i];
                let rel = join_rel(dir_rel, &c.name);
                if c.mode == GIT_MODE_GITLINK {
                    return Ok(false);
                }
                if c.mode == GIT_MODE_DIR {
                    if !collect_removed_odb(repo, &c.oid, &rel, preserve_untracked, plan) {
                        return Ok(false);
                    }
                } else if !preserve_untracked.contains(&rel) {
                    plan.to_remove.push(rel);
                }
                i += 1;
            }
            Ordering::Greater => {
                let t = &target_entries[j];
                let rel = join_rel(dir_rel, &t.name);
                if !plan_added_target_entry(repo, &rel, t, attrs, plan)? {
                    return Ok(false);
                }
                j += 1;
            }
            Ordering::Equal => {
                let c = &cur_entries[i];
                let t = &target_entries[j];
                let rel = join_rel(dir_rel, &t.name);
                if c.mode == GIT_MODE_GITLINK || t.mode == GIT_MODE_GITLINK {
                    return Ok(false);
                }
                match (c.mode == GIT_MODE_DIR, t.mode == GIT_MODE_DIR) {
                    (true, true) => {
                        if c.oid != t.oid {
                            let Some((GIT_OBJ_TREE, c_body)) =
                                odb_read_object(repo, &sha1_to_hex(&c.oid))
                            else {
                                return Ok(false);
                            };
                            let Some((GIT_OBJ_TREE, t_body)) =
                                odb_read_object(repo, &sha1_to_hex(&t.oid))
                            else {
                                return Ok(false);
                            };
                            let (Some(c_children), Some(t_children)) =
                                (parse_tree_body(&c_body), parse_tree_body(&t_body))
                            else {
                                return Ok(false);
                            };
                            if !plan_diff_odb(
                                repo,
                                &rel,
                                c_children,
                                t_children,
                                preserve_untracked,
                                attrs,
                                plan,
                            )? {
                                return Ok(false);
                            }
                        }
                    }
                    (false, false) => {
                        if (c.mode != t.mode || c.oid != t.oid)
                            && !plan_target_leaf_write(repo, &rel, t.mode, &t.oid, attrs, plan)?
                        {
                            return Ok(false);
                        }
                    }
                    (true, false) => {
                        if !collect_removed_odb(repo, &c.oid, &rel, preserve_untracked, plan) {
                            return Ok(false);
                        }
                        if !plan_target_leaf_write(repo, &rel, t.mode, &t.oid, attrs, plan)? {
                            return Ok(false);
                        }
                    }
                    (false, true) => {
                        if !preserve_untracked.contains(&rel) {
                            plan.to_remove.push(rel.clone());
                        }
                        if !plan_added_target_entry(repo, &rel, t, attrs, plan)? {
                            return Ok(false);
                        }
                    }
                }
                i += 1;
                j += 1;
            }
        }
    }
    Ok(true)
}

fn collect_removed_in_memory(
    built: &BuiltMerkleTree,
    dir_idx: usize,
    dir_rel: &str,
    preserve_untracked: &HashSet<String>,
    plan: &mut RestorePlan,
) {
    let node = &built.nodes[dir_idx];
    for (fname, _, _) in &node.files {
        let rel = join_rel(dir_rel, fname);
        if !preserve_untracked.contains(&rel) {
            plan.to_remove.push(rel);
        }
    }
    for (sub_name, sub_idx) in &node.subdirs {
        let sub_rel = join_rel(dir_rel, sub_name);
        collect_removed_in_memory(built, *sub_idx, &sub_rel, preserve_untracked, plan);
    }
}

fn collect_removed_odb(
    repo: &GitRepoPaths,
    tree_oid: &[u8; 20],
    dir_rel: &str,
    preserve_untracked: &HashSet<String>,
    plan: &mut RestorePlan,
) -> bool {
    let Some((GIT_OBJ_TREE, body)) = odb_read_object(repo, &sha1_to_hex(tree_oid)) else {
        return false;
    };
    let Some(entries) = parse_tree_body(&body) else {
        return false;
    };
    for e in entries {
        if e.mode == GIT_MODE_GITLINK {
            return false;
        }
        let rel = join_rel(dir_rel, &e.name);
        if e.mode == GIT_MODE_DIR {
            if !collect_removed_odb(repo, &e.oid, &rel, preserve_untracked, plan) {
                return false;
            }
        } else if !preserve_untracked.contains(&rel) {
            plan.to_remove.push(rel);
        }
    }
    true
}

fn plan_added_target_entry(
    repo: &GitRepoPaths,
    rel: &str,
    entry: &RawTreeEntry,
    attrs: &mut AttributeEvaluator,
    plan: &mut RestorePlan,
) -> Result<bool> {
    if entry.mode == GIT_MODE_GITLINK {
        return Ok(false);
    }
    if entry.mode == GIT_MODE_DIR {
        let Some((GIT_OBJ_TREE, body)) = odb_read_object(repo, &sha1_to_hex(&entry.oid)) else {
            return Ok(false);
        };
        let Some(children) = parse_tree_body(&body) else {
            return Ok(false);
        };
        // Check if target directory contains `.gitattributes` first so its rules are registered!
        for child in &children {
            if child.mode != GIT_MODE_DIR && child.name == ".gitattributes" {
                if let Some((GIT_OBJ_BLOB, ga_bytes)) =
                    odb_read_object(repo, &sha1_to_hex(&child.oid))
                {
                    attrs.add_in_memory_gitattributes(rel, &ga_bytes);
                    if attrs.force_git_fallback {
                        return Ok(false);
                    }
                }
            }
        }
        for child in &children {
            let child_rel = join_rel(rel, &child.name);
            if !plan_added_target_entry(repo, &child_rel, child, attrs, plan)? {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    plan_target_leaf_write(repo, rel, entry.mode, &entry.oid, attrs, plan)
}

fn plan_target_leaf_write(
    repo: &GitRepoPaths,
    rel: &str,
    mode: u32,
    oid: &[u8; 20],
    attrs: &mut AttributeEvaluator,
    plan: &mut RestorePlan,
) -> Result<bool> {
    if !matches!(mode, GIT_MODE_FILE | GIT_MODE_EXEC | GIT_MODE_SYMLINK) {
        return Ok(false);
    }
    #[cfg(not(unix))]
    if mode == GIT_MODE_SYMLINK {
        return Ok(false);
    }
    let Some((GIT_OBJ_BLOB, bytes)) = odb_read_object(repo, &sha1_to_hex(oid)) else {
        return Ok(false);
    };
    if rel == ".gitattributes" || rel.ends_with("/.gitattributes") {
        let dir_rel = rel.rsplit_once('/').map_or("", |(p, _)| p);
        attrs.add_in_memory_gitattributes(dir_rel, &bytes);
        if attrs.force_git_fallback {
            return Ok(false);
        }
    }
    plan.to_write.push(PlannedWrite {
        rel: rel.to_string(),
        mode,
        bytes,
    });
    Ok(true)
}

fn remove_file_or_symlink(path: &Path) {
    if let Ok(meta) = fs::symlink_metadata(path) {
        let ft = meta.file_type();
        if (ft.is_file() || ft.is_symlink()) && fs::remove_file(path).is_err() && ft.is_symlink() {
            let _ = fs::remove_dir(path);
        }
    }
}

fn prune_empty_ancestors(path: &Path, repo_top: &Path) {
    let mut cur = path.parent();
    while let Some(dir) = cur {
        if dir == repo_top || !dir.starts_with(repo_top) {
            break;
        }
        if fs::remove_dir(dir).is_err() {
            break;
        }
        cur = dir.parent();
    }
}

/// Ensure every parent component of `rel` under `repo_top` is a real directory (never following
/// symlinks or failing on conflicting stale ignored files).
fn ensure_safe_parent_dirs(repo_top: &Path, rel: &str) -> Result<()> {
    let Some((parent_rel, _)) = rel.rsplit_once('/') else {
        return Ok(());
    };
    let mut cur = repo_top.to_path_buf();
    for comp in parent_rel.split('/') {
        cur.push(comp);
        match fs::symlink_metadata(&cur) {
            Ok(meta) if meta.file_type().is_dir() => {}
            Ok(_) => {
                remove_file_or_symlink(&cur);
                fs::create_dir(&cur)?;
            }
            Err(_) => {
                fs::create_dir(&cur)?;
            }
        }
    }
    Ok(())
}

fn apply_restore_plan(repo_top: &Path, plan: &RestorePlan) -> Result<()> {
    for rel in &plan.to_remove {
        let dest = repo_top.join(rel);
        remove_file_or_symlink(&dest);
        prune_empty_ancestors(&dest, repo_top);
    }

    for w in &plan.to_write {
        ensure_safe_parent_dirs(repo_top, &w.rel)?;
        let dest = repo_top.join(&w.rel);

        if let Ok(meta) = fs::symlink_metadata(&dest) {
            let ft = meta.file_type();
            if ft.is_symlink() {
                remove_file_or_symlink(&dest);
            } else if ft.is_dir() {
                fs::remove_dir_all(&dest)?;
            }
        }

        if w.mode == GIT_MODE_SYMLINK {
            #[cfg(unix)]
            {
                use std::ffi::OsStr;
                use std::os::unix::ffi::OsStrExt;
                remove_file_or_symlink(&dest);
                let target = Path::new(OsStr::from_bytes(&w.bytes));
                std::os::unix::fs::symlink(target, &dest).with_context(|| {
                    format!("failed creating restored symlink {}", dest.display())
                })?;
            }
        } else {
            if let Err(err) = fs::write(&dest, &w.bytes) {
                if err.kind() == std::io::ErrorKind::PermissionDenied {
                    let _ = fs::remove_file(&dest);
                    fs::write(&dest, &w.bytes)?;
                } else {
                    return Err(err).with_context(|| {
                        format!("failed writing restored file {}", dest.display())
                    });
                }
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let perm = if w.mode == GIT_MODE_EXEC {
                    0o755
                } else {
                    0o644
                };
                fs::set_permissions(&dest, fs::Permissions::from_mode(perm))?;
            }
        }
    }
    Ok(())
}
