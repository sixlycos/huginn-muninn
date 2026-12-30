//! Project-scoped Codex integration. Never enter the recording or undo hooks.
use super::*;
use crate::memory::auto::turn;

fn id<'a>(payload: &'a Value, key: &str) -> Option<&'a str> {
    payload[key]
        .as_str()
        .filter(|s| !s.trim().is_empty() && s.len() <= 256)
}

pub(super) fn turn_key(payload: &Value) -> Option<String> {
    let key = serde_json::to_vec(&(id(payload, "session_id")?, id(payload, "turn_id")?)).ok()?;
    Some(blake3::hash(&key).to_hex()[..32].to_string())
}

pub(super) fn full_turn(payload: &Value, harness: HarnessKind) -> Option<String> {
    if harness == HarnessKind::Codex {
        return turn_key(payload);
    }
    let key = serde_json::to_vec(&(
        harness.as_str(),
        id(payload, "session_id")?,
        id(payload, "turn_id").or_else(|| id(payload, "prompt_id"))?,
    ))
    .ok()?;
    Some(blake3::hash(&key).to_hex()[..32].to_string())
}

pub(crate) fn invocation(path: &str) -> Option<String> {
    if !Path::new(path).is_absolute()
        || path.contains(['\'', '\u{2018}', '\u{2019}', '\u{201a}', '\u{201b}'])
        || path.contains(char::is_control)
    {
        return None;
    }
    #[cfg(windows)]
    let path = path.replace('\\', "/");
    let invoke = if cfg!(windows) { "& " } else { "" };
    Some(format!("{invoke}'{path}'"))
}

fn rewrite(cmd: &str, turn: &str) -> Option<Value> {
    let exe = std::env::current_exe().ok()?;
    let invoke = invocation(exe.to_str()?)?;
    let wrapped = format!("{invoke} run --focus --codex-turn {turn} -- {cmd}");
    Some(json!({"hookSpecificOutput":{
        "hookEventName":"PreToolUse", "permissionDecision":"allow",
        "updatedInput":{"command":wrapped}
    }}))
}

pub(crate) fn handle(payload: &Value, cwd: &Path, home: &Path) -> Value {
    dispatch(payload, cwd, home).unwrap_or_else(|| json!({}))
}

