#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};
use chrono::Utc;
use cm_protocol::canon_path;
use serde::{Deserialize, Serialize};

const SHARED_DIRS: &[&str] = &["node_modules", ".venv", "venv", "target"];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SandboxManifest {
    pub id: String,
    pub name: String,
    pub source_root: String,
    pub sandbox_path: String,
    pub is_git_worktree: bool,
    pub junctions: Vec<String>,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct SandboxDiff {
    pub id: String,
    pub added: Vec<String>,
    pub modified: Vec<String>,
    pub deleted: Vec<String>,
}

fn sandboxes_dir(cm_home: &Path) -> PathBuf {
    cm_home.join("sandboxes")
}

fn link_dir(src: &Path, dst: &Path) -> Result<()> {
    if !src.is_dir() || dst.exists() {
        return Ok(());
    }
    #[cfg(windows)]
    {
        let out = Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &dst.to_string_lossy(),
                &src.to_string_lossy(),
            ])
            .output()?;
        if !out.status.success() {
            bail!("mklink /J failed");
        }
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(src, dst)?;
    }
    Ok(())
}

fn unlink_dir(p: &Path) -> Result<()> {
    let Ok(meta) = fs::symlink_metadata(p) else {
        return Ok(());
    };
    #[cfg(windows)]
    {
        let _ = meta;
        fs::remove_dir(p)?;
    }
    #[cfg(unix)]
    {
        if meta.file_type().is_symlink() {
            fs::remove_file(p)?;
        }
    }
    Ok(())
}

pub fn start_sandbox(cwd: &Path, name: &str, cm_home: &Path) -> Result<SandboxManifest> {
    let clean: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect::<String>()
        .trim_matches('-')
        .to_string();
    let clean = if clean.is_empty() {
        "trial".to_string()
    } else {
        clean
    };
    let now = Utc::now().timestamp();
    let short = &blake3::hash(format!("{}:{clean}:{now}", cwd.display()).as_bytes()).to_hex()[..8];
    let id = format!("sbx-{clean}-{short}");

    let base = sandboxes_dir(cm_home);
    let ws_dir = base.join("workspaces").join(&id);
    let mf_dir = base.join("manifests");
    fs::create_dir_all(&mf_dir)?;
    if let Some(p) = ws_dir.parent() {
        fs::create_dir_all(p)?;
    }

    let mut junctions = Vec::new();
    let git_top = Command::new("git")
        .args(["-C", &cwd.to_string_lossy(), "rev-parse", "--show-toplevel"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| PathBuf::from(String::from_utf8_lossy(&o.stdout).trim()))
        .filter(|p| !p.as_os_str().is_empty());

    let (source_root, is_git_worktree) = if let Some(top) = git_top {
        let wt_ok = Command::new("git")
            .args([
                "-C",
                &top.to_string_lossy(),
                "worktree",
                "add",
                "--detach",
                &ws_dir.to_string_lossy(),
                "HEAD",
            ])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        if wt_ok {
            for h in SHARED_DIRS {
                let sp = top.join(h);
                let dp = ws_dir.join(h);
                if sp.is_dir() && link_dir(&sp, &dp).is_ok() {
                    junctions.push((*h).to_string());
                }
            }
            (canon_path(&top), true)
        } else {
            copy_filtered(&top, &ws_dir, &mut junctions)?;
            (canon_path(&top), false)
        }
    } else {
        copy_filtered(cwd, &ws_dir, &mut junctions)?;
        (canon_path(cwd), false)
    };

    let mf = SandboxManifest {
        id: id.clone(),
        name: clean,
        source_root,
        sandbox_path: canon_path(&ws_dir),
        is_git_worktree,
        junctions,
        created_at: now,
    };
    fs::write(
        mf_dir.join(format!("{id}.json")),
        serde_json::to_string_pretty(&mf)?,
    )?;
    Ok(mf)
}

fn copy_filtered(src: &Path, dst: &Path, junctions: &mut Vec<String>) -> Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let ns = entry.file_name().to_string_lossy().to_string();
        if matches!(
            ns.as_str(),
            ".git" | ".next" | ".cm" | ".raven" | "__pycache__"
        ) {
            continue;
        }
        let sp = entry.path();
        let dp = dst.join(entry.file_name());
        if SHARED_DIRS.contains(&ns.as_ref()) && sp.is_dir() {
            if link_dir(&sp, &dp).is_ok() {
                junctions.push(ns);
            }
            continue;
        }
        let ft = entry.file_type()?;
        if ft.is_dir() {
            copy_filtered(&sp, &dp, junctions)?;
        } else if ft.is_file() {
            fs::copy(&sp, &dp)?;
        }
    }
    Ok(())
}

