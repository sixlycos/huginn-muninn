#![forbid(unsafe_code)]

use std::fs;
use std::path::Path;

use anyhow::{bail, Result};
use chrono::Utc;
use muninn_polyglot::fingerprint::extract_fingerprint_cached;
use muninn_recorder::git_store::{discover_git_repo, GitRepoPaths};
use serde::{Deserialize, Serialize};

use crate::cortex::CortexStore;

const PENDING_FAIL_FILE: &str = "pending-cortex-failure.json";
const RECOVERY_WINDOW_SECS: i64 = 180;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PendingShellFailure {
    cmd: String,
    stderr_text: String,
    at_epoch_s: i64,
}

fn learning_allowed() -> bool {
    !std::env::var("MUNINN_LEARN").is_ok_and(|v| v.eq_ignore_ascii_case("off") || v == "0")
}

/// Record a failed command into the per-worktree 180-second recovery window.
pub fn record_pending_failure(repo: &GitRepoPaths, cmd: &str, stderr_text: &str) {
    if !learning_allowed() || cmd.trim().is_empty() {
        return;
    }
    let dir = repo.git_dir.join("muninn");
    let _ = fs::create_dir_all(&dir);
    let rec = PendingShellFailure {
        cmd: cmd.trim().to_string(),
        stderr_text: stderr_text.chars().take(1024).collect(),
        at_epoch_s: Utc::now().timestamp(),
    };
    if let Ok(bytes) = serde_json::to_vec(&rec) {
        let p = dir.join(PENDING_FAIL_FILE);
        let tmp = p.with_extension(format!("tmp.{}", std::process::id()));
        if fs::write(&tmp, bytes).is_ok() {
            let _ = fs::rename(&tmp, &p);
        }
    }
}

/// Recall a <=120-char cross-project Cortex pitfall prescription when a command fails.
pub fn recall_cortex_hint(
    ws_root: &Path,
    muninn_home: &Path,
    cmd: &str,
    stderr_text: &str,
) -> Option<String> {
    if !learning_allowed() || cmd.trim().is_empty() || stderr_text.trim().is_empty() {
        return None;
    }
    let local_dir = discover_git_repo(ws_root).map(|r| r.common_git_dir.join("muninn"));
    let (ctx, _) = extract_fingerprint_cached(ws_root, local_dir.as_deref());
    let first_word = cmd.split_whitespace().next().unwrap_or("");
    let hint = CortexStore::recall_prescription(
        muninn_home,
        local_dir.as_deref(),
        &ctx,
        first_word,
        stderr_text,
    )?;
    let formatted = format!("[Muninn] {hint}");
    Some(formatted.chars().take(120).collect())
}

/// Resolve a pending failure when a command succeeds within 180 seconds in the same worktree,
/// automatically distilling cross-project genes or clean habits.
pub fn resolve_pending_failure_on_success(repo: &GitRepoPaths, muninn_home: &Path, cmd: &str) {
    if !learning_allowed() || cmd.trim().is_empty() {
        return;
    }
    let local_dir = repo.common_git_dir.join("muninn");
    let (ctx, lexicon) = extract_fingerprint_cached(&repo.repo_top, Some(&local_dir));
    let fixed_tokens: Vec<String> = cmd.split_whitespace().map(str::to_string).collect();
    if fixed_tokens.is_empty() {
        return;
    }

    let pending_path = repo.git_dir.join("muninn").join(PENDING_FAIL_FILE);
    if let Ok(bytes) = fs::read(&pending_path) {
        let _ = fs::remove_file(&pending_path);
        if let Ok(pending) = serde_json::from_slice::<PendingShellFailure>(&bytes) {
            let age = Utc::now().timestamp() - pending.at_epoch_s;
            if (0..=RECOVERY_WINDOW_SECS).contains(&age) {
                let failed_tokens: Vec<String> =
                    pending.cmd.split_whitespace().map(str::to_string).collect();
                if !failed_tokens.is_empty() {
                    CortexStore::observe_transition(
                        muninn_home,
                        Some(&local_dir),
                        &ctx,
                        &lexicon,
                        &failed_tokens,
                        &pending.stderr_text,
                        &fixed_tokens,
                    );
                    return;
                }
            }
        }
    }

    CortexStore::observe_clean_success(muninn_home, &ctx, &lexicon, &fixed_tokens);
}

