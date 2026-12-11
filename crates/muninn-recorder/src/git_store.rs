#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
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

/// Read `HEAD:<rel_path>` bytes from Git (used only when HEAD changed during drift attribution).
pub fn read_head_file_blob(repo: &GitRepoPaths, rel_path: &str) -> Option<Vec<u8>> {
    let norm = rel_path.replace('\\', "/");
    let spec = format!("HEAD:{norm}");
    let out = Command::new("git")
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
