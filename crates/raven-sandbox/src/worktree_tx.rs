#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{anyhow, bail, Context, Result};
use chrono::Utc;
use raven_protocol::{canon_path, SandboxTxManifest};

const SHARED_HEAVY_DIRS: &[&str] = &["node_modules", ".venv", "venv", "target"];

fn sandboxes_root(raven_home: &Path) -> PathBuf {
    raven_home.join(".cache").join("sandboxes")
}

fn manifests_dir(raven_home: &Path) -> PathBuf {
    sandboxes_root(raven_home).join("manifests")
}

pub fn is_inside_active_sandbox(cwd: &str, raven_home: &Path) -> bool {
    let sroot = canon_path(sandboxes_root(raven_home));
    let cur = canon_path(cwd);
    !sroot.is_empty() && cur.starts_with(&format!("{sroot}/"))
}

fn find_git_toplevel(dir: &Path) -> Option<PathBuf> {
    let out = Command::new("git")
        .args(["-C", &dir.to_string_lossy(), "rev-parse", "--show-toplevel"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if s.is_empty() {
        None
    } else {
        Some(PathBuf::from(s))
    }
}

fn git_head_sha(repo: &Path) -> String {
    Command::new("git")
        .args(["-C", &repo.to_string_lossy(), "rev-parse", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

fn link_heavy_dir(src: &Path, dst: &Path) -> Result<()> {
    if !src.is_dir() || dst.exists() {
        return Ok(());
    }
    #[cfg(windows)]
    {
        let status = Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &dst.to_string_lossy(),
                &src.to_string_lossy(),
            ])
            .output()
            .context("failed to invoke mklink /J")?;
        if !status.status.success() {
            bail!(
                "mklink /J failed: {}",
                String::from_utf8_lossy(&status.stderr)
            );
        }
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(src, dst).context("failed to symlink heavy dir")?;
    }
    Ok(())
}

/// Safely unlink a directory junction / symlink WITHOUT traversing into or deleting target contents.
fn unlink_heavy_dir(junction_path: &Path) -> Result<()> {
    let Ok(meta) = fs::symlink_metadata(junction_path) else {
        return Ok(());
    };
    #[cfg(windows)]
    {
        let _ = meta;
        // On Windows, `fs::remove_dir` on a directory Junction deletes ONLY the reparse point!
        fs::remove_dir(junction_path)
            .with_context(|| format!("failed to unlink junction {}", junction_path.display()))?;
    }
    #[cfg(unix)]
    {
        if meta.file_type().is_symlink() {
            fs::remove_file(junction_path)?;
        }
    }
    Ok(())
}

fn copy_workspace_filtered(src_root: &Path, dst_root: &Path, junctions: &mut Vec<String>) -> Result<()> {
    fs::create_dir_all(dst_root)?;
    for entry in fs::read_dir(src_root)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if matches!(name_str.as_ref(), ".git" | ".next" | ".turbo" | ".raven" | "__pycache__") {
            continue;
        }
        let src_path = entry.path();
        let dst_path = dst_root.join(&name);
        if SHARED_HEAVY_DIRS.contains(&name_str.as_ref()) && src_path.is_dir() {
            if link_heavy_dir(&src_path, &dst_path).is_ok() {
                junctions.push(name_str.to_string());
            }
            continue;
        }
        let ft = entry.file_type()?;
        if ft.is_dir() {
            copy_dir_recursive(&src_path, &dst_path)?;
        } else if ft.is_file() {
            fs::copy(&src_path, &dst_path)?;
        }
    }
    Ok(())
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if matches!(name_str.as_ref(), "node_modules" | "target" | "__pycache__" | ".git") {
            continue;
        }
        let sp = entry.path();
        let dp = dst.join(&name);
        let ft = entry.file_type()?;
        if ft.is_dir() {
            copy_dir_recursive(&sp, &dp)?;
        } else if ft.is_file() {
            fs::copy(&sp, &dp)?;
        }
    }
    Ok(())
}

fn sync_dirty_git_files(src_repo: &Path, dst_wt: &Path) -> Result<()> {
    let out = Command::new("git")
        .args([
            "-C",
            &src_repo.to_string_lossy(),
            "status",
            "--porcelain",
            "-uall",
        ])
        .output()?;
    if !out.status.success() {
        return Ok(());
    }
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        if line.len() < 4 {
            continue;
        }
        let status = &line[..2];
        let rel = line[3..].trim().trim_matches('"');
        if rel.is_empty() {
            continue;
        }
        let sp = src_repo.join(rel);
        let dp = dst_wt.join(rel);
        if status.contains('D') {
            let _ = fs::remove_file(&dp);
        } else if sp.is_file() {
            if let Some(parent) = dp.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(&sp, &dp)?;
        }
    }
    Ok(())
}