/// Direct CLI transition hook invoked asynchronously by `zsh` / `bash` precmd hook.
pub fn handle_shell_observe(ws_root: &Path, muninn_home: &Path, args: &[String]) -> Result<i32> {
    if !learning_allowed() {
        return Ok(0);
    }
    let mut failed_cmd = String::new();
    let mut fixed_cmd = String::new();
    let mut stderr_text = String::new();
    let mut hint_only = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--failed" if i + 1 < args.len() => {
                failed_cmd = args[i + 1].clone();
                i += 2;
            }
            "--fixed" if i + 1 < args.len() => {
                fixed_cmd = args[i + 1].clone();
                i += 2;
            }
            "--stderr" if i + 1 < args.len() => {
                stderr_text = args[i + 1].clone();
                i += 2;
            }
            "--hint-only" => {
                hint_only = true;
                i += 1;
            }
            _ => i += 1,
        }
    }

    if hint_only {
        if let Some(hint) = recall_cortex_hint(ws_root, muninn_home, &failed_cmd, &stderr_text) {
            eprintln!("{hint}");
        }
        return Ok(0);
    }

    let local_dir = discover_git_repo(ws_root).map(|r| r.common_git_dir.join("muninn"));
    let (ctx, lexicon) = extract_fingerprint_cached(ws_root, local_dir.as_deref());
    let fail_toks: Vec<String> = failed_cmd.split_whitespace().map(str::to_string).collect();
    let fix_toks: Vec<String> = fixed_cmd.split_whitespace().map(str::to_string).collect();

    if !fail_toks.is_empty() && !fix_toks.is_empty() {
        CortexStore::observe_transition(
            muninn_home,
            local_dir.as_deref(),
            &ctx,
            &lexicon,
            &fail_toks,
            &stderr_text,
            &fix_toks,
        );
    } else if !fix_toks.is_empty() {
        CortexStore::observe_clean_success(muninn_home, &ctx, &lexicon, &fix_toks);
    }
    Ok(0)
}

/// Emit zero-overhead ambient shell integration script (`eval "$(h shell-init zsh)"`).
/// Spawns 0 subprocesses during normal passing commands; only activates on failure or recovery!
pub fn render_shell_init_script(shell: &str) -> Result<&'static str> {
    match shell.trim().to_ascii_lowercase().as_str() {
        "" | "zsh" => Ok(
            r#"# Hugin x Muninn zero-friction shell hook (0ms overhead on normal commands; set MUNINN_LEARN=off to pause)
_hugin_preexec() { _hugin_last_cmd="$1"; }
_hugin_precmd() {
  local code=$?
  [[ "${MUNINN_LEARN:-1}" == "off" || -z "${_hugin_last_cmd:-}" ]] && { _hugin_last_cmd=""; return; }
  if (( code != 0 )); then
    _hugin_fail_cmd="$_hugin_last_cmd"
    _hugin_fail_cwd="$PWD"
    _hugin_fail_at=$EPOCHSECONDS
  elif [[ -n "${_hugin_fail_cmd:-}" && "$_hugin_fail_cwd" == "$PWD" ]] && (( EPOCHSECONDS - _hugin_fail_at <= 180 )); then
    (muninn shell-observe --failed "$_hugin_fail_cmd" --fixed "$_hugin_last_cmd" >/dev/null 2>&1 &!)
    _hugin_fail_cmd=""
  fi
  _hugin_last_cmd=""
}
autoload -Uz add-zsh-hook
add-zsh-hook preexec _hugin_preexec
add-zsh-hook precmd _hugin_precmd
"#,
        ),
        "bash" => Ok(
            r#"# Hugin x Muninn zero-friction bash hook (set MUNINN_LEARN=off to pause)
_hugin_precmd() {
  local code=$?
  local last_cmd
  last_cmd=$(HISTTIMEFORMAT='' history 1 | sed 's/^[ ]*[0-9]*[ ]*//')
  [[ "${MUNINN_LEARN:-1}" == "off" || -z "$last_cmd" ]] && return
  if (( code != 0 )); then
    _hugin_fail_cmd="$last_cmd"
    _hugin_fail_cwd="$PWD"
    _hugin_fail_at=$SECONDS
  elif [[ -n "${_hugin_fail_cmd:-}" && "$_hugin_fail_cwd" == "$PWD" ]] && (( SECONDS - _hugin_fail_at <= 180 )); then
    (muninn shell-observe --failed "$_hugin_fail_cmd" --fixed "$last_cmd" >/dev/null 2>&1 &)
    _hugin_fail_cmd=""
  fi
}
PROMPT_COMMAND="_hugin_precmd${PROMPT_COMMAND:+;$PROMPT_COMMAND}"
"#,
        ),
        other => bail!("Unsupported shell `{other}`. Supported: zsh, bash"),
    }
}
