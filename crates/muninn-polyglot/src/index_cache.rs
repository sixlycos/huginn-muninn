#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::UNIX_EPOCH;

use anyhow::{Context, Result};
use muninn_protocol::{CallerBreak, PolyglotScanReport};
use serde::{Deserialize, Serialize};

use crate::autosense::scan_workspace_topology;
use crate::graph::{FileIndex, PolyglotGraph};
use crate::languages::{is_ignored_workspace_dir, BuiltinLang};
use crate::resolver::{load_tsconfig_aliases, TsPathAliases, WorkspaceFsIndex};

/// 8-byte file magic identifying a Muninn incremental index cache.
pub const INDEX_MAGIC: [u8; 8] = *b"MUNIDX01";
/// Wire format version; bump whenever `PersistedIndex` schema changes.
pub const INDEX_FORMAT_VERSION: u32 = 3;
const HEADER_LEN: usize = 16; // 8B magic + 4B version + 4B crc32

static CACHE_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedFileEntry {
    pub mtime_nanos: u64,
    pub size: u64,
    pub blake3: [u8; 32],
    pub index: FileIndex,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersistedIndex {
    pub report: PolyglotScanReport,
    pub ts_aliases: HashMap<String, TsPathAliases>,
    pub files: HashMap<String, CachedFileEntry>,
    /// Reverse import adjacency list: `target_path` (or Go `dir:<pkg>`) -> caller rel paths.
    pub reverse_imports: HashMap<String, Vec<String>>,
}

impl PersistedIndex {
    pub fn into_graph(self) -> PolyglotGraph {
        PolyglotGraph {
            report: self.report,
            ts_aliases: self.ts_aliases,
            files: self.files.into_iter().map(|(k, v)| (k, v.index)).collect(),
            indexed: true,
        }
    }
}

#[derive(Debug)]
pub enum IndexLoadOutcome {
    Valid(Box<PersistedIndex>),
    Missing,
    Corrupt,
}

pub fn index_cache_path(git_dir: &Path) -> PathBuf {
    git_dir.join("muninn").join("index.bin")
}

fn file_mtime_and_size(meta: &fs::Metadata) -> (u64, u64) {
    let mtime_nanos = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    (mtime_nanos, meta.len())
}

fn atomic_write_cache(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let seq = CACHE_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_file_name(format!("index.bin.tmp.{}.{seq}", std::process::id()));
    fs::write(&tmp, bytes)?;
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(path);
        if let Err(err2) = fs::rename(&tmp, path) {
            let _ = fs::remove_file(&tmp);
            return Err(err2).with_context(|| {
                format!(
                    "failed replacing index cache {} (initial error: {err})",
                    path.display()
                )
            });
        }
    }
    Ok(())
}

/// Load and validate `<git-dir>/muninn/index.bin` (8B magic + u32 version + CRC32 + postcard body).
pub fn load_index_cache(git_dir: &Path) -> IndexLoadOutcome {
    let path = index_cache_path(git_dir);
    if !path.is_file() {
        return IndexLoadOutcome::Missing;
    }
    let Ok(raw) = fs::read(&path) else {
        return IndexLoadOutcome::Corrupt;
    };
    if raw.len() < HEADER_LEN {
        return IndexLoadOutcome::Corrupt;
    }
    if raw[0..8] != INDEX_MAGIC {
        return IndexLoadOutcome::Corrupt;
    }
    let version = u32::from_le_bytes([raw[8], raw[9], raw[10], raw[11]]);
    if version != INDEX_FORMAT_VERSION {
        return IndexLoadOutcome::Corrupt;
    }
    let expected_crc = u32::from_le_bytes([raw[12], raw[13], raw[14], raw[15]]);
    let body = &raw[HEADER_LEN..];
    if crc32fast::hash(body) != expected_crc {
        return IndexLoadOutcome::Corrupt;
    }
    match postcard::from_bytes::<PersistedIndex>(body) {
        Ok(idx) => IndexLoadOutcome::Valid(Box::new(idx)),
        Err(_) => IndexLoadOutcome::Corrupt,
    }
}

