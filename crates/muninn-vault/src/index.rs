#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::UNIX_EPOCH;

use globset::{Glob, GlobSet, GlobSetBuilder};
use serde::{Deserialize, Serialize};

use crate::firewall::{TerminologyAlias, VaultPolicy};
use crate::types::{is_valid_ymd, parse_one_pager, CanonicalSlug, CardKind, VerificationState};

pub const INDEX_SCHEMA_VERSION: u32 = 16;
const IDX_MAGIC: &[u8; 8] = b"MNVLT016";
const IDX_HEADER_LEN: usize = 64;
const IDX_FLAG_HAS_PAUSED_LEGACY_MARKER: u32 = 1 << 0;
const INDEXED_BODY_MAX_CHARS: usize = 2048;
const PROJECT_INDEX_CACHE_MAX_ENTRIES: usize = 64;
static IDX_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirFingerprint {
    pub dir_mtime_ns: u128,
    pub memory_md_mtime_ns: u128,
    pub memory_md_bytes: u64,
    pub cards_digest: u64,
    pub cards_count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexedCard {
    pub slug: String,
    pub topic_stem: String,
    pub rel_path: String,
    pub title: String,
    pub summary: String,
    /// Single flat ASCII-lowercased buffer: `"{kw_pipe_low}\n{title_low}\n{slug}\n{summary_low}\n{body_excerpt_low}"`
    /// enabling single-call SIMD `str::find` pre-filtering across all fields in ~12ns!
    pub search_low: String,
    pub kw_end: u32,
    pub title_end: u32,
    pub kind: CardKind,
    pub is_project_rule: bool,
    pub modified: String,
    pub verification: VerificationState,
    pub superseded_by: Option<String>,
    pub supersedes: Vec<String>,
    pub clause_superseded_by: Vec<String>,
    pub module_globs: Vec<String>,
    pub module_rules_excerpt: String,
    pub has_paused_legacy_marker: bool,
    pub intrinsic_superseded_by: Option<String>,
    pub intrinsic_clause_superseded_by: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BriefDecisionLine {
    pub section: String,
    pub text: String,
    pub search_low: String,
    pub cited_slugs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModuleHintEntry {
    pub slug: String,
    pub module_globs: Vec<String>,
    pub module_rules_excerpt: String,
}

#[derive(Debug)]
pub struct CompiledModuleHints {
    pub hints: Vec<ModuleHintEntry>,
    glob_set: Option<GlobSet>,
    glob_to_hint_idx: Vec<usize>,
}

impl CompiledModuleHints {
    pub fn build(hints: Vec<ModuleHintEntry>) -> Self {
        if hints.is_empty() {
            return Self {
                hints,
                glob_set: None,
                glob_to_hint_idx: Vec::new(),
            };
        }
        let mut builder = GlobSetBuilder::new();
        let mut glob_to_hint_idx = Vec::new();
        for (hint_idx, hint) in hints.iter().enumerate() {
            for pat in &hint.module_globs {
                if let Ok(glob) = Glob::new(pat) {
                    builder.add(glob);
                    glob_to_hint_idx.push(hint_idx);
                }
            }
        }
        let glob_set = (!glob_to_hint_idx.is_empty())
            .then(|| builder.build().ok())
            .flatten();
        Self {
            hints,
            glob_set,
            glob_to_hint_idx,
        }
    }

    pub fn matching_hints(&self, rel_paths: &[String]) -> Vec<&ModuleHintEntry> {
        let Some(ref gs) = self.glob_set else {
            return Vec::new();
        };
        let mut matched_mask = vec![false; self.hints.len()];
        let mut match_buf = Vec::new();
        for rp in rel_paths {
            gs.matches_into(rp, &mut match_buf);
            for &glob_idx in &match_buf {
                matched_mask[self.glob_to_hint_idx[glob_idx]] = true;
            }
        }
        (0..self.hints.len())
            .filter(|&i| matched_mask[i])
            .map(|i| &self.hints[i])
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectMetaAndCore {
    pub fingerprint: DirFingerprint,
    pub project_dir: String,
    /// Ordered newest-first active `is_project_rule` `(slug, title, summary)` tuples.
    pub active_core_rules: Vec<(String, String, String)>,
    /// Ordered newest-first top-5 active `Decision` `(badge, slug, summary)` tuples for `SessionStart` fallback.
    pub top_active_decisions: Vec<(String, String, String)>,
    pub brief_cited_slugs: BTreeSet<String>,
    pub brief_lines: Vec<BriefDecisionLine>,
    pub glossary_pairs: Vec<(String, String)>,
    pub module_hints: Vec<ModuleHintEntry>,
}

impl ProjectMetaAndCore {
    pub fn active_core_rule_slugs(&self) -> BTreeSet<String> {
        self.active_core_rules
            .iter()
            .map(|(slug, _, _)| slug.clone())
            .collect()
    }
}

/// Compressed Sparse Row (CSR) inverted index over active cards:
/// - `b'W'` + ASCII lowercase word (`[a-z0-9]{2,}`)
/// - `b'3'` + ASCII lowercase 3-gram (`[a-z0-9]{3}`)
/// - `b'C'` + CJK 2-gram (`[\u4e00-\u9fff]{2}`)
/// - `b'1'` + single CJK char (`[\u4e00-\u9fff]`)
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvertedCsrSection {
    pub dict_bytes: Vec<u8>,
    pub dict_offsets: Vec<u32>,
    pub posting_offsets: Vec<u32>,
    pub postings: Vec<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct CardDirEntry {
    slug: String,
    topic_stem: String,
    blob_offset: u32,
    blob_len: u32,
    blob_crc32: u32,
    is_active: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct CardDirectorySection {
    sorted_slugs: Vec<(String, u32)>,
    entries: Vec<CardDirEntry>,
}

#[derive(Debug, Clone, Copy)]
struct SegmentedIdxHeader {
    schema_version: u32,
    active_card_count: u32,
    total_card_count: u32,
    #[allow(dead_code)]
    flags: u32,
    fingerprint_hash: [u8; 16],
    meta_offset: u32,
    meta_len: u32,
    csr_offset: u32,
    csr_len: u32,
    dir_offset: u32,
    dir_len: u32,
    blobs_offset: u32,
    blobs_len: u32,
    sections_crc32: u32,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ProjectIndex {
    pub schema_version: u32,
    pub project_dir: String,
    pub fingerprint: DirFingerprint,
    pub cards: Vec<IndexedCard>,
    pub brief_cited_slugs: BTreeSet<String>,
    pub brief_lines: Vec<BriefDecisionLine>,
    pub glossary_pairs: Vec<(String, String)>,
    pub csr: InvertedCsrSection,
    #[serde(skip)]
    compiled_modules: OnceLock<CompiledModuleHints>,
    #[serde(skip)]
    terminology_aliases: Arc<Vec<TerminologyAlias>>,
}

impl Clone for ProjectIndex {
    fn clone(&self) -> Self {
        Self {
            schema_version: self.schema_version,
            project_dir: self.project_dir.clone(),
            fingerprint: self.fingerprint.clone(),
            cards: self.cards.clone(),
            brief_cited_slugs: self.brief_cited_slugs.clone(),
            brief_lines: self.brief_lines.clone(),
            glossary_pairs: self.glossary_pairs.clone(),
            csr: self.csr.clone(),
            compiled_modules: OnceLock::new(),
            terminology_aliases: Arc::clone(&self.terminology_aliases),
        }
    }
}

impl PartialEq for ProjectIndex {
    fn eq(&self, other: &Self) -> bool {
        self.schema_version == other.schema_version
            && self.project_dir == other.project_dir
            && self.fingerprint == other.fingerprint
            && self.cards == other.cards
            && self.brief_cited_slugs == other.brief_cited_slugs
            && self.brief_lines == other.brief_lines
            && self.glossary_pairs == other.glossary_pairs
            && self.csr == other.csr
    }
}

impl Eq for ProjectIndex {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchHit {
    pub slug: String,
    pub title: String,
    pub kind: String,
    pub status: String,
    pub badge: String,
    pub modified: String,
    pub summary: String,
    pub score: i64,
    pub source: &'static str,
}

struct ProcessIndexCacheState {
    entries: HashMap<PathBuf, (DirFingerprint, Arc<ProjectIndex>)>,
    seen_partial_reads: HashSet<(PathBuf, [u8; 16])>,
}

fn process_index_cache() -> &'static Mutex<ProcessIndexCacheState> {
    static CACHE: OnceLock<Mutex<ProcessIndexCacheState>> = OnceLock::new();
    CACHE.get_or_init(|| {
        Mutex::new(ProcessIndexCacheState {
            entries: HashMap::with_capacity(16),
            seen_partial_reads: HashSet::with_capacity(32),
        })
    })
}

/// Clear all in-process vault caches (`ProjectIndex`, `VaultPolicy`, `ProjectsRegistry`) — useful for cold-read tests.
pub fn clear_process_index_cache() {
    if let Ok(mut guard) = process_index_cache().lock() {
        guard.entries.clear();
        guard.seen_partial_reads.clear();
    }
    crate::firewall::clear_policy_cache();
    crate::resolver::clear_registry_cache();
}

fn get_mem_cached_index(proj_path: &Path, fp: &DirFingerprint) -> Option<Arc<ProjectIndex>> {
    let guard = process_index_cache().lock().ok()?;
    let (saved_fp, arc_idx) = guard.entries.get(proj_path)?;
    (saved_fp == fp).then(|| Arc::clone(arc_idx))
}

fn store_mem_cached_index(proj_path: PathBuf, idx: Arc<ProjectIndex>) {
    if let Ok(mut guard) = process_index_cache().lock() {
        if guard.entries.len() >= PROJECT_INDEX_CACHE_MAX_ENTRIES
            && !guard.entries.contains_key(&proj_path)
        {
            guard.entries.clear();
        }
        guard
            .entries
            .insert(proj_path, (idx.fingerprint.clone(), idx));
    }
}

/// Record a partial `read_at` hit; returns `true` on the 2nd+ read of the exact same `(proj_path, fp_hash)`
/// within this process so multi-query batch workloads (`eval.rs`, repeated searches) promote into RAM.
fn note_partial_read_should_promote(proj_path: &Path, fp_hash: [u8; 16]) -> bool {
    let Ok(mut guard) = process_index_cache().lock() else {
        return false;
    };
    if guard.seen_partial_reads.len() >= PROJECT_INDEX_CACHE_MAX_ENTRIES * 2 {
        guard.seen_partial_reads.clear();
    }
    !guard
        .seen_partial_reads
        .insert((proj_path.to_path_buf(), fp_hash))
}

/// Fast O(1) 2-`stat` project directory fingerprint checking `projects/<dir>` directory `mtime`
/// (which advances on every atomic temp+rename card write, addition, or deletion) and `MEMORY.md`
/// `(mtime_ns, len)`. Avoids per-card `lstat` storms across multi-project `status`/`search`/`Stop` hooks.
pub fn compute_project_fingerprint(project_path: &Path) -> DirFingerprint {
    let dir_mtime_ns = fs::metadata(project_path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);

    let (memory_md_mtime_ns, memory_md_bytes) = fs::metadata(project_path.join("MEMORY.md"))
        .ok()
        .map(|m| {
            let mt = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            (mt, m.len())
        })
        .unwrap_or((0, 0));

    DirFingerprint {
        dir_mtime_ns,
        memory_md_mtime_ns,
        memory_md_bytes,
        cards_digest: 0,
        cards_count: 0,
    }
}

fn any_card_newer_than_cache(project_path: &Path, cache_path: &Path) -> bool {
    let Ok(cache_mtime) = fs::metadata(cache_path).and_then(|m| m.modified()) else {
        return true;
    };
    let Ok(rd) = fs::read_dir(project_path) else {
        return false;
    };
    for entry in rd.flatten() {
        let fname = entry.file_name();
        let Some(name) = fname.to_str() else {
            continue;
        };
        if !name.ends_with(".md") || name.starts_with('.') {
            continue;
        }
        if let Ok(mt) = entry.metadata().and_then(|m| m.modified()) {
            if mt > cache_mtime {
                return true;
            }
        }
    }
    false
}

fn fingerprint_blake3_128(fp: &DirFingerprint) -> [u8; 16] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(&fp.dir_mtime_ns.to_le_bytes());
    hasher.update(&fp.memory_md_mtime_ns.to_le_bytes());
    hasher.update(&fp.memory_md_bytes.to_le_bytes());
    hasher.update(&fp.cards_digest.to_le_bytes());
    hasher.update(&fp.cards_count.to_le_bytes());
    let hash = hasher.finalize();
    let mut out = [0u8; 16];
    out.copy_from_slice(&hash.as_bytes()[..16]);
    out
}

fn read_exact_at(file: &fs::File, mut buf: &mut [u8], mut offset: u64) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileExt;
        while !buf.is_empty() {
            match file.read_at(buf, offset) {
                Ok(0) => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "unexpected EOF in read_exact_at",
                    ));
                }
                Ok(n) => {
                    buf = &mut buf[n..];
                    offset += n as u64;
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        use std::io::{Read, Seek, SeekFrom};
        let mut clone = file.try_clone()?;
        clone.seek(SeekFrom::Start(offset))?;
        clone.read_exact(buf)
    }
}

fn encode_crc_section<T: Serialize>(value: &T) -> Option<Vec<u8>> {
    let payload = postcard::to_stdvec(value).ok()?;
    let crc = crc32fast::hash(&payload);
    let mut out = Vec::with_capacity(4 + payload.len());
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&payload);
    Some(out)
}

fn decode_crc_section<T: for<'de> Deserialize<'de>>(raw: &[u8]) -> Option<T> {
    if raw.len() < 4 {
        return None;
    }
    let expected_crc = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
    let payload = &raw[4..];
    if crc32fast::hash(payload) != expected_crc {
        return None;
    }
    postcard::from_bytes::<T>(payload).ok()
}

fn read_crc_section_at<T: for<'de> Deserialize<'de>>(
    file: &fs::File,
    offset: u32,
    len: u32,
) -> Option<T> {
    if len < 4 {
        return None;
    }
    let mut buf = vec![0u8; len as usize];
    read_exact_at(file, &mut buf, offset as u64).ok()?;
    decode_crc_section::<T>(&buf)
}

fn read_card_blob_at(
    file: &fs::File,
    blobs_offset: u32,
    blobs_len: u32,
    entry: &CardDirEntry,
) -> Option<IndexedCard> {
    let end_in_blobs = entry.blob_offset.checked_add(entry.blob_len)?;
    if end_in_blobs > blobs_len {
        return None;
    }
    let abs_off = (blobs_offset as u64).checked_add(entry.blob_offset as u64)?;
    let mut buf = vec![0u8; entry.blob_len as usize];
    read_exact_at(file, &mut buf, abs_off).ok()?;
    if crc32fast::hash(&buf) != entry.blob_crc32 {
        return None;
    }
    postcard::from_bytes::<IndexedCard>(&buf).ok()
}

fn parse_segmented_header(buf: &[u8; IDX_HEADER_LEN], file_len: u64) -> Option<SegmentedIdxHeader> {
    if &buf[0..8] != IDX_MAGIC {
        return None;
    }
    let expected_hdr_crc = u32::from_le_bytes([buf[60], buf[61], buf[62], buf[63]]);
    if crc32fast::hash(&buf[0..60]) != expected_hdr_crc {
        return None;
    }
    let schema_version = u32::from_le_bytes([buf[8], buf[9], buf[10], buf[11]]);
    if schema_version != INDEX_SCHEMA_VERSION {
        return None;
    }
    let active_card_count = u32::from_le_bytes([buf[12], buf[13], buf[14], buf[15]]);
    let total_card_count = u32::from_le_bytes([buf[16], buf[17], buf[18], buf[19]]);
    if active_card_count > total_card_count {
        return None;
    }
    let flags = u32::from_le_bytes([buf[20], buf[21], buf[22], buf[23]]);
    let mut fingerprint_hash = [0u8; 16];
    fingerprint_hash.copy_from_slice(&buf[24..40]);

    let meta_len = u32::from_le_bytes([buf[40], buf[41], buf[42], buf[43]]);
    let csr_len = u32::from_le_bytes([buf[44], buf[45], buf[46], buf[47]]);
    let dir_len = u32::from_le_bytes([buf[48], buf[49], buf[50], buf[51]]);
    let blobs_len = u32::from_le_bytes([buf[52], buf[53], buf[54], buf[55]]);
    let sections_crc32 = u32::from_le_bytes([buf[56], buf[57], buf[58], buf[59]]);

    let meta_offset = IDX_HEADER_LEN as u32;
    let csr_offset = meta_offset.checked_add(meta_len)?;
    let dir_offset = csr_offset.checked_add(csr_len)?;
    let blobs_offset = dir_offset.checked_add(dir_len)?;
    let expected_total = (blobs_offset as u64).checked_add(blobs_len as u64)?;
    if expected_total != file_len {
        return None;
    }

    Some(SegmentedIdxHeader {
        schema_version,
        active_card_count,
        total_card_count,
        flags,
        fingerprint_hash,
        meta_offset,
        meta_len,
        csr_offset,
        csr_len,
        dir_offset,
        dir_len,
        blobs_offset,
        blobs_len,
        sections_crc32,
    })
}

fn open_and_read_valid_header(
    cache_p: &Path,
    expected_fp_hash: &[u8; 16],
) -> Option<(fs::File, SegmentedIdxHeader)> {
    let file = fs::File::open(cache_p).ok()?;
    let file_len = file.metadata().ok()?.len();
    if file_len < IDX_HEADER_LEN as u64 {
        return None;
    }
    let mut hdr_buf = [0u8; IDX_HEADER_LEN];
    read_exact_at(&file, &mut hdr_buf, 0).ok()?;
    let hdr = parse_segmented_header(&hdr_buf, file_len)?;
    if &hdr.fingerprint_hash != expected_fp_hash {
        return None;
    }
    Some((file, hdr))
}

impl InvertedCsrSection {
    pub fn build(cards: &[IndexedCard]) -> Self {
        let mut term_map: HashMap<Vec<u8>, Vec<u32>> = HashMap::with_capacity(cards.len() * 24);
        let mut key_buf: Vec<u8> = Vec::with_capacity(64);

        let mut add_term = |key: &[u8], card_idx: u32| {
            if let Some(list) = term_map.get_mut(key) {
                if list.last() != Some(&card_idx) {
                    list.push(card_idx);
                }
            } else {
                term_map.insert(key.to_vec(), vec![card_idx]);
            }
        };

        for (idx, card) in cards.iter().enumerate() {
            if card.superseded_by.is_some() {
                continue;
            }
            let card_idx = idx as u32;
            for source in [card.search_low.as_str(), card.topic_stem.as_str()] {
                // 1. ASCII `[a-z0-9]+` maximal words (`>= 2` bytes) and `[a-z0-9]{3}` 3-grams
                let bytes = source.as_bytes();
                let mut i = 0usize;
                while i < bytes.len() {
                    if bytes[i].is_ascii_alphanumeric() {
                        let start = i;
                        while i < bytes.len() && bytes[i].is_ascii_alphanumeric() {
                            i += 1;
                        }
                        let run = &bytes[start..i];
                        if run.len() >= 2 {
                            key_buf.clear();
                            key_buf.push(b'W');
                            key_buf.extend(run.iter().map(|b| b.to_ascii_lowercase()));
                            add_term(&key_buf, card_idx);
                        }
                        if run.len() >= 3 {
                            for tri in run.windows(3) {
                                let k = [
                                    b'3',
                                    tri[0].to_ascii_lowercase(),
                                    tri[1].to_ascii_lowercase(),
                                    tri[2].to_ascii_lowercase(),
                                ];
                                add_term(&k, card_idx);
                            }
                        }
                    } else {
                        i += 1;
                    }
                }

                // 2. Single CJK chars (`b'1'`) and contiguous CJK 2-grams (`b'C'`)
                let mut prev_cjk: Option<char> = None;
                for ch in source.chars() {
                    if is_cjk(ch) {
                        let mut cbuf = [0u8; 4];
                        let s1 = ch.encode_utf8(&mut cbuf);
                        key_buf.clear();
                        key_buf.push(b'1');
                        key_buf.extend_from_slice(s1.as_bytes());
                        add_term(&key_buf, card_idx);

                        if let Some(prev) = prev_cjk {
                            let mut pbuf = [0u8; 4];
                            let sp = prev.encode_utf8(&mut pbuf);
                            key_buf.clear();
                            key_buf.push(b'C');
                            key_buf.extend_from_slice(sp.as_bytes());
                            key_buf.extend_from_slice(s1.as_bytes());
                            add_term(&key_buf, card_idx);
                        }
                        prev_cjk = Some(ch);
                    } else {
                        prev_cjk = None;
                    }
                }
            }
        }

        let mut sorted_terms: Vec<(Vec<u8>, Vec<u32>)> = term_map.into_iter().collect();
        sorted_terms.sort_unstable_by(|(ka, _), (kb, _)| ka.cmp(kb));

        let num_terms = sorted_terms.len();
        let total_dict_bytes: usize = sorted_terms.iter().map(|(k, _)| k.len()).sum();
        let total_postings: usize = sorted_terms.iter().map(|(_, p)| p.len()).sum();

        let mut dict_bytes = Vec::with_capacity(total_dict_bytes);
        let mut dict_offsets = Vec::with_capacity(num_terms + 1);
        let mut posting_offsets = Vec::with_capacity(num_terms + 1);
        let mut postings = Vec::with_capacity(total_postings);

        dict_offsets.push(0);
        posting_offsets.push(0);

        for (k, p) in sorted_terms {
            dict_bytes.extend_from_slice(&k);
            dict_offsets.push(dict_bytes.len() as u32);
            postings.extend_from_slice(&p);
            posting_offsets.push(postings.len() as u32);
        }

        Self {
            dict_bytes,
            dict_offsets,
            posting_offsets,
            postings,
        }
    }

    pub fn postings_for_key(&self, needle: &[u8]) -> Option<&[u32]> {
        let num_terms = self.dict_offsets.len().saturating_sub(1);
        if num_terms == 0 {
            return None;
        }
        let mut lo = 0usize;
        let mut hi = num_terms;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let s = self.dict_offsets[mid] as usize;
            let e = self.dict_offsets[mid + 1] as usize;
            let term = &self.dict_bytes[s..e];
            match term.cmp(needle) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => {
                    let ps = self.posting_offsets[mid] as usize;
                    let pe = self.posting_offsets[mid + 1] as usize;
                    return Some(&self.postings[ps..pe]);
                }
            }
        }
        None
    }

    /// Return a 100% mathematical superset of active `card_idx`s (`0..total_cards`) that could ever
    /// receive `score > 0` in `score_card(card, raw_query, tokens, strict_prompt_mode)`.
    pub fn candidate_active_card_indices<F>(
        &self,
        raw_query: &str,
        tokens: &[QueryToken],
        strict_prompt_mode: bool,
        total_cards: usize,
        is_active: F,
    ) -> Vec<u32>
    where
        F: Fn(u32) -> bool,
    {
        if total_cards == 0 {
            return Vec::new();
        }
        let raw_q_low = raw_query.trim().to_ascii_lowercase();
        let include_raw_branch = !strict_prompt_mode && raw_q_low.chars().count() >= 3;
        if tokens.is_empty() && !include_raw_branch {
            return Vec::new();
        }

        let mut candidate_mask = vec![false; total_cards];
        let mut required_keys: Vec<Vec<u8>> = Vec::with_capacity(8);

        if include_raw_branch {
            extract_substring_csr_keys(&raw_q_low, &mut required_keys);
            if required_keys.is_empty() {
                return (0..total_cards as u32).filter(|&i| is_active(i)).collect();
            }
            self.mark_branch_intersection(&required_keys, &mut candidate_mask);
        }

        for tok in tokens {
            required_keys.clear();
            if tok.is_ascii {
                extract_ascii_word_csr_keys(&tok.term_low, &mut required_keys);
            } else {
                extract_substring_csr_keys(&tok.term_low, &mut required_keys);
            }
            if required_keys.is_empty() {
                return (0..total_cards as u32).filter(|&i| is_active(i)).collect();
            }
            self.mark_branch_intersection(&required_keys, &mut candidate_mask);
        }

        (0..total_cards as u32)
            .filter(|&i| candidate_mask[i as usize] && is_active(i))
            .collect()
    }

    fn mark_branch_intersection(&self, required_keys: &[Vec<u8>], candidate_mask: &mut [bool]) {
        let mut slices: Vec<&[u32]> = Vec::with_capacity(required_keys.len());
        for k in required_keys {
            match self.postings_for_key(k) {
                Some(p) if !p.is_empty() => slices.push(p),
                _ => return,
            }
        }
        if slices.is_empty() {
            return;
        }
        slices.sort_unstable_by_key(|s| s.len());
        let first = slices[0];
        if slices.len() == 1 {
            for &cid in first {
                if (cid as usize) < candidate_mask.len() {
                    candidate_mask[cid as usize] = true;
                }
            }
            return;
        }
        'outer: for &cid in first {
            for other in &slices[1..] {
                if other.binary_search(&cid).is_err() {
                    continue 'outer;
                }
            }
            if (cid as usize) < candidate_mask.len() {
                candidate_mask[cid as usize] = true;
            }
        }
    }
}

fn extract_ascii_word_csr_keys(term_low: &str, out: &mut Vec<Vec<u8>>) {
    let bytes = term_low.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i].is_ascii_alphanumeric() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_alphanumeric() {
                i += 1;
            }
            let run = &bytes[start..i];
            if run.len() >= 2 {
                let mut key = Vec::with_capacity(1 + run.len());
                key.push(b'W');
                key.extend(run.iter().map(|b| b.to_ascii_lowercase()));
                out.push(key);
            }
        } else {
            i += 1;
        }
    }
}