pub fn list_sandboxes(cm_home: &Path) -> Result<Vec<SandboxManifest>> {
    let mf_dir = sandboxes_dir(cm_home).join("manifests");
    if !mf_dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for e in fs::read_dir(mf_dir)?.flatten() {
        if let Ok(raw) = fs::read_to_string(e.path()) {
            if let Ok(mf) = serde_json::from_str::<SandboxManifest>(&raw) {
                out.push(mf);
            }
        }
    }
    out.sort_by_key(|m| -m.created_at);
    Ok(out)
}

pub fn load_sandbox(id: &str, cm_home: &Path) -> Result<SandboxManifest> {
    let p = sandboxes_dir(cm_home)
        .join("manifests")
        .join(format!("{id}.json"));
    let raw = fs::read_to_string(&p).with_context(|| format!("Sandbox `{id}` not found"))?;
    Ok(serde_json::from_str(&raw)?)
}

fn hash_tree(
    base: &Path,
    cur: &Path,
    skip: &[String],
    out: &mut BTreeMap<String, String>,
) -> Result<()> {
    if !cur.exists() {
        return Ok(());
    }
    for e in fs::read_dir(cur)?.flatten() {
        let ns = e.file_name().to_string_lossy().to_string();
        if matches!(
            ns.as_str(),
            ".git" | ".next" | ".cm" | ".raven" | "__pycache__"
        ) || SHARED_DIRS.contains(&ns.as_ref())
            || skip.contains(&ns)
        {
            continue;
        }
        let p = e.path();
        let meta = fs::symlink_metadata(&p)?;
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            hash_tree(base, &p, skip, out)?;
        } else if meta.is_file() {
            let rel = p
                .strip_prefix(base)
                .unwrap_or(&p)
                .to_string_lossy()
                .replace('\\', "/");
            let h = blake3::hash(&fs::read(&p)?).to_hex().to_string();
            out.insert(rel, h);
        }
    }
    Ok(())
}

pub fn diff_sandbox(id: &str, cm_home: &Path) -> Result<SandboxDiff> {
    let mf = load_sandbox(id, cm_home)?;
    let (mut src_m, mut sbx_m) = (BTreeMap::new(), BTreeMap::new());
    hash_tree(
        Path::new(&mf.source_root),
        Path::new(&mf.source_root),
        &mf.junctions,
        &mut src_m,
    )?;
    hash_tree(
        Path::new(&mf.sandbox_path),
        Path::new(&mf.sandbox_path),
        &mf.junctions,
        &mut sbx_m,
    )?;

    let mut added = Vec::new();
    let mut modified = Vec::new();
    let mut deleted = Vec::new();
    for (k, v) in &sbx_m {
        match src_m.get(k) {
            None => added.push(k.clone()),
            Some(ov) if ov != v => modified.push(k.clone()),
            _ => {}
        }
    }
    for k in src_m.keys() {
        if !sbx_m.contains_key(k) {
            deleted.push(k.clone());
        }
    }
    Ok(SandboxDiff {
        id: mf.id,
        added,
        modified,
        deleted,
    })
}

pub fn apply_sandbox(id: &str, cm_home: &Path) -> Result<SandboxDiff> {
    let mf = load_sandbox(id, cm_home)?;
    let d = diff_sandbox(id, cm_home)?;
    let (src_r, sbx_r) = (Path::new(&mf.source_root), Path::new(&mf.sandbox_path));
    for rel in d.added.iter().chain(d.modified.iter()) {
        let dp = src_r.join(rel);
        if let Some(p) = dp.parent() {
            fs::create_dir_all(p)?;
        }
        fs::copy(sbx_r.join(rel), dp)?;
    }
    for rel in &d.deleted {
        let _ = fs::remove_file(src_r.join(rel));
    }
    abort_sandbox(id, cm_home)?;
    Ok(d)
}

pub fn abort_sandbox(id: &str, cm_home: &Path) -> Result<()> {
    let mf = load_sandbox(id, cm_home)?;
    let sbx_r = Path::new(&mf.sandbox_path);
    for j in &mf.junctions {
        unlink_dir(&sbx_r.join(j))?;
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
    if sbx_r.exists() {
        fs::remove_dir_all(sbx_r)?;
    }
    let _ = fs::remove_file(
        sandboxes_dir(cm_home)
            .join("manifests")
            .join(format!("{id}.json")),
    );
    Ok(())
}