/// Serialize `PersistedIndex` with `8B magic + u32 version + u32 crc32 + postcard body` atomically.
pub fn save_index_cache(git_dir: &Path, idx: &PersistedIndex) -> Result<()> {
    let body = postcard::to_stdvec(idx).context("postcard serialize PersistedIndex failed")?;
    let crc = crc32fast::hash(&body);
    let mut out = Vec::with_capacity(HEADER_LEN + body.len());
    out.extend_from_slice(&INDEX_MAGIC);
    out.extend_from_slice(&INDEX_FORMAT_VERSION.to_le_bytes());
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&body);
    atomic_write_cache(&index_cache_path(git_dir), &out)
}

fn add_reverse_edges(
    reverse: &mut HashMap<String, Vec<String>>,
    caller_rel: &str,
    file_idx: &FileIndex,
) {
    let mut targets: HashSet<&str> = HashSet::new();
    for b in file_idx.imports.values() {
        targets.insert(b.target_path.as_str());
    }
    for target in targets {
        let list = reverse.entry(target.to_string()).or_default();
        if !list.iter().any(|c| c == caller_rel) {
            list.push(caller_rel.to_string());
        }
    }
}

fn remove_reverse_edges(
    reverse: &mut HashMap<String, Vec<String>>,
    caller_rel: &str,
    old_idx: &FileIndex,
) {
    let mut targets: HashSet<&str> = HashSet::new();
    for b in old_idx.imports.values() {
        targets.insert(b.target_path.as_str());
    }
    for target in targets {
        if let Some(list) = reverse.get_mut(target) {
            list.retain(|c| c != caller_rel);
            if list.is_empty() {
                reverse.remove(target);
            }
        }
    }
}

fn walk_all_source_files(
    base: &Path,
    cur: &Path,
    out: &mut Vec<(String, PathBuf, u64, u64)>,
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
        let p = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            *has_symlinks = true;
            continue;
        }
        if ft.is_dir() {
            if let Ok(rel) = p.strip_prefix(base) {
                dirs_set.insert(rel.to_string_lossy().replace('\\', "/"));
            }
            walk_all_source_files(base, &p, out, all_files, dirs_set, has_symlinks);
        } else if ft.is_file() {
            let rel = p
                .strip_prefix(base)
                .unwrap_or(&p)
                .to_string_lossy()
                .replace('\\', "/");
            all_files.push(rel.clone());
            if BuiltinLang::from_path(&p).is_some() {
                if let Ok(meta) = entry.metadata() {
                    let (mtime, size) = file_mtime_and_size(&meta);
                    if size <= 2 * 1024 * 1024 {
                        out.push((rel, p, mtime, size));
                    }
                }
            }
        }
    }
}