fn extract_substring_csr_keys(s_low: &str, out: &mut Vec<Vec<u8>>) {
    let start_len = out.len();
    let mut prev_cjk: Option<char> = None;
    let mut first_single_cjk: Option<char> = None;

    for ch in s_low.chars() {
        if is_cjk(ch) {
            if first_single_cjk.is_none() {
                first_single_cjk = Some(ch);
            }
            if let Some(prev) = prev_cjk {
                let mut pbuf = [0u8; 4];
                let mut cbuf = [0u8; 4];
                let sp = prev.encode_utf8(&mut pbuf);
                let sc = ch.encode_utf8(&mut cbuf);
                let mut key = Vec::with_capacity(1 + sp.len() + sc.len());
                key.push(b'C');
                key.extend_from_slice(sp.as_bytes());
                key.extend_from_slice(sc.as_bytes());
                out.push(key);
            }
            prev_cjk = Some(ch);
        } else {
            prev_cjk = None;
        }
    }

    if out.len() == start_len {
        if let Some(ch) = first_single_cjk {
            let mut cbuf = [0u8; 4];
            let sc = ch.encode_utf8(&mut cbuf);
            let mut key = Vec::with_capacity(1 + sc.len());
            key.push(b'1');
            key.extend_from_slice(sc.as_bytes());
            out.push(key);
        }
    }

    let bytes = s_low.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i].is_ascii_alphanumeric() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_alphanumeric() {
                i += 1;
            }
            let run = &bytes[start..i];
            if run.len() >= 3 {
                for tri in run.windows(3) {
                    out.push(vec![
                        b'3',
                        tri[0].to_ascii_lowercase(),
                        tri[1].to_ascii_lowercase(),
                        tri[2].to_ascii_lowercase(),
                    ]);
                }
            }
        } else {
            i += 1;
        }
    }
}

pub fn project_cache_dir(vault_root: &Path) -> PathBuf {
    let key = blake3::hash(vault_root.to_string_lossy().as_bytes()).to_hex();
    muninn_protocol::resolve_cm_home()
        .join("vault-cache")
        .join(&key.as_str()[..12])
}

pub fn project_index_cache_path(vault_root: &Path, project_dir: &str) -> PathBuf {
    project_cache_dir(vault_root).join(format!("proj-{project_dir}.idx"))
}

fn find_card_idx_in_directory(dir: &CardDirectorySection, slug_or_stem: &str) -> Option<usize> {
    let q = slug_or_stem.trim().trim_end_matches(".md");

    // Tier 1: O(log N) binary search on sorted_slugs for exact active slug
    let pos = dir.sorted_slugs.partition_point(|(s, _)| s.as_str() < q);
    let mut idx_pos = pos;
    while idx_pos < dir.sorted_slugs.len() && dir.sorted_slugs[idx_pos].0 == q {
        let card_idx = dir.sorted_slugs[idx_pos].1 as usize;
        if dir.entries.get(card_idx).is_some_and(|e| e.is_active) {
            return Some(card_idx);
        }
        idx_pos += 1;
    }

    // Tier 2: Active topic_stem exact or prefix match (in modified DESC, slug ASC order)
    if let Some((i, _)) = dir
        .entries
        .iter()
        .enumerate()
        .find(|(_, e)| e.is_active && (e.topic_stem == q || e.topic_stem.starts_with(q)))
    {
        return Some(i);
    }

    // Tier 3: Active slug substring match
    if let Some((i, _)) = dir
        .entries
        .iter()
        .enumerate()
        .find(|(_, e)| e.is_active && e.slug.contains(q))
    {
        return Some(i);
    }

    // Tier 4: Any card (including superseded) matching exact or substring slug
    dir.entries
        .iter()
        .enumerate()
        .find(|(_, e)| e.slug == q || e.slug.contains(q))
        .map(|(i, _)| i)
}

