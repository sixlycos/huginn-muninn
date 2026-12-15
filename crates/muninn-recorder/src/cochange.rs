#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use chrono::Utc;
use serde::{Deserialize, Serialize};

use crate::git_store::{read_head_and_branch, GitRepoPaths};
use crate::ledger::{atomic_write_bytes, muninn_dir, DeliveredLedger};

const COCHANGE_HISTORY_LIMIT: &str = "300";
const MIN_CO_OCCURRENCES: u32 = 5;
const MIN_RATIO_PERCENT: u32 = 60;
const MAX_FILES_PER_COMMIT: usize = 30;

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

    pub fn load(repo: &GitRepoPaths) -> Option<Self> {
        let bytes = fs::read(Self::path(repo)).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    pub fn save(&self, repo: &GitRepoPaths) {
        if let Ok(bytes) = serde_json::to_vec(self) {
            let _ = atomic_write_bytes(&Self::path(repo), &bytes);
        }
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

/// Record that `rel_path` was touched in `session_id` and return at most 1 concise co-change
/// reminder line if a co-change or naming-mapped partner has not been touched in this session
/// and has not already been reminded for this `(session_id, rel_path, partner)` pair.
pub fn cochange_reminder_for_edit(
    repo: &GitRepoPaths,
    session_id: &str,
    rel_path: &str,
) -> Option<String> {
    cochange_reminder_from_cache(repo, session_id, rel_path, &load_or_update_cochange(repo))
}

pub fn cochange_reminder_from_cache(
    repo: &GitRepoPaths,
    session_id: &str,
    rel_path: &str,
    cache: &CochangeCache,
) -> Option<String> {
    let norm = rel_path.replace('\\', "/");
    let now = Utc::now().timestamp();
    let mut delivered = DeliveredLedger::load(repo);

    let touched = delivered
        .session_touched
        .entry(session_id.to_string())
        .or_default();
    if !touched.iter().any(|p| p == &norm) {
        touched.push(norm.clone());
    }
    let touched_set: BTreeSet<String> = touched.iter().cloned().collect();

    let mut candidates: Vec<String> = cache.partners.get(&norm).cloned().unwrap_or_default();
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
        reminder = Some(format!(
            "Co-change: `{norm}` usually changes with `{partner}` (not touched in this session)."
        ));
        break;
    }

    let _ = delivered.save(repo);
    reminder
}