/// Build or incrementally refresh the full workspace index with **NO 800-file cap**, saving to
/// `<git-dir>/muninn/index.bin`. Corrupt/truncated/old-version caches are automatically deleted and rebuilt.
pub fn build_or_refresh_full_index(ws_root: &Path, git_dir: &Path) -> Result<PersistedIndex> {
    let existing = match load_index_cache(git_dir) {
        IndexLoadOutcome::Valid(idx) => Some(*idx),
        IndexLoadOutcome::Corrupt => {
            let _ = fs::remove_file(index_cache_path(git_dir));
            None
        }
        IndexLoadOutcome::Missing => None,
    };

    let mut disk_files = Vec::new();
    let mut all_files = Vec::new();
    let mut dirs_set = HashSet::new();
    dirs_set.insert(String::new());
    let mut has_symlinks = false;
    walk_all_source_files(
        ws_root,
        ws_root,
        &mut disk_files,
        &mut all_files,
        &mut dirs_set,
        &mut has_symlinks,
    );
    let fs_idx = WorkspaceFsIndex::from_parts(ws_root, all_files, dirs_set, has_symlinks);

    let report = scan_workspace_topology(ws_root);
    let ts_aliases = load_tsconfig_aliases(ws_root, &report);
    let helper_graph = PolyglotGraph {
        report: report.clone(),
        ts_aliases: ts_aliases.clone(),
        files: HashMap::new(),
        indexed: true,
    };

    let mut idx = match existing {
        Some(mut prev) => {
            if prev.ts_aliases != ts_aliases || prev.report != report {
                prev.files.clear();
                prev.reverse_imports.clear();
            }
            prev.report = report;
            prev.ts_aliases = ts_aliases;
            prev
        }
        None => PersistedIndex {
            report,
            ts_aliases,
            files: HashMap::new(),
            reverse_imports: HashMap::new(),
        },
    };

    let mut seen_on_disk: HashSet<String> = HashSet::with_capacity(disk_files.len());
    let mut dirty = false;

    for (rel, full_path, mtime, size) in disk_files {
        seen_on_disk.insert(rel.clone());
        let unchanged = idx
            .files
            .get(&rel)
            .is_some_and(|e| e.mtime_nanos == mtime && e.size == size);
        if unchanged {
            continue;
        }
        if let Ok(src) = fs::read_to_string(&full_path) {
            let hash = *blake3::hash(src.as_bytes()).as_bytes();
            let parsed = helper_graph.index_single_file_with_fs(
                ws_root,
                &rel,
                &full_path,
                &src,
                Some(&fs_idx),
            );
            if let Some(old_entry) = idx.files.remove(&rel) {
                remove_reverse_edges(&mut idx.reverse_imports, &rel, &old_entry.index);
            }
            add_reverse_edges(&mut idx.reverse_imports, &rel, &parsed);
            idx.files.insert(
                rel,
                CachedFileEntry {
                    mtime_nanos: mtime,
                    size,
                    blake3: hash,
                    index: parsed,
                },
            );
            dirty = true;
        }
    }

    // Remove deleted files
    let stale_keys: Vec<String> = idx
        .files
        .keys()
        .filter(|k| !seen_on_disk.contains(*k))
        .cloned()
        .collect();
    for k in stale_keys {
        if let Some(old_entry) = idx.files.remove(&k) {
            remove_reverse_edges(&mut idx.reverse_imports, &k, &old_entry.index);
            dirty = true;
        }
    }

    if dirty || !index_cache_path(git_dir).is_file() {
        save_index_cache(git_dir, &idx)?;
    }

    Ok(idx)
}

