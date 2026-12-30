#![forbid(unsafe_code)]

use std::collections::{BTreeSet, HashMap};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::SystemTime;

use anyhow::{bail, Context, Result};
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use flate2::Compression;
use sha1::{Digest, Sha1};

pub const GIT_OBJ_COMMIT: u8 = 1;
pub const GIT_OBJ_TREE: u8 = 2;
pub const GIT_OBJ_BLOB: u8 = 3;
pub const GIT_OBJ_TAG: u8 = 4;
const GIT_OBJ_OFS_DELTA: u8 = 6;
const GIT_OBJ_REF_DELTA: u8 = 7;

const MAX_DELTA_DEPTH: usize = 64;
const MAX_PACK_OBJ_BYTES: usize = 256 * 1024 * 1024;
const PACK_CACHE_CAP: usize = 32;
const HEAD_TREE_CACHE_CAP: usize = 16;
const HEAD_PATH_CACHE_CAP: usize = 8192;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitRepoPaths {
    pub repo_top: PathBuf,
    /// Per-worktree git directory (e.g. `.git` or `.git/worktrees/<name>`).
    pub git_dir: PathBuf,
    /// Shared git directory holding `objects/` and shared `refs/` (`.git`).
    pub common_git_dir: PathBuf,
}

/// Pure-Rust Git repository discovery (0 subprocesses, supports regular repos & `git worktree`).
pub fn discover_git_repo(start: &Path) -> Option<GitRepoPaths> {
    let mut cur = if start.is_file() {
        start.parent()?.to_path_buf()
    } else {
        start.to_path_buf()
    };

    loop {
        let dot_git = cur.join(".git");
        if dot_git.is_dir() {
            return Some(GitRepoPaths {
                repo_top: cur,
                git_dir: dot_git.clone(),
                common_git_dir: dot_git,
            });
        }
        if dot_git.is_file() {
            if let Ok(raw) = fs::read_to_string(&dot_git) {
                if let Some(rest) = raw.trim().strip_prefix("gitdir:") {
                    let gdir_raw = PathBuf::from(rest.trim());
                    let git_dir = if gdir_raw.is_absolute() {
                        gdir_raw
                    } else {
                        cur.join(gdir_raw)
                    };
                    let git_dir = fs::canonicalize(&git_dir).unwrap_or(git_dir);
                    let common_git_dir = resolve_common_git_dir(&git_dir);
                    return Some(GitRepoPaths {
                        repo_top: cur,
                        git_dir,
                        common_git_dir,
                    });
                }
            }
        }
        if !cur.pop() {
            return None;
        }
    }
}

fn resolve_common_git_dir(git_dir: &Path) -> PathBuf {
    let commondir_file = git_dir.join("commondir");
    if let Ok(raw) = fs::read_to_string(&commondir_file) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            let resolved = if p.is_absolute() { p } else { git_dir.join(p) };
            return fs::canonicalize(&resolved).unwrap_or(resolved);
        }
    }
    git_dir.to_path_buf()
}

/// Pure-Rust HEAD OID and current branch reader (0 subprocesses).
pub fn read_head_and_branch(repo: &GitRepoPaths) -> (Option<String>, String) {
    let head_path = repo.git_dir.join("HEAD");
    let Ok(raw) = fs::read_to_string(&head_path) else {
        return (None, String::new());
    };
    let trimmed = raw.trim();
    if let Some(ref_name) = trimmed.strip_prefix("ref:") {
        let ref_name = ref_name.trim();
        let branch = ref_name
            .strip_prefix("refs/heads/")
            .unwrap_or(ref_name)
            .to_string();
        let oid = resolve_ref_oid(repo, ref_name);
        (oid, branch)
    } else if is_hex_oid(trimmed) {
        (Some(trimmed.to_string()), "HEAD".to_string())
    } else {
        (None, String::new())
    }
}

fn resolve_ref_oid(repo: &GitRepoPaths, ref_name: &str) -> Option<String> {
    // 1. Loose ref under worktree git_dir or common_git_dir
    for base in [&repo.git_dir, &repo.common_git_dir] {
        let p = base.join(ref_name);
        if let Ok(val) = fs::read_to_string(&p) {
            let t = val.trim();
            if is_hex_oid(t) {
                return Some(t.to_string());
            }
            if let Some(sym) = t.strip_prefix("ref:") {
                return resolve_ref_oid(repo, sym.trim());
            }
        }
    }

    // 2. Fallback to `packed-refs`
    let packed = repo.common_git_dir.join("packed-refs");
    if let Ok(text) = fs::read_to_string(&packed) {
        for line in text.lines() {
            let l = line.trim();
            if l.is_empty() || l.starts_with('#') || l.starts_with('^') {
                continue;
            }
            if let Some((oid, rname)) = l.split_once(' ') {
                if rname.trim() == ref_name && is_hex_oid(oid) {
                    return Some(oid.to_string());
                }
            }
        }
    }
    None
}

fn packed_refs_contains(common_git_dir: &Path, ref_name: &str) -> bool {
    let packed = common_git_dir.join("packed-refs");
    let Ok(text) = fs::read_to_string(&packed) else {
        return false;
    };
    text.lines().any(|line| {
        let l = line.trim();
        !l.is_empty()
            && !l.starts_with('#')
            && !l.starts_with('^')
            && l.split_once(' ')
                .is_some_and(|(_, rname)| rname.trim() == ref_name)
    })
}