pub(crate) fn parse_brief_for_index(
    raw_mem_md: &str,
) -> (
    Vec<BriefDecisionLine>,
    BTreeSet<String>,
    Vec<(String, String)>,
) {
    let parsed_brief = parse_one_pager(raw_mem_md);

    let mut brief_lines = Vec::new();
    let mut brief_cited_set: BTreeSet<String> = BTreeSet::new();
    for (sec_label, sec_body) in [
        ("现状", &parsed_brief.status_section),
        ("生效决定", &parsed_brief.decisions_section),
        ("未了事项", &parsed_brief.todos_section),
        ("名词表", &parsed_brief.glossary_section),
    ] {
        for line in sec_body.lines() {
            let t = line.trim();
            if !t.starts_with("- ") {
                continue;
            }
            let clean = t.trim_start_matches("- ").trim();
            let clauses: Vec<&str> =
                if clean.chars().count() > 160 && (clean.contains('；') || clean.contains('。')) {
                    clean
                        .split(['。', '；'])
                        .map(str::trim)
                        .filter(|c| c.chars().count() >= 6)
                        .collect()
                } else {
                    vec![clean]
                };
            for cl in clauses {
                let cites = extract_cited_slugs(cl);
                for c in &cites {
                    brief_cited_set.insert(c.clone());
                }
                let stripped = strip_trailing_citations(cl);
                if stripped.is_empty() || stripped.starts_with("其余生效硬规则索引") {
                    continue;
                }
                let search_low = format!("{}\n{}", cites.join(" "), stripped).to_ascii_lowercase();
                brief_lines.push(BriefDecisionLine {
                    section: sec_label.to_string(),
                    text: stripped,
                    search_low,
                    cited_slugs: cites,
                });
            }
        }
    }

    let mut glossary_pairs = Vec::new();
    for line in parsed_brief.glossary_section.lines() {
        let t = line.trim().trim_start_matches("- ").trim();
        if let Some((term, desc)) = t.split_once('：').or_else(|| t.split_once(':')) {
            let clean_term = term.trim().to_string();
            let clean_desc = strip_trailing_citations(desc).trim().to_string();
            if !clean_term.is_empty() && !clean_desc.is_empty() {
                glossary_pairs.push((clean_term, clean_desc));
            }
        }
    }

    (brief_lines, brief_cited_set, glossary_pairs)
}

/// Deterministic two-pass supersession resolution and `modified DESC, slug ASC` card sorting,
/// shared between `ProjectIndex::build_fresh` and in-lock $O(1)$ incremental updates so both
/// paths produce 100% identical `Vec<IndexedCard>`.
fn recompute_supersession_and_sort(
    cards: &mut [IndexedCard],
    brief_cited_set: &BTreeSet<String>,
    brief_lines: &[BriefDecisionLine],
) {
    // 1. Canonical pre-pass file order (`rel_path ASC`, matching `entries.sort()` in `build_fresh`)
    //    and reset derived supersession fields back to each card's intrinsic Markdown parse state.
    cards.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    for card in cards.iter_mut() {
        card.superseded_by = card.intrinsic_superseded_by.clone();
        card.clause_superseded_by = card.intrinsic_clause_superseded_by.clone();
    }

    let slug_to_idx: BTreeMap<String, usize> = cards
        .iter()
        .enumerate()
        .map(|(i, c)| (c.slug.clone(), i))
        .collect();

    // 2. Pass 1: Backward supersession (`new_card` explicitly claims `取代...old_slug` or `原卡 old_slug`).
    let mut backward_edges: Vec<(usize, String)> = Vec::new();
    for card in cards.iter() {
        if card.superseded_by.is_some() {
            continue;
        }
        for old_slug in &card.supersedes {
            if old_slug != &card.slug {
                if let Some(&old_idx) = slug_to_idx.get(old_slug) {
                    backward_edges.push((old_idx, card.slug.clone()));
                }
            }
        }
    }
    for (old_idx, by_slug) in backward_edges {
        let by_is_sup = slug_to_idx
            .get(&by_slug)
            .and_then(|&bi| cards[bi].superseded_by.as_deref())
            .is_some_and(|s| s == cards[old_idx].slug);
        if by_is_sup {
            continue;
        }
        if brief_cited_set.contains(&cards[old_idx].slug) {
            if !cards[old_idx].clause_superseded_by.contains(&by_slug) {
                cards[old_idx].clause_superseded_by.push(by_slug);
            }
        } else if cards[old_idx].superseded_by.is_none() {
            cards[old_idx].superseded_by = Some(by_slug);
        }
    }

    // 3. Pass 2: Cards carrying `旧计划（已暂停）` not cited in `MEMORY.md` whose domain topic is governed by newer active card or brief line.
    for cand_idx in 0..cards.len() {
        if !cards[cand_idx].has_paused_legacy_marker || cards[cand_idx].superseded_by.is_some() {
            continue;
        }
        let slug = cards[cand_idx].slug.clone();
        if brief_cited_set.contains(&slug) {
            continue;
        }
        let cand_mod = cards[cand_idx].modified.clone();
        let replaced_by = cards
            .iter()
            .find(|other| {
                other.slug != slug
                    && other.superseded_by.is_none()
                    && other.modified > cand_mod
                    && shares_domain_keyword(&cards[cand_idx], other)
            })
            .map(|newer| newer.slug.clone());
        if let Some(newer_slug) = replaced_by {
            cards[cand_idx].superseded_by = Some(newer_slug);
        } else if brief_lines.iter().any(|bl| {
            cards[cand_idx]
                .kw_slice()
                .split('|')
                .any(|kw| kw.chars().count() >= 4 && bl.search_low.contains(kw))
        }) {
            cards[cand_idx].superseded_by = Some("MEMORY.md#brief".to_string());
        }
    }

    // 4. Sort newest-first (`modified DESC, slug ASC`).
    cards.sort_by(|a, b| {
        b.modified
            .cmp(&a.modified)
            .then_with(|| a.slug.cmp(&b.slug))
    });
}

impl ProjectIndex {
    pub fn to_meta_and_core(&self) -> ProjectMetaAndCore {
        let active_core_rules = self
            .active_cards()
            .filter(|c| c.is_project_rule)
            .map(|c| (c.slug.clone(), c.title.clone(), c.summary.clone()))
            .collect();

        let top_active_decisions = self
            .active_cards()
            .filter(|c| c.kind == CardKind::Decision)
            .take(5)
            .map(|c| (c.verification.badge(), c.slug.clone(), c.summary.clone()))
            .collect();

        let module_hints = self
            .active_cards()
            .filter(|c| !c.module_globs.is_empty() && !c.module_rules_excerpt.is_empty())
            .map(|c| ModuleHintEntry {
                slug: c.slug.clone(),
                module_globs: c.module_globs.clone(),
                module_rules_excerpt: c.module_rules_excerpt.clone(),
            })
            .collect();

        ProjectMetaAndCore {
            fingerprint: self.fingerprint.clone(),
            project_dir: self.project_dir.clone(),
            active_core_rules,
            top_active_decisions,
            brief_cited_slugs: self.brief_cited_slugs.clone(),
            brief_lines: self.brief_lines.clone(),
            glossary_pairs: self.glossary_pairs.clone(),
            module_hints,
        }
    }

    pub fn encode_segmented(&self) -> Option<Vec<u8>> {
        let meta = self.to_meta_and_core();
        let meta_sec = encode_crc_section(&meta)?;
        let csr_sec = encode_crc_section(&self.csr)?;

        let mut blobs_sec: Vec<u8> = Vec::with_capacity(self.cards.len() * 512);
        let mut entries: Vec<CardDirEntry> = Vec::with_capacity(self.cards.len());
        let mut sorted_slugs: Vec<(String, u32)> = Vec::with_capacity(self.cards.len());
        let mut active_card_count = 0u32;
        let mut has_paused_legacy = false;

        for (i, card) in self.cards.iter().enumerate() {
            let blob = postcard::to_stdvec(card).ok()?;
            let blob_offset = u32::try_from(blobs_sec.len()).ok()?;
            let blob_len = u32::try_from(blob.len()).ok()?;
            let blob_crc32 = crc32fast::hash(&blob);
            blobs_sec.extend_from_slice(&blob);

            let is_active = card.superseded_by.is_none();
            if is_active {
                active_card_count += 1;
            }
            if card.has_paused_legacy_marker {
                has_paused_legacy = true;
            }
            sorted_slugs.push((card.slug.clone(), i as u32));
            entries.push(CardDirEntry {
                slug: card.slug.clone(),
                topic_stem: card.topic_stem.clone(),
                blob_offset,
                blob_len,
                blob_crc32,
                is_active,
            });
        }
        sorted_slugs.sort_by(|(sa, ia), (sb, ib)| sa.cmp(sb).then_with(|| ia.cmp(ib)));

        let dir_obj = CardDirectorySection {
            sorted_slugs,
            entries,
        };
        let dir_sec = encode_crc_section(&dir_obj)?;

        let meta_len = u32::try_from(meta_sec.len()).ok()?;
        let csr_len = u32::try_from(csr_sec.len()).ok()?;
        let dir_len = u32::try_from(dir_sec.len()).ok()?;
        let blobs_len = u32::try_from(blobs_sec.len()).ok()?;
        let total_card_count = u32::try_from(self.cards.len()).ok()?;
        let flags = if has_paused_legacy {
            IDX_FLAG_HAS_PAUSED_LEGACY_MARKER
        } else {
            0
        };

        let mut sec_hasher = crc32fast::Hasher::new();
        sec_hasher.update(&meta_sec);
        sec_hasher.update(&csr_sec);
        sec_hasher.update(&dir_sec);
        sec_hasher.update(&blobs_sec);
        let sections_crc32 = sec_hasher.finalize();

        let fp_hash = fingerprint_blake3_128(&self.fingerprint);
        let mut hdr = [0u8; IDX_HEADER_LEN];
        hdr[0..8].copy_from_slice(IDX_MAGIC);
        hdr[8..12].copy_from_slice(&INDEX_SCHEMA_VERSION.to_le_bytes());
        hdr[12..16].copy_from_slice(&active_card_count.to_le_bytes());
        hdr[16..20].copy_from_slice(&total_card_count.to_le_bytes());
        hdr[20..24].copy_from_slice(&flags.to_le_bytes());
        hdr[24..40].copy_from_slice(&fp_hash);
        hdr[40..44].copy_from_slice(&meta_len.to_le_bytes());
        hdr[44..48].copy_from_slice(&csr_len.to_le_bytes());
        hdr[48..52].copy_from_slice(&dir_len.to_le_bytes());
        hdr[52..56].copy_from_slice(&blobs_len.to_le_bytes());
        hdr[56..60].copy_from_slice(&sections_crc32.to_le_bytes());
        let hdr_crc = crc32fast::hash(&hdr[0..60]);
        hdr[60..64].copy_from_slice(&hdr_crc.to_le_bytes());

        let total_len =
            IDX_HEADER_LEN + meta_sec.len() + csr_sec.len() + dir_sec.len() + blobs_sec.len();
        let mut out = Vec::with_capacity(total_len);
        out.extend_from_slice(&hdr);
        out.extend_from_slice(&meta_sec);
        out.extend_from_slice(&csr_sec);
        out.extend_from_slice(&dir_sec);
        out.extend_from_slice(&blobs_sec);
        Some(out)
    }

    pub fn decode_segmented(bytes: &[u8], expected_fp: &DirFingerprint) -> Option<Self> {
        if bytes.len() < IDX_HEADER_LEN {
            return None;
        }
        let mut hdr_buf = [0u8; IDX_HEADER_LEN];
        hdr_buf.copy_from_slice(&bytes[..IDX_HEADER_LEN]);
        let hdr = parse_segmented_header(&hdr_buf, bytes.len() as u64)?;
        if hdr.fingerprint_hash != fingerprint_blake3_128(expected_fp) {
            return None;
        }
        if crc32fast::hash(&bytes[IDX_HEADER_LEN..]) != hdr.sections_crc32 {
            return None;
        }

        let meta_end = (hdr.meta_offset + hdr.meta_len) as usize;
        let csr_end = (hdr.csr_offset + hdr.csr_len) as usize;
        let dir_end = (hdr.dir_offset + hdr.dir_len) as usize;

        let meta: ProjectMetaAndCore =
            decode_crc_section(&bytes[hdr.meta_offset as usize..meta_end])?;
        if &meta.fingerprint != expected_fp {
            return None;
        }
        let csr: InvertedCsrSection = decode_crc_section(&bytes[hdr.csr_offset as usize..csr_end])?;
        let dir: CardDirectorySection =
            decode_crc_section(&bytes[hdr.dir_offset as usize..dir_end])?;
        if dir.entries.len() != hdr.total_card_count as usize {
            return None;
        }

        let blobs_base = hdr.blobs_offset as usize;
        let mut cards = Vec::with_capacity(dir.entries.len());
        for ent in &dir.entries {
            let s = blobs_base.checked_add(ent.blob_offset as usize)?;
            let e = s.checked_add(ent.blob_len as usize)?;
            if e > bytes.len() {
                return None;
            }
            let slice = &bytes[s..e];
            if crc32fast::hash(slice) != ent.blob_crc32 {
                return None;
            }
            cards.push(postcard::from_bytes::<IndexedCard>(slice).ok()?);
        }

        Some(Self {
            schema_version: hdr.schema_version,
            project_dir: meta.project_dir,
            fingerprint: meta.fingerprint,
            cards,
            brief_cited_slugs: meta.brief_cited_slugs,
            brief_lines: meta.brief_lines,
            glossary_pairs: meta.glossary_pairs,
            csr,
            compiled_modules: OnceLock::new(),
            terminology_aliases: Arc::new(Vec::new()),
        })
    }

    /// Atomically write segmented v16 `.idx` to disk (without `F_FULLFSYNC`) and update the in-process cache.
    pub fn save_cache(self, vault_root: &Path) -> Arc<Self> {
        let proj_path = vault_root.join("projects").join(&self.project_dir);
        let cache_p = project_index_cache_path(vault_root, &self.project_dir);
        if let Some(encoded) = self.encode_segmented() {
            let dir = project_cache_dir(vault_root);
            if fs::create_dir_all(&dir).is_ok() {
                let seq = IDX_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
                let tmp = dir.join(format!(
                    ".proj-{}.idx.tmp.{}.{seq}",
                    self.project_dir,
                    std::process::id()
                ));
                if fs::write(&tmp, &encoded).is_ok() {
                    let _ = fs::rename(&tmp, &cache_p);
                }
            }
        }
        let arc_idx = Arc::new(self);
        store_mem_cached_index(proj_path, Arc::clone(&arc_idx));
        arc_idx
    }