/// Fast incremental caller check backed by `<git-dir>/muninn/index.bin`.
/// - Returns `None` ONLY when `index.bin` has never been created yet (so hook falls back gracefully).
/// - If `index.bin` exists but is corrupt (truncated / CRC mismatch / old version), deletes and
///   rebuilds it automatically without error!
/// - Checks ALL callers in the reverse import map (0 silent drops!) and refreshes any caller whose
///   `(mtime, size)` changed via grouped `fs::read_dir` scans (avoiding N per-file `stat` syscalls).
pub fn check_callers_using_index(
    ws_root: &Path,
    git_dir: &Path,
    rel_path: &str,
    new_source: &str,
    old_source: Option<&str>,
) -> Option<Vec<CallerBreak>> {
    let mut idx = match load_index_cache(git_dir) {
        IndexLoadOutcome::Valid(v) => *v,
        IndexLoadOutcome::Missing => return None,
        IndexLoadOutcome::Corrupt => {
            let _ = fs::remove_file(index_cache_path(git_dir));
            build_or_refresh_full_index(ws_root, git_dir).ok()?
        }
    };

    let norm_rel = rel_path.replace('\\', "/");
    let full_p = ws_root.join(&norm_rel);

    let helper_graph = PolyglotGraph {
        report: idx.report.clone(),
        ts_aliases: idx.ts_aliases.clone(),
        files: HashMap::new(),
        indexed: true,
    };

    let old_exports = match old_source {
        Some(prev) => {
            helper_graph
                .index_single_file(ws_root, &norm_rel, &full_p, prev)
                .exports
        }
        None => idx
            .files
            .get(&norm_rel)
            .map(|e| e.index.exports.clone())
            .unwrap_or_default(),
    };

    let new_file_idx = helper_graph.index_single_file(ws_root, &norm_rel, &full_p, new_source);
    let new_exports = new_file_idx.exports.clone();

    // Update target file entry in memory; only rewrite the full cache file when reverse edges,
    // callers, or non-hook export caches actually changed (hook calls always supply `old_source`).
    let (tgt_mtime, tgt_size) = fs::metadata(&full_p)
        .map(|m| file_mtime_and_size(&m))
        .unwrap_or((0, new_source.len() as u64));
    let tgt_hash = *blake3::hash(new_source.as_bytes()).as_bytes();
    let old_targets: HashSet<&str> = idx
        .files
        .get(&norm_rel)
        .map(|e| {
            e.index
                .imports
                .values()
                .map(|b| b.target_path.as_str())
                .collect()
        })
        .unwrap_or_default();
    let new_targets: HashSet<&str> = new_file_idx
        .imports
        .values()
        .map(|b| b.target_path.as_str())
        .collect();
    let mut dirty =
        old_source.is_none() || !idx.files.contains_key(&norm_rel) || old_targets != new_targets;
    if let Some(old_entry) = idx.files.remove(&norm_rel) {
        remove_reverse_edges(&mut idx.reverse_imports, &norm_rel, &old_entry.index);
    }
    add_reverse_edges(&mut idx.reverse_imports, &norm_rel, &new_file_idx);
    idx.files.insert(
        norm_rel.clone(),
        CachedFileEntry {
            mtime_nanos: tgt_mtime,
            size: tgt_size,
            blake3: tgt_hash,
            index: new_file_idx,
        },
    );

    let pkg_dir_tag = Path::new(&norm_rel)
        .parent()
        .map(|p| format!("dir:{}", p.to_string_lossy().replace('\\', "/")))
        .unwrap_or_else(|| "dir:".to_string());

    // Gather all callers from the reverse import table (direct + Go pkg dir)
    let mut caller_set: HashSet<String> = HashSet::new();
    if let Some(list) = idx.reverse_imports.get(&norm_rel) {
        for c in list {
            caller_set.insert(c.clone());
        }
    }
    if let Some(list) = idx.reverse_imports.get(&pkg_dir_tag) {
        for c in list {
            caller_set.insert(c.clone());
        }
    }

    // Group callers by parent directory and refresh `(mtime, size)` via ONE `read_dir` per dir
    // (on Windows `DirEntry::metadata` reads `WIN32_FIND_DATAW` directly with 0 extra syscalls!).
    let mut by_dir: HashMap<PathBuf, Vec<(String, String)>> = HashMap::new();
    for caller_rel in &caller_set {
        if caller_rel == &norm_rel {
            continue;
        }
        let cp = Path::new(caller_rel);
        let parent = cp
            .parent()
            .map(|d| ws_root.join(d))
            .unwrap_or_else(|| ws_root.to_path_buf());
        let fname = cp
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        by_dir
            .entry(parent)
            .or_default()
            .push((caller_rel.clone(), fname));
    }

    let mut to_remove: Vec<String> = Vec::new();
    let mut to_reparse: Vec<(String, PathBuf, u64, u64)> = Vec::new();

    for (dir_path, items) in by_dir {
        let mut dir_stats: HashMap<String, (u64, u64)> = HashMap::new();
        if let Ok(rd) = fs::read_dir(&dir_path) {
            for e in rd.flatten() {
                if let Ok(meta) = e.metadata() {
                    if meta.is_file() {
                        dir_stats.insert(
                            e.file_name().to_string_lossy().to_string(),
                            file_mtime_and_size(&meta),
                        );
                    }
                }
            }
        }
        for (caller_rel, fname) in items {
            match dir_stats.get(&fname) {
                None => {
                    if !ws_root.join(&caller_rel).exists() {
                        to_remove.push(caller_rel);
                    }
                }
                Some(&(mtime, size)) => {
                    let unchanged = idx
                        .files
                        .get(&caller_rel)
                        .is_some_and(|e| e.mtime_nanos == mtime && e.size == size);
                    if !unchanged && size <= 2 * 1024 * 1024 {
                        to_reparse.push((caller_rel, dir_path.join(&fname), mtime, size));
                    }
                }
            }
        }
    }

    for dead in to_remove {
        caller_set.remove(&dead);
        if let Some(old_entry) = idx.files.remove(&dead) {
            remove_reverse_edges(&mut idx.reverse_imports, &dead, &old_entry.index);
            dirty = true;
        }
    }

    for (caller_rel, full_path, mtime, size) in to_reparse {
        if let Ok(src) = fs::read_to_string(&full_path) {
            let hash = *blake3::hash(src.as_bytes()).as_bytes();
            let parsed = helper_graph.index_single_file(ws_root, &caller_rel, &full_path, &src);
            if let Some(old_entry) = idx.files.remove(&caller_rel) {
                remove_reverse_edges(&mut idx.reverse_imports, &caller_rel, &old_entry.index);
            }
            add_reverse_edges(&mut idx.reverse_imports, &caller_rel, &parsed);
            idx.files.insert(
                caller_rel,
                CachedFileEntry {
                    mtime_nanos: mtime,
                    size,
                    blake3: hash,
                    index: parsed,
                },
            );
            dirty = true;
        }
    }

    // Evaluate ALL callers in memory
    let mut breaks = Vec::new();
    for caller_rel in &caller_set {
        if let Some(entry) = idx.files.get(caller_rel) {
            PolyglotGraph::check_single_caller(
                &norm_rel,
                &pkg_dir_tag,
                &old_exports,
                &new_exports,
                caller_rel,
                &entry.index,
                &mut breaks,
            );
        }
    }

    breaks.sort_by(|a, b| {
        a.caller_file
            .cmp(&b.caller_file)
            .then_with(|| a.caller_line.cmp(&b.caller_line))
    });

    if dirty {
        let _ = save_index_cache(git_dir, &idx);
    }

    Some(breaks)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use tempfile::TempDir;

    use super::{
        build_or_refresh_full_index, check_callers_using_index, index_cache_path, load_index_cache,
        IndexLoadOutcome,
    };

    #[test]
    fn index_cache_handles_over_800_callers_incremental_updates_and_corruption_recovery() {
        let ws = TempDir::new().unwrap();
        let git_dir = ws.path().join(".git");
        fs::create_dir_all(&git_dir).unwrap();
        fs::create_dir_all(ws.path().join("src")).unwrap();

        let target = ws.path().join("src/f1.ts");
        let old_src = "export function foo(a: number) { return a + 1; }\n";
        fs::write(&target, old_src).unwrap();

        // Create 900 callers (> old 800 cap!) all importing `foo` from `./f1`
        for i in 0..900 {
            let p = ws.path().join(format!("src/caller_{i:04}.ts"));
            fs::write(
                &p,
                "import { foo } from './f1';\nexport const v = foo(1);\n",
            )
            .unwrap();
        }

        // 1. Full build has NO 800-file cap -> all 901 files indexed, 900 reverse edges!
        let idx = build_or_refresh_full_index(ws.path(), &git_dir).unwrap();
        assert_eq!(idx.files.len(), 901);
        assert_eq!(
            idx.reverse_imports
                .get("src/f1.ts")
                .map(Vec::len)
                .unwrap_or(0),
            900
        );

        // 2. Signature change reports ALL 900 callers!
        let new_src = "export function foo(a: number, b: number) { return a + b; }\n";
        fs::write(&target, new_src).unwrap();
        let breaks =
            check_callers_using_index(ws.path(), &git_dir, "src/f1.ts", new_src, Some(old_src))
                .unwrap();
        assert_eq!(
            breaks.len(),
            900,
            "All 900 callers (>800 cap) must be reported without silent drops"
        );

        // 2b. Incremental update: fix one caller and confirm mtime/size refresh updates only it
        fs::write(
            ws.path().join("src/caller_0000.ts"),
            "import { foo } from './f1';\nexport const v = foo(1, 2);\n",
        )
        .unwrap();
        let breaks_after_fix =
            check_callers_using_index(ws.path(), &git_dir, "src/f1.ts", new_src, Some(old_src))
                .unwrap();
        assert_eq!(
            breaks_after_fix.len(),
            899,
            "Fixing caller_0000.ts must be detected incrementally"
        );
        // Restore caller_0000.ts for the corruption tests below
        fs::write(
            ws.path().join("src/caller_0000.ts"),
            "import { foo } from './f1';\nexport const v = foo(1);\n",
        )
        .unwrap();

        // 3. Corruption test #1: truncated file -> detected as Corrupt and auto-rebuilds without error!
        let cache_p = index_cache_path(&git_dir);
        let good_bytes = fs::read(&cache_p).unwrap();
        fs::write(&cache_p, &good_bytes[..20]).unwrap();
        assert!(matches!(
            load_index_cache(&git_dir),
            IndexLoadOutcome::Corrupt
        ));
        let breaks_trunc =
            check_callers_using_index(ws.path(), &git_dir, "src/f1.ts", new_src, Some(old_src))
                .unwrap();
        assert_eq!(breaks_trunc.len(), 900);
        assert!(matches!(
            load_index_cache(&git_dir),
            IndexLoadOutcome::Valid(_)
        ));

        // 4. Corruption test #2: 1-byte flip in body (CRC32 mismatch) -> auto-rebuilds without error!
        let mut flipped = fs::read(&cache_p).unwrap();
        let mid = flipped.len() / 2;
        flipped[mid] ^= 0xFF;
        fs::write(&cache_p, &flipped).unwrap();
        assert!(matches!(
            load_index_cache(&git_dir),
            IndexLoadOutcome::Corrupt
        ));
        let breaks_crc =
            check_callers_using_index(ws.path(), &git_dir, "src/f1.ts", new_src, Some(old_src))
                .unwrap();
        assert_eq!(breaks_crc.len(), 900);

        // 5. Corruption test #3: old format version in header -> auto-rebuilds without error!
        let mut old_ver = fs::read(&cache_p).unwrap();
        old_ver[8..12].copy_from_slice(&0u32.to_le_bytes());
        fs::write(&cache_p, &old_ver).unwrap();
        assert!(matches!(
            load_index_cache(&git_dir),
            IndexLoadOutcome::Corrupt
        ));
        let breaks_ver =
            check_callers_using_index(ws.path(), &git_dir, "src/f1.ts", new_src, Some(old_src))
                .unwrap();
        assert_eq!(breaks_ver.len(), 900);
        assert!(matches!(
            load_index_cache(&git_dir),
            IndexLoadOutcome::Valid(_)
        ));
    }

    #[cfg(unix)]
    #[test]
    fn transient_read_dir_failure_preserves_existing_callers_and_reports_breaks() {
        use std::os::unix::fs::PermissionsExt;
        use std::path::PathBuf;

        struct PermsRestore(PathBuf);
        impl Drop for PermsRestore {
            fn drop(&mut self) {
                let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755));
            }
        }

        let ws = tempfile::TempDir::new().unwrap();
        let git_dir = ws.path().join(".git");
        let lib_dir = ws.path().join("src/lib");
        let callers_dir = ws.path().join("src/callers");
        fs::create_dir_all(&git_dir).unwrap();
        fs::create_dir_all(&lib_dir).unwrap();
        fs::create_dir_all(&callers_dir).unwrap();

        let old_src = "export function calc(x: number) { return x; }\n";
        let new_src = "export function calc(x: number, y: number) { return x + y; }\n";
        fs::write(lib_dir.join("math.ts"), old_src).unwrap();
        fs::write(
            callers_dir.join("use_math.ts"),
            "import { calc } from '../lib/math';\nexport const v = calc(1);\n",
        )
        .unwrap();

        build_or_refresh_full_index(ws.path(), &git_dir).unwrap();

        // Make `src/callers` traverse-only (`--x--x--x`): `fs::read_dir` fails with PermissionDenied,
        // while `ws_root.join("src/callers/use_math.ts").exists()` still succeeds!
        let _restore = PermsRestore(callers_dir.clone());
        fs::set_permissions(&callers_dir, fs::Permissions::from_mode(0o111)).unwrap();
        if fs::read_dir(&callers_dir).is_ok() {
            // Running as root ignores 0o111 read restrictions; skip assertion in root container.
            return;
        }

        fs::write(lib_dir.join("math.ts"), new_src).unwrap();
        let breaks = check_callers_using_index(
            ws.path(),
            &git_dir,
            "src/lib/math.ts",
            new_src,
            Some(old_src),
        )
        .unwrap();
        assert_eq!(
            breaks.len(),
            1,
            "transient read_dir failure must not drop existing caller nodes"
        );
    }
}
