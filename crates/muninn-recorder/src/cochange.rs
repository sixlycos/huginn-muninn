#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use chrono::Utc;
use serde::{Deserialize, Serialize};

use crate::git_store::{read_head_and_branch, GitRepoPaths};
use crate::ledger::{atomic_write_bytes, muninn_dir, DeliveredLedger};

const COCHANGE_MAGIC: &[u8; 8] = b"MNCOHB02";
const MAX_HOT_SECTION_BYTES: usize = 32 * 1024 * 1024;
const COCHANGE_HISTORY_LIMIT: &str = "300";
const MIN_CO_OCCURRENCES: u32 = 5;
const MIN_RATIO_PERCENT: u32 = 60;
const MAX_FILES_PER_COMMIT: usize = 30;

#[derive(Serialize)]
struct HotSectionRef<'a> {
    head_oid: &'a str,
    partners: &'a BTreeMap<String, Vec<String>>,
}

#[derive(Deserialize)]
struct HotSectionOwned {
    head_oid: String,
    partners: BTreeMap<String, Vec<String>>,
}

#[derive(Serialize, Deserialize)]
struct ColdSection {
    paths: Vec<String>,
    file_commits: Vec<u32>,
    pair_commits: Vec<(u32, u32, u32)>,
}

#[derive(Deserialize)]
struct LegacyHotJson {
    #[serde(default)]
    head_oid: String,
    #[serde(default)]
    partners: BTreeMap<String, Vec<String>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CochangeCache {
    #[serde(default)]
    pub head_oid: String,
    #[serde(default)]
    pub file_commits: BTreeMap<String, u32>,
    /// Key = `"path_a\0path_b"` (`path_a < path_b`)
    #[serde(default)]
    pub pair_commits: BTreeMap<String, u32>,
    /// Derived lookup: file -> partner files meeting `co >= 5 && co / commits >= 60%`.
    #[serde(default)]
    pub partners: BTreeMap<String, Vec<String>>,
}

impl CochangeCache {
    pub fn together(&self, a: &str, b: &str) -> u32 {
        let (a, b) = if a < b { (a, b) } else { (b, a) };
        self.pair_commits
            .get(&format!("{a}\0{b}"))
            .copied()
            .unwrap_or(0)
    }