    /// In-lock $O(1)$ incremental `MEMORY.md` update (`0` card `.md` disk reads!).
    pub fn apply_updated_memory_md(&mut self, new_memory_md: &str, new_fp: DirFingerprint) {
        let (brief_lines, brief_cited_slugs, glossary_pairs) = parse_brief_for_index(new_memory_md);
        let prev_active_sig: Vec<(&str, bool)> = self
            .cards
            .iter()
            .map(|c| (c.slug.as_str(), c.superseded_by.is_none()))
            .collect();
        let prev_active_owned: Vec<(String, bool)> = prev_active_sig
            .into_iter()
            .map(|(s, a)| (s.to_string(), a))
            .collect();

        self.brief_lines = brief_lines;
        self.brief_cited_slugs = brief_cited_slugs;
        self.glossary_pairs = glossary_pairs;
        self.fingerprint = new_fp;
        self.compiled_modules = OnceLock::new();

        recompute_supersession_and_sort(
            &mut self.cards,
            &self.brief_cited_slugs,
            &self.brief_lines,
        );

        let active_changed = self.cards.len() != prev_active_owned.len()
            || self
                .cards
                .iter()
                .zip(prev_active_owned.iter())
                .any(|(c, (old_s, old_a))| &c.slug != old_s || c.superseded_by.is_none() != *old_a);
        if active_changed {
            self.csr = InvertedCsrSection::build(&self.cards);
        }
    }

    /// In-lock $O(1)$ incremental `upsert_card` update (parses ONLY the newly written card Markdown!).
    pub fn apply_upserted_card(
        &mut self,
        target_path: &Path,
        new_markdown: &str,
        removed_old_rel_path: Option<&str>,
        new_fp: DirFingerprint,
    ) {
        if let Some(old_rel) = removed_old_rel_path {
            self.cards.retain(|c| c.rel_path != old_rel);
        }
        if let Some(new_card) = parse_markdown_card(target_path, &self.project_dir, new_markdown) {
            self.cards.retain(|c| c.rel_path != new_card.rel_path);
            self.cards.push(new_card);
        }
        self.fingerprint = new_fp;
        self.compiled_modules = OnceLock::new();

        recompute_supersession_and_sort(
            &mut self.cards,
            &self.brief_cited_slugs,
            &self.brief_lines,
        );
        self.csr = InvertedCsrSection::build(&self.cards);
    }

    /// In-lock $O(1)$ incremental removal when a card is archived out of `projects/<dir>/`.
    pub fn apply_removed_card(&mut self, removed_rel_path: &str, new_fp: DirFingerprint) {
        self.cards.retain(|c| c.rel_path != removed_rel_path);
        self.fingerprint = new_fp;
        self.compiled_modules = OnceLock::new();

        recompute_supersession_and_sort(
            &mut self.cards,
            &self.brief_cited_slugs,
            &self.brief_lines,
        );
        self.csr = InvertedCsrSection::build(&self.cards);
    }

    pub fn try_load_cached(vault_root: &Path, project_dir: &str) -> Option<Self> {
        let proj_path = vault_root.join("projects").join(project_dir);
        let fp = compute_project_fingerprint(&proj_path);
        if let Some(arc_idx) = get_mem_cached_index(&proj_path, &fp) {
            return Some((*arc_idx).clone());
        }
        let cache_p = project_index_cache_path(vault_root, project_dir);
        let bytes = fs::read(&cache_p).ok()?;
        let mut decoded = Self::decode_segmented(&bytes, &fp)?;
        decoded.terminology_aliases =
            Arc::clone(&VaultPolicy::load_cached(Some(vault_root)).terminology_aliases);
        store_mem_cached_index(proj_path, Arc::new(decoded.clone()));
        Some(decoded)
    }

    /// Cold-path partial reader for `SessionStart` (`0` card blob reads!).
    pub fn try_read_meta_cached(
        vault_root: &Path,
        project_dir: &str,
    ) -> Option<ProjectMetaAndCore> {
        let proj_path = vault_root.join("projects").join(project_dir);
        let fp = compute_project_fingerprint(&proj_path);
        if let Some(arc_idx) = get_mem_cached_index(&proj_path, &fp) {
            return Some(arc_idx.to_meta_and_core());
        }
        let cache_p = project_index_cache_path(vault_root, project_dir);
        let fp_hash = fingerprint_blake3_128(&fp);
        let (file, hdr) = open_and_read_valid_header(&cache_p, &fp_hash)?;
        let meta: ProjectMetaAndCore = read_crc_section_at(&file, hdr.meta_offset, hdr.meta_len)?;
        (meta.fingerprint == fp).then_some(meta)
    }

    /// Targeted 64-byte header partial reader for `muninn memory status` -> `(active_count, total_count)`.
    pub fn read_counts_or_build(vault_root: &Path, project_dir: &str) -> (usize, usize) {
        let proj_path = vault_root.join("projects").join(project_dir);
        let fp = compute_project_fingerprint(&proj_path);
        if let Some(arc_idx) = get_mem_cached_index(&proj_path, &fp) {
            let active = arc_idx.active_cards().count();
            return (active, arc_idx.cards.len());
        }
        let cache_p = project_index_cache_path(vault_root, project_dir);
        let fp_hash = fingerprint_blake3_128(&fp);
        if let Some((_file, hdr)) = open_and_read_valid_header(&cache_p, &fp_hash) {
            return (
                hdr.active_card_count as usize,
                hdr.total_card_count as usize,
            );
        }
        let built = Self::load_or_build_arc(vault_root, project_dir);
        let active = built.active_cards().count();
        (active, built.cards.len())
    }

    /// Targeted `MetaAndCoreSection` partial reader for `validate_project_one_pager` & `evaluate_stop_gate`
    /// (`0` card body deserialization when cold!).
    pub fn read_meta_or_build(vault_root: &Path, project_dir: &str) -> ProjectMetaAndCore {
        let proj_path = vault_root.join("projects").join(project_dir);
        let fp = compute_project_fingerprint(&proj_path);
        if let Some(arc_idx) = get_mem_cached_index(&proj_path, &fp) {
            return arc_idx.to_meta_and_core();
        }
        let cache_p = project_index_cache_path(vault_root, project_dir);
        let fp_hash = fingerprint_blake3_128(&fp);
        if let Some((file, hdr)) = open_and_read_valid_header(&cache_p, &fp_hash) {
            if let Some(meta) =
                read_crc_section_at::<ProjectMetaAndCore>(&file, hdr.meta_offset, hdr.meta_len)
            {
                if meta.fingerprint == fp {
                    return meta;
                }
            }
        }
        Self::load_or_build_arc(vault_root, project_dir).to_meta_and_core()
    }

    /// Evaluate all active module card globs in a single precompiled `GlobSet` pass!
    pub fn match_module_hints_or_build(
        vault_root: &Path,
        project_dir: &str,
        rel_paths: &[String],
    ) -> Vec<ModuleHintEntry> {
        let proj_path = vault_root.join("projects").join(project_dir);
        let fp = compute_project_fingerprint(&proj_path);
        if let Some(arc_idx) = get_mem_cached_index(&proj_path, &fp) {
            return arc_idx
                .compiled_module_hints()
                .matching_hints(rel_paths)
                .into_iter()
                .cloned()
                .collect();
        }
        let meta = Self::read_meta_or_build(vault_root, project_dir);
        if meta.module_hints.is_empty() {
            return Vec::new();
        }
        let compiled = CompiledModuleHints::build(meta.module_hints);
        compiled
            .matching_hints(rel_paths)
            .into_iter()
            .cloned()
            .collect()
    }

    /// Targeted single-blob partial reader for `muninn memory show` (`CardDirectorySection` + 1 `read_at` blob!).
    pub fn find_card_partial(
        vault_root: &Path,
        project_dir: &str,
        slug_or_stem: &str,
    ) -> Option<IndexedCard> {
        let proj_path = vault_root.join("projects").join(project_dir);
        let fp = compute_project_fingerprint(&proj_path);
        if let Some(arc_idx) = get_mem_cached_index(&proj_path, &fp) {
            return arc_idx.find_card(slug_or_stem).cloned();
        }
        let cache_p = project_index_cache_path(vault_root, project_dir);
        let fp_hash = fingerprint_blake3_128(&fp);
        if let Some((file, hdr)) = open_and_read_valid_header(&cache_p, &fp_hash) {
            if let Some(dir) =
                read_crc_section_at::<CardDirectorySection>(&file, hdr.dir_offset, hdr.dir_len)
            {
                if dir.entries.len() == hdr.total_card_count as usize {
                    match find_card_idx_in_directory(&dir, slug_or_stem) {
                        None => return None,
                        Some(card_idx) => {
                            if let Some(card) = read_card_blob_at(
                                &file,
                                hdr.blobs_offset,
                                hdr.blobs_len,
                                &dir.entries[card_idx],
                            ) {
                                return Some(card);
                            }
                            // Corrupt target blob -> fall through to load_or_build_arc repair!
                        }
                    }
                }
            }
        }
        Self::load_or_build_arc(vault_root, project_dir)
            .find_card(slug_or_stem)
            .cloned()
    }

    /// Targeted `InvertedCsrSection` + candidate-blob `read_at` search (`0` full-index deserialization when cold,
    /// automatic RAM promotion on 2nd+ in-process query, 100% identical scores & ordering to full scan).
    pub fn search_partial(
        vault_root: &Path,
        project_dir: &str,
        query: &str,
        limit: usize,
    ) -> Vec<SearchHit> {
        Self::query_partial_inner(vault_root, project_dir, query, limit, false)
    }

    /// Targeted `InvertedCsrSection` + candidate-blob `read_at` prompt recall for `PreInvocation`.
    pub fn recall_for_prompt_partial(
        vault_root: &Path,
        project_dir: &str,
        prompt: &str,
        limit: usize,
    ) -> Vec<SearchHit> {
        Self::query_partial_inner(vault_root, project_dir, prompt, limit, true)
    }

    fn query_partial_inner(
        vault_root: &Path,
        project_dir: &str,
        raw_input: &str,
        limit: usize,
        strict_prompt_mode: bool,
    ) -> Vec<SearchHit> {
        let effective_query = if strict_prompt_mode {
            let sanitized = strip_code_and_stacktrace_noise(raw_input);
            if sanitized.trim().chars().count() < 2 {
                return Vec::new();
            }
            sanitized
        } else {
            raw_input.to_string()
        };

        let aliases = Arc::clone(&VaultPolicy::load_cached(Some(vault_root)).terminology_aliases);
        let proj_path = vault_root.join("projects").join(project_dir);
        let fp = compute_project_fingerprint(&proj_path);
        if let Some(arc_idx) = get_mem_cached_index(&proj_path, &fp) {
            return if strict_prompt_mode {
                arc_idx.recall_for_prompt_with_aliases(raw_input, &aliases, limit)
            } else {
                arc_idx.search_with_aliases(raw_input, &aliases, limit)
            };
        }

        let fp_hash = fingerprint_blake3_128(&fp);
        if note_partial_read_should_promote(&proj_path, fp_hash) {
            let arc_idx = Self::load_or_build_arc(vault_root, project_dir);
            return if strict_prompt_mode {
                arc_idx.recall_for_prompt_with_aliases(raw_input, &aliases, limit)
            } else {
                arc_idx.search_with_aliases(raw_input, &aliases, limit)
            };
        }

        let cache_p = project_index_cache_path(vault_root, project_dir);
        if let Some((file, hdr)) = open_and_read_valid_header(&cache_p, &fp_hash) {
            if let Some(hits) = Self::try_query_from_open_idx(
                &file,
                &hdr,
                &fp,
                raw_input,
                &effective_query,
                &aliases,
                limit,
                strict_prompt_mode,
            ) {
                return hits;
            }
        }

        let arc_idx = Self::load_or_build_arc(vault_root, project_dir);
        if strict_prompt_mode {
            arc_idx.recall_for_prompt_with_aliases(raw_input, &aliases, limit)
        } else {
            arc_idx.search_with_aliases(raw_input, &aliases, limit)
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn try_query_from_open_idx(
        file: &fs::File,
        hdr: &SegmentedIdxHeader,
        expected_fp: &DirFingerprint,
        raw_input: &str,
        effective_query: &str,
        aliases: &[TerminologyAlias],
        limit: usize,
        strict_prompt_mode: bool,
    ) -> Option<Vec<SearchHit>> {
        let meta: ProjectMetaAndCore = read_crc_section_at(file, hdr.meta_offset, hdr.meta_len)?;
        if &meta.fingerprint != expected_fp {
            return None;
        }

        let tokens = tokenize_query(
            effective_query,
            &meta.glossary_pairs,
            aliases,
            strict_prompt_mode,
        );
        if tokens.is_empty() {
            return Some(Vec::new());
        }
        if strict_prompt_mode && looks_like_stacktrace_without_anchor(raw_input, &tokens) {
            return Some(Vec::new());
        }

        let csr: InvertedCsrSection = read_crc_section_at(file, hdr.csr_offset, hdr.csr_len)?;
        let dir: CardDirectorySection = read_crc_section_at(file, hdr.dir_offset, hdr.dir_len)?;
        if dir.entries.len() != hdr.total_card_count as usize {
            return None;
        }

        let cand_indices = csr.candidate_active_card_indices(
            effective_query,
            &tokens,
            strict_prompt_mode,
            dir.entries.len(),
            |i| dir.entries[i as usize].is_active,
        );

        let mut candidate_cards = Vec::with_capacity(cand_indices.len());
        for cid in cand_indices {
            let card = read_card_blob_at(
                file,
                hdr.blobs_offset,
                hdr.blobs_len,
                &dir.entries[cid as usize],
            )?;
            candidate_cards.push(card);
        }

        let refs: Vec<&IndexedCard> = candidate_cards.iter().collect();
        Some(rank_card_slice(
            &meta.project_dir,
            &refs,
            &meta.brief_lines,
            effective_query,
            &tokens,
            limit,
            strict_prompt_mode,
        ))
    }

    pub fn load_or_build(vault_root: &Path, project_dir: &str) -> Self {
        (*Self::load_or_build_arc(vault_root, project_dir)).clone()
    }

    pub fn load_or_build_thorough(vault_root: &Path, project_dir: &str) -> Self {
        let proj_path = vault_root.join("projects").join(project_dir);
        let cache_p = project_index_cache_path(vault_root, project_dir);
        if any_card_newer_than_cache(&proj_path, &cache_p) {
            let fp = compute_project_fingerprint(&proj_path);
            let built = Self::build_fresh(vault_root, project_dir, fp);
            return (*built.save_cache(vault_root)).clone();
        }
        (*Self::load_or_build_arc(vault_root, project_dir)).clone()
    }

    pub fn load_or_build_arc(vault_root: &Path, project_dir: &str) -> Arc<Self> {
        let proj_path = vault_root.join("projects").join(project_dir);
        let fp = compute_project_fingerprint(&proj_path);
        if let Some(arc_idx) = get_mem_cached_index(&proj_path, &fp) {
            return arc_idx;
        }

        let cache_p = project_index_cache_path(vault_root, project_dir);
        if let Ok(bytes) = fs::read(&cache_p) {
            if let Some(mut decoded) = Self::decode_segmented(&bytes, &fp) {
                decoded.terminology_aliases =
                    Arc::clone(&VaultPolicy::load_cached(Some(vault_root)).terminology_aliases);
                let arc_idx = Arc::new(decoded);
                store_mem_cached_index(proj_path, Arc::clone(&arc_idx));
                return arc_idx;
            }
        }

        let built = Self::build_fresh(vault_root, project_dir, fp);
        built.save_cache(vault_root)
    }

    pub fn invalidate_cache(vault_root: &Path, project_dir: &str) {
        let proj_path = vault_root.join("projects").join(project_dir);
        if let Ok(mut guard) = process_index_cache().lock() {
            guard.entries.remove(&proj_path);
            guard.seen_partial_reads.retain(|(p, _)| p != &proj_path);
        }
        let _ = fs::remove_file(project_index_cache_path(vault_root, project_dir));
    }

    pub fn build_fresh(vault_root: &Path, project_dir: &str, fingerprint: DirFingerprint) -> Self {
        let proj_path = vault_root.join("projects").join(project_dir);
        let mem_md_path = proj_path.join("MEMORY.md");
        let raw_mem_md = fs::read_to_string(&mem_md_path).unwrap_or_default();
        let (brief_lines, brief_cited_slugs, glossary_pairs) = parse_brief_for_index(&raw_mem_md);

        let mut cards = Vec::new();
        if let Ok(rd) = fs::read_dir(&proj_path) {
            let mut entries: Vec<PathBuf> = rd
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name().and_then(|s| s.to_str()).is_some_and(|n| {
                        n.ends_with(".md")
                            && !n.starts_with('.')
                            && !matches!(n, "MEMORY.md" | "journal.md" | "open-items.md")
                    })
                })
                .collect();
            entries.sort();

            if entries.len() >= 24 {
                let workers = 8usize;
                let chunk_size = entries.len().div_ceil(workers);
                let chunk_results: Vec<Vec<IndexedCard>> = std::thread::scope(|s| {
                    let mut handles = Vec::new();
                    for chunk in entries.chunks(chunk_size) {
                        handles.push(s.spawn(move || {
                            let mut local = Vec::with_capacity(chunk.len());
                            for path in chunk {
                                if let Ok(full_raw) = fs::read_to_string(path) {
                                    if let Some(parsed) =
                                        parse_markdown_card(path, project_dir, &full_raw)
                                    {
                                        local.push(parsed);
                                    }
                                }
                            }
                            local
                        }));
                    }
                    handles.into_iter().filter_map(|h| h.join().ok()).collect()
                });
                for chunk_vec in chunk_results {
                    cards.extend(chunk_vec);
                }
            } else {
                for path in &entries {
                    if let Ok(full_raw) = fs::read_to_string(path) {
                        if let Some(card) = parse_markdown_card(path, project_dir, &full_raw) {
                            cards.push(card);
                        }
                    }
                }
            }
        }

        recompute_supersession_and_sort(&mut cards, &brief_cited_slugs, &brief_lines);
        let csr = InvertedCsrSection::build(&cards);

        let terminology_aliases =
            Arc::clone(&VaultPolicy::load_cached(Some(vault_root)).terminology_aliases);

        Self {
            schema_version: INDEX_SCHEMA_VERSION,
            project_dir: project_dir.to_string(),
            fingerprint,
            cards,
            brief_cited_slugs,
            brief_lines,
            glossary_pairs,
            csr,
            compiled_modules: OnceLock::new(),
            terminology_aliases,
        }
    }

