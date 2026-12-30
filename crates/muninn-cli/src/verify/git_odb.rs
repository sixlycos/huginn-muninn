//! Pure-Rust Git Object Database (`HEAD` commit, tree, loose & Packfile v2 blob) reader.
//! Eliminates `git show HEAD:...` and `git ls-tree` + `git cat-file` subprocess storms.
use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

use flate2::read::ZlibDecoder;
use muninn_polyglot::causal::file_stat_tuple;
use muninn_recorder::git_store::{discover_git_repo, read_head_and_branch, GitRepoPaths};

const MAX_OBJECT_BYTES: usize = 16 * 1024 * 1024;
const MAX_DELTA_DEPTH: usize = 64;
const MAX_INLINE_PACK_BYTES: u64 = 32 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GitObjKind {
    Commit,
    Tree,
    Blob,
    Tag,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct HeadTreeEntry {
    pub mode: u32,
    pub oid: [u8; 20],
}

pub(crate) enum OdbHeadLookup<T> {
    Found(T),
    NotInHead,
    UnsupportedFallback,
}

struct PackIndexV2 {
    pack_path: PathBuf,
    idx_bytes: Vec<u8>,
    fanout: [u32; 256],
    num_objects: usize,
    inline_pack: Option<Vec<u8>>,
}

impl PackIndexV2 {
    fn load(idx_path: &Path) -> Option<Self> {
        let pack_path = idx_path.with_extension("pack");
        let pack_meta = fs::metadata(&pack_path).ok()?;
        if !pack_meta.is_file() {
            return None;
        }
        let idx_bytes = fs::read(idx_path).ok()?;
        // v2 header: `\377tOc` + version 2 (8B) + 256*4 fanout (1024B) + 40B trailers
        if idx_bytes.len() < 8 + 1024 + 40 {
            return None;
        }
        if idx_bytes[0..4] != [0xff, b't', b'O', b'c'] || idx_bytes[4..8] != [0, 0, 0, 2] {
            return None;
        }
        let mut fanout = [0u32; 256];
        let mut prev_count = 0u32;
        for (i, slot) in fanout.iter_mut().enumerate() {
            let off = 8 + i * 4;
            let count = u32::from_be_bytes([
                idx_bytes[off],
                idx_bytes[off + 1],
                idx_bytes[off + 2],
                idx_bytes[off + 3],
            ]);
            if count < prev_count {
                return None;
            }
            prev_count = count;
            *slot = count;
        }
        let num_objects = fanout[255] as usize;
        // 8 + 1024 + N*20 (OIDs) + N*4 (CRC) + N*4 (off4) + 40 (trailers)
        let min_len = 1032usize
            .checked_add(num_objects.checked_mul(28)?)?
            .checked_add(40)?;
        if idx_bytes.len() < min_len {
            return None;
        }
        let inline_pack = if pack_meta.len() <= MAX_INLINE_PACK_BYTES {
            fs::read(&pack_path).ok()
        } else {
            None
        };
        Some(Self {
            pack_path,
            idx_bytes,
            fanout,
            num_objects,
            inline_pack,
        })
    }

    fn find_offset(&self, oid: &[u8; 20]) -> Option<u64> {
        let first = oid[0] as usize;
        let lo = if first == 0 {
            0
        } else {
            self.fanout[first - 1] as usize
        };
        let hi = self.fanout[first] as usize;
        if lo >= hi {
            return None;
        }
        let oid_base = 1032usize;
        let mut left = lo;
        let mut right = hi;
        let mut found_idx = None;
        while left < right {
            let mid = left + (right - left) / 2;
            let start = oid_base + mid * 20;
            let cand = &self.idx_bytes[start..start + 20];
            match cand.cmp(oid) {
                std::cmp::Ordering::Equal => {
                    found_idx = Some(mid);
                    break;
                }
                std::cmp::Ordering::Less => left = mid + 1,
                std::cmp::Ordering::Greater => right = mid,
            }
        }
        let idx = found_idx?;
        let off4_base = oid_base + self.num_objects * 24;
        let o4_pos = off4_base + idx * 4;
        let raw_off = u32::from_be_bytes([
            self.idx_bytes[o4_pos],
            self.idx_bytes[o4_pos + 1],
            self.idx_bytes[o4_pos + 2],
            self.idx_bytes[o4_pos + 3],
        ]);
        if (raw_off & 0x8000_0000) == 0 {
            Some(raw_off as u64)
        } else {
            let idx8 = (raw_off & 0x7fff_ffff) as usize;
            let off8_base = off4_base + self.num_objects * 4;
            let o8_pos = off8_base.checked_add(idx8.checked_mul(8)?)?;
            if o8_pos + 8 + 40 > self.idx_bytes.len() {
                return None;
            }
            Some(u64::from_be_bytes([
                self.idx_bytes[o8_pos],
                self.idx_bytes[o8_pos + 1],
                self.idx_bytes[o8_pos + 2],
                self.idx_bytes[o8_pos + 3],
                self.idx_bytes[o8_pos + 4],
                self.idx_bytes[o8_pos + 5],
                self.idx_bytes[o8_pos + 6],
                self.idx_bytes[o8_pos + 7],
            ]))
        }
    }
}

struct CachedPackDir {
    dir_mtime_ns: u64,
    dir_ctime_ns: u64,
    packs: Vec<Arc<PackIndexV2>>,
}

struct CachedHeadState {
    common_git_dir: PathBuf,
    head_oid: [u8; 20],
    root_tree_oid: [u8; 20],
    /// dir_rel ("" for root, "src/verify" for subdir) -> map of child name -> HeadTreeEntry
    trees_by_dir: HashMap<String, HashMap<String, HeadTreeEntry>>,
    blobs: HashMap<[u8; 20], Arc<Vec<u8>>>,
    blobs_total_bytes: usize,
}

static PACK_CACHE: LazyLock<Mutex<HashMap<PathBuf, CachedPackDir>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static HEAD_CACHE: LazyLock<Mutex<Vec<CachedHeadState>>> = LazyLock::new(|| Mutex::new(Vec::new()));

fn hex_to_oid20(hex: &str) -> Option<[u8; 20]> {
    if hex.len() != 40 {
        return None;
    }
    let mut out = [0u8; 20];
    let bytes = hex.as_bytes();
    for i in 0..20 {
        let hi = hex_nibble(bytes[i * 2])?;
        let lo = hex_nibble(bytes[i * 2 + 1])?;
        out[i] = (hi << 4) | lo;
    }
    Some(out)
}

#[inline]
fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn oid20_to_hex(oid: &[u8; 20]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = [0u8; 40];
    for (i, &b) in oid.iter().enumerate() {
        out[i * 2] = HEX[(b >> 4) as usize];
        out[i * 2 + 1] = HEX[(b & 0x0f) as usize];
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn load_repo_packs(common_git_dir: &Path) -> Result<Vec<Arc<PackIndexV2>>, ()> {
    if common_git_dir.join("objects/info/alternates").is_file() {
        return Err(());
    }
    let pack_dir = common_git_dir.join("objects/pack");
    let Ok(meta) = fs::metadata(&pack_dir) else {
        return Ok(Vec::new());
    };
    if !meta.is_dir() {
        return Ok(Vec::new());
    }
    let (mtime_ns, ctime_ns, _, _) = file_stat_tuple(&meta);
    if let Ok(guard) = PACK_CACHE.lock() {
        if let Some(hit) = guard.get(&pack_dir) {
            if hit.dir_mtime_ns == mtime_ns && hit.dir_ctime_ns == ctime_ns {
                return Ok(hit.packs.clone());
            }
        }
    }

    let Ok(rd) = fs::read_dir(&pack_dir) else {
        return Ok(Vec::new());
    };
    let mut packs = Vec::new();
    for entry in rd.flatten() {
        let p = entry.path();
        let name = entry.file_name();
        let ns = name.to_string_lossy();
        if ns.ends_with(".idx") {
            let loaded = PackIndexV2::load(&p).ok_or(())?;
            packs.push(Arc::new(loaded));
        }
    }

    if let Ok(mut guard) = PACK_CACHE.lock() {
        if guard.len() >= 16 {
            guard.clear();
        }
        guard.insert(
            pack_dir,
            CachedPackDir {
                dir_mtime_ns: mtime_ns,
                dir_ctime_ns: ctime_ns,
                packs: packs.clone(),
            },
        );
    }
    Ok(packs)
}

fn read_loose_object(common_git_dir: &Path, oid: &[u8; 20]) -> Option<(GitObjKind, Vec<u8>)> {
    let hex = oid20_to_hex(oid);
    let obj_path = common_git_dir
        .join("objects")
        .join(&hex[..2])
        .join(&hex[2..]);
    if !obj_path.is_file() {
        return None;
    }
    let compressed = fs::read(&obj_path).ok()?;
    let mut raw = Vec::new();
    ZlibDecoder::new(&compressed[..])
        .take((MAX_OBJECT_BYTES + 64) as u64)
        .read_to_end(&mut raw)
        .ok()?;
    let nul = memchr::memchr(0, &raw)?;
    let hdr = std::str::from_utf8(&raw[..nul]).ok()?;
    let (kind_str, size_str) = hdr.split_once(' ')?;
    let expected_size: usize = size_str.parse().ok()?;
    let kind = match kind_str {
        "commit" => GitObjKind::Commit,
        "tree" => GitObjKind::Tree,
        "blob" => GitObjKind::Blob,
        "tag" => GitObjKind::Tag,
        _ => return None,
    };
    let body = raw[nul + 1..].to_vec();
    (body.len() == expected_size && body.len() <= MAX_OBJECT_BYTES).then_some((kind, body))
}

fn apply_git_delta(base: &[u8], delta: &[u8]) -> Option<Vec<u8>> {
    let mut idx = 0usize;
    let read_varint = |buf: &[u8], pos: &mut usize| -> Option<usize> {
        let mut val = 0usize;
        let mut shift = 0u32;
        loop {
            let b = *buf.get(*pos)?;
            *pos += 1;
            val |= ((b & 0x7f) as usize).checked_shl(shift)?;
            if (b & 0x80) == 0 {
                return Some(val);
            }
            shift += 7;
            if shift >= usize::BITS {
                return None;
            }
        }
    };

    let src_size = read_varint(delta, &mut idx)?;
    if src_size != base.len() {
        return None;
    }
    let dst_size = read_varint(delta, &mut idx)?;
    if dst_size > MAX_OBJECT_BYTES {
        return None;
    }

    let mut out = Vec::with_capacity(dst_size);
    while idx < delta.len() {
        let cmd = delta[idx];
        idx += 1;
        if (cmd & 0x80) != 0 {
            let mut cp_off = 0usize;
            let mut cp_size = 0usize;
            if (cmd & 0x01) != 0 {
                cp_off |= *delta.get(idx)? as usize;
                idx += 1;
            }
            if (cmd & 0x02) != 0 {
                cp_off |= (*delta.get(idx)? as usize) << 8;
                idx += 1;
            }
            if (cmd & 0x04) != 0 {
                cp_off |= (*delta.get(idx)? as usize) << 16;
                idx += 1;
            }
            if (cmd & 0x08) != 0 {
                cp_off |= (*delta.get(idx)? as usize) << 24;
                idx += 1;
            }
            if (cmd & 0x10) != 0 {
                cp_size |= *delta.get(idx)? as usize;
                idx += 1;
            }
            if (cmd & 0x20) != 0 {
                cp_size |= (*delta.get(idx)? as usize) << 8;
                idx += 1;
            }
            if (cmd & 0x40) != 0 {
                cp_size |= (*delta.get(idx)? as usize) << 16;
                idx += 1;
            }
            if cp_size == 0 {
                cp_size = 0x10000;
            }
            let slice = base.get(cp_off..cp_off.checked_add(cp_size)?)?;
            out.extend_from_slice(slice);
        } else if cmd != 0 {
            let len = cmd as usize;
            let slice = delta.get(idx..idx.checked_add(len)?)?;
            idx += len;
            out.extend_from_slice(slice);
        } else {
            return None;
        }
    }
    (out.len() == dst_size).then_some(out)
}

fn read_pack_object_at(
    common_git_dir: &Path,
    packs: &[Arc<PackIndexV2>],
    pack: &PackIndexV2,
    offset: u64,
    depth: usize,
) -> Option<(GitObjKind, Vec<u8>)> {
    if depth > MAX_DELTA_DEPTH {
        return None;
    }

    if let Some(pack_bytes) = &pack.inline_pack {
        let mut pos = usize::try_from(offset).ok()?;
        let b0 = *pack_bytes.get(pos)?;
        pos += 1;
        let obj_type = (b0 >> 4) & 0x07;
        let mut size = (b0 & 0x0f) as usize;
        let mut shift = 4u32;
        let mut prev = b0;
        while (prev & 0x80) != 0 {
            if shift >= usize::BITS {
                return None;
            }
            prev = *pack_bytes.get(pos)?;
            pos += 1;
            size |= ((prev & 0x7f) as usize).checked_shl(shift)?;
            shift += 7;
        }
        if size > MAX_OBJECT_BYTES {
            return None;
        }
        match obj_type {
            1..=4 => {
                let kind = match obj_type {
                    1 => GitObjKind::Commit,
                    2 => GitObjKind::Tree,
                    3 => GitObjKind::Blob,
                    _ => GitObjKind::Tag,
                };
                let mut body = Vec::with_capacity(size);
                ZlibDecoder::new(pack_bytes.get(pos..)?)
                    .take((size + 1) as u64)
                    .read_to_end(&mut body)
                    .ok()?;
                (body.len() == size).then_some((kind, body))
            }
            6 => {
                // OBJ_OFS_DELTA
                let mut b = *pack_bytes.get(pos)?;
                pos += 1;
                let mut neg_off = (b & 0x7f) as u64;
                while (b & 0x80) != 0 {
                    b = *pack_bytes.get(pos)?;
                    pos += 1;
                    neg_off = neg_off
                        .checked_add(1)?
                        .checked_shl(7)?
                        .bitor((b & 0x7f) as u64);
                }
                let base_offset = offset.checked_sub(neg_off)?;
                let mut delta = Vec::with_capacity(size);
                ZlibDecoder::new(pack_bytes.get(pos..)?)
                    .take((size + 1) as u64)
                    .read_to_end(&mut delta)
                    .ok()?;
                if delta.len() != size {
                    return None;
                }
                let (base_kind, base_bytes) =
                    read_pack_object_at(common_git_dir, packs, pack, base_offset, depth + 1)?;
                let out = apply_git_delta(&base_bytes, &delta)?;
                Some((base_kind, out))
            }
            7 => {
                // OBJ_REF_DELTA
                let base_slice = pack_bytes.get(pos..pos + 20)?;
                let mut base_oid = [0u8; 20];
                base_oid.copy_from_slice(base_slice);
                pos += 20;
                let mut delta = Vec::with_capacity(size);
                ZlibDecoder::new(pack_bytes.get(pos..)?)
                    .take((size + 1) as u64)
                    .read_to_end(&mut delta)
                    .ok()?;
                if delta.len() != size {
                    return None;
                }
                let (base_kind, base_bytes) =
                    read_any_object(common_git_dir, packs, &base_oid, depth + 1)?;
                let out = apply_git_delta(&base_bytes, &delta)?;
                Some((base_kind, out))
            }
            _ => None,
        }
    } else {
        let mut file = File::open(&pack.pack_path).ok()?;
        file.seek(SeekFrom::Start(offset)).ok()?;
        let read_u8 = |f: &mut File| -> Option<u8> {
            let mut b = [0u8; 1];
            f.read_exact(&mut b).ok()?;
            Some(b[0])
        };
        let b0 = read_u8(&mut file)?;
        let obj_type = (b0 >> 4) & 0x07;
        let mut size = (b0 & 0x0f) as usize;
        let mut shift = 4u32;
        let mut prev = b0;
        while (prev & 0x80) != 0 {
            if shift >= usize::BITS {
                return None;
            }
            prev = read_u8(&mut file)?;
            size |= ((prev & 0x7f) as usize).checked_shl(shift)?;
            shift += 7;
        }
        if size > MAX_OBJECT_BYTES {
            return None;
        }
        match obj_type {
            1..=4 => {
                let kind = match obj_type {
                    1 => GitObjKind::Commit,
                    2 => GitObjKind::Tree,
                    3 => GitObjKind::Blob,
                    _ => GitObjKind::Tag,
                };
                let mut body = Vec::with_capacity(size);
                ZlibDecoder::new(file)
                    .take((size + 1) as u64)
                    .read_to_end(&mut body)
                    .ok()?;
                (body.len() == size).then_some((kind, body))
            }
            6 => {
                let mut b = read_u8(&mut file)?;
                let mut neg_off = (b & 0x7f) as u64;
                while (b & 0x80) != 0 {
                    b = read_u8(&mut file)?;
                    neg_off = neg_off
                        .checked_add(1)?
                        .checked_shl(7)?
                        .bitor((b & 0x7f) as u64);
                }
                let base_offset = offset.checked_sub(neg_off)?;
                let mut delta = Vec::with_capacity(size);
                ZlibDecoder::new(file)
                    .take((size + 1) as u64)
                    .read_to_end(&mut delta)
                    .ok()?;
                if delta.len() != size {
                    return None;
                }
                let (base_kind, base_bytes) =
                    read_pack_object_at(common_git_dir, packs, pack, base_offset, depth + 1)?;
                let out = apply_git_delta(&base_bytes, &delta)?;
                Some((base_kind, out))
            }
            7 => {
                let mut base_oid = [0u8; 20];
                file.read_exact(&mut base_oid).ok()?;
                let mut delta = Vec::with_capacity(size);
                ZlibDecoder::new(file)
                    .take((size + 1) as u64)
                    .read_to_end(&mut delta)
                    .ok()?;
                if delta.len() != size {
                    return None;
                }
                let (base_kind, base_bytes) =
                    read_any_object(common_git_dir, packs, &base_oid, depth + 1)?;
                let out = apply_git_delta(&base_bytes, &delta)?;
                Some((base_kind, out))
            }
            _ => None,
        }
    }
}

trait BitOrExt {
    fn bitor(self, rhs: Self) -> Self;
}
impl BitOrExt for u64 {
    #[inline]
    fn bitor(self, rhs: Self) -> Self {
        self | rhs
    }
}

fn read_any_object(
    common_git_dir: &Path,
    packs: &[Arc<PackIndexV2>],
    oid: &[u8; 20],
    depth: usize,
) -> Option<(GitObjKind, Vec<u8>)> {
    if let Some(obj) = read_loose_object(common_git_dir, oid) {
        return Some(obj);
    }
    for pack in packs {
        if let Some(offset) = pack.find_offset(oid) {
            return read_pack_object_at(common_git_dir, packs, pack, offset, depth);
        }
    }
    None
}

fn parse_tree_entries(tree_bytes: &[u8]) -> Option<HashMap<String, HeadTreeEntry>> {
    let mut map = HashMap::new();
    let mut idx = 0usize;
    while idx < tree_bytes.len() {
        let rel_space = memchr::memchr(b' ', &tree_bytes[idx..])?;
        let mode_str = std::str::from_utf8(&tree_bytes[idx..idx + rel_space]).ok()?;
        let mode = u32::from_str_radix(mode_str, 8).ok()?;
        let name_start = idx + rel_space + 1;
        let rel_nul = memchr::memchr(0, &tree_bytes[name_start..])?;
        let name_end = name_start + rel_nul;
        let name = std::str::from_utf8(&tree_bytes[name_start..name_end]).ok()?;
        let oid_start = name_end + 1;
        let oid_end = oid_start.checked_add(20)?;
        let oid_slice = tree_bytes.get(oid_start..oid_end)?;
        let mut oid = [0u8; 20];
        oid.copy_from_slice(oid_slice);
        map.insert(name.to_string(), HeadTreeEntry { mode, oid });
        idx = oid_end;
    }
    Some(map)
}

fn parse_commit_tree_oid(commit_bytes: &[u8]) -> Option<[u8; 20]> {
    let text = std::str::from_utf8(commit_bytes).ok()?;
    let tree_hex = text.lines().find_map(|l| l.strip_prefix("tree "))?.trim();
    hex_to_oid20(tree_hex)
}

fn with_head_state<R>(
    repo: &GitRepoPaths,
    f: impl FnOnce(&mut CachedHeadState, &[Arc<PackIndexV2>]) -> OdbHeadLookup<R>,
) -> OdbHeadLookup<R> {
    let (head_opt, _) = read_head_and_branch(repo);
    let Some(head_hex) = head_opt else {
        // Unborn branch (`git init` with no commits yet) -> authoritatively not in HEAD!
        return OdbHeadLookup::NotInHead;
    };
    let Some(head_oid) = hex_to_oid20(&head_hex) else {
        // 64-char SHA-256 repo or unknown ref format
        return OdbHeadLookup::UnsupportedFallback;
    };
    let Ok(packs) = load_repo_packs(&repo.common_git_dir) else {
        return OdbHeadLookup::UnsupportedFallback;
    };

    let Ok(mut guard) = HEAD_CACHE.lock() else {
        return OdbHeadLookup::UnsupportedFallback;
    };
    let pos = guard
        .iter()
        .position(|st| st.common_git_dir == repo.common_git_dir && st.head_oid == head_oid);
    let idx = if let Some(existing) = pos {
        existing
    } else {
        let Some((kind, commit_bytes)) =
            read_any_object(&repo.common_git_dir, &packs, &head_oid, 0)
        else {
            return OdbHeadLookup::UnsupportedFallback;
        };
        if kind != GitObjKind::Commit {
            return OdbHeadLookup::UnsupportedFallback;
        }
        let Some(root_tree_oid) = parse_commit_tree_oid(&commit_bytes) else {
            return OdbHeadLookup::UnsupportedFallback;
        };
        let Some((tkind, root_tree_bytes)) =
            read_any_object(&repo.common_git_dir, &packs, &root_tree_oid, 0)
        else {
            return OdbHeadLookup::UnsupportedFallback;
        };
        if tkind != GitObjKind::Tree {
            return OdbHeadLookup::UnsupportedFallback;
        }
        let Some(root_entries) = parse_tree_entries(&root_tree_bytes) else {
            return OdbHeadLookup::UnsupportedFallback;
        };
        let mut trees_by_dir = HashMap::new();
        trees_by_dir.insert(String::new(), root_entries);
        if guard.len() >= 8 {
            guard.remove(0);
        }
        guard.push(CachedHeadState {
            common_git_dir: repo.common_git_dir.clone(),
            head_oid,
            root_tree_oid,
            trees_by_dir,
            blobs: HashMap::new(),
            blobs_total_bytes: 0,
        });
        guard.len() - 1
    };

    f(&mut guard[idx], &packs)
}

fn resolve_entry_in_state(
    state: &mut CachedHeadState,
    packs: &[Arc<PackIndexV2>],
    rel_path: &str,
) -> OdbHeadLookup<HeadTreeEntry> {
    let clean = rel_path.trim_start_matches("./").replace('\\', "/");
    let parts: Vec<&str> = clean.split('/').filter(|s| !s.is_empty()).collect();
    if parts.is_empty() {
        return OdbHeadLookup::Found(HeadTreeEntry {
            mode: 0o040000,
            oid: state.root_tree_oid,
        });
    }
    let mut cur_dir_key = String::new();
    for (i, &seg) in parts.iter().enumerate() {
        let entry = match state
            .trees_by_dir
            .get(&cur_dir_key)
            .and_then(|m| m.get(seg))
            .copied()
        {
            Some(e) => e,
            None => return OdbHeadLookup::NotInHead,
        };
        if i + 1 == parts.len() {
            return OdbHeadLookup::Found(entry);
        }
        // Intermediate segment must be a directory tree (`0o040000`)
        if entry.mode != 0o040000 {
            return OdbHeadLookup::NotInHead;
        }
        let next_dir_key = if cur_dir_key.is_empty() {
            seg.to_string()
        } else {
            format!("{cur_dir_key}/{seg}")
        };
        if !state.trees_by_dir.contains_key(&next_dir_key) {
            let Some((tkind, tbytes)) =
                read_any_object(&state.common_git_dir, packs, &entry.oid, 0)
            else {
                return OdbHeadLookup::UnsupportedFallback;
            };
            if tkind != GitObjKind::Tree {
                return OdbHeadLookup::UnsupportedFallback;
            }
            let Some(entries) = parse_tree_entries(&tbytes) else {
                return OdbHeadLookup::UnsupportedFallback;
            };
            state.trees_by_dir.insert(next_dir_key.clone(), entries);
        }
        cur_dir_key = next_dir_key;
    }
    OdbHeadLookup::NotInHead
}

fn read_blob_in_state(
    state: &mut CachedHeadState,
    packs: &[Arc<PackIndexV2>],
    oid: &[u8; 20],
    max_bytes: usize,
) -> Option<Arc<Vec<u8>>> {
    if let Some(hit) = state.blobs.get(oid) {
        return (hit.len() <= max_bytes).then(|| Arc::clone(hit));
    }
    let (kind, bytes) = read_any_object(&state.common_git_dir, packs, oid, 0)?;
    if kind != GitObjKind::Blob || bytes.len() > max_bytes {
        return None;
    }
    let arc = Arc::new(bytes);
    if arc.len() <= 512 * 1024 {
        if state.blobs_total_bytes + arc.len() > 16 * 1024 * 1024 {
            state.blobs.clear();
            state.blobs_total_bytes = 0;
        }
        state.blobs_total_bytes += arc.len();
        state.blobs.insert(*oid, Arc::clone(&arc));
    }
    Some(arc)
}

pub(crate) fn lookup_head_blob_bytes(
    ws_root: &Path,
    rel_path: &str,
    max_bytes: usize,
) -> OdbHeadLookup<(u32, Arc<Vec<u8>>)> {
    let Some(repo) = discover_git_repo(ws_root) else {
        return OdbHeadLookup::NotInHead;
    };
    let rel_from_top = if repo.repo_top == ws_root {
        rel_path.trim_start_matches("./").to_string()
    } else if let Ok(prefix) = ws_root.strip_prefix(&repo.repo_top) {
        let p = prefix.to_string_lossy().replace('\\', "/");
        if p.is_empty() {
            rel_path.trim_start_matches("./").to_string()
        } else {
            format!("{p}/{}", rel_path.trim_start_matches("./"))
        }
    } else {
        return OdbHeadLookup::UnsupportedFallback;
    };

    with_head_state(&repo, |state, packs| {
        match resolve_entry_in_state(state, packs, &rel_from_top) {
            OdbHeadLookup::Found(entry) => {
                // Submodule gitlink (0o160000) or directory (0o040000) is not a blob
                if matches!(entry.mode, 0o040000 | 0o160000) {
                    return OdbHeadLookup::NotInHead;
                }
                match read_blob_in_state(state, packs, &entry.oid, max_bytes) {
                    Some(bytes) => OdbHeadLookup::Found((entry.mode, bytes)),
                    None => OdbHeadLookup::UnsupportedFallback,
                }
            }
            OdbHeadLookup::NotInHead => OdbHeadLookup::NotInHead,
            OdbHeadLookup::UnsupportedFallback => OdbHeadLookup::UnsupportedFallback,
        }
    })
}

pub(crate) fn lookup_head_entry_exists(ws_root: &Path, rel_path: &str) -> OdbHeadLookup<bool> {
    let Some(repo) = discover_git_repo(ws_root) else {
        return OdbHeadLookup::NotInHead;
    };
    let rel_from_top = if repo.repo_top == ws_root {
        rel_path.trim_start_matches("./").to_string()
    } else if let Ok(prefix) = ws_root.strip_prefix(&repo.repo_top) {
        let p = prefix.to_string_lossy().replace('\\', "/");
        if p.is_empty() {
            rel_path.trim_start_matches("./").to_string()
        } else {
            format!("{p}/{}", rel_path.trim_start_matches("./"))
        }
    } else {
        return OdbHeadLookup::UnsupportedFallback;
    };

    with_head_state(&repo, |state, packs| {
        match resolve_entry_in_state(state, packs, &rel_from_top) {
            OdbHeadLookup::Found(_) => OdbHeadLookup::Found(true),
            OdbHeadLookup::NotInHead => OdbHeadLookup::NotInHead,
            OdbHeadLookup::UnsupportedFallback => OdbHeadLookup::UnsupportedFallback,
        }
    })
}

/// Pure-Rust batch `HEAD` reader for `locales::previous(root, paths)` (modes `100644`/`100755`, <= `limit`).
pub(crate) fn lookup_head_regular_blobs_batch(
    repo_top: &Path,
    paths: &[&str],
    max_files: usize,
    max_size: usize,
) -> OdbHeadLookup<BTreeMap<String, Vec<u8>>> {
    let Some(repo) = discover_git_repo(repo_top) else {
        return OdbHeadLookup::NotInHead;
    };
    if repo.repo_top != repo_top {
        return OdbHeadLookup::UnsupportedFallback;
    }
    with_head_state(&repo, |state, packs| {
        let mut out = BTreeMap::new();
        let mut seen = std::collections::HashSet::new();
        let mut count = 0usize;
        for &path in paths {
            if !seen.insert(path) {
                continue;
            }
            if count >= max_files {
                break;
            }
            match resolve_entry_in_state(state, packs, path) {
                OdbHeadLookup::Found(entry) => {
                    if !matches!(entry.mode, 0o100644 | 0o100755) {
                        continue;
                    }
                    if let Some(blob) = read_blob_in_state(state, packs, &entry.oid, max_size) {
                        count += 1;
                        out.insert(path.to_string(), blob.as_ref().clone());
                    }
                }
                OdbHeadLookup::NotInHead => {}
                OdbHeadLookup::UnsupportedFallback => return OdbHeadLookup::UnsupportedFallback,
            }
        }
        OdbHeadLookup::Found(out)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use tempfile::TempDir;

    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?} failed: {out:?}");
    }

    #[test]
    fn pure_rust_git_odb_reads_head_blobs_across_loose_and_git_gc_delta_packs() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        git(root, &["init", "-q"]);
        git(root, &["config", "user.name", "Muninn"]);
        git(root, &["config", "user.email", "test@example.invalid"]);

        fs::create_dir_all(root.join("src/deep/nested")).unwrap();
        // Commit 1: base version of a larger file so `git gc` creates an OFS_DELTA chain!
        let mut base_body = String::new();
        for i in 0..200 {
            base_body.push_str(&format!(
                "export const line_{i:03} = 'shared-payload-{i}';\n"
            ));
        }
        fs::write(root.join("src/deep/nested/mod.ts"), &base_body).unwrap();
        fs::write(root.join("src/only_v1.ts"), "export const v1 = true;\n").unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-qm", "c1"]);

        // Commit 2: small delta edit + delete `only_v1.ts`
        let head_body = format!("{base_body}export const added_in_c2 = 42;\n");
        fs::write(root.join("src/deep/nested/mod.ts"), &head_body).unwrap();
        fs::remove_file(root.join("src/only_v1.ts")).unwrap();
        git(root, &["add", "-A"]);
        git(root, &["commit", "-qm", "c2"]);

        // Verify loose object reading first
        match lookup_head_blob_bytes(root, "src/deep/nested/mod.ts", 1024 * 1024) {
            OdbHeadLookup::Found((_, bytes)) => {
                assert_eq!(std::str::from_utf8(&bytes).unwrap(), head_body);
            }
            _ => panic!("expected loose HEAD blob hit"),
        }
        assert!(matches!(
            lookup_head_blob_bytes(root, "src/only_v1.ts", 1024 * 1024),
            OdbHeadLookup::NotInHead
        ));

        // Force aggressive pack + delta compression (`git gc --aggressive --prune=now`)
        git(root, &["gc", "--aggressive", "--prune=now", "-q"]);

        // Clear in-memory HEAD cache so we exercise cold `.idx` + `.pack` + `OFS_DELTA` decoding!
        HEAD_CACHE.lock().unwrap().clear();
        PACK_CACHE.lock().unwrap().clear();

        match lookup_head_blob_bytes(root, "src/deep/nested/mod.ts", 1024 * 1024) {
            OdbHeadLookup::Found((mode, bytes)) => {
                assert!(matches!(mode, 0o100644 | 0o100755));
                assert_eq!(std::str::from_utf8(&bytes).unwrap(), head_body);
            }
            _ => panic!("expected packed HEAD blob hit after git gc"),
        }
        assert!(matches!(
            lookup_head_entry_exists(root, "src/deep/nested/mod.ts"),
            OdbHeadLookup::Found(true)
        ));
        assert!(matches!(
            lookup_head_entry_exists(root, "src/missing.ts"),
            OdbHeadLookup::NotInHead
        ));
    }
}
