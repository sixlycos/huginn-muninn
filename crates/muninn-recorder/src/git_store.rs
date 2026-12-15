#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{bail, Context, Result};
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use flate2::Compression;
use sha1::{Digest, Sha1};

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

fn is_hex_oid(s: &str) -> bool {
    (s.len() == 40 || s.len() == 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Compute exact Git blob SHA-1 OID (`sha1("blob <len>\0" + content)`).
pub fn compute_blob_oid(content: &[u8]) -> String {
    let header = format!("blob {}\0", content.len());
    let mut hasher = Sha1::new();
    hasher.update(header.as_bytes());
    hasher.update(content);
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(40);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

/// Write a Git loose blob object directly into `<common_git_dir>/objects/xx/<38hex>` in pure Rust.
/// Spawns 0 subprocesses and skips writing when the content-addressed object already exists.
pub fn write_loose_blob(repo: &GitRepoPaths, content: &[u8]) -> Result<String> {
    let oid = compute_blob_oid(content);
    let (prefix, rest) = oid.split_at(2);
    let obj_dir = repo.common_git_dir.join("objects").join(prefix);
    let obj_path = obj_dir.join(rest);
    if obj_path.is_file() {
        return Ok(oid);
    }

    fs::create_dir_all(&obj_dir)
        .with_context(|| format!("failed creating git object dir {}", obj_dir.display()))?;

    let header = format!("blob {}\0", content.len());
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
                format!("failed renaming loose blob into {}", obj_path.display())
            });
        }
    }

    Ok(oid)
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

/// Read a Git blob by OID directly from loose objects in pure Rust, falling back to `git cat-file`
/// only when the object has been packed into a `.pack` file.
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
        return Ok(Some(raw[nul_pos + 1..].to_vec()));
    }

    // Fallback for packed objects (after `git gc`)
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
    Ok(None)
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
    Some((header, raw[nul_pos + 1..].to_vec()))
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
                let mut hex = String::with_capacity(40);
                for &b in &tree_body[oid_start..oid_end] {
                    use std::fmt::Write as _;
                    let _ = write!(&mut hex, "{b:02x}");
                }
                return Some(hex);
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

/// One lazy cat-file process per scan. Send one request and consume its entire
/// reply before the next, so neither pipe can fill while waiting for the other.
pub(crate) struct BlobReader<'a> {
    repo: &'a GitRepoPaths,
    child: Option<Child>,
}

impl<'a> BlobReader<'a> {
    pub(crate) fn new(repo: &'a GitRepoPaths) -> Self {
        Self { repo, child: None }
    }

    pub(crate) fn head(&mut self, path: &str) -> Option<Vec<u8>> {
        // Newlines are valid in Git paths but delimit requests in --batch.
        if path.contains(['\n', '\r']) {
            return read_head_file_blob(self.repo, path);
        }
        self.read(&format!("HEAD:{}", path.replace('\\', "/")))
            .unwrap_or_else(|_| read_head_file_blob(self.repo, path))
    }

    pub(crate) fn blob(&mut self, oid: &str) -> Option<Vec<u8>> {
        if !is_hex_oid(oid) {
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

/// Read `HEAD:<rel_path>` bytes from Git.
pub fn read_head_file_blob(repo: &GitRepoPaths, rel_path: &str) -> Option<Vec<u8>> {
    let norm = rel_path.replace('\\', "/");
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

/// Pin all referenced blob OIDs in a synthetic parentless commit under `refs/muninn/keep`
/// so `git gc` never prunes active ledger or undo blobs. Never touches `git log` or `.git/index`.
pub fn keep_blobs_alive(repo: &GitRepoPaths, blob_oids: &[String]) -> Result<Option<String>> {
    let unique: BTreeSet<&str> = blob_oids
        .iter()
        .map(String::as_str)
        .filter(|oid| is_hex_oid(oid))
        .filter(|oid| {
            let (p, r) = oid.split_at(2);
            repo.common_git_dir
                .join("objects")
                .join(p)
                .join(r)
                .is_file()
                || Command::new("git")
                    .args([
                        "--git-dir",
                        &repo.common_git_dir.to_string_lossy(),
                        "cat-file",
                        "-e",
                        oid,
                    ])
                    .status()
                    .is_ok_and(|s| s.success())
        })
        .collect();
    if unique.is_empty() {
        return Ok(None);
    }

    let mut mktree = Command::new("git")
        .args([
            "--git-dir",
            &repo.common_git_dir.to_string_lossy(),
            "mktree",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("spawning git mktree for refs/muninn/keep failed")?;
    if let Some(mut stdin) = mktree.stdin.take() {
        for (i, oid) in unique.iter().enumerate() {
            writeln!(stdin, "100644 blob {oid}\tb_{i:06}_{oid}")?;
        }
    }
    let tree_out = mktree.wait_with_output()?;
    if !tree_out.status.success() {
        bail!(
            "git mktree failed: {}",
            String::from_utf8_lossy(&tree_out.stderr)
        );
    }
    let tree_oid = String::from_utf8_lossy(&tree_out.stdout).trim().to_string();

    let commit_out = Command::new("git")
        .args([
            "--git-dir",
            &repo.common_git_dir.to_string_lossy(),
            "commit-tree",
            &tree_oid,
            "-m",
            "muninn-keep-blobs",
        ])
        .env("GIT_AUTHOR_NAME", "muninn")
        .env("GIT_AUTHOR_EMAIL", "muninn@localhost")
        .env("GIT_COMMITTER_NAME", "muninn")
        .env("GIT_COMMITTER_EMAIL", "muninn@localhost")
        .output()?;
    if !commit_out.status.success() {
        bail!(
            "git commit-tree failed: {}",
            String::from_utf8_lossy(&commit_out.stderr)
        );
    }
    let commit_oid = String::from_utf8_lossy(&commit_out.stdout)
        .trim()
        .to_string();

    let ref_out = Command::new("git")
        .args([
            "--git-dir",
            &repo.common_git_dir.to_string_lossy(),
            "update-ref",
            "refs/muninn/keep",
            &commit_oid,
        ])
        .output()?;
    if !ref_out.status.success() {
        bail!(
            "git update-ref refs/muninn/keep failed: {}",
            String::from_utf8_lossy(&ref_out.stderr)
        );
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