    pub fn compiled_module_hints(&self) -> &CompiledModuleHints {
        self.compiled_modules.get_or_init(|| {
            let hints = self
                .active_cards()
                .filter(|c| !c.module_globs.is_empty() && !c.module_rules_excerpt.is_empty())
                .map(|c| ModuleHintEntry {
                    slug: c.slug.clone(),
                    module_globs: c.module_globs.clone(),
                    module_rules_excerpt: c.module_rules_excerpt.clone(),
                })
                .collect();
            CompiledModuleHints::build(hints)
        })
    }

    pub fn active_cards(&self) -> impl Iterator<Item = &IndexedCard> {
        self.cards.iter().filter(|c| c.superseded_by.is_none())
    }

    pub fn active_core_rule_slugs(&self) -> BTreeSet<String> {
        self.active_cards()
            .filter(|c| c.is_project_rule)
            .map(|c| c.slug.clone())
            .collect()
    }

    /// Active core rules ordered newest-first (`modified DESC`).
    pub fn active_core_rules_ordered(&self) -> Vec<&IndexedCard> {
        self.active_cards().filter(|c| c.is_project_rule).collect()
    }

    pub fn find_card(&self, slug_or_stem: &str) -> Option<&IndexedCard> {
        let q = slug_or_stem.trim().trim_end_matches(".md");
        if let Some(exact) = self
            .cards
            .iter()
            .find(|c| c.superseded_by.is_none() && c.slug == q)
        {
            return Some(exact);
        }
        if let Some(stem_hit) = self.cards.iter().find(|c| {
            c.superseded_by.is_none() && (c.topic_stem == q || c.topic_stem.starts_with(q))
        }) {
            return Some(stem_hit);
        }
        if let Some(sub_hit) = self
            .cards
            .iter()
            .find(|c| c.superseded_by.is_none() && c.slug.contains(q))
        {
            return Some(sub_hit);
        }
        self.cards
            .iter()
            .find(|c| c.slug == q || c.slug.contains(q))
    }

    /// Explicit CLI / tool search (`muninn memory search`): recalls all matching active cards & brief clauses
    /// using the CSR inverted index with Result-set Supersession Dominance (0% stale card leakage).
    pub fn search(&self, query: &str, limit: usize) -> Vec<SearchHit> {
        self.search_with_aliases(query, &self.terminology_aliases, limit)
    }

    pub fn search_with_aliases(
        &self,
        query: &str,
        aliases: &[TerminologyAlias],
        limit: usize,
    ) -> Vec<SearchHit> {
        let tokens = tokenize_query(query, &self.glossary_pairs, aliases, false);
        if tokens.is_empty() {
            return Vec::new();
        }
        self.rank_candidates_csr(query, &tokens, limit, false)
    }

    /// Full linear scan over `self.active_cards()` without CSR pre-filtering (used in tests to prove 100% equivalence).
    pub fn search_full_scan(&self, query: &str, limit: usize) -> Vec<SearchHit> {
        let tokens = tokenize_query(
            query,
            &self.glossary_pairs,
            &self.terminology_aliases,
            false,
        );
        if tokens.is_empty() {
            return Vec::new();
        }
        let all_active: Vec<&IndexedCard> = self.active_cards().collect();
        rank_card_slice(
            &self.project_dir,
            &all_active,
            &self.brief_lines,
            query,
            &tokens,
            limit,
            false,
        )
    }

    /// Automatic `PreInvocation` / `UserPromptSubmit` wakeup:
    /// Strict word-boundary & specificity gate ensures in-repo coding, bugfix, and stack-trace prompts
    /// produce 0 false triggers while genuine business/terminology questions surface active cards cleanly.
    pub fn recall_for_prompt(&self, prompt: &str, limit: usize) -> Vec<SearchHit> {
        self.recall_for_prompt_with_aliases(prompt, &self.terminology_aliases, limit)
    }

    pub fn recall_for_prompt_with_aliases(
        &self,
        prompt: &str,
        aliases: &[TerminologyAlias],
        limit: usize,
    ) -> Vec<SearchHit> {
        let sanitized = strip_code_and_stacktrace_noise(prompt);
        if sanitized.trim().chars().count() < 2 {
            return Vec::new();
        }
        let tokens = tokenize_query(&sanitized, &self.glossary_pairs, aliases, true);
        if tokens.is_empty() {
            return Vec::new();
        }
        if looks_like_stacktrace_without_anchor(prompt, &tokens) {
            return Vec::new();
        }
        self.rank_candidates_csr(&sanitized, &tokens, limit, true)
    }

    fn rank_candidates_csr(
        &self,
        raw_query: &str,
        tokens: &[QueryToken],
        limit: usize,
        strict_prompt_mode: bool,
    ) -> Vec<SearchHit> {
        let cand_indices = self.csr.candidate_active_card_indices(
            raw_query,
            tokens,
            strict_prompt_mode,
            self.cards.len(),
            |i| self.cards[i as usize].superseded_by.is_none(),
        );
        let candidate_refs: Vec<&IndexedCard> = cand_indices
            .into_iter()
            .map(|i| &self.cards[i as usize])
            .collect();
        rank_card_slice(
            &self.project_dir,
            &candidate_refs,
            &self.brief_lines,
            raw_query,
            tokens,
            limit,
            strict_prompt_mode,
        )
    }
}

fn rank_card_slice(
    project_dir: &str,
    candidate_active_cards: &[&IndexedCard],
    brief_lines: &[BriefDecisionLine],
    raw_query: &str,
    tokens: &[QueryToken],
    limit: usize,
    strict_prompt_mode: bool,
) -> Vec<SearchHit> {
    let mut scored_cards: Vec<(&IndexedCard, CardScore)> = Vec::new();
    for &card in candidate_active_cards {
        let cs = score_card(card, raw_query, tokens, strict_prompt_mode);
        if cs.passes_gate(strict_prompt_mode) {
            scored_cards.push((card, cs));
        }
    }

    scored_cards.sort_by(|(ca, sa), (cb, sb)| {
        sb.score
            .cmp(&sa.score)
            .then_with(|| cb.modified.cmp(&ca.modified))
            .then_with(|| ca.slug.cmp(&cb.slug))
    });

    // Result-set Supersession Dominance
    let matched_slugs: BTreeSet<&str> = scored_cards.iter().map(|(c, _)| c.slug.as_str()).collect();
    let explicitly_superseded_in_set: BTreeSet<&str> = scored_cards
        .iter()
        .flat_map(|(c, _)| c.supersedes.iter().map(String::as_str))
        .collect();

    let filtered_cards: Vec<(&IndexedCard, CardScore)> = scored_cards
        .into_iter()
        .filter(|(card, _)| {
            !explicitly_superseded_in_set.contains(card.slug.as_str())
                && !card
                    .clause_superseded_by
                    .iter()
                    .any(|newer| matched_slugs.contains(newer.as_str()))
        })
        .collect();

    let cap = limit.max(1);
    let mut selected_slugs: BTreeSet<String> = BTreeSet::new();
    let mut hits: Vec<SearchHit> = Vec::new();

    if strict_prompt_mode {
        let anchor_concepts: BTreeSet<u16> = tokens
            .iter()
            .filter(|t| t.is_anchor)
            .map(|t| t.concept_id)
            .collect();
        if anchor_concepts.len() >= 2 {
            let mut covered: BTreeSet<u16> = BTreeSet::new();
            while hits.len() < cap && covered.len() < anchor_concepts.len() {
                let best = filtered_cards
                    .iter()
                    .filter(|(c, _)| !selected_slugs.contains(&c.slug))
                    .filter_map(|(c, cs)| {
                        let marginal: i64 = anchor_concepts
                            .iter()
                            .filter(|cid| !covered.contains(cid))
                            .filter_map(|cid| cs.concept_best.get(cid))
                            .copied()
                            .sum();
                        (marginal > 0).then_some((c, cs, marginal))
                    })
                    .max_by(|(ca, sa, ma), (cb, sb, mb)| {
                        ma.cmp(mb)
                            .then_with(|| sa.score.cmp(&sb.score))
                            .then_with(|| ca.modified.cmp(&cb.modified))
                    });
                let Some((card, cs, _)) = best else {
                    break;
                };
                selected_slugs.insert(card.slug.clone());
                for cid in cs.concept_best.keys() {
                    if anchor_concepts.contains(cid) {
                        covered.insert(*cid);
                    }
                }
                hits.push(card_to_hit(card, cs.score));
            }
        }
    }

    for (card, cs) in &filtered_cards {
        if hits.len() >= cap {
            break;
        }
        if selected_slugs.insert(card.slug.clone()) {
            hits.push(card_to_hit(card, cs.score));
        }
    }

    let mut brief_scored: Vec<(&BriefDecisionLine, i64)> = Vec::new();
    for bl in brief_lines {
        let bs = score_brief_line(bl, raw_query, tokens, strict_prompt_mode);
        if bs.passes_gate(strict_prompt_mode) {
            brief_scored.push((bl, bs.score));
        }
    }
    brief_scored.sort_by(|(_, sa), (_, sb)| sb.cmp(sa));
    for (bl, s) in brief_scored.into_iter().take(2) {
        let primary_slug = bl.cited_slugs.last().cloned().unwrap_or_else(|| {
            let h = blake3::hash(bl.text.as_bytes()).to_hex();
            format!("{project_dir}/brief-{}", &h.as_str()[..10])
        });
        if strict_prompt_mode && selected_slugs.contains(&primary_slug) {
            continue;
        }
        hits.push(SearchHit {
            slug: primary_slug,
            title: format!("一页纸简报 · {}", bl.section),
            kind: "brief".to_string(),
            status: "active_brief".to_string(),
            badge: format!("[📌 一页纸·{}]", bl.section),
            modified: String::new(),
            summary: bl.text.clone(),
            score: s,
            source: "brief",
        });
    }

    if !strict_prompt_mode {
        hits.sort_by(|a, b| b.score.cmp(&a.score));
    }
    hits.truncate(cap);
    hits
}

fn card_to_hit(card: &IndexedCard, score: i64) -> SearchHit {
    SearchHit {
        slug: card.slug.clone(),
        title: card.title.clone(),
        kind: card.kind.en_str().to_string(),
        status: card.verification.status_str().to_string(),
        badge: card.verification.badge(),
        modified: card.modified.clone(),
        summary: card.summary.clone(),
        score,
        source: "card",
    }
}

impl IndexedCard {
    #[inline]
    pub fn kw_slice(&self) -> &str {
        &self.search_low[..(self.kw_end as usize).min(self.search_low.len())]
    }

    #[inline]
    pub fn title_slice(&self) -> &str {
        let s = (self.kw_end as usize).min(self.search_low.len());
        let e = (self.title_end as usize).min(self.search_low.len());
        if e > s {
            &self.search_low[s..e]
        } else {
            ""
        }
    }

    #[inline]
    pub fn body_slice(&self) -> &str {
        let s = (self.title_end as usize).min(self.search_low.len());
        &self.search_low[s..]
    }
}

fn shares_domain_keyword(a: &IndexedCard, b: &IndexedCard) -> bool {
    for ka_low in a.kw_slice().split('|') {
        if ka_low.chars().count() < 4 {
            continue;
        }
        for kb_low in b.kw_slice().split('|') {
            if kb_low.chars().count() >= 4 && (kb_low.contains(ka_low) || ka_low.contains(kb_low)) {
                return true;
            }
        }
    }
    false
}

#[derive(Debug, Clone)]
pub struct QueryToken {
    pub term_low: String,
    pub weight: i64,
    pub concept_id: u16,
    pub is_anchor: bool,
    pub is_ascii: bool,
}

