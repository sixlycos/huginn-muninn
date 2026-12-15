//! Keep Codex edit targets inside the originating worktree, before ledger writes.
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{ErrorKind, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use muninn_protocol::NormalizedEvent;
use muninn_recorder::git_store::GitRepoPaths;
use muninn_rules::local_safety::{contains_secret, is_env_secret_file};
use serde_json::Value;

const MAX_BYTES: u64 = 300 * 1024;

pub(super) fn local_edit(payload: &Value, ev: &NormalizedEvent) -> bool {
    let response = &ev.tool_response;
    payload
        .get("tool_target_is_remote")
        .is_none_or(|v| v == false)
        && !ev.is_interrupt
        && ev.error.is_none()
        && response["success"] != false
        && response["is_error"] != true
        && response.get("exit_code").is_none_or(|code| code == 0)
        && response
            .as_str()
            .and_then(|s| s.lines().next())
            .is_none_or(|s| !s.starts_with("Exit code:") || s == "Exit code: 0")
}

pub(crate) fn private(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let name = lower.as_str();
    is_env_secret_file(name)
        || name.starts_with(".dev.vars.")
        || matches!(
            name,
            ".git"
                | ".ssh"
                | ".aws"
                | ".gnupg"
                | ".kube"
                | ".netrc"
                | ".envrc"
                | ".npmrc"
                | ".pypirc"
                | ".git-credentials"
                | ".docker"
                | ".codex"
                | "id_rsa"
                | "id_dsa"
                | "id_ecdsa"
                | "id_ed25519"
                | "auth.json"
                | "credentials"
                | "secrets"
                | ".secrets"
        )
        || [
            "credentials.",
            "secrets.",
            "secret.",
            "service-account.",
            ".secrets.",
        ]
        .iter()
        .any(|p| name.starts_with(p))
        || [".pfx", ".p12", ".jks", ".keystore", ".kdbx", ".tfstate"]
            .iter()
            .any(|s| name.ends_with(s))
}

fn candidate(root: &Path, path: &Path) -> Option<String> {
    let rel = path.strip_prefix(root).ok()?;
    let mut cursor = root.to_owned();
    for part in rel.components() {
        let Component::Normal(name) = part else {
            return None;
        };
        let name = name.to_str()?;
        if name.contains([':', '\\'])
            || name.ends_with(['.', ' '])
            || name.chars().any(char::is_control)
            || private(name)
        {
            return None;
        }
        cursor.push(name);
        let meta = match fs::symlink_metadata(&cursor) {
            Ok(meta) => meta,
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(_) => return None,
        };
        if meta.is_symlink() {
            return None;
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if meta.file_attributes() & 0x400 != 0 {
                return None; // FILE_ATTRIBUTE_REPARSE_POINT, including junctions
            }
        }
        if cursor == path {
            if !meta.is_file() || meta.len() > MAX_BYTES {
                return None;
            }
        } else if !meta.is_dir() || cursor.join(".git").try_exists().ok()? {
            return None;
        }
    }
    (!rel.as_os_str().is_empty()).then(|| rel.to_string_lossy().replace('\\', "/"))
}

// Reject linked parents before even probing for a related test.
pub(super) fn existing_candidate(root: &Path, path: &Path) -> bool {
    candidate(root, path).is_some() && path.symlink_metadata().is_ok_and(|m| m.is_file())
}

fn clean_text(path: &Path) -> std::io::Result<String> {
    let mut text = String::new();
    File::open(path)?
        .take(MAX_BYTES + 1)
        .read_to_string(&mut text)?;
    if text.len() > MAX_BYTES as usize || text.contains('\0') || contains_secret(&text) {
        return Err(ErrorKind::InvalidData.into());
    }
    Ok(text)
}

// Ask Git once, including tracked files that now match an ignore rule.
fn ignored(root: &Path, input: Vec<u8>) -> Option<HashSet<String>> {
    let mut child = Command::new("git")
        .current_dir(root)
        .args([
            "--no-optional-locks",
            "-c",
            "core.fsmonitor=false",
            "check-ignore",
            "--no-index",
            "--stdin",
            "-z",
        ])
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    let mut stdin = child.stdin.take()?;
    let out = std::thread::scope(|scope| {
        let writer = scope.spawn(move || stdin.write_all(&input));
        let out = child.wait_with_output().ok();
        writer.join().ok()?.ok()?;
        out
    })?;
    if !out.stderr.is_empty() {
        return None;
    }
    match out.status.code() {
        Some(1) if out.stdout.is_empty() => Some(HashSet::new()),
        Some(0) => {
            let raw = std::str::from_utf8(&out.stdout).ok()?.strip_suffix('\0')?;
            raw.split('\0')
                .map(|p| (!p.is_empty()).then(|| p.to_owned()))
                .collect()
        }
        _ => None,
    }
}

fn checked_paths(repo: &GitRepoPaths, paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut input = Vec::new();
    let paths: Vec<_> = paths
        .into_iter()
        .filter_map(|path| {
            let rel = candidate(&repo.repo_top, &path)?;
            input.extend_from_slice(rel.as_bytes());
            input.push(0);
            Some((path, rel))
        })
        .collect();
    if paths.is_empty() {
        return Vec::new();
    }
    let Some(ignored) = ignored(&repo.repo_top, input) else {
        return Vec::new();
    };
    paths
        .into_iter()
        .filter(|(_, rel)| !ignored.contains(rel))
        .map(|(path, _)| path)
        .collect()
}

pub(crate) fn eligible_texts(
    repo: &GitRepoPaths,
    paths: Vec<PathBuf>,
) -> impl Iterator<Item = (PathBuf, Option<String>)> {
    checked_paths(repo, paths).into_iter().filter_map(|path| {
        match clean_text(&path) {
            Ok(text) => Some((path, Some(text))),
            // Ledger snapshots can include paths about to be created.
            Err(e) if e.kind() == ErrorKind::NotFound => Some((path, None)),
            Err(_) => None,
        }
    })
}

pub(super) fn eligible(repo: &GitRepoPaths, paths: Vec<PathBuf>) -> Vec<PathBuf> {
    eligible_texts(repo, paths).map(|(path, _)| path).collect()
}