fn is_hex_oid(s: &str) -> bool {
    (s.len() == 40 || s.len() == 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

#[inline]
fn decode_hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn hex_to_sha1(hex: &str) -> Option<[u8; 20]> {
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

fn sha1_to_hex(raw: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut buf = Vec::with_capacity(raw.len() * 2);
    for &b in raw {
        buf.push(HEX[(b >> 4) as usize]);
        buf.push(HEX[(b & 0x0f) as usize]);
    }
    String::from_utf8(buf).expect("valid ascii hex")
}

fn compute_git_object_sha1(kind: &str, content: &[u8]) -> [u8; 20] {
    let header = format!("{kind} {}\0", content.len());
    let mut hasher = Sha1::new();
    hasher.update(header.as_bytes());
    hasher.update(content);
    hasher.finalize().into()
}

/// Compute exact Git blob SHA-1 OID (`sha1("blob <len>\0" + content)`).
pub fn compute_blob_oid(content: &[u8]) -> String {
    sha1_to_hex(&compute_git_object_sha1("blob", content))
}

fn write_loose_git_object(common_git_dir: &Path, kind: &str, content: &[u8]) -> Result<String> {
    let oid = sha1_to_hex(&compute_git_object_sha1(kind, content));
    let (prefix, rest) = oid.split_at(2);
    let obj_dir = common_git_dir.join("objects").join(prefix);
    let obj_path = obj_dir.join(rest);
    if obj_path.is_file() {
        return Ok(oid);
    }

    fs::create_dir_all(&obj_dir)
        .with_context(|| format!("failed creating git object dir {}", obj_dir.display()))?;

    let header = format!("{kind} {}\0", content.len());
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(header.as_bytes())?;
    encoder.write_all(content)?;
    let compressed = encoder.finish()?;

    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = obj_dir.join(format!(
        "tmp_muninn_{}_{}_{}",
        std::process::id(),
        seq,
        rest
    ));
    fs::write(&tmp_path, &compressed)?;

    // Content-addressed objects are immutable; if another process raced and created it, clean up tmp.
    if let Err(err) = fs::rename(&tmp_path, &obj_path) {
        let _ = fs::remove_file(&tmp_path);
        if !obj_path.is_file() {
            return Err(err).with_context(|| {
                format!("failed renaming loose {kind} into {}", obj_path.display())
            });
        }
    }

    Ok(oid)
}

/// Write a Git loose blob object directly into `<common_git_dir>/objects/xx/<38hex>` in pure Rust.
/// Spawns 0 subprocesses and skips writing when the content-addressed object already exists.
pub fn write_loose_blob(repo: &GitRepoPaths, content: &[u8]) -> Result<String> {
    write_loose_git_object(&repo.common_git_dir, "blob", content)
}

/// Fast path for a regular-file OID supplied by Git itself. A packed,
/// linked, oversized or malformed object is a cache miss. Do not run Git
/// here or allocate based on an untrusted object header.
pub fn bounded_loose_blob(repo: &GitRepoPaths, oid: &str, limit: usize) -> Option<Vec<u8>> {
    if oid.len() != 40 || !is_hex_oid(oid) {
        return None;
    }
    let objects = repo.common_git_dir.join("objects");
    let fanout = objects.join(&oid[..2]);
    let path = fanout.join(&oid[2..]);
    if !objects.symlink_metadata().ok()?.is_dir()
        || !fanout.symlink_metadata().ok()?.is_dir()
        || !path.symlink_metadata().ok()?.is_file()
    {
        return None;
    }
    let input = fs::File::open(path)
        .ok()?
        .take(limit.checked_add(4096)? as u64);
    let mut data = Vec::new();
    ZlibDecoder::new(input)
        .take(limit.checked_add(48)? as u64)
        .read_to_end(&mut data)
        .ok()?;
    let nul = data.iter().position(|b| *b == 0)?;
    let bytes = data.get(nul + 1..)?;
    if bytes.len() > limit
        || data[..nul] != *format!("blob {}", bytes.len()).as_bytes()
        || compute_blob_oid(bytes) != oid
    {
        return None;
    }
    Some(bytes.to_vec())
}

// ============================================================================
// Pure-Rust Git Object Database (Loose + Packfile `.idx` v2 / `.pack` Reader)
// ============================================================================

struct PackIndex {
    pack_path: PathBuf,
    fanout: [u32; 256],
    oids: Vec<[u8; 20]>,
    offsets: Vec<u64>,
}

impl PackIndex {
    fn parse_v2(idx_path: &Path) -> Option<Self> {
        let pack_path = idx_path.with_extension("pack");
        if !pack_path.is_file() {
            return None;
        }
        let data = fs::read(idx_path).ok()?;
        if data.len() < 1032 + 40 || &data[..8] != b"\xfftOc\x00\x00\x00\x02" {
            return None;
        }

        let mut fanout = [0u32; 256];
        let mut prev = 0u32;
        for (i, slot) in fanout.iter_mut().enumerate() {
            let off = 8 + i * 4;
            let val = u32::from_be_bytes([data[off], data[off + 1], data[off + 2], data[off + 3]]);
            if val < prev {
                return None;
            }
            *slot = val;
            prev = val;
        }

        let count = fanout[255] as usize;
        let oids_start = 1032usize;
        let crc_start = oids_start.checked_add(count.checked_mul(20)?)?;
        let off4_start = crc_start.checked_add(count.checked_mul(4)?)?;
        let off8_start = off4_start.checked_add(count.checked_mul(4)?)?;
        let min_total = off8_start.checked_add(40)?;
        if data.len() < min_total {
            return None;
        }
        let trailer_start = data.len() - 40;

        let mut oids = Vec::with_capacity(count);
        for i in 0..count {
            let base = oids_start + i * 20;
            let mut sha = [0u8; 20];
            sha.copy_from_slice(&data[base..base + 20]);
            oids.push(sha);
        }

        let mut offsets = Vec::with_capacity(count);
        for i in 0..count {
            let base = off4_start + i * 4;
            let raw =
                u32::from_be_bytes([data[base], data[base + 1], data[base + 2], data[base + 3]]);
            if (raw & 0x8000_0000) == 0 {
                offsets.push(raw as u64);
            } else {
                let large_idx = (raw & 0x7fff_ffff) as usize;
                let lbase = off8_start.checked_add(large_idx.checked_mul(8)?)?;
                if lbase.checked_add(8)? > trailer_start {
                    return None;
                }
                let off64 = u64::from_be_bytes([
                    data[lbase],
                    data[lbase + 1],
                    data[lbase + 2],
                    data[lbase + 3],
                    data[lbase + 4],
                    data[lbase + 5],
                    data[lbase + 6],
                    data[lbase + 7],
                ]);
                offsets.push(off64);
            }
        }

        Some(Self {
            pack_path,
            fanout,
            oids,
            offsets,
        })
    }

    #[inline]
    fn lookup(&self, oid: &[u8; 20]) -> Option<u64> {
        let first = oid[0] as usize;
        let lo = if first == 0 {
            0
        } else {
            self.fanout[first - 1] as usize
        };
        let hi = self.fanout[first] as usize;
        let slice = self.oids.get(lo..hi)?;
        let rel = slice.binary_search(oid).ok()?;
        self.offsets.get(lo + rel).copied()
    }
}

struct CachedPackSet {
    dir_mtime: Option<SystemTime>,
    idx_names: Vec<(String, u64)>,
    packs: Vec<PackIndex>,
}

static PACK_SET_CACHE: LazyLock<Mutex<HashMap<PathBuf, Arc<CachedPackSet>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn list_pack_idx_entries(pack_dir: &Path) -> Vec<(String, u64, PathBuf)> {
    let Ok(rd) = fs::read_dir(pack_dir) else {
        return Vec::new();
    };
    let mut entries = Vec::new();
    for entry in rd.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("idx") {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        let len = entry.metadata().map(|m| m.len()).unwrap_or(0);
        entries.push((name, len, path));
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    entries
}

fn load_pack_set_uncached(common_git_dir: &Path) -> Arc<CachedPackSet> {
    let pack_dir = common_git_dir.join("objects").join("pack");
    let dir_mtime = fs::metadata(&pack_dir).and_then(|m| m.modified()).ok();
    let idx_entries = list_pack_idx_entries(&pack_dir);
    let mut idx_names = Vec::with_capacity(idx_entries.len());
    let mut packs = Vec::with_capacity(idx_entries.len());
    for (name, len, path) in idx_entries {
        idx_names.push((name, len));
        if let Some(parsed) = PackIndex::parse_v2(&path) {
            packs.push(parsed);
        }
    }
    Arc::new(CachedPackSet {
        dir_mtime,
        idx_names,
        packs,
    })
}

fn get_pack_set(common_git_dir: &Path, force_check_entries: bool) -> Arc<CachedPackSet> {
    let pack_dir = common_git_dir.join("objects").join("pack");
    let cur_mtime = fs::metadata(&pack_dir).and_then(|m| m.modified()).ok();

    if let Ok(guard) = PACK_SET_CACHE.lock() {
        if let Some(cached) = guard.get(common_git_dir) {
            if !force_check_entries && cached.dir_mtime == cur_mtime {
                return Arc::clone(cached);
            }
            if force_check_entries {
                let live_names: Vec<(String, u64)> = list_pack_idx_entries(&pack_dir)
                    .into_iter()
                    .map(|(n, l, _)| (n, l))
                    .collect();
                if cached.idx_names == live_names {
                    return Arc::clone(cached);
                }
            }
        }
    }

    let fresh = load_pack_set_uncached(common_git_dir);
    if let Ok(mut guard) = PACK_SET_CACHE.lock() {
        if guard.len() >= PACK_CACHE_CAP {
            guard.clear();
        }
        guard.insert(common_git_dir.to_path_buf(), Arc::clone(&fresh));
    }
    fresh
}

fn read_u8(r: &mut impl Read) -> Option<u8> {
    let mut b = [0u8; 1];
    r.read_exact(&mut b).ok()?;
    Some(b[0])
}

fn inflate_exact_from_reader(reader: &mut impl Read, expected_size: usize) -> Option<Vec<u8>> {
    if expected_size > MAX_PACK_OBJ_BYTES {
        return None;
    }
    let mut out = Vec::with_capacity(expected_size.min(16 * 1024 * 1024));
    let cap = (expected_size as u64).checked_add(1)?;
    ZlibDecoder::new(reader)
        .take(cap)
        .read_to_end(&mut out)
        .ok()?;
    (out.len() == expected_size).then_some(out)
}

fn read_le_varint(buf: &[u8], pos: &mut usize) -> Option<usize> {
    let mut val: usize = 0;
    let mut shift: u32 = 0;
    loop {
        let b = *buf.get(*pos)?;
        *pos += 1;
        if shift >= (usize::BITS - 1) {
            return None;
        }
        val |= ((b & 0x7f) as usize) << shift;
        if (b & 0x80) == 0 {
            return Some(val);
        }
        shift += 7;
    }
}

fn apply_git_delta(base: &[u8], delta: &[u8]) -> Option<Vec<u8>> {
    let mut pos = 0usize;
    let src_size = read_le_varint(delta, &mut pos)?;
    if src_size != base.len() {
        return None;
    }
    let dst_size = read_le_varint(delta, &mut pos)?;
    if dst_size > MAX_PACK_OBJ_BYTES {
        return None;
    }
    let mut out = Vec::with_capacity(dst_size);

    while pos < delta.len() {
        let cmd = delta[pos];
        pos += 1;
        if (cmd & 0x80) != 0 {
            let mut cp_off: usize = 0;
            if (cmd & 0x01) != 0 {
                cp_off |= *delta.get(pos)? as usize;
                pos += 1;
            }
            if (cmd & 0x02) != 0 {
                cp_off |= (*delta.get(pos)? as usize) << 8;
                pos += 1;
            }
            if (cmd & 0x04) != 0 {
                cp_off |= (*delta.get(pos)? as usize) << 16;
                pos += 1;
            }
            if (cmd & 0x08) != 0 {
                cp_off |= (*delta.get(pos)? as usize) << 24;
                pos += 1;
            }

            let mut cp_size: usize = 0;
            if (cmd & 0x10) != 0 {
                cp_size |= *delta.get(pos)? as usize;
                pos += 1;
            }
            if (cmd & 0x20) != 0 {
                cp_size |= (*delta.get(pos)? as usize) << 8;
                pos += 1;
            }
            if (cmd & 0x40) != 0 {
                cp_size |= (*delta.get(pos)? as usize) << 16;
                pos += 1;
            }
            if cp_size == 0 {
                cp_size = 0x10000;
            }

            let cp_end = cp_off.checked_add(cp_size)?;
            if cp_end > base.len() || out.len().checked_add(cp_size)? > dst_size {
                return None;
            }
            out.extend_from_slice(&base[cp_off..cp_end]);
        } else if cmd != 0 {
            let ins_len = cmd as usize;
            let ins_end = pos.checked_add(ins_len)?;
            if ins_end > delta.len() || out.len().checked_add(ins_len)? > dst_size {
                return None;
            }
            out.extend_from_slice(&delta[pos..ins_end]);
            pos = ins_end;
        } else {
            return None;
        }
    }

    (out.len() == dst_size).then_some(out)
}

fn header_kind_to_type_id(header: &str) -> Option<u8> {
    let kind = header.split_once(' ').map(|(k, _)| k).unwrap_or(header);
    match kind {
        "commit" => Some(GIT_OBJ_COMMIT),
        "tree" => Some(GIT_OBJ_TREE),
        "blob" => Some(GIT_OBJ_BLOB),
        "tag" => Some(GIT_OBJ_TAG),
        _ => None,
    }
}

/// Pure-Rust reader for loose Git objects (`commit` / `tree` / `blob`). Spawns 0 subprocesses.
fn read_loose_object_raw(common_git_dir: &Path, oid: &str) -> Option<(String, Vec<u8>)> {
    if !is_hex_oid(oid) {
        return None;
    }
    let (prefix, rest) = oid.split_at(2);
    let obj_path = common_git_dir.join("objects").join(prefix).join(rest);
    if !obj_path.is_file() {
        return None;
    }
    let compressed = fs::read(&obj_path).ok()?;
    let mut decoder = ZlibDecoder::new(&compressed[..]);
    let mut raw = Vec::new();
    decoder.read_to_end(&mut raw).ok()?;
    let nul_pos = raw.iter().position(|&b| b == 0)?;
    let header = std::str::from_utf8(&raw[..nul_pos]).ok()?.to_string();
    raw.drain(..=nul_pos);
    Some((header, raw))
}

fn read_packed_object_at(
    common_git_dir: &Path,
    pack_set: &CachedPackSet,
    pack_idx: usize,
    offset: u64,
    depth: usize,
) -> Option<(u8, Vec<u8>)> {
    if depth > MAX_DELTA_DEPTH || offset < 12 {
        return None;
    }
    let pack = pack_set.packs.get(pack_idx)?;
    let mut file = File::open(&pack.pack_path).ok()?;
    file.seek(SeekFrom::Start(offset)).ok()?;
    let mut reader = BufReader::with_capacity(8192, file);

    let b0 = read_u8(&mut reader)?;
    let obj_type = (b0 >> 4) & 0x07;
    let mut size: usize = (b0 & 0x0f) as usize;
    let mut shift: u32 = 4;
    let mut cur = b0;
    while (cur & 0x80) != 0 {
        cur = read_u8(&mut reader)?;
        if shift >= (usize::BITS - 1) {
            return None;
        }
        size |= ((cur & 0x7f) as usize) << shift;
        shift += 7;
    }

    match obj_type {
        GIT_OBJ_COMMIT | GIT_OBJ_TREE | GIT_OBJ_BLOB | GIT_OBJ_TAG => {
            let data = inflate_exact_from_reader(&mut reader, size)?;
            Some((obj_type, data))
        }
        GIT_OBJ_OFS_DELTA => {
            let mut c = read_u8(&mut reader)?;
            let mut rel_off: u64 = (c & 0x7f) as u64;
            while (c & 0x80) != 0 {
                rel_off = rel_off.checked_add(1)?;
                if rel_off >= (1u64 << 57) {
                    return None;
                }
                c = read_u8(&mut reader)?;
                rel_off = (rel_off << 7) + ((c & 0x7f) as u64);
            }
            let base_offset = offset.checked_sub(rel_off)?;
            let delta = inflate_exact_from_reader(&mut reader, size)?;
            drop(reader);
            let (base_type, base_data) =
                read_packed_object_at(common_git_dir, pack_set, pack_idx, base_offset, depth + 1)?;
            let out = apply_git_delta(&base_data, &delta)?;
            Some((base_type, out))
        }
        GIT_OBJ_REF_DELTA => {
            let mut base_oid = [0u8; 20];
            reader.read_exact(&mut base_oid).ok()?;
            let delta = inflate_exact_from_reader(&mut reader, size)?;
            drop(reader);
            let (base_type, base_data) =
                odb_read_by_sha1(common_git_dir, pack_set, &base_oid, depth + 1)?;
            let out = apply_git_delta(&base_data, &delta)?;
            Some((base_type, out))
        }
        _ => None,
    }
}

fn odb_read_by_sha1(
    common_git_dir: &Path,
    pack_set: &CachedPackSet,
    sha: &[u8; 20],
    depth: usize,
) -> Option<(u8, Vec<u8>)> {
    if depth > MAX_DELTA_DEPTH {
        return None;
    }
    let hex = sha1_to_hex(sha);
    if let Some((hdr, body)) = read_loose_object_raw(common_git_dir, &hex) {
        let tid = header_kind_to_type_id(&hdr)?;
        return Some((tid, body));
    }
    for (pidx, pack) in pack_set.packs.iter().enumerate() {
        if let Some(off) = pack.lookup(sha) {
            if let Some(res) = read_packed_object_at(common_git_dir, pack_set, pidx, off, depth) {
                return Some(res);
            }
        }
    }
    None
}

/// Check whether `hex_oid` exists locally in loose objects or `.idx` v2 packfiles (0 git subprocesses
/// on standard repositories; falls back to `git cat-file -e` only if `objects/info/alternates` is used).
pub fn odb_has_object(repo: &GitRepoPaths, hex_oid: &str) -> bool {
    if !is_hex_oid(hex_oid) {
        return false;
    }
    let (prefix, rest) = hex_oid.split_at(2);
    if repo
        .common_git_dir
        .join("objects")
        .join(prefix)
        .join(rest)
        .is_file()
    {
        return true;
    }
    if let Some(sha) = hex_to_sha1(hex_oid) {
        let pack_set = get_pack_set(&repo.common_git_dir, false);
        if pack_set
            .packs
            .iter()
            .any(|p| p.lookup(&sha).is_some() && p.pack_path.is_file())
        {
            return true;
        }
        // Re-check `.idx` directory listing once in case `git gc` ran within the same timestamp tick
        let refreshed = get_pack_set(&repo.common_git_dir, true);
        if !Arc::ptr_eq(&pack_set, &refreshed)
            && refreshed
                .packs
                .iter()
                .any(|p| p.lookup(&sha).is_some() && p.pack_path.is_file())
        {
            return true;
        }
    }
    if repo
        .common_git_dir
        .join("objects/info/alternates")
        .is_file()
        || hex_oid.len() == 64
    {
        return Command::new("git")
            .env("GIT_NO_LAZY_FETCH", "1")
            .args([
                "--git-dir",
                &repo.common_git_dir.to_string_lossy(),
                "cat-file",
                "-e",
                hex_oid,
            ])
            .status()
            .is_ok_and(|s| s.success());
    }
    false
}

/// Read any Git object (`1=commit, 2=tree, 3=blob, 4=tag`) from loose objects or `.pack` files
/// in 100% safe Rust (0 subprocesses).
pub fn odb_read_object(repo: &GitRepoPaths, hex_oid: &str) -> Option<(u8, Vec<u8>)> {
    if !is_hex_oid(hex_oid) {
        return None;
    }
    if let Some((hdr, body)) = read_loose_object_raw(&repo.common_git_dir, hex_oid) {
        let tid = header_kind_to_type_id(&hdr)?;
        return Some((tid, body));
    }
    let sha = hex_to_sha1(hex_oid)?;
    let pack_set = get_pack_set(&repo.common_git_dir, false);
    for (pidx, pack) in pack_set.packs.iter().enumerate() {
        if let Some(off) = pack.lookup(&sha) {
            if let Some(res) = read_packed_object_at(&repo.common_git_dir, &pack_set, pidx, off, 0)
            {
                return Some(res);
            }
        }
    }
    let refreshed = get_pack_set(&repo.common_git_dir, true);
    if !Arc::ptr_eq(&pack_set, &refreshed) {
        for (pidx, pack) in refreshed.packs.iter().enumerate() {
            if let Some(off) = pack.lookup(&sha) {
                if let Some(res) =
                    read_packed_object_at(&repo.common_git_dir, &refreshed, pidx, off, 0)
                {
                    return Some(res);
                }
            }
        }
    }
    None
}

/// Read a Git blob by OID directly from loose or packed objects in pure Rust, falling back to
/// `git cat-file` only if an object is missing locally (e.g. alternates/partial clone).
pub fn read_blob(repo: &GitRepoPaths, oid: &str) -> Result<Option<Vec<u8>>> {
    if !is_hex_oid(oid) {
        return Ok(None);
    }
    let (prefix, rest) = oid.split_at(2);
    let obj_path = repo.common_git_dir.join("objects").join(prefix).join(rest);
    if obj_path.is_file() {
        let compressed = fs::read(&obj_path)?;
        let mut decoder = ZlibDecoder::new(&compressed[..]);
        let mut raw = Vec::new();
        decoder.read_to_end(&mut raw)?;
        let Some(nul_pos) = raw.iter().position(|&b| b == 0) else {
            bail!("corrupt git loose object {oid}: missing NUL header delimiter");
        };
        let header = std::str::from_utf8(&raw[..nul_pos]).unwrap_or("");
        if !header.starts_with("blob ") {
            bail!("git object {oid} is not a blob (header: {header})");
        }
        raw.drain(..=nul_pos);
        return Ok(Some(raw));
    }

    if let Some((obj_type, bytes)) = odb_read_object(repo, oid) {
        if obj_type != GIT_OBJ_BLOB {
            bail!("git packed object {oid} is not a blob (type_id: {obj_type})");
        }
        return Ok(Some(bytes));
    }

    // Rare fallback for git alternates / SHA-256 / partial clones
    if repo
        .common_git_dir
        .join("objects/info/alternates")
        .is_file()
        || oid.len() == 64
    {
        let out = Command::new("git")
            .env("GIT_NO_LAZY_FETCH", "1")
            .args([
                "--git-dir",
                &repo.common_git_dir.to_string_lossy(),
                "cat-file",
                "blob",
                oid,
            ])
            .output();
        if let Ok(o) = out {
            if o.status.success() {
                return Ok(Some(o.stdout));
            }
        }
    }
    Ok(None)
}

fn find_entry_oid_in_tree(tree_body: &[u8], target_name: &str) -> Option<String> {
    let mut idx = 0usize;
    while idx < tree_body.len() {
        let space = tree_body[idx..].iter().position(|&b| b == b' ')?;
        let name_start = idx + space + 1;
        let nul_rel = tree_body[name_start..].iter().position(|&b| b == 0)?;
        let name_end = name_start + nul_rel;
        let oid_start = name_end + 1;
        let oid_end = oid_start + 20;
        if oid_end > tree_body.len() {
            return None;
        }
        if let Ok(name) = std::str::from_utf8(&tree_body[name_start..name_end]) {
            if name == target_name {
                return Some(sha1_to_hex(&tree_body[oid_start..oid_end]));
            }
        }
        idx = oid_end;
    }
    None
}

/// Pure-Rust lookup of `HEAD:<rel_path>` blob OID from loose Git commit & tree objects (0 git spawns).
/// Returns `None` if HEAD is missing, the file is not in HEAD, or objects are packed.
pub fn read_loose_head_blob_oid(repo: &GitRepoPaths, rel_path: &str) -> Option<String> {
    let (head_oid_opt, _) = read_head_and_branch(repo);
    let commit_oid = head_oid_opt?;
    let (hdr, body) = read_loose_object_raw(&repo.common_git_dir, &commit_oid)?;
    if !hdr.starts_with("commit ") {
        return None;
    }
    let commit_text = std::str::from_utf8(&body).ok()?;
    let mut cur_tree_oid = commit_text
        .lines()
        .find_map(|l| l.strip_prefix("tree "))
        .map(str::trim)?
        .to_string();

    let norm = rel_path.replace('\\', "/");
    let parts: Vec<&str> = norm.split('/').filter(|s| !s.is_empty()).collect();
    if parts.is_empty() {
        return None;
    }
    for (i, part) in parts.iter().enumerate() {
        let (thdr, tbody) = read_loose_object_raw(&repo.common_git_dir, &cur_tree_oid)?;
        if !thdr.starts_with("tree ") {
            return None;
        }
        let next_oid = find_entry_oid_in_tree(&tbody, part)?;
        if i + 1 == parts.len() {
            return Some(next_oid);
        }
        cur_tree_oid = next_oid;
    }
    None
}

#[derive(Clone, Copy)]
enum TreeEntryKind {
    Tree,
    Blob,
    Gitlink,
}

type ParsedTreeMap = HashMap<String, (TreeEntryKind, String)>;

#[derive(Default)]
struct HeadCommitTreeCache {
    root_tree_oid: String,
    trees: HashMap<String, Arc<ParsedTreeMap>>,
    paths: HashMap<String, Option<String>>,
}

static HEAD_TREE_CACHE: LazyLock<Mutex<HashMap<(PathBuf, String), HeadCommitTreeCache>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn parse_tree_entries_map(tree_body: &[u8]) -> Option<ParsedTreeMap> {
    let mut map = HashMap::new();
    let mut idx = 0usize;
    while idx < tree_body.len() {
        let space = tree_body[idx..].iter().position(|&b| b == b' ')?;
        let mode = &tree_body[idx..idx + space];
        let name_start = idx + space + 1;
        let nul_rel = tree_body[name_start..].iter().position(|&b| b == 0)?;
        let name_end = name_start + nul_rel;
        let oid_start = name_end + 1;
        let oid_end = oid_start + 20;
        if oid_end > tree_body.len() {
            return None;
        }
        if let Ok(name) = std::str::from_utf8(&tree_body[name_start..name_end]) {
            let kind = if mode == b"40000" || mode == b"040000" {
                TreeEntryKind::Tree
            } else if mode == b"160000" {
                TreeEntryKind::Gitlink
            } else {
                TreeEntryKind::Blob
            };
            map.insert(
                name.to_string(),
                (kind, sha1_to_hex(&tree_body[oid_start..oid_end])),
            );
        }
        idx = oid_end;
    }
    Some(map)
}

#[derive(Clone)]
enum HeadPathLookup {
    FoundBlob(String),
    DefinitelyAbsent,
    MissingLocalObject,
}

fn lookup_head_blob_oid_cached(repo: &GitRepoPaths, norm_rel: &str) -> HeadPathLookup {
    let (head_oid_opt, _) = read_head_and_branch(repo);
    let Some(commit_oid) = head_oid_opt else {
        return HeadPathLookup::DefinitelyAbsent;
    };
    let parts: Vec<&str> = norm_rel.split('/').filter(|s| !s.is_empty()).collect();
    if parts.is_empty() {
        return HeadPathLookup::DefinitelyAbsent;
    }

    let cache_key = (repo.common_git_dir.clone(), commit_oid.clone());
    let mut root_tree_opt: Option<String> = None;

    if let Ok(guard) = HEAD_TREE_CACHE.lock() {
        if let Some(entry) = guard.get(&cache_key) {
            if let Some(hit) = entry.paths.get(norm_rel) {
                return match hit {
                    Some(oid) => HeadPathLookup::FoundBlob(oid.clone()),
                    None => HeadPathLookup::DefinitelyAbsent,
                };
            }
            if !entry.root_tree_oid.is_empty() {
                root_tree_opt = Some(entry.root_tree_oid.clone());
            }
        }
    }

    let root_tree_oid = match root_tree_opt {
        Some(t) => t,
        None => {
            let Some((ctype, cbody)) = odb_read_object(repo, &commit_oid) else {
                return HeadPathLookup::MissingLocalObject;
            };
            if ctype != GIT_OBJ_COMMIT {
                return HeadPathLookup::DefinitelyAbsent;
            }
            let Ok(ctext) = std::str::from_utf8(&cbody) else {
                return HeadPathLookup::DefinitelyAbsent;
            };
            let Some(tree_oid) = ctext
                .lines()
                .find_map(|l| l.strip_prefix("tree "))
                .map(|s| s.trim().to_string())
            else {
                return HeadPathLookup::DefinitelyAbsent;
            };
            if let Ok(mut guard) = HEAD_TREE_CACHE.lock() {
                if guard.len() >= HEAD_TREE_CACHE_CAP && !guard.contains_key(&cache_key) {
                    guard.clear();
                }
                guard.entry(cache_key.clone()).or_default().root_tree_oid = tree_oid.clone();
            }
            tree_oid
        }
    };

    let mut cur_tree_oid = root_tree_oid;
    let mut found_blob: Option<String> = None;

    for (i, &part) in parts.iter().enumerate() {
        let cached_tree = HEAD_TREE_CACHE.lock().ok().and_then(|g| {
            g.get(&cache_key)
                .and_then(|e| e.trees.get(&cur_tree_oid).cloned())
        });

        let tree_map = match cached_tree {
            Some(m) => m,
            None => {
                let Some((ttype, tbody)) = odb_read_object(repo, &cur_tree_oid) else {
                    return HeadPathLookup::MissingLocalObject;
                };
                if ttype != GIT_OBJ_TREE {
                    return HeadPathLookup::DefinitelyAbsent;
                }
                let Some(parsed) = parse_tree_entries_map(&tbody) else {
                    return HeadPathLookup::DefinitelyAbsent;
                };
                let arc_map = Arc::new(parsed);
                if let Ok(mut guard) = HEAD_TREE_CACHE.lock() {
                    if let Some(entry) = guard.get_mut(&cache_key) {
                        if entry.trees.len() < 1024 {
                            entry
                                .trees
                                .insert(cur_tree_oid.clone(), Arc::clone(&arc_map));
                        }
                    }
                }
                arc_map
            }
        };

        let Some((kind, next_oid)) = tree_map.get(part) else {
            found_blob = None;
            break;
        };

        if i + 1 == parts.len() {
            found_blob = match kind {
                TreeEntryKind::Blob => Some(next_oid.clone()),
                TreeEntryKind::Tree | TreeEntryKind::Gitlink => None,
            };
        } else {
            match kind {
                TreeEntryKind::Tree => cur_tree_oid = next_oid.clone(),
                TreeEntryKind::Blob | TreeEntryKind::Gitlink => {
                    found_blob = None;
                    break;
                }
            }
        }
    }

    if let Ok(mut guard) = HEAD_TREE_CACHE.lock() {
        if let Some(entry) = guard.get_mut(&cache_key) {
            if entry.paths.len() >= HEAD_PATH_CACHE_CAP {
                entry.paths.clear();
            }
            entry.paths.insert(norm_rel.to_string(), found_blob.clone());
        }
    }

    match found_blob {
        Some(oid) => HeadPathLookup::FoundBlob(oid),
        None => HeadPathLookup::DefinitelyAbsent,
    }
}

/// Pure-Rust lookup of `HEAD:<rel_path>` blob OID across both loose AND packed Git objects (0 git spawns).
pub fn read_head_blob_oid(repo: &GitRepoPaths, rel_path: &str) -> Option<String> {
    let norm = rel_path.replace('\\', "/");
    match lookup_head_blob_oid_cached(repo, &norm) {
        HeadPathLookup::FoundBlob(oid) => Some(oid),
        HeadPathLookup::DefinitelyAbsent | HeadPathLookup::MissingLocalObject => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiblingWorktreeInfo {
    pub name: String,
    pub repo: GitRepoPaths,
}

/// Enumerate all sibling worktrees sharing `repo.common_git_dir` (pure filesystem scan, 0 git spawns).
/// Excludes `repo` itself. Includes both linked worktrees (`<common>/worktrees/<name>`) and the main
/// worktree (`<common>`) when `repo` is itself a linked worktree.
pub fn discover_sibling_worktrees(repo: &GitRepoPaths) -> Vec<SiblingWorktreeInfo> {
    let self_git_dir = fs::canonicalize(&repo.git_dir).unwrap_or_else(|_| repo.git_dir.clone());
    let common_canon =
        fs::canonicalize(&repo.common_git_dir).unwrap_or_else(|_| repo.common_git_dir.clone());

    let mut out = Vec::new();

    // 1. Main worktree (when current repo is a linked worktree)
    if self_git_dir != common_canon {
        if let Some(main_top) = common_canon.parent() {
            let name = main_top
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "main".to_string());
            out.push(SiblingWorktreeInfo {
                name,
                repo: GitRepoPaths {
                    repo_top: main_top.to_path_buf(),
                    git_dir: common_canon.clone(),
                    common_git_dir: common_canon.clone(),
                },
            });
        }
    }

    // 2. Linked worktrees under `<common_git_dir>/worktrees/*`
    let wt_root = common_canon.join("worktrees");
    if let Ok(rd) = fs::read_dir(&wt_root) {
        for entry in rd.flatten() {
            let wt_git_dir = entry.path();
            if !wt_git_dir.is_dir() {
                continue;
            }
            let wt_canon = fs::canonicalize(&wt_git_dir).unwrap_or_else(|_| wt_git_dir.clone());
            if wt_canon == self_git_dir {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            let wt_top = fs::read_to_string(wt_canon.join("gitdir"))
                .ok()
                .and_then(|s| {
                    let trimmed = s.trim();
                    if trimmed.is_empty() {
                        return None;
                    }
                    PathBuf::from(trimmed).parent().map(Path::to_path_buf)
                })
                .unwrap_or_else(|| wt_canon.clone());
            out.push(SiblingWorktreeInfo {
                name,
                repo: GitRepoPaths {
                    repo_top: wt_top,
                    git_dir: wt_canon,
                    common_git_dir: common_canon.clone(),
                },
            });
        }
    }

    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Pure-Rust-first blob reader with lazy `git cat-file --batch` fallback ONLY for alternates/SHA-256.
pub(crate) struct BlobReader<'a> {
    repo: &'a GitRepoPaths,
    child: Option<Child>,
}

impl<'a> BlobReader<'a> {
    pub(crate) fn new(repo: &'a GitRepoPaths) -> Self {
        Self { repo, child: None }
    }

    pub(crate) fn head(&mut self, path: &str) -> Option<Vec<u8>> {
        let norm = path.replace('\\', "/");
        match lookup_head_blob_oid_cached(self.repo, &norm) {
            HeadPathLookup::FoundBlob(oid) => {
                if let Some((GIT_OBJ_BLOB, bytes)) = odb_read_object(self.repo, &oid) {
                    return Some(bytes);
                }
            }
            HeadPathLookup::DefinitelyAbsent => return None,
            HeadPathLookup::MissingLocalObject => {}
        }
        if path.contains(['\n', '\r']) {
            return read_head_file_blob(self.repo, path);
        }
        self.read(&format!("HEAD:{norm}"))
            .unwrap_or_else(|_| read_head_file_blob(self.repo, path))
    }

    pub(crate) fn blob(&mut self, oid: &str) -> Option<Vec<u8>> {
        if !is_hex_oid(oid) {
            return None;
        }
        if let Some((GIT_OBJ_BLOB, bytes)) = odb_read_object(self.repo, oid) {
            return Some(bytes);
        }
        if !self
            .repo
            .common_git_dir
            .join("objects/info/alternates")
            .is_file()
            && oid.len() == 40
        {
            return None;
        }
        self.read(oid)
            .unwrap_or_else(|_| read_blob(self.repo, oid).ok().flatten())
    }

    fn read(&mut self, spec: &str) -> Result<Option<Vec<u8>>> {
        let child = match &mut self.child {
            Some(child) => child,
            None => self.child.insert(
                Command::new("git")
                    .current_dir(&self.repo.repo_top)
                    .args(["cat-file", "--batch"])
                    .env("GIT_NO_LAZY_FETCH", "1")
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .spawn()?,
            ),
        };
        let result = Self::request(child, spec);
        if result.is_err() {
            // A partial reply cannot be reused for the next path.
            self.close();
        }
        result
    }

    fn request(child: &mut Child, spec: &str) -> Result<Option<Vec<u8>>> {
        writeln!(child.stdin.as_mut().unwrap(), "{spec}")?;
        let mut out = BufReader::new(child.stdout.as_mut().unwrap());
        let mut header = String::new();
        out.read_line(&mut header)?;
        if header.ends_with(" missing\n") {
            return Ok(None);
        }
        let mut fields = header.split_ascii_whitespace();
        let _oid = fields.next().context("missing cat-file oid")?;
        let kind = fields.next().context("missing cat-file type")?;
        let size: u64 = fields.next().context("missing cat-file size")?.parse()?;
        let mut body = Vec::new();
        let n = out.by_ref().take(size).read_to_end(&mut body)?;
        let mut end = [0];
        out.read_exact(&mut end)?;
        if n as u64 != size || end != *b"\n" {
            bail!("invalid cat-file response");
        }
        Ok((kind == "blob").then_some(body))
    }

    fn close(&mut self) {
        if let Some(mut child) = self.child.take() {
            // Drop the output pipe even on protocol errors before waiting.
            drop(child.stdout.take());
            let _ = child.wait();
        }
    }
}

impl Drop for BlobReader<'_> {
    fn drop(&mut self) {
        self.close();
    }
}

/// Read `HEAD:<rel_path>` bytes purely in Rust across loose & packed objects (0 subprocesses on
/// normal repos), falling back to `git cat-file` only when an object is missing locally.
pub fn read_head_file_blob(repo: &GitRepoPaths, rel_path: &str) -> Option<Vec<u8>> {
    let norm = rel_path.replace('\\', "/");
    match lookup_head_blob_oid_cached(repo, &norm) {
        HeadPathLookup::FoundBlob(oid) => {
            if let Some((GIT_OBJ_BLOB, bytes)) = odb_read_object(repo, &oid) {
                return Some(bytes);
            }
        }
        HeadPathLookup::DefinitelyAbsent => return None,
        HeadPathLookup::MissingLocalObject => {}
    }

    let spec = format!("HEAD:{norm}");
    let out = Command::new("git")
        .env("GIT_NO_LAZY_FETCH", "1")
        .args([
            "-C",
            &repo.repo_top.to_string_lossy(),
            "cat-file",
            "blob",
            &spec,
        ])
        .output()
        .ok()?;
    if out.status.success() {
        Some(out.stdout)
    } else {
        None
    }
}

/// Compute the per-worktree GC keep-alive ref name (`refs/muninn/keep/<wt_key>`) so multiple
/// worktrees sharing `common_git_dir` never overwrite each other's pinned snapshot blobs.
pub fn keep_alive_ref_name(repo: &GitRepoPaths) -> String {
    let canon_git = fs::canonicalize(&repo.git_dir).unwrap_or_else(|_| repo.git_dir.clone());
    let canon_common =
        fs::canonicalize(&repo.common_git_dir).unwrap_or_else(|_| repo.common_git_dir.clone());
    let hash_hex = blake3::hash(canon_git.to_string_lossy().as_bytes()).to_hex();
    let short_hash = &hash_hex[..12];

    let raw_label = if canon_git == canon_common {
        "main".to_string()
    } else {
        canon_git
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "wt".to_string())
    };
    let sanitized: String = raw_label
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(32)
        .collect();
    let prefix = sanitized.trim_matches('_');
    let wt_key = if prefix.is_empty() {
        format!("wt-{short_hash}")
    } else {
        format!("{prefix}-{short_hash}")
    };
    format!("refs/muninn/keep/{wt_key}")
}

/// Pin all referenced blob OIDs in a synthetic parentless commit under `refs/muninn/keep/<wt_key>`
/// in 100% pure Rust (0 `git` subprocesses on the steady path!) so `git gc` never prunes active
/// ledger or undo blobs across any worktree. Never touches `git log` or `.git/index`.
pub fn keep_blobs_alive(repo: &GitRepoPaths, blob_oids: &[String]) -> Result<Option<String>> {
    let unique: BTreeSet<&str> = blob_oids
        .iter()
        .map(String::as_str)
        .filter(|oid| oid.len() == 40 && odb_has_object(repo, oid))
        .collect();
    if unique.is_empty() {
        return Ok(None);
    }

    let ref_name = keep_alive_ref_name(repo);

    // Migrate away from legacy flat `refs/muninn/keep` file ref if present, preventing Git
    // file-vs-directory collisions when creating `refs/muninn/keep/<wt_key>`.
    let legacy_loose = repo.common_git_dir.join("refs/muninn/keep");
    if legacy_loose.is_file() {
        let _ = fs::remove_file(&legacy_loose);
    }
    if packed_refs_contains(&repo.common_git_dir, "refs/muninn/keep") {
        let _ = Command::new("git")
            .args([
                "--git-dir",
                &repo.common_git_dir.to_string_lossy(),
                "update-ref",
                "-d",
                "refs/muninn/keep",
            ])
            .output();
    }

    // Build canonical sorted binary Git `tree` object (`"100644 b{idx:04}\0" + 20B raw SHA-1`)
    let mut entries: Vec<(String, [u8; 20])> = Vec::with_capacity(unique.len());
    for (idx, oid) in unique.iter().enumerate() {
        let Some(raw_sha) = hex_to_sha1(oid) else {
            continue;
        };
        entries.push((format!("b{idx:04}"), raw_sha));
    }
    if entries.is_empty() {
        return Ok(None);
    }
    entries.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));

    let mut tree_body = Vec::with_capacity(entries.len() * 34);
    for (name, raw_sha) in &entries {
        tree_body.extend_from_slice(b"100644 ");
        tree_body.extend_from_slice(name.as_bytes());
        tree_body.push(0);
        tree_body.extend_from_slice(raw_sha);
    }
    let tree_oid = write_loose_git_object(&repo.common_git_dir, "tree", &tree_body)?;

    // Build parentless Git `commit` object and write as loose object
    let commit_body = format!(
        "tree {tree_oid}\nauthor Muninn <muninn@local> 1700000000 +0000\ncommitter Muninn <muninn@local> 1700000000 +0000\n\nmuninn keep-alive\n"
    );
    let commit_oid =
        write_loose_git_object(&repo.common_git_dir, "commit", commit_body.as_bytes())?;

    // Atomically write `<common_git_dir>/refs/muninn/keep/<wt_key>` staging temp file outside `refs/`
    let ref_path = repo.common_git_dir.join(&ref_name);
    if let Some(parent) = ref_path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed creating ref dir {}", parent.display()))?;
    }
    let tmp_dir = repo.common_git_dir.join("muninn");
    fs::create_dir_all(&tmp_dir)?;
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_ref = tmp_dir.join(format!("keep_ref.tmp.{}.{seq}", std::process::id()));
    let ref_payload = format!("{commit_oid}\n");
    fs::write(&tmp_ref, ref_payload.as_bytes())?;
    if let Err(err) = fs::rename(&tmp_ref, &ref_path) {
        let _ = fs::remove_file(&ref_path);
        if let Err(err2) = fs::rename(&tmp_ref, &ref_path) {
            let _ = fs::remove_file(&tmp_ref);
            return Err(err2).with_context(|| {
                format!(
                    "failed writing keep-alive ref {} (initial error: {err})",
                    ref_path.display()
                )
            });
        }
    }

    Ok(Some(commit_oid))
}

#[cfg(test)]
mod bounded_tests {
    use super::*;
    #[test]
    fn only_read_bounded_verified_loose_blobs() {
        let dir = tempfile::tempdir().unwrap();
        let repo = GitRepoPaths {
            repo_top: dir.path().into(),
            git_dir: dir.path().into(),
            common_git_dir: dir.path().into(),
        };
        let oid = write_loose_blob(&repo, b"abcdef").unwrap();
        assert_eq!(bounded_loose_blob(&repo, &oid, 6).unwrap(), b"abcdef");
        assert!(bounded_loose_blob(&repo, &oid, 5).is_none());
        assert!(bounded_loose_blob(&repo, "wrong", 6).is_none());
        let bad = write_loose_blob(&repo, b"xyz").unwrap();
        let path = |id: &str| dir.path().join("objects").join(&id[..2]).join(&id[2..]);
        fs::copy(path(&bad), path(&oid)).unwrap();
        assert!(bounded_loose_blob(&repo, &oid, 6).is_none());
    }
}