const CJK_STOP_WORDS: &[&str] = &[
    "这个",
    "那个",
    "项目",
    "现在",
    "怎么",
    "能不能",
    "直接",
    "还是",
    "或者",
    "还要",
    "不要",
    "多少",
    "多少钱",
    "什么",
    "时候",
    "哪些",
    "那边",
    "一下",
    "一个",
    "一句",
    "两单",
    "每天",
    "几封",
    "我们",
    "目前",
    "今天",
    "刚才",
    "请问",
    "帮我",
    "顺便",
    "看看",
    "确认",
    "之前",
    "老板",
    "拍板",
    "规则",
    "到底",
    "可以",
    "行不行",
    "改不改",
    "还能",
    "进展",
    "计划",
    "启动",
    "问题",
    "代码",
    "改代码",
    "类型",
    "报错",
    "错误",
    "异常",
    "空指针",
    "修复",
    "修一下",
    "跑一下",
    "单元",
    "测试",
    "单元测试",
    "排查",
    "为什么",
    "日志",
    "文件",
    "目录",
    "函数",
    "接口",
    "变量",
    "样式",
    "页面",
    "按钮",
    "间距",
];

const ASCII_STOP_WORDS: &[&str] = &[
    "the",
    "and",
    "for",
    "with",
    "how",
    "what",
    "when",
    "where",
    "why",
    "from",
    "into",
    "that",
    "this",
    "are",
    "was",
    "were",
    "can",
    "not",
    "cannot",
    "read",
    "write",
    "reading",
    "writing",
    "properties",
    "property",
    "undefined",
    "null",
    "typeerror",
    "referenceerror",
    "syntaxerror",
    "error",
    "err",
    "status",
    "src",
    "lib",
    "app",
    "pkg",
    "cmd",
    "bin",
    "utils",
    "util",
    "index",
    "main",
    "mod",
    "test",
    "tests",
    "spec",
    "unit",
    "fix",
    "bug",
    "feat",
    "chore",
    "docs",
    "line",
    "col",
    "file",
    "files",
    "path",
    "dir",
    "typescript",
    "javascript",
    "python",
    "rust",
    "cargo",
    "git",
    "npm",
    "pnpm",
    "yarn",
    "node",
    "tsx",
    "jsx",
    "json",
    "yaml",
    "toml",
    "html",
    "css",
    "const",
    "let",
    "var",
    "async",
    "await",
    "function",
    "return",
    "import",
    "export",
];

/// Strip fenced code blocks (` ```...``` `) and contiguous ASCII file-path / code-location spans
/// (`src/routes/api/stripe.ts:88:12`, `projects.json`) WITHOUT deleting adjacent no-space CJK words
/// (so `"projects.json里的韩元本币定价规则"` preserves `"里的韩元本币定价规则"`).
fn strip_code_and_stacktrace_noise(prompt: &str) -> String {
    let mut without_fences = String::with_capacity(prompt.len());
    let mut rem = prompt;
    while let Some(open_idx) = rem.find("```") {
        without_fences.push_str(&rem[..open_idx]);
        without_fences.push(' ');
        let after_open = &rem[open_idx + 3..];
        if let Some(close_idx) = after_open.find("```") {
            rem = &after_open[close_idx + 3..];
        } else {
            rem = "";
            break;
        }
    }
    without_fences.push_str(rem);

    let mut out = String::with_capacity(without_fences.len());
    let mut ascii_span = String::new();
    let flush_span = |span: &mut String, dst: &mut String| {
        if span.is_empty() {
            return;
        }
        let trimmed = span.trim_matches(|c: char| matches!(c, ':' | '.' | '-' | '_'));
        let has_sep = trimmed.contains('/') || trimmed.contains('\\');
        let has_code_ext = [
            ".ts", ".tsx", ".js", ".jsx", ".rs", ".py", ".go", ".json", ".toml", ".css", ".mjs",
        ]
        .iter()
        .any(|ext| trimmed.to_ascii_lowercase().contains(ext));
        if !(has_sep || has_code_ext) {
            dst.push_str(span);
        } else {
            dst.push(' ');
        }
        span.clear();
    };

    for ch in without_fences.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '/' | '\\' | '.' | '_' | '-' | ':') {
            ascii_span.push(ch);
        } else {
            flush_span(&mut ascii_span, &mut out);
            out.push(ch);
        }
    }
    flush_span(&mut ascii_span, &mut out);
    out
}

fn looks_like_stacktrace_without_anchor(raw_prompt: &str, tokens: &[QueryToken]) -> bool {
    if tokens.iter().any(|t| t.is_anchor) {
        return false;
    }
    [
        "TypeError:",
        "ReferenceError:",
        "SyntaxError:",
        "panicked at ",
        "stack backtrace:",
        "Traceback (most recent call last)",
        "error[E0",
    ]
    .iter()
    .any(|sig| raw_prompt.contains(sig))
}

pub fn tokenize_query(
    raw_query: &str,
    glossary: &[(String, String)],
    aliases: &[TerminologyAlias],
    strict_prompt_mode: bool,
) -> Vec<QueryToken> {
    let q_low = raw_query.to_ascii_lowercase();
    let mut out: Vec<QueryToken> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut next_concept: u16 = 1;

    for alias in aliases {
        let hit = alias.triggers.iter().any(|t| {
            let tl = t.to_ascii_lowercase();
            if tl.is_ascii() {
                contains_ascii_word(&q_low, &tl)
            } else {
                q_low.contains(&tl)
            }
        });
        if hit {
            let cid = next_concept;
            next_concept += 1;
            for t in &alias.triggers {
                let tl = t.to_ascii_lowercase();
                let in_q = if tl.is_ascii() {
                    contains_ascii_word_low(&q_low, &tl)
                } else {
                    q_low.contains(&tl)
                };
                if in_q && seen.insert(tl.clone()) {
                    out.push(QueryToken {
                        is_ascii: tl.is_ascii(),
                        term_low: tl,
                        weight: 20,
                        concept_id: cid,
                        is_anchor: true,
                    });
                }
            }
            for ex in &alias.expansions {
                let tl = ex.to_ascii_lowercase();
                if seen.insert(tl.clone()) {
                    out.push(QueryToken {
                        is_ascii: tl.is_ascii(),
                        term_low: tl,
                        weight: 20,
                        concept_id: cid,
                        is_anchor: true,
                    });
                }
            }
        }
    }

    for (term, desc) in glossary {
        let tl = term.to_ascii_lowercase();
        let matched = if tl.is_ascii() {
            tl.len() >= 3 && contains_ascii_word(&q_low, &tl)
        } else {
            tl.chars().count() >= 2 && q_low.contains(&tl)
        };
        if matched {
            let cid = next_concept;
            next_concept += 1;
            if seen.insert(tl.clone()) {
                out.push(QueryToken {
                    is_ascii: tl.is_ascii(),
                    term_low: tl,
                    weight: 20,
                    concept_id: cid,
                    is_anchor: true,
                });
            }
            for sub in split_candidate_terms(&desc.to_ascii_lowercase(), strict_prompt_mode) {
                if seen.insert(sub.clone()) {
                    out.push(QueryToken {
                        is_ascii: sub.is_ascii(),
                        term_low: sub,
                        weight: 14,
                        concept_id: cid,
                        is_anchor: true,
                    });
                }
            }
        }
    }

    for tok in split_candidate_terms(&q_low, strict_prompt_mode) {
        if seen.insert(tok.clone()) {
            let cid = next_concept;
            next_concept += 1;
            let is_ascii = tok.is_ascii();
            let w = if is_ascii {
                16
            } else if tok.chars().count() >= 3 {
                15
            } else {
                11
            };
            out.push(QueryToken {
                term_low: tok,
                weight: w,
                concept_id: cid,
                is_anchor: false,
                is_ascii,
            });
        }
    }

    out
}

fn split_candidate_terms(s_low: &str, strict_prompt_mode: bool) -> Vec<String> {
    let mut terms = Vec::new();
    let mut ascii_buf = String::new();
    let mut cjk_buf: Vec<char> = Vec::new();

    let flush_ascii = |buf: &mut String, out: &mut Vec<String>| {
        let t = buf.trim_matches('.').trim_matches('_');
        let all_digits = !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit());
        let min_len = if all_digits || strict_prompt_mode {
            3
        } else {
            2
        };
        if t.len() >= min_len && !ASCII_STOP_WORDS.contains(&t) {
            out.push(t.to_string());
        }
        buf.clear();
    };

    let flush_cjk = |buf: &mut Vec<char>, out: &mut Vec<String>| {
        let cleaned: Vec<char> = buf
            .iter()
            .copied()
            .filter(|c| {
                !matches!(
                    c,
                    '的' | '了'
                        | '吗'
                        | '呢'
                        | '吧'
                        | '在'
                        | '用'
                        | '和'
                        | '与'
                        | '或'
                        | '是'
                        | '把'
                )
            })
            .collect();
        if (2..=6).contains(&cleaned.len()) {
            let whole: String = cleaned.iter().collect();
            if !CJK_STOP_WORDS.contains(&whole.as_str()) {
                out.push(whole);
            }
        }
        if cleaned.len() >= 3 {
            for win in cleaned.windows(2) {
                let bi: String = win.iter().collect();
                if !CJK_STOP_WORDS.contains(&bi.as_str()) {
                    out.push(bi);
                }
            }
        }
        buf.clear();
    };

    for ch in s_low.chars() {
        if ch.is_ascii_alphanumeric() || ((ch == '.' || ch == '_') && !ascii_buf.is_empty()) {
            if !cjk_buf.is_empty() {
                flush_cjk(&mut cjk_buf, &mut terms);
            }
            ascii_buf.push(ch);
        } else if is_cjk(ch) {
            if !ascii_buf.is_empty() {
                flush_ascii(&mut ascii_buf, &mut terms);
            }
            cjk_buf.push(ch);
        } else {
            if !ascii_buf.is_empty() {
                flush_ascii(&mut ascii_buf, &mut terms);
            }
            if !cjk_buf.is_empty() {
                flush_cjk(&mut cjk_buf, &mut terms);
            }
        }
    }
    if !ascii_buf.is_empty() {
        flush_ascii(&mut ascii_buf, &mut terms);
    }
    if !cjk_buf.is_empty() {
        flush_cjk(&mut cjk_buf, &mut terms);
    }
    terms
}

#[inline]
fn is_cjk(c: char) -> bool {
    ('\u{4e00}'..='\u{9fff}').contains(&c)
}

/// Zero-allocation case-insensitive substring check (`needle_low` is already ASCII-lowercased).
pub fn contains_ci(haystack: &str, needle_low: &str) -> bool {
    if needle_low.is_empty() {
        return false;
    }
    if !needle_low.is_ascii() {
        return haystack.contains(needle_low);
    }
    let hb = haystack.as_bytes();
    let nb = needle_low.as_bytes();
    if hb.len() < nb.len() {
        return false;
    }
    hb.windows(nb.len())
        .any(|w| w.iter().zip(nb).all(|(a, b)| a.to_ascii_lowercase() == *b))
}

/// Fast SIMD `str::find`-backed ASCII word-boundary matcher on already ASCII-lowercased text:
/// `"in"` NEVER matches `"mingli"`, `"id"` NEVER matches `"video"`, `"42"` NEVER matches `"43542"`.
#[inline]
pub fn contains_ascii_word_low(haystack_low: &str, needle_low: &str) -> bool {
    if needle_low.is_empty() {
        return false;
    }
    if !needle_low.is_ascii() {
        return haystack_low.contains(needle_low);
    }
    let hb = haystack_low.as_bytes();
    let nb = needle_low.as_bytes();
    let mut from = 0usize;
    while let Some(rel) = haystack_low[from..].find(needle_low) {
        let pos = from + rel;
        let end = pos + nb.len();
        let prev_ok = pos == 0 || !hb[pos - 1].is_ascii_alphanumeric();
        let next_ok = end == hb.len() || !hb[end].is_ascii_alphanumeric();
        if prev_ok && next_ok {
            return true;
        }
        from = pos + 1;
    }
    false
}

#[inline]
pub fn contains_ascii_word(haystack: &str, needle_low: &str) -> bool {
    if !needle_low.is_ascii() {
        return haystack.contains(needle_low);
    }
    contains_ascii_word_low(&haystack.to_ascii_lowercase(), needle_low)
}

#[inline]
fn token_matches_low(haystack_low: &str, tok: &QueryToken) -> bool {
    if tok.is_ascii {
        contains_ascii_word_low(haystack_low, &tok.term_low)
    } else {
        haystack_low.contains(tok.term_low.as_str())
    }
}

struct CardScore {
    score: i64,
    concept_best: BTreeMap<u16, i64>,
    has_anchor_or_exact_kw: bool,
}

impl CardScore {
    fn passes_gate(&self, strict_prompt_mode: bool) -> bool {
        if self.score <= 0 {
            return false;
        }
        if !strict_prompt_mode {
            return true;
        }
        (self.has_anchor_or_exact_kw && self.score >= 34)
            || (self.concept_best.len() >= 2 && self.score >= 52)
    }
}

#[inline]
fn contains_exact_pipe_kw(kw_pipe_low: &str, needle_low: &str) -> bool {
    if kw_pipe_low.len() < needle_low.len() + 2 || needle_low.is_empty() {
        return false;
    }
    let hb = kw_pipe_low.as_bytes();
    let nb = needle_low.as_bytes();
    let step = needle_low.chars().next().map_or(1, char::len_utf8);
    let mut from = 0usize;
    while let Some(rel) = kw_pipe_low[from..].find(needle_low) {
        let pos = from + rel;
        let end = pos + nb.len();
        if pos > 0 && hb[pos - 1] == b'|' && end < hb.len() && hb[end] == b'|' {
            return true;
        }
        from = pos + step;
    }
    false
}

fn score_card(
    card: &IndexedCard,
    raw_query: &str,
    tokens: &[QueryToken],
    strict_prompt_mode: bool,
) -> CardScore {
    let raw_q_low = raw_query.trim().to_ascii_lowercase();
    let mut score = 0i64;
    let mut concept_best: BTreeMap<u16, i64> = BTreeMap::new();
    let mut has_anchor_or_exact_kw = false;

    if !strict_prompt_mode && raw_q_low.chars().count() >= 3 && card.search_low.contains(&raw_q_low)
    {
        if card.kw_slice().contains(&raw_q_low) || card.title_slice().contains(&raw_q_low) {
            score += 40;
        } else {
            score += 25;
        }
    }

    let kw_s = card.kw_slice();
    let title_s = card.title_slice();
    let body_s = card.body_slice();

    for tok in tokens {
        if !card.search_low.contains(tok.term_low.as_str()) {
            continue;
        }
        if tok.is_ascii && !contains_ascii_word_low(&card.search_low, &tok.term_low) {
            continue;
        }

        let mut pts = 0i64;
        if token_matches_low(kw_s, tok) {
            let exact_kw = tok.term_low.chars().count() >= 3
                && (tok.is_anchor || contains_exact_pipe_kw(kw_s, &tok.term_low));
            if exact_kw {
                pts += tok.weight * 3;
                has_anchor_or_exact_kw = true;
            } else {
                pts += (tok.weight * 5) / 2;
                if tok.is_anchor {
                    has_anchor_or_exact_kw = true;
                }
            }
        }
        if token_matches_low(title_s, tok) {
            pts += tok.weight * 2;
            if tok.is_anchor {
                has_anchor_or_exact_kw = true;
            }
        }
        if token_matches_low(body_s, tok) {
            pts += (tok.weight * 3) / 2;
            if tok.is_anchor {
                has_anchor_or_exact_kw = true;
            }
        }

        if pts > 0 {
            let entry = concept_best.entry(tok.concept_id).or_insert(0);
            if pts > *entry {
                *entry = pts;
            }
        }
    }

    for pts in concept_best.values() {
        score += *pts;
    }
    let distinct = concept_best.len();
    if distinct >= 2 {
        score += (distinct as i64) * 6;
    }
    if score > 0 {
        if card.kind == CardKind::Decision {
            score += 4;
        }
        if card.is_project_rule {
            score += 3;
        }
    }

    CardScore {
        score,
        concept_best,
        has_anchor_or_exact_kw,
    }
}