pub fn start_tx(cwd: &Path, slug: &str, raven_home: &Path) -> Result<SandboxTxManifest> {
    let clean_slug: String = slug
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '-' })
        .collect::<String>()
        .trim_matches('-')
        .to_string();
    let clean_slug = if clean_slug.is_empty() {
        "speculative".to_string()
    } else {
        clean_slug
    };

    let now = Utc::now().timestamp();
    let hash_seed = format!("{}:{}:{}", cwd.display(), clean_slug, Utc::now().timestamp_nanos_opt().unwrap_or(0));
    let short_id = &blake3::hash(hash_seed.as_bytes()).to_hex()[..8];
    let tx_id = format!("tx-{clean_slug}-{short_id}");

    let ws_dir = sandboxes_root(raven_home).join("workspaces").join(&tx_id);
    let mf_dir = manifests_dir(raven_home);
    fs::create_dir_all(&mf_dir)?;
    if let Some(parent) = ws_dir.parent() {
        fs::create_dir_all(parent)?;
    }

    let mut junctions = Vec::new();
    let (source_root, is_git_worktree, base_head) = if let Some(git_top) = find_git_toplevel(cwd) {
        let head = git_head_sha(&git_top);
        let wt_ok = !head.is_empty()
            && Command::new("git")
                .args([
                    "-C",
                    &git_top.to_string_lossy(),
                    "worktree",
                    "add",
                    "--detach",
                    &ws_dir.to_string_lossy(),
                    &head,
                ])
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false);

        if wt_ok {
            sync_dirty_git_files(&git_top, &ws_dir)?;
            for heavy in SHARED_HEAVY_DIRS {
                let sp = git_top.join(heavy);
                let dp = ws_dir.join(heavy);
                if sp.is_dir() && link_heavy_dir(&sp, &dp).is_ok() {
                    junctions.push((*heavy).to_string());
                }
            }
            (canon_path(&git_top), true, head)
        } else {
            copy_workspace_filtered(&git_top, &ws_dir, &mut junctions)?;
            (canon_path(&git_top), false, head)
        }
    } else {
        copy_workspace_filtered(cwd, &ws_dir, &mut junctions)?;
        (canon_path(cwd), false, String::new())
    };

    let manifest = SandboxTxManifest {
        tx_id: tx_id.clone(),
        slug: clean_slug,
        source_root,
        sandbox_path: canon_path(&ws_dir),
        is_git_worktree,
        base_head,
        junctions,
        created_at: now,
    };

    let mf_path = mf_dir.join(format!("{tx_id}.json"));
    fs::write(&mf_path, serde_json::to_string_pretty(&manifest)?)?;
    Ok(manifest)
}

pub fn list_txs(raven_home: &Path) -> Result<Vec<SandboxTxManifest>> {
    let mf_dir = manifests_dir(raven_home);
    if !mf_dir.exists() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for entry in fs::read_dir(mf_dir)? {
        let p = entry?.path();
        if p.extension().and_then(|s| s.to_str()) == Some("json") {
            if let Ok(raw) = fs::read_to_string(&p) {
                if let Ok(mf) = serde_json::from_str::<SandboxTxManifest>(&raw) {
                    out.push(mf);
                }
            }
        }
    }
    out.sort_by_key(|m| -m.created_at);
    Ok(out)
}

pub fn load_tx(tx_id: &str, raven_home: &Path) -> Result<SandboxTxManifest> {
    let mf_path = manifests_dir(raven_home).join(format!("{tx_id}.json"));
    let raw = fs::read_to_string(&mf_path)
        .with_context(|| format!("Sandbox transaction `{tx_id}` not found"))?;
    Ok(serde_json::from_str(&raw)?)
}