fn dispatch(payload: &Value, cwd: &Path, home: &Path) -> Option<Value> {
    let event = payload["hook_event_name"].as_str()?;
    let ev = normalize(HarnessKind::Codex, "", payload);
    if ev.harness != HarnessKind::Codex {
        return None;
    }
    let vault_root = muninn_vault::resolve_vault_root();
    if event == "PreToolUse" {
        let raw_targets = edit_paths(&ev, cwd);
        if let Some(vault_deny) = muninn_vault::hooks::evaluate_pre_tool_use(
            vault_root.as_deref(),
            cwd,
            &ev,
            &raw_targets,
        ) {
            return Some(vault_deny.format_pre_tool_response(HarnessKind::Codex));
        }
        if ev.tool_name == "Bash" {
            let verdict = evaluate_local_safety(&ev);
            if verdict.action == GateAction::Deny {
                return Some(verdict.format_pre_tool_response(HarnessKind::Codex));
            }
        }
    }
    if event == "SessionStart" {
        if let Some(root) = vault_root.as_deref() {
            if let Some(capsule) =
                muninn_vault::hooks::build_session_start_capsule(root, cwd, HarnessKind::Codex)
            {
                return Some(format_pre_invocation_context(
                    HarnessKind::Codex,
                    HookLifecycle::SessionStart,
                    Some(&capsule),
                ));
            }
        }
    }
    if event == "UserPromptSubmit" {
        if let Some(root) = vault_root.as_deref() {
            let sk = id(payload, "session_id").unwrap_or("codex-default");
            if let Some(hint) = muninn_vault::hooks::match_pre_invocation_topic(
                root,
                cwd,
                HarnessKind::Codex,
                sk,
                payload,
            ) {
                return Some(format_pre_invocation_context(
                    HarnessKind::Codex,
                    HookLifecycle::PreInvocation,
                    Some(&hint),
                ));
            }
        }
    }
    if std::env::var("MUNINN_CODEX").is_ok_and(|s| s.eq_ignore_ascii_case("off"))
        || ev.cwd.as_deref() != Some(cwd)
        || payload
            .get("tool_target_is_remote")
            .is_some_and(|v| v != false)
        || ev.is_interrupt
        || ev.error.is_some()
    {
        return None;
    }
    if event == "Stop" && advice::main_agent(payload) && payload["stop_hook_active"] != true {
        if let Some(root) = vault_root.as_deref() {
            let sk = id(payload, "session_id").unwrap_or("codex-default");
            if let Some(v_block) =
                muninn_vault::hooks::evaluate_stop_gate(root, cwd, HarnessKind::Codex, sk, payload)
            {
                return Some(v_block);
            }
        }
    }
    let repo = discover_git_repo(cwd).filter(|r| r.repo_top == cwd)?;
    let session = id(payload, "session_id")?;
    let key = turn_key(payload)?;
    let turn = key.as_str();
    match event {
        "PreToolUse" if ev.tool_name == "Bash" => {
            id(payload, "tool_use_id")?;
            let input = payload["tool_input"].as_object()?;
            let cmd = input.get("command")?.as_str()?;
            if input.len() != 1 {
                return None;
            }
            let mut output = if advice::main_agent(payload) && memory::codex_check(cmd, cwd) {
                rewrite(cmd, turn)
            } else {
                None
            };
            if let Some(hint) = turn::notice(&repo, home, session).or_else(|| {
                advice::diff_hint(&repo, home, &ev, turn, cmd, advice::main_agent(payload))
            }) {
                let value = output.get_or_insert_with(
                    || json!({"hookSpecificOutput":{"hookEventName":"PreToolUse"}}),
                );
                value["hookSpecificOutput"]["additionalContext"] = json!(hint);
            }
            output
        }
        "PostToolUse" if ev.tool_name == "apply_patch" => {
            id(payload, "tool_use_id")?;
            let input = payload["tool_input"].as_object()?;
            let patch = input.get("command")?.as_str()?.trim();
            if input.len() != 1
                || !patch.starts_with("*** Begin Patch")
                || !patch.ends_with("*** End Patch")
                || ev.tool_response.as_str()?.lines().next()? != "Exit code: 0"
            {
                return None;
            }
            let paths = edit_paths(&ev, &repo.repo_top);
            crate::autopilot::record_session_write_activity(
                &repo,
                home,
                crate::autopilot::AutopilotStorage::HomeState,
                session,
                &paths,
            );
            if queue(&repo, home, &paths, turn).is_err() {
                return Some(
                    json!({"systemMessage":"Huginn & Muninn · Could not schedule checks · muninn auto status"}),
                );
            }
            let rel: Vec<_> = paths
                .iter()
                .filter_map(|p| {
                    p.strip_prefix(&repo.repo_top)
                        .ok()?
                        .to_str()
                        .map(|s| s.replace('\\', "/"))
                })
                .collect();
            let rel: Vec<_> = rel.iter().map(String::as_str).collect();
            let note = advice::workflow_twins(&repo, home, turn, &paths, &ev)
                .or_else(|| advice::edit_hint(&repo, home, &ev, turn, &rel, None))?;
            Some(format_post_tool_context(ev.harness, Some(&note)))
        }
        "Stop" if advice::main_agent(payload) => {
            if payload["stop_hook_active"] != true {
                let has_explicit_auto = memory::auto::watched(&repo, home)
                    .ok()
                    .is_some_and(|w| !w.is_empty());
                if !has_explicit_auto {
                    if let Some(block_json) = crate::autopilot::evaluate_silent_stop_gate(
                        cwd,
                        home,
                        crate::autopilot::AutopilotStorage::HomeState,
                        HarnessKind::Codex,
                        payload,
                    ) {
                        return Some(block_json);
                    }
                }
            }
            turn::take(&repo, home, turn).map(|text| json!({"systemMessage":text}))
        }
        _ => None,
    }
}

fn queue(repo: &GitRepoPaths, home: &Path, paths: &[PathBuf], turn: &str) -> anyhow::Result<()> {
    let watched = memory::auto::watched(repo, home)?;
    if watched.is_empty() {
        return Ok(());
    }
    let mut paths = paths.to_vec();
    let total = paths.len();
    paths.retain(|p| {
        p.starts_with(&repo.repo_top) && watched.contains(&repo_relative_path(repo, p))
    });
    let files = eligibility::eligible(repo, paths);
    let relative: Vec<_> = files.iter().map(|p| repo_relative_path(repo, p)).collect();
    let targets: Vec<_> = relative.iter().map(String::as_str).collect();
    memory::auto::after_edit(repo, home, &targets, Some((turn, total)))?;
    Ok(())
}