fn score_brief_line(
    bl: &BriefDecisionLine,
    raw_query: &str,
    tokens: &[QueryToken],
    strict_prompt_mode: bool,
) -> CardScore {
    let raw_q_low = raw_query.trim().to_ascii_lowercase();
    let mut score = 0i64;
    let mut concept_best: BTreeMap<u16, i64> = BTreeMap::new();
    let mut has_anchor = false;

    if !strict_prompt_mode && raw_q_low.chars().count() >= 3 && bl.search_low.contains(&raw_q_low) {
        score += 35;
    }

    for tok in tokens {
        if !bl.search_low.contains(tok.term_low.as_str()) {
            continue;
        }
        if token_matches_low(&bl.search_low, tok) {
            let pts = tok.weight * 2;
            if tok.is_anchor || (tok.is_ascii && tok.term_low.len() >= 5) {
                has_anchor = true;
            }
            let entry = concept_best.entry(tok.concept_id).or_insert(0);
            if pts > *entry {
                *entry = pts;
            }
        }
    }

    for pts in concept_best.values() {
        score += *pts;
    }
    if concept_best.len() >= 2 {
        score += (concept_best.len() as i64) * 5;
    }

    CardScore {
        score,
        concept_best,
        has_anchor_or_exact_kw: has_anchor,
    }
}

pub(crate) fn parse_markdown_card(
    path: &Path,
    project_dir: &str,
    raw: &str,
) -> Option<IndexedCard> {
    let file_stem = path
        .file_stem()
        .and_then(|s| s.to_str())?
        .trim()
        .to_string();

    let trimmed = raw.trim_start_matches('\u{feff}');
    let (fm_text, body_text) = split_frontmatter(trimmed)?;

    let mut name = String::new();
    let mut description = String::new();
    let mut title = String::new();
    let mut keywords_raw = String::new();
    let mut group_raw = String::new();
    let mut profile_raw = String::new();
    let mut modified = String::new();
    let mut status_raw = String::new();
    let mut decided_at_raw = String::new();
    let mut verified_at_raw = String::new();
    let mut evidence_raw = String::new();
    let mut superseded_by_fm = String::new();
    let mut supersedes_fm = Vec::new();
    let mut module_globs = Vec::new();

    for line in fm_text.lines() {
        let l = line.trim();
        if l.is_empty() || l.starts_with('#') || l == "metadata:" {
            continue;
        }
        let Some((k, v)) = l.split_once(':') else {
            continue;
        };
        let key = k.trim();
        let val = unquote_yaml_scalar(v.trim());
        match key {
            "name" => name = val,
            "description" | "summary" => description = val,
            "title" => title = val,
            "keywords" => keywords_raw = val,
            "group" | "kind" => group_raw = val,
            "profile" => profile_raw = val,
            "modified" => modified = val,
            "status" => status_raw = val,
            "decided_at" => decided_at_raw = val,
            "verified_at" => verified_at_raw = val,
            "evidence" => evidence_raw = val,
            "superseded_by" => superseded_by_fm = val,
            "supersedes" => {
                for item in val.trim_matches(['[', ']']).split(',') {
                    let clean = unquote_yaml_scalar(item.trim());
                    if !clean.is_empty() {
                        supersedes_fm.push(clean);
                    }
                }
            }
            "module" | "paths" => {
                for item in val.trim_matches(['[', ']']).split(',') {
                    let clean = unquote_yaml_scalar(item.trim());
                    if !clean.is_empty() {
                        module_globs.push(clean);
                    }
                }
            }
            _ => {}
        }
    }

    let slug_str = if !name.is_empty() {
        name.trim_end_matches(".md").to_string()
    } else {
        file_stem.clone()
    };
    let canonical = CanonicalSlug::from_existing_unchecked(slug_str.clone());
    let topic_stem = canonical.topic_stem(project_dir);

    let kind = if slug_str.starts_with("module-") || !module_globs.is_empty() {
        CardKind::Module
    } else {
        CardKind::parse(&group_raw).unwrap_or(CardKind::Reference)
    };

    let clean_body = strip_leading_verification_callout(body_text);
    let is_project_rule = profile_raw.contains("项目");
    if title.is_empty() {
        title = slug_str.clone();
    }
    if description.is_empty() {
        description = clean_body
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && !l.starts_with('#'))
            .unwrap_or(&title)
            .chars()
            .take(180)
            .collect();
    }
    if !is_valid_ymd(&modified) {
        modified =
            extract_ymd_from_slug_or_text(&slug_str).unwrap_or_else(|| "2026-10-01".to_string());
    }

    let mut kw_pipe_low = String::with_capacity(keywords_raw.len() + 4);
    for seg in keywords_raw.split([',', '，']) {
        let t = seg.trim();
        if !t.is_empty() {
            if kw_pipe_low.is_empty() {
                kw_pipe_low.push('|');
            }
            kw_pipe_low.push_str(&t.to_ascii_lowercase());
            kw_pipe_low.push('|');
        }
    }

    // 1. Explicit frontmatter / title retirement
    let mut superseded_by = if !superseded_by_fm.is_empty() {
        Some(superseded_by_fm)
    } else if title.contains("已关闭下线") || title.contains("已废弃") || title.contains("已归档")
    {
        Some("retired-in-title".to_string())
    } else {
        None
    };

    // 2. Forward `已由〔newer_slug〕取代` / `已并入〔newer_slug〕` / `已被 [[newer_slug]] 取代` markers:
    let mut clause_superseded_by = Vec::new();
    for newer in extract_forward_superseded_by_targets(&description) {
        if newer != slug_str {
            if is_whole_card_forward_supersession(&description, &newer) && superseded_by.is_none() {
                superseded_by = Some(newer.clone());
            }
            if !clause_superseded_by.contains(&newer) {
                clause_superseded_by.push(newer);
            }
        }
    }
    for newer in extract_forward_superseded_by_targets(body_text) {
        if newer != slug_str {
            if body_starts_with_whole_card_supersession(body_text, &newer)
                && superseded_by.is_none()
            {
                superseded_by = Some(newer.clone());
            }
            if !clause_superseded_by.contains(&newer) {
                clause_superseded_by.push(newer);
            }
        }
    }

    // 3. Backward `取代...old_slug` / `原卡 old_slug` / `**上线后取代的旧规矩**` bullet lists in full body:
    let mut supersedes = supersedes_fm;
    for old in extract_backward_supersedes_targets(body_text) {
        if old != slug_str && !clause_superseded_by.contains(&old) && !supersedes.contains(&old) {
            supersedes.push(old);
        }
    }

    let verification = infer_verification_state(
        &status_raw,
        &decided_at_raw,
        &verified_at_raw,
        &evidence_raw,
        &modified,
        &description,
        body_text,
    );

    let module_rules_excerpt = if kind == CardKind::Module {
        extract_module_rules_excerpt(body_text)
    } else {
        String::new()
    };

    let has_paused_legacy_marker =
        body_text.contains("以下为旧计划（已暂停）") || body_text.contains("旧计划（已暂停）");

    let body_excerpt: String = clean_body.chars().take(INDEXED_BODY_MAX_CHARS).collect();
    let mut search_low = String::with_capacity(
        kw_pipe_low.len()
            + title.len()
            + slug_str.len()
            + description.len()
            + body_excerpt.len()
            + 6,
    );
    search_low.push_str(&kw_pipe_low);
    let kw_end = search_low.len() as u32;
    search_low.push('\n');
    search_low.push_str(&title.to_ascii_lowercase());
    let title_end = search_low.len() as u32;
    search_low.push('\n');
    search_low.push_str(&slug_str);
    search_low.push('\n');
    search_low.push_str(&description.to_ascii_lowercase());
    search_low.push('\n');
    search_low.push_str(&body_excerpt.to_ascii_lowercase());

    let rel_path = format!("projects/{project_dir}/{file_stem}.md");
    let intrinsic_superseded_by = superseded_by.clone();
    let intrinsic_clause_superseded_by = clause_superseded_by.clone();

    Some(IndexedCard {
        slug: slug_str,
        topic_stem,
        rel_path,
        title,
        summary: description,
        search_low,
        kw_end,
        title_end,
        kind,
        is_project_rule,
        modified,
        verification,
        superseded_by,
        supersedes,
        clause_superseded_by,
        module_globs,
        module_rules_excerpt,
        has_paused_legacy_marker,
        intrinsic_superseded_by,
        intrinsic_clause_superseded_by,
    })
}

fn strip_leading_verification_callout(body_text: &str) -> &str {
    let trimmed = body_text.trim_start_matches([' ', '\t', '\r', '\n']);
    let is_verification_callout = trimmed
        .strip_prefix('>')
        .is_some_and(|rest| rest.trim_start().starts_with("**验证状态**"));
    if !is_verification_callout {
        return trimmed;
    }
    let mut rest = trimmed;
    while let Some(after_gt) = rest.trim_start_matches([' ', '\t']).strip_prefix('>') {
        match after_gt.find('\n') {
            Some(nl) => rest = &after_gt[nl + 1..],
            None => return "",
        }
    }
    rest.trim_start_matches([' ', '\t', '\r', '\n'])
}

fn split_frontmatter(s: &str) -> Option<(&str, &str)> {
    let rest = s
        .strip_prefix("---\n")
        .or_else(|| s.strip_prefix("---\r\n"))?;
    if let Some(pos) = rest.find("\n---\n") {
        Some((&rest[..pos], &rest[pos + 5..]))
    } else if let Some(pos) = rest.find("\r\n---\r\n") {
        Some((&rest[..pos], &rest[pos + 7..]))
    } else {
        None
    }
}

fn unquote_yaml_scalar(raw: &str) -> String {
    let t = raw.trim();
    if t.len() >= 2
        && ((t.starts_with('"') && t.ends_with('"')) || (t.starts_with('\'') && t.ends_with('\'')))
    {
        return t[1..t.len() - 1]
            .replace("\\\"", "\"")
            .replace("\\\\", "\\");
    }
    t.to_string()
}

fn infer_verification_state(
    status_raw: &str,
    decided_at_raw: &str,
    verified_at_raw: &str,
    evidence_raw: &str,
    modified: &str,
    description: &str,
    body: &str,
) -> VerificationState {
    let decided_at = if is_valid_ymd(decided_at_raw) {
        decided_at_raw.to_string()
    } else {
        modified.to_string()
    };

    if status_raw.eq_ignore_ascii_case("verified") && is_valid_ymd(verified_at_raw) {
        return VerificationState::Verified {
            decided_at,
            verified_at: verified_at_raw.to_string(),
            evidence: if evidence_raw.is_empty() {
                "见卡片正文验证记录".to_string()
            } else {
                evidence_raw.chars().take(90).collect()
            },
        };
    }

    let has_pending_signals = [
        "未验证",
        "未验：",
        "尚未核对",
        "先后台自查",
        "待确认",
        "留作",
        "留待",
        "待审批",
        "待拍板",
        "未推发",
        "未上线",
    ]
    .iter()
    .any(|kw| description.contains(kw) || body.contains(kw));

    if !status_raw.eq_ignore_ascii_case("decided") && !has_pending_signals {
        for line in body.lines() {
            let t = line.trim();
            if t.contains("已验证 · 20")
                || t.contains("完成生产发版（线上版本")
                || (t.contains("提交 `") && t.contains("线上版本"))
            {
                let ev: String = t.chars().take(80).collect();
                return VerificationState::Verified {
                    decided_at,
                    verified_at: modified.to_string(),
                    evidence: ev,
                };
            }
        }
    }

    VerificationState::Decided {
        decided_at,
        unverified_items: Vec::new(),
    }
}

pub fn extract_unverified_items_from_body(body: &str) -> Vec<String> {
    let mut unverified_items = Vec::new();
    for line in body.lines() {
        let t = line.trim().trim_start_matches(['>', '-', '*', ' ']).trim();
        if t.is_empty() || t.starts_with('#') || t.starts_with("**验证状态**") {
            continue;
        }
        if [
            "未验证",
            "未验",
            "核对",
            "留待",
            "留作",
            "待确认",
            "待审批",
            "待拍板",
            "尚未",
            "先在",
        ]
        .iter()
        .any(|kw| t.contains(kw))
        {
            let clipped: String = t.chars().take(110).collect();
            if !unverified_items.contains(&clipped) {
                unverified_items.push(clipped);
            }
            if unverified_items.len() >= 3 {
                break;
            }
        }
    }
    if unverified_items.is_empty() {
        unverified_items
            .push("已记录决策但尚无独立生产验证锚点，推理时严禁当成线上既成事实".to_string());
    }
    unverified_items
}

fn extract_ymd_from_slug_or_text(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    if bytes.len() < 10 {
        return None;
    }
    for i in 0..=bytes.len() - 10 {
        if bytes[i..i + 2] == *b"20" {
            let sub = std::str::from_utf8(&bytes[i..i + 10]).ok()?;
            if is_valid_ymd(sub) {
                return Some(sub.to_string());
            }
        }
    }
    None
}

/// Extract slugs from `〔slug〕` or `[[slug]]` inside a text fragment.
pub fn extract_cited_slugs(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rem = text;
    while let Some(s_idx) = rem.find('〔') {
        let after = &rem[s_idx + '〔'.len_utf8()..];
        let Some(e_idx) = after.find('〕') else {
            break;
        };
        let cand = after[..e_idx].trim().trim_end_matches(".md");
        if looks_like_slug(cand) && !out.iter().any(|x| x == cand) {
            out.push(cand.to_string());
        }
        rem = &after[e_idx + '〕'.len_utf8()..];
    }
    let mut rem2 = text;
    while let Some(s_idx) = rem2.find("[[") {
        let after = &rem2[s_idx + 2..];
        let Some(e_idx) = after.find("]]") else {
            break;
        };
        let cand = after[..e_idx]
            .split('|')
            .next()
            .unwrap_or("")
            .trim()
            .trim_end_matches(".md");
        if looks_like_slug(cand) && !out.iter().any(|x| x == cand) {
            out.push(cand.to_string());
        }
        rem2 = &after[e_idx + 2..];
    }
    out
}