    /// Inspect a bounded window of HEAD without opening or updating the hook ledger.
    pub fn preview(root: &Path) -> Option<Self> {
        const MAX_BYTES: u64 = 2 * 1024 * 1024;
        let mut child = Command::new("git")
            .current_dir(root)
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .args([
                "log",
                "--no-show-signature",
                "--no-ext-diff",
                "--no-textconv",
                "--no-renames",
                "--name-only",
                "-z",
                "--format=%x00",
                "-n",
                COCHANGE_HISTORY_LIMIT,
                "HEAD",
                "--",
            ])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .ok()?;
        let mut log = String::new();
        let read = child
            .stdout
            .take()?
            .take(MAX_BYTES + 1)
            .read_to_string(&mut log);
        if read.is_err() || log.len() as u64 > MAX_BYTES {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        if !child.wait().ok()?.success() {
            return None;
        }
        // A NUL in the format plus Git's record terminator separates commits.
        let commits: Vec<_> = log
            .split("\0\0\n")
            .filter_map(|block| {
                let files: Vec<_> = block
                    .split_terminator('\0')
                    .filter(|f| !f.is_empty())
                    .take(MAX_FILES_PER_COMMIT + 1)
                    .map(str::to_owned)
                    .collect();
                (!files.is_empty()).then_some(files)
            })
            .collect();
        let mut cache = Self::default();
        cache.ingest_commits(&commits);
        Some(cache)
    }

    pub fn path(repo: &GitRepoPaths) -> PathBuf {
        muninn_dir(repo).join("cochange.bin")
    }

    /// Read ONLY the hot `(head_oid, partners)` header section of `cochange.bin` without touching
    /// the multi-MB cold `pair_commits` tail, while transparently supporting legacy JSON files.
    pub fn load_hot_section(
        repo: &GitRepoPaths,
    ) -> Option<(String, BTreeMap<String, Vec<String>>)> {
        let mut file = File::open(Self::path(repo)).ok()?;
        let mut header = [0u8; 16];
        let mut read_len = 0usize;
        while read_len < header.len() {
            match file.read(&mut header[read_len..]) {
                Ok(0) => break,
                Ok(n) => read_len += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => return None,
            }
        }
        if read_len == 0 {
            return None;
        }
        if read_len == 16 && &header[..8] == COCHANGE_MAGIC {
            let hot_len =
                u32::from_le_bytes([header[8], header[9], header[10], header[11]]) as usize;
            if hot_len > MAX_HOT_SECTION_BYTES {
                return None;
            }
            let hot_crc32 = u32::from_le_bytes([header[12], header[13], header[14], header[15]]);
            let mut hot_bytes = vec![0u8; hot_len];
            file.read_exact(&mut hot_bytes).ok()?;
            if crc32fast::hash(&hot_bytes) != hot_crc32 {
                return None;
            }
            let hot: HotSectionOwned = postcard::from_bytes(&hot_bytes).ok()?;
            return Some((hot.head_oid, hot.partners));
        }

        // Legacy JSON fallback (`crates/muninn-cli/tests/codex.rs` or older ledgers)
        let mut all = Vec::with_capacity(read_len + 256);
        all.extend_from_slice(&header[..read_len]);
        file.read_to_end(&mut all).ok()?;
        let legacy: LegacyHotJson = serde_json::from_slice(&all).ok()?;
        Some((legacy.head_oid, legacy.partners))
    }

    pub fn load(repo: &GitRepoPaths) -> Option<Self> {
        let bytes = fs::read(Self::path(repo)).ok()?;
        if bytes.len() >= 20 && &bytes[..8] == COCHANGE_MAGIC {
            let hot_len = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize;
            if hot_len > MAX_HOT_SECTION_BYTES {
                return None;
            }
            let hot_crc32 = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
            let hot_end = 16usize.checked_add(hot_len)?;
            let cold_hdr_end = hot_end.checked_add(4)?;
            if bytes.len() < cold_hdr_end {
                return None;
            }
            let hot_bytes = &bytes[16..hot_end];
            if crc32fast::hash(hot_bytes) != hot_crc32 {
                return None;
            }
            let cold_crc32 = u32::from_le_bytes([
                bytes[hot_end],
                bytes[hot_end + 1],
                bytes[hot_end + 2],
                bytes[hot_end + 3],
            ]);
            let cold_bytes = &bytes[cold_hdr_end..];
            if crc32fast::hash(cold_bytes) != cold_crc32 {
                return None;
            }

            let hot: HotSectionOwned = postcard::from_bytes(hot_bytes).ok()?;
            let cold: ColdSection = postcard::from_bytes(cold_bytes).ok()?;
            if cold.paths.len() != cold.file_commits.len() {
                return None;
            }

            let mut file_commits = BTreeMap::new();
            for (path, &cnt) in cold.paths.iter().zip(&cold.file_commits) {
                if cnt > 0 {
                    file_commits.insert(path.clone(), cnt);
                }
            }
            let mut pair_commits = BTreeMap::new();
            for &(ia, ib, co) in &cold.pair_commits {
                let a = cold.paths.get(ia as usize)?;
                let b = cold.paths.get(ib as usize)?;
                pair_commits.insert(format!("{a}\0{b}"), co);
            }
            return Some(Self {
                head_oid: hot.head_oid,
                file_commits,
                pair_commits,
                partners: hot.partners,
            });
        }

        // Legacy JSON fallback
        serde_json::from_slice(&bytes).ok()
    }

    pub fn save(&self, repo: &GitRepoPaths) {
        let hot = HotSectionRef {
            head_oid: &self.head_oid,
            partners: &self.partners,
        };
        let Ok(hot_bytes) = postcard::to_allocvec(&hot) else {
            return;
        };
        let Ok(hot_len_u32) = u32::try_from(hot_bytes.len()) else {
            return;
        };

        let mut all_paths: BTreeSet<&str> = self.file_commits.keys().map(String::as_str).collect();
        for pair_key in self.pair_commits.keys() {
            if let Some((a, b)) = pair_key.split_once('\0') {
                all_paths.insert(a);
                all_paths.insert(b);
            }
        }

        let mut paths = Vec::with_capacity(all_paths.len());
        let mut file_commits = Vec::with_capacity(all_paths.len());
        let mut path_to_idx: BTreeMap<&str, u32> = BTreeMap::new();
        for (idx, p) in all_paths.into_iter().enumerate() {
            let Ok(idx_u32) = u32::try_from(idx) else {
                return;
            };
            path_to_idx.insert(p, idx_u32);
            paths.push(p.to_string());
            file_commits.push(self.file_commits.get(p).copied().unwrap_or(0));
        }

        let mut pair_commits = Vec::with_capacity(self.pair_commits.len());
        for (pair_key, &co) in &self.pair_commits {
            if let Some((a, b)) = pair_key.split_once('\0') {
                if let (Some(&ia), Some(&ib)) = (path_to_idx.get(a), path_to_idx.get(b)) {
                    pair_commits.push((ia, ib, co));
                }
            }
        }

        let cold = ColdSection {
            paths,
            file_commits,
            pair_commits,
        };
        let Ok(cold_bytes) = postcard::to_allocvec(&cold) else {
            return;
        };

        let hot_crc32 = crc32fast::hash(&hot_bytes);
        let cold_crc32 = crc32fast::hash(&cold_bytes);

        let mut out = Vec::with_capacity(20 + hot_bytes.len() + cold_bytes.len());
        out.extend_from_slice(COCHANGE_MAGIC);
        out.extend_from_slice(&hot_len_u32.to_le_bytes());
        out.extend_from_slice(&hot_crc32.to_le_bytes());
        out.extend_from_slice(&hot_bytes);
        out.extend_from_slice(&cold_crc32.to_le_bytes());
        out.extend_from_slice(&cold_bytes);

        let _ = atomic_write_bytes(&Self::path(repo), &out);
    }

    fn ingest_commits(&mut self, commits: &[Vec<String>]) {
        for files in commits {
            if files.len() < 2 || files.len() > MAX_FILES_PER_COMMIT {
                for f in files {
                    if files.len() <= MAX_FILES_PER_COMMIT {
                        *self.file_commits.entry(f.clone()).or_insert(0) += 1;
                    }
                }
                continue;
            }
            for f in files {
                *self.file_commits.entry(f.clone()).or_insert(0) += 1;
            }
            for i in 0..files.len() {
                for j in (i + 1)..files.len() {
                    let (a, b) = if files[i] <= files[j] {
                        (&files[i], &files[j])
                    } else {
                        (&files[j], &files[i])
                    };
                    let key = format!("{a}\0{b}");
                    *self.pair_commits.entry(key).or_insert(0) += 1;
                }
            }
        }
        self.recompute_partners();
    }

    fn recompute_partners(&mut self) {
        let mut map: BTreeMap<String, Vec<(u32, String)>> = BTreeMap::new();
        for (pair_key, &co) in &self.pair_commits {
            if co < MIN_CO_OCCURRENCES {
                continue;
            }
            let Some((a, b)) = pair_key.split_once('\0') else {
                continue;
            };
            let count_a = self.file_commits.get(a).copied().unwrap_or(0);
            if count_a > 0 && co * 100 >= count_a * MIN_RATIO_PERCENT {
                map.entry(a.to_string())
                    .or_default()
                    .push((co, b.to_string()));
            }
            let count_b = self.file_commits.get(b).copied().unwrap_or(0);
            if count_b > 0 && co * 100 >= count_b * MIN_RATIO_PERCENT {
                map.entry(b.to_string())
                    .or_default()
                    .push((co, a.to_string()));
            }
        }

        self.partners.clear();
        for (k, mut vals) in map {
            vals.sort_by(|x, y| y.0.cmp(&x.0).then_with(|| x.1.cmp(&y.1)));
            self.partners
                .insert(k, vals.into_iter().map(|(_, p)| p).collect());
        }
    }
}

fn parse_git_log_commits(stdout: &str) -> Vec<Vec<String>> {
    let mut commits = Vec::new();
    let mut current: BTreeSet<String> = BTreeSet::new();
    let mut in_commit = false;

    for raw_line in stdout.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with("COMMIT:") {
            if in_commit && !current.is_empty() {
                commits.push(current.into_iter().collect());
                current = BTreeSet::new();
            }
            in_commit = true;
            continue;
        }
        if in_commit {
            current.insert(line.replace('\\', "/"));
        }
    }
    if in_commit && !current.is_empty() {
        commits.push(current.into_iter().collect());
    }
    commits
}

/// Load or incrementally update `<git-dir>/muninn/cochange.bin`.
/// When `HEAD` has not changed since the last build, spawns 0 `git` processes!
pub fn load_or_update_cochange(repo: &GitRepoPaths) -> CochangeCache {
    let (cur_head_opt, _) = read_head_and_branch(repo);
    let Some(cur_head) = cur_head_opt else {
        return CochangeCache::default();
    };

    if let Some(mut cached) = CochangeCache::load(repo) {
        if cached.head_oid == cur_head {
            return cached;
        }
        // Incremental update ONLY when `cached.head_oid` is a linear/merge ancestor of `HEAD`.
        // Branch switches, rebases, and `commit --amend` rebuild cleanly from `HEAD` so pairs are never double-counted!
        if !cached.head_oid.is_empty() {
            let is_ancestor = Command::new("git")
                .args([
                    "-C",
                    &repo.repo_top.to_string_lossy(),
                    "merge-base",
                    "--is-ancestor",
                    &cached.head_oid,
                    "HEAD",
                ])
                .status()
                .is_ok_and(|st| st.success());
            if is_ancestor {
                let range = format!("{}..HEAD", cached.head_oid);
                if let Ok(out) = Command::new("git")
                    .args([
                        "-C",
                        &repo.repo_top.to_string_lossy(),
                        "log",
                        "--name-only",
                        "--format=COMMIT:%H",
                        "-n",
                        COCHANGE_HISTORY_LIMIT,
                        &range,
                    ])
                    .output()
                {
                    if out.status.success() {
                        let commits = parse_git_log_commits(&String::from_utf8_lossy(&out.stdout));
                        cached.ingest_commits(&commits);
                        cached.head_oid = cur_head;
                        cached.save(repo);
                        return cached;
                    }
                }
            }
        }
    }

    // Full initial build from last 300 commits
    let mut fresh = CochangeCache {
        head_oid: cur_head,
        ..Default::default()
    };
    if let Ok(out) = Command::new("git")
        .args([
            "-C",
            &repo.repo_top.to_string_lossy(),
            "log",
            "--name-only",
            "--format=COMMIT:%H",
            "-n",
            COCHANGE_HISTORY_LIMIT,
            "HEAD",
        ])
        .output()
    {
        if out.status.success() {
            let commits = parse_git_log_commits(&String::from_utf8_lossy(&out.stdout));
            fresh.ingest_commits(&commits);
        }
    }
    fresh.save(repo);
    fresh
}

/// Discover existing test/source partner files via language naming conventions:
/// - TS/JS: `x.ts` <-> `x.test.ts` / `x.spec.ts` / `__tests__/x.ts` / `__tests__/x.test.ts`
/// - Python: `foo.py` <-> `test_foo.py` / `foo_test.py` / `tests/test_foo.py`
/// - Go: `foo.go` <-> `foo_test.go`
/// - Rust: `src/foo.rs` <-> `tests/foo.rs`
pub fn naming_mapped_partners(repo: &GitRepoPaths, rel_path: &str) -> Vec<String> {
    let norm = rel_path.replace('\\', "/");
    let p = Path::new(&norm);
    let Some(ext) = p.extension().and_then(|e| e.to_str()) else {
        return Vec::new();
    };
    let Some(stem) = p.file_stem().and_then(|s| s.to_str()) else {
        return Vec::new();
    };
    let parent = p
        .parent()
        .map(|d| d.to_string_lossy().replace('\\', "/"))
        .unwrap_or_default();

    let join_rel = |dir: &str, name: String| -> String {
        if dir.is_empty() || dir == "." {
            name
        } else {
            format!("{dir}/{name}")
        }
    };

    let mut candidates = Vec::new();
    match ext {
        "ts" | "tsx" | "js" | "jsx" => {
            if let Some(base) = stem
                .strip_suffix(".test")
                .or_else(|| stem.strip_suffix(".spec"))
            {
                candidates.push(join_rel(&parent, format!("{base}.{ext}")));
                if let Some(grand) = parent.strip_suffix("/__tests__") {
                    candidates.push(join_rel(grand, format!("{base}.{ext}")));
                } else if parent == "__tests__" {
                    candidates.push(format!("{base}.{ext}"));
                }
            } else if parent.ends_with("/__tests__") || parent == "__tests__" {
                let grand = parent.strip_suffix("/__tests__").unwrap_or("");
                candidates.push(join_rel(grand, format!("{stem}.{ext}")));
            } else {
                candidates.push(join_rel(&parent, format!("{stem}.test.{ext}")));
                candidates.push(join_rel(&parent, format!("{stem}.spec.{ext}")));
                candidates.push(join_rel(&parent, format!("__tests__/{stem}.{ext}")));
                candidates.push(join_rel(&parent, format!("__tests__/{stem}.test.{ext}")));
            }
        }
        "py" => {
            if let Some(base) = stem
                .strip_prefix("test_")
                .or_else(|| stem.strip_suffix("_test"))
            {
                candidates.push(join_rel(&parent, format!("{base}.py")));
                if parent == "tests" || parent.ends_with("/tests") {
                    let grand = parent.strip_suffix("/tests").unwrap_or("");
                    candidates.push(join_rel(grand, format!("{base}.py")));
                }
            } else {
                candidates.push(join_rel(&parent, format!("test_{stem}.py")));
                candidates.push(join_rel(&parent, format!("{stem}_test.py")));
                candidates.push(format!("tests/test_{stem}.py"));
                if !parent.is_empty() {
                    candidates.push(join_rel(&parent, format!("tests/test_{stem}.py")));
                }
            }
        }
        "go" => {
            if let Some(base) = stem.strip_suffix("_test") {
                candidates.push(join_rel(&parent, format!("{base}.go")));
            } else {
                candidates.push(join_rel(&parent, format!("{stem}_test.go")));
            }
        }
        "rs" => {
            if parent == "tests" || parent.ends_with("/tests") {
                let prefix = parent.strip_suffix("tests").unwrap_or("");
                candidates.push(format!("{prefix}src/{stem}.rs"));
            } else if parent == "src" || parent.ends_with("/src") {
                let prefix = parent.strip_suffix("src").unwrap_or("");
                candidates.push(format!("{prefix}tests/{stem}.rs"));
            }
        }
        _ => {}
    }

    candidates
        .into_iter()
        .filter(|c| c != &norm && repo.repo_top.join(c).is_file())
        .collect()
}

/// Fast hot-path reader that returns ONLY the derived `partners` table from `cochange.bin`.
/// When `HEAD` is unchanged and `MNCOHB02` is present, reads only the 16-byte prefix + `hot_len`
/// bytes without ever reading or deserializing the multi-MB `cold_bytes` tail.
pub fn load_or_update_cochange_partners(repo: &GitRepoPaths) -> BTreeMap<String, Vec<String>> {
    let (cur_head_opt, _) = read_head_and_branch(repo);
    let Some(cur_head) = cur_head_opt else {
        return BTreeMap::new();
    };
    if let Some((cached_head, partners)) = CochangeCache::load_hot_section(repo) {
        if cached_head == cur_head {
            return partners;
        }
    }
    load_or_update_cochange(repo).partners
}

/// Record that `rel_path` was touched in `session_id` and return at most 1 concise co-change
/// reminder line if a co-change or naming-mapped partner has not been touched in this session
/// and has not already been reminded for this `(session_id, rel_path, partner)` pair.
pub fn cochange_reminder_for_edit(
    repo: &GitRepoPaths,
    session_id: &str,
    rel_path: &str,
) -> Option<String> {
    let partners = load_or_update_cochange_partners(repo);
    cochange_reminder_with_partners(repo, session_id, rel_path, &partners)
}

pub fn cochange_reminder_from_cache(
    repo: &GitRepoPaths,
    session_id: &str,
    rel_path: &str,
    cache: &CochangeCache,
) -> Option<String> {
    cochange_reminder_with_partners(repo, session_id, rel_path, &cache.partners)
}

fn cochange_reminder_with_partners(
    repo: &GitRepoPaths,
    session_id: &str,
    rel_path: &str,
    partners_map: &BTreeMap<String, Vec<String>>,
) -> Option<String> {
    let norm = rel_path.replace('\\', "/");
    let now = Utc::now().timestamp();
    let mut delivered = DeliveredLedger::load(repo);
    let mut dirty = false;

    let touched = delivered
        .session_touched
        .entry(session_id.to_string())
        .or_default();
    if !touched.iter().any(|p| p == &norm) {
        touched.push(norm.clone());
        dirty = true;
    }
    let touched_set: BTreeSet<String> = touched.iter().cloned().collect();

    let mut candidates: Vec<String> = partners_map.get(&norm).cloned().unwrap_or_default();
    for mapped in naming_mapped_partners(repo, &norm) {
        if !candidates.contains(&mapped) {
            candidates.push(mapped);
        }
    }

    let mut reminder = None;
    for partner in candidates {
        if !repo.repo_top.join(&partner).is_file() {
            continue;
        }
        if touched_set.contains(&partner) {
            continue;
        }
        let pair_key = format!("{session_id}|{norm}|{partner}");
        if delivered.cochange_reminded.contains_key(&pair_key) {
            continue;
        }
        delivered.cochange_reminded.insert(pair_key, now);
        dirty = true;
        reminder = Some(format!(
            "Co-change: `{norm}` usually changes with `{partner}` (not touched in this session)."
        ));
        break;
    }

    if dirty {
        let _ = delivered.save(repo);
    }
    reminder
}