fn walk_files_hashes(root: &Path, skip_junctions: &[String]) -> Result<BTreeMap<String, String>> {
    let mut map = BTreeMap::new();
    walk_rec(root, root, skip_junctions, &mut map)?;
    Ok(map)
}

fn walk_rec(
    base: &Path,
    cur: &Path,
    skip_junctions: &[String],
    out: &mut BTreeMap<String, String>,
) -> Result<()> {
    if !cur.exists() {
        return Ok(());
    }
    for entry in fs::read_dir(cur)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if matches!(name_str.as_ref(), ".git" | ".next" | ".turbo" | ".raven" | "__pycache__")
            || SHARED_HEAVY_DIRS.contains(&name_str.as_ref())
            || skip_junctions.iter().any(|j| j == name_str.as_ref())
        {
            continue;
        }
        let p = entry.path();
        let meta = fs::symlink_metadata(&p)?;
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            walk_rec(base, &p, skip_junctions, out)?;
        } else if meta.is_file() {
            let rel = p
                .strip_prefix(base)
                .unwrap_or(&p)
                .to_string_lossy()
                .replace('\\', "/");
            let bytes = fs::read(&p)?;
            let hash = blake3::hash(&bytes).to_hex().to_string();
            out.insert(rel, hash);
        }
    }
    Ok(())
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct SandboxDiffSummary {
    pub tx_id: String,
    pub added: Vec<String>,
    pub modified: Vec<String>,
    pub deleted: Vec<String>,
}

pub fn diff_tx(tx_id: &str, raven_home: &Path) -> Result<SandboxDiffSummary> {
    let mf = load_tx(tx_id, raven_home)?;
    let src_hashes = walk_files_hashes(Path::new(&mf.source_root), &mf.junctions)?;
    let sbx_hashes = walk_files_hashes(Path::new(&mf.sandbox_path), &mf.junctions)?;

    let mut added = Vec::new();
    let mut modified = Vec::new();
    let mut deleted = Vec::new();

    for (rel, sh) in &sbx_hashes {
        match src_hashes.get(rel) {
            None => added.push(rel.clone()),
            Some(oh) if oh != sh => modified.push(rel.clone()),
            _ => {}
        }
    }
    for rel in src_hashes.keys() {
        if !sbx_hashes.contains_key(rel) {
            deleted.push(rel.clone());
        }
    }

    Ok(SandboxDiffSummary {
        tx_id: mf.tx_id,
        added,
        modified,
        deleted,
    })
}

pub fn apply_tx(tx_id: &str, raven_home: &Path) -> Result<SandboxDiffSummary> {
    let mf = load_tx(tx_id, raven_home)?;
    let diff = diff_tx(tx_id, raven_home)?;
    let src_root = Path::new(&mf.source_root);
    let sbx_root = Path::new(&mf.sandbox_path);

    for rel in diff.added.iter().chain(diff.modified.iter()) {
        let sp = sbx_root.join(rel);
        let dp = src_root.join(rel);
        if let Some(parent) = dp.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(&sp, &dp)?;
    }
    for rel in &diff.deleted {
        let dp = src_root.join(rel);
        if dp.is_file() {
            let _ = fs::remove_file(&dp);
        }
    }

    abort_tx(tx_id, raven_home)?;
    Ok(diff)
}

pub fn abort_tx(tx_id: &str, raven_home: &Path) -> Result<()> {
    let mf = load_tx(tx_id, raven_home)?;
    let sbx_root = Path::new(&mf.sandbox_path);

    // CRITICAL: Unlink shared heavy directory junctions FIRST so target node_modules/.venv are untouched!
    for j in &mf.junctions {
        let jp = sbx_root.join(j);
        unlink_heavy_dir(&jp)?;
    }

    if mf.is_git_worktree {
        let _ = Command::new("git")
            .args([
                "-C",
                &mf.source_root,
                "worktree",
                "remove",
                "--force",
                &mf.sandbox_path,
            ])
            .output();
    }
    if sbx_root.exists() {
        fs::remove_dir_all(sbx_root)
            .map_err(|e| anyhow!("failed removing sandbox dir {}: {e}", sbx_root.display()))?;
    }
    let mf_path = manifests_dir(raven_home).join(format!("{tx_id}.json"));
    let _ = fs::remove_file(mf_path);
    Ok(())
}