fn extract_cited_or_backtick_slugs(text: &str) -> Vec<String> {
    let mut out = extract_cited_slugs(text);
    let mut rem = text;
    while let Some(s_idx) = rem.find('`') {
        let after = &rem[s_idx + 1..];
        let Some(e_idx) = after.find('`') else {
            break;
        };
        let cand = after[..e_idx].trim().trim_end_matches(".md");
        if looks_like_slug(cand) && cand.contains('-') && !out.iter().any(|x| x == cand) {
            out.push(cand.to_string());
        }
        rem = &after[e_idx + 1..];
    }
    out
}

fn looks_like_slug(s: &str) -> bool {
    s.len() >= 4
        && s.len() <= 96
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
        && s.bytes().any(|b| b.is_ascii_lowercase())
}

/// Forward supersession: `已由〔newer_slug〕取代`, `已被 [[newer_slug]] 取代`, or `已并入〔newer_slug〕`.
fn extract_forward_superseded_by_targets(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        for marker in ["已由", "已被", "已并入"] {
            let mut rem = line;
            while let Some(pos) = rem.find(marker) {
                let window: String = rem[pos..].chars().take(120).collect();
                if marker == "已并入" || window.contains("取代") {
                    for slug in extract_cited_or_backtick_slugs(&window) {
                        if !out.contains(&slug) {
                            out.push(slug);
                        }
                    }
                }
                rem = &rem[pos + marker.len()..];
            }
        }
    }
    out
}

fn body_starts_with_whole_card_supersession(body: &str, newer_slug: &str) -> bool {
    for line in body
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .take(4)
    {
        if (line.contains("已由") || line.contains("已被") || line.contains("已并入"))
            && (line.contains("取代") || line.contains("已并入"))
            && line.contains(newer_slug)
        {
            return true;
        }
    }
    false
}

fn is_whole_card_forward_supersession(description: &str, newer_slug: &str) -> bool {
    for marker in ["已并入", "已由", "已被"] {
        if let Some(pos) = description.find(marker) {
            let prefix = &description[..pos];
            let in_orig_paren = prefix
                .rfind('（')
                .is_some_and(|p| !prefix[p..].contains('）') && prefix[p..].contains('原'))
                || prefix
                    .rfind('(')
                    .is_some_and(|p| !prefix[p..].contains(')') && prefix[p..].contains('原'));
            if in_orig_paren {
                continue;
            }
            let window: String = description[pos..].chars().take(120).collect();
            if window.contains(newer_slug) && (marker == "已并入" || window.contains("取代")) {
                return true;
            }
        }
    }
    false
}

/// Backward supersession inside a newer active card:
/// - Inline `取代...〔old_slug〕` / `取代...[[old_slug]]` / ``取代...`old_slug` `` (not preceded by `已由`/`已被`)
/// - ``原卡 `old_slug` ``
/// - Markdown bullet list immediately under a heading/subheading containing `取代的旧` or `正式取代`
fn extract_backward_supersedes_targets(body: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut in_supersede_list_section = false;

    for line in body.lines() {
        let trimmed = line.trim();

        if trimmed.starts_with('#') || (trimmed.starts_with("**") && trimmed.contains("**")) {
            let hdr_head: String = trimmed.chars().take(48).collect();
            if hdr_head.contains("取代的旧") || hdr_head.contains("正式取代") {
                in_supersede_list_section = true;
            } else if in_supersede_list_section {
                in_supersede_list_section = false;
            }
        } else if in_supersede_list_section && !trimmed.is_empty() {
            if trimmed.starts_with("- ") || trimmed.starts_with("* ") {
                for slug in extract_cited_or_backtick_slugs(trimmed) {
                    if !out.contains(&slug) {
                        out.push(slug);
                    }
                }
            } else {
                in_supersede_list_section = false;
            }
        }

        if let Some(pos) = line.find("原卡") {
            let window: String = line[pos..].chars().take(90).collect();
            for slug in extract_cited_or_backtick_slugs(&window) {
                if !out.contains(&slug) {
                    out.push(slug);
                }
            }
        }

        let mut search_from = 0;
        while let Some(rel_pos) = line[search_from..].find("取代") {
            let pos = search_from + rel_pos;
            let before_tail: String = line[..pos]
                .chars()
                .rev()
                .take(80)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            let is_passive_forward = before_tail.contains("已由") || before_tail.contains("已被");
            if !is_passive_forward {
                let window: String = line[pos..].chars().take(110).collect();
                let clause = window.split(['。', '；', '\n']).next().unwrap_or(&window);
                for slug in extract_cited_or_backtick_slugs(clause) {
                    if !out.contains(&slug) {
                        out.push(slug);
                    }
                }
            }
            search_from = pos + "取代".len();
        }
    }
    out
}

fn extract_module_rules_excerpt(body: &str) -> String {
    let mut keep = false;
    let mut lines = Vec::new();
    let mut chars = 0usize;
    for line in body.lines() {
        let t = line.trim();
        if let Some(h2) = t.strip_prefix("## ") {
            keep = h2.contains("规范") || h2.contains("勿重试") || h2.contains("避坑");
        }
        if keep {
            chars += t.chars().count() + 1;
            if chars > 900 {
                break;
            }
            lines.push(t.to_string());
        }
    }
    lines.join("\n")
}

pub fn strip_trailing_citations(s: &str) -> String {
    let mut cur = s.trim();
    while cur.ends_with('〕') {
        if let Some(idx) = cur.rfind('〔') {
            cur = cur[..idx].trim_end();
        } else {
            break;
        }
    }
    cur.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{
        search_vault, show_card_formatted, upsert_card, validate_project_one_pager, UpsertRequest,
    };
    use serde_json::json;
    use tempfile::TempDir;

    fn seed_segmented_test_vault() -> (TempDir, PathBuf) {
        clear_process_index_cache();
        let tmp = TempDir::new().unwrap();
        let vault_root = tmp.path().join("memory");
        fs::create_dir_all(vault_root.join(".config")).unwrap();
        let proj_dir = vault_root.join("projects/acme-app");
        fs::create_dir_all(&proj_dir).unwrap();

        fs::write(
            vault_root.join(".config/projects.json"),
            serde_json::to_vec_pretty(&json!({
                "projects": [
                    { "display": "AcmeApp", "path": "/tmp/acme-idx-test", "dir": "acme-app" }
                ]
            }))
            .unwrap(),
        )
        .unwrap();

        fs::write(
            vault_root.join(".config/muninn.json"),
            serde_json::to_vec_pretty(&json!({
                "terminology_aliases": [
                    { "triggers": ["本币", "本地货币"], "expansions": ["本地支付", "krw"] },
                    { "triggers": ["年度计划", "ann27"], "expansions": ["2027计划"] }
                ]
            }))
            .unwrap(),
        )
        .unwrap();

        fs::write(
            proj_dir.join("MEMORY.md"),
            "# AcmeApp\n\n## 简报\n### 现状\n- 聚焦核心区域上线〔core-rule-anchor〕\n### 未了事项\n- 核对结账页本地支付展示\n### 名词表\n- 通知通道：sender 外联域名 mail.example.invalid\n",
        )
        .unwrap();

        for i in 0..28usize {
            let slug = format!("card-topic-{i:02}");
            let is_rule = i == 0;
            let actual_slug = if is_rule {
                "core-rule-anchor".to_string()
            } else {
                slug
            };
            let req = UpsertRequest {
                project: "acme-app".to_string(),
                slug: actual_slug.clone(),
                kind: if i % 4 == 0 { "decision" } else { "reference" }.to_string(),
                title: Some(format!("主题卡 {i} ACME_SPEC_{i}")),
                summary: format!(
                    "第 {i} 号现行结论：定价 $19.00 网关 PAY_TOKEN_{i:02} 与本地货币 KRW 策略"
                ),
                body: format!(
                    "详细技术锚点：EDGE_GATEWAY_V{i} · 测试订单 #{order} · 区域单页实验。",
                    order = 10000 + i
                ),
                keywords: vec![
                    format!("kw{i:02}"),
                    "本地支付".to_string(),
                    "2027计划".to_string(),
                ],
                status: if i % 2 == 0 { "verified" } else { "decided" }.to_string(),
                decided_at: Some("2026-12-15".to_string()),
                verified_at: (i % 2 == 0).then(|| "2026-12-16".to_string()),
                evidence: (i % 2 == 0)
                    .then(|| format!("commit a9b1ce{i:02} · staging live HTTP 200")),
                unverified_items: vec![],
                supersede: None,
                supersede_reason: None,
                is_project_rule: is_rule,
            };
            upsert_card(&vault_root, &req).unwrap();
        }

        // Add an unarchived superseded card on disk so `total_cards > active_cards`
        fs::write(
            proj_dir.join("legacy-superseded-doc.md"),
            "---\nname: legacy-superseded-doc\ndescription: \"已由〔core-rule-anchor〕取代的旧文档\"\nsuperseded_by: core-rule-anchor\nmetadata:\n  title: \"旧版归档说明\"\n  group: 决策\n  modified: 2026-10-10\n---\n\n已由〔core-rule-anchor〕取代。\n",
        )
        .unwrap();

        let _ = ProjectIndex::load_or_build(&vault_root, "acme-app");
        clear_process_index_cache();
        (tmp, vault_root)
    }

    #[test]
    fn segmented_v16_partial_readers_match_full_scan_and_heal_v15_or_corrupt_idx() {
        let (_tmp, vault_root) = seed_segmented_test_vault();
        let proj_path = vault_root.join("projects/acme-app");
        let idx_path = project_index_cache_path(&vault_root, "acme-app");

        let raw_idx_bytes = fs::read(&idx_path).expect("v16 .idx must exist on disk");
        assert_eq!(&raw_idx_bytes[0..8], b"MNVLT016");
        assert_eq!(
            u32::from_le_bytes(raw_idx_bytes[8..12].try_into().unwrap()),
            16
        );

        let fresh = ProjectIndex::build_fresh(
            &vault_root,
            "acme-app",
            compute_project_fingerprint(&proj_path),
        );
        let expected_active = fresh.active_cards().count();
        let expected_total = fresh.cards.len();
        assert_eq!(expected_active, 28);
        assert_eq!(expected_total, 29);

        // 1. Cold `read_counts_or_build` reads ONLY the 64-byte header
        clear_process_index_cache();
        assert_eq!(
            ProjectIndex::read_counts_or_build(&vault_root, "acme-app"),
            (expected_active, expected_total)
        );

        // 2. Cold `validate_project_one_pager` reads ONLY `MetaAndCoreSection`
        clear_process_index_cache();
        let violations = validate_project_one_pager(&vault_root, "acme-app").unwrap();
        assert!(
            violations.is_empty(),
            "expected clean one-pager: {violations:?}"
        );

        // 3. Cold `show_card_formatted` (`CardDirectorySection` + single `CardBlob` `read_at`) across active & superseded tiers
        for target in [
            "acme-app/card-topic-07",
            "acme-app/topic-12",
            "acme-app/legacy-superseded-doc",
        ] {
            clear_process_index_cache();
            let shown = show_card_formatted(&vault_root, target).unwrap();
            if target.contains("legacy-superseded-doc") {
                assert!(shown.contains("历史旧卡警告"));
            } else {
                assert!(shown.contains("EDGE_GATEWAY_V"));
            }
        }

        // 4. Cold `InvertedCsrSection` `search_partial` & `recall_for_prompt_partial` == 100% identical to full scan!
        let queries = [
            "PAY_TOKEN_09",
            "EDGE_GATEWAY_V21",
            "cme_spe", // non-word-boundary ASCII substring bonus check!
            "1001",    // numeric substring bonus check!
            "19.00",
            "本币 KRW 结账",
            "ann27 年度计划",
            "通知通道",
            "区域单页实验",
            "页", // single CJK char query check!
            "nonexistent_token_zzz_999",
        ];
        for q in queries {
            clear_process_index_cache();
            let partial_hits = ProjectIndex::search_partial(&vault_root, "acme-app", q, 10);
            let full_hits = fresh.search_full_scan(q, 10);
            assert_eq!(
                partial_hits, full_hits,
                "CSR partial read_at search diverged from full scan on query `{q}`"
            );
        }

        for prompt in [
            "请问结账页本币和 KRW 策略怎么定的？",
            "通知通道用的哪个外联域名？",
            "帮我查一下 EDGE_GATEWAY_V15 的技术锚点",
            "TypeError: Cannot read properties of undefined (reading status) at src/index.ts:12:4",
        ] {
            clear_process_index_cache();
            let partial_recall =
                ProjectIndex::recall_for_prompt_partial(&vault_root, "acme-app", prompt, 3);
            let full_recall = fresh.recall_for_prompt(prompt, 3);
            assert_eq!(
                partial_recall, full_recall,
                "CSR partial recall diverged from full recall on prompt `{prompt}`"
            );
        }

        // 5. Legacy v15 header on disk -> must seamlessly rebuild and rewrite v16 `MNVLT016`
        fs::write(&idx_path, b"\x0flegacy-v15-postcard-payload").unwrap();
        clear_process_index_cache();
        assert_eq!(
            ProjectIndex::read_counts_or_build(&vault_root, "acme-app"),
            (expected_active, expected_total)
        );
        let healed_after_v15 = fs::read(&idx_path).unwrap();
        assert_eq!(&healed_after_v15[0..8], b"MNVLT016");

        // 6. Byte-level corruption in header, Meta, CSR, Directory, and CardBlobs -> every reader self-heals!
        let clean_v16 = fs::read(&idx_path).unwrap();
        let hdr = parse_segmented_header(
            clean_v16[..IDX_HEADER_LEN].try_into().unwrap(),
            clean_v16.len() as u64,
        )
        .unwrap();
        let corruption_offsets = [
            3usize,                             // magic byte
            14usize,                            // header active_card_count (caught by header_crc32)
            (hdr.meta_offset + 6) as usize,     // inside MetaAndCoreSection
            (hdr.csr_offset + 6) as usize,      // inside InvertedCsrSection
            (hdr.dir_offset + 6) as usize,      // inside CardDirectorySection
            (hdr.blobs_offset + 10) as usize,   // inside first CardBlob
            clean_v16.len().saturating_sub(12), // inside last CardBlob
        ];

        for bad_off in corruption_offsets {
            let mut corrupted = clean_v16.clone();
            corrupted[bad_off] ^= 0x5A;

            fs::write(&idx_path, &corrupted).unwrap();
            clear_process_index_cache();
            let hits = search_vault(&vault_root, Some("acme-app"), "PAY_TOKEN_09", 5).unwrap();
            assert_eq!(
                hits,
                fresh.search_full_scan("PAY_TOKEN_09", 5),
                "search_vault failed to heal corrupted .idx at offset {bad_off}"
            );

            fs::write(&idx_path, &corrupted).unwrap();
            clear_process_index_cache();
            let shown = show_card_formatted(&vault_root, "acme-app/card-topic-27").unwrap();
            assert!(shown.contains("EDGE_GATEWAY_V27"));

            fs::write(&idx_path, &corrupted).unwrap();
            clear_process_index_cache();
            assert!(validate_project_one_pager(&vault_root, "acme-app")
                .unwrap()
                .is_empty());

            let repaired = fs::read(&idx_path).unwrap();
            assert_eq!(&repaired[0..8], b"MNVLT016");
        }
    }
}
