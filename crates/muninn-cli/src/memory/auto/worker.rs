use super::activity::Outcome;
use super::*;

fn disabled() -> bool {
    std::env::var("MUNINN_AUTO").is_ok_and(|s| s.eq_ignore_ascii_case("off"))
}

#[cfg(windows)]
fn launch(repo: &GitRepoPaths) -> Result<()> {
    // Redirecting stdio alone leaves the original hook pipes inherited on Windows.
    let exe = std::env::current_exe()?;
    let _worker = winsafe::CreateProcess(
        Some(exe.to_str().context("invalid executable path")?),
        Some("muninn auto --drain"),
        None,
        None,
        false,
        winsafe::co::CREATE::NO_WINDOW,
        &[],
        Some(repo.repo_top.to_str().context("invalid worktree path")?),
        &mut winsafe::STARTUPINFO::default(),
    )?;
    Ok(())
}

#[cfg(not(windows))]
fn launch(repo: &GitRepoPaths) -> Result<()> {
    Command::new(std::env::current_exe()?)
        .current_dir(&repo.repo_top)
        .args(["auto", "--drain"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(())
}

// Filter by the approval list before opening any file mentioned in a Codex
// patch. The enqueue operation below checks the rules again under lock.
pub(crate) fn watched(
    repo: &GitRepoPaths,
    home: &Path,
) -> Result<std::collections::HashSet<String>> {
    if disabled() || !home.join(AUTO_DIR).is_dir() {
        return Ok(Default::default());
    }
    let rules = load(&directory(repo, home)?)?.rules;
    Ok(rules
        .into_iter()
        .filter(|(_, r)| !matches!(r.state, State::Trial | State::Paused))
        .map(|(source, _)| source)
        .collect())
}

pub(crate) fn after_edit(
    repo: &GitRepoPaths,
    home: &Path,
    paths: &[&str],
    codex: Option<(&str, usize)>,
) -> Result<Vec<String>> {
    if disabled() || !home.join(AUTO_DIR).is_dir() {
        return Ok(Vec::new());
    }
    let dir = directory(repo, home)?;
    if !dir.join("tests.json").is_file() {
        return Ok(Vec::new());
    }
    let (handled, queued) = edit(&dir, |rules| {
        let mut handled = Vec::new();
        let mut queued = false;
        let now = chrono::Utc::now().timestamp_millis();
        // An observed edit outside the watched group makes an undo inconclusive.
        let group = paths
            .first()
            .filter(|_| codex.is_none_or(|(_, total)| total == paths.len()))
            .and_then(|p| rules.get(*p))
            .filter(|first| {
                paths.iter().all(|p| {
                    rules.get(*p).is_some_and(|r| {
                        !matches!(r.state, State::Trial | State::Paused)
                            && r.command == first.command
                    })
                })
            })
            .map(|first| first.command.clone());
        for rule in rules.values_mut() {
            if group.as_ref() != Some(&rule.command) {
                if let Some(last) = &mut rule.receipt {
                    last.passed = None;
                }
            }
        }
        for &source in paths {
            let Some(rule) = rules.get_mut(source) else {
                continue;
            };
            if matches!(rule.state, State::Trial | State::Paused) {
                continue;
            }
            let Ok(hash) = digest(&repo.repo_top, source) else {
                rule.pending_turn = codex.map(|(id, _)| id.to_owned());
                rule.state = State::Paused;
                continue;
            };
            handled.push(source.to_owned());
            if rule.source_hash != hash || rule.state == State::Unverified {
                if rule.state != State::Queued {
                    rule.pending_changes = 0;
                    rule.pending_turn = codex.map(|(id, _)| id.to_owned());
                } else if rule.pending_turn.as_deref() != codex.map(|(id, _)| id) {
                    // Coalesced edits from different turns have no single owner.
                    rule.pending_turn = None;
                }
                if rule.source_hash != hash {
                    rule.pending_changes = rule.pending_changes.saturating_add(1);
                }
                rule.source_hash = hash;
                rule.state = State::Queued;
                rule.queued_at_ms = now;
                queued = true;
            }
        }
        if queued {
            let worker = lockfile(&dir, "worker.lock")?;
            match worker.try_lock() {
                Ok(()) => (),
                Err(std::fs::TryLockError::WouldBlock) => queued = false,
                Err(std::fs::TryLockError::Error(e)) => return Err(e.into()),
            }
        }
        Ok((handled, queued))
    })?;
    if queued && launch(repo).is_err() {
        edit(&dir, |rules| {
            for rule in rules.values_mut().filter(|r| r.state == State::Queued) {
                rule.receipt = None;
                rule.state = State::Failed(Failure::Worker);
            }
            Ok(())
        })?;
        bail!("Could not start auto test worker")
    }
    Ok(handled)
}

// Only the background worker sleeps. All sources sharing a command share its deadline.
const QUIET_MS: i64 = 500;

fn next_command(rules: &Rules, now: i64) -> Option<(&str, u64)> {
    let mut deadlines = BTreeMap::new();
    for rule in rules.values().filter(|r| r.state == State::Queued) {
        let age = now.saturating_sub(rule.queued_at_ms);
        let delay = if (0..QUIET_MS).contains(&age) {
            (QUIET_MS - age) as u64
        } else {
            0
        };
        let group = deadlines.entry(rule.command.as_str()).or_insert(0);
        *group = (*group).max(delay);
    }
    deadlines.into_iter().min_by_key(|(_, delay)| *delay)
}

// A shared test depends on all approved sources for that command, including
// siblings whose edit event may not have arrived yet. Never infer authority here.
fn snapshot(repo: &GitRepoPaths, rules: &Rules, command: &str) -> Option<String> {
    let mut hash = blake3::Hasher::new();
    hash.update(read_head_and_branch(repo).0?.as_bytes());
    for (source, rule) in rules {
        if rule.command == command && !matches!(rule.state, State::Trial | State::Paused) {
            if !learned::source_path(source) {
                return None;
            }
            let bytes = digest(&repo.repo_top, source).ok()?;
            hash.update(&serde_json::to_vec(&(source, &rule.inputs, bytes)).ok()?);
        }
    }
    Some(hash.finalize().to_hex().to_string())
}

enum Next {
    Idle,
    Wait(u64),
    Again,
    Run(String, String, Child),
}

fn start(repo: &GitRepoPaths, ledger: &mut Ledger) -> Next {
    let rules = &mut ledger.rules;
    let Some((command, delay)) = next_command(rules, chrono::Utc::now().timestamp_millis()) else {
        return Next::Idle;
    };
    if delay > 0 {
        return Next::Wait(delay);
    }
    let command = command.to_owned();
    for (source, rule) in rules.iter_mut() {
        if rule.command == command && rule.state == State::Queued {
            if let Err(state) = current(repo, source, rule) {
                rule.state = state;
                rule.receipt = None;
            }
        }
    }
    let queued = |r: &Rule| r.command == command && r.state == State::Queued;
    let Some(first) = rules.values().find(|r| queued(r)) else {
        return Next::Again;
    };
    let Some(key) = snapshot(repo, rules, &command) else {
        for rule in rules.values_mut().filter(|r| queued(r)) {
            rule.state = State::Unverified;
            rule.receipt = None;
        }
        return Next::Again;
    };
    // Only an undo before a new run starts can restore the previous success.
    let changes = rules
        .values()
        .filter(|r| queued(r))
        .fold(0u64, |sum, r| sum.saturating_add(r.pending_changes));
    let turn = first.pending_turn.clone().filter(|id| {
        rules
            .values()
            .filter(|r| queued(r))
            .all(|r| r.pending_turn.as_ref() == Some(id))
    });
    if let Some(count) = rules.values().filter(|r| queued(r)).find_map(|r| {
        r.receipt
            .as_ref()
            .filter(|last| last.snapshot == key)?
            .passed
    }) {
        for rule in rules.values_mut().filter(|r| queued(r)) {
            rule.state = State::Reused(count);
            rule.pending_turn = None;
            rule.receipt = Some(Receipt {
                snapshot: key.clone(),
                passed: Some(count),
            });
        }
        activity::record(&mut ledger.history, command, changes, Outcome::Reused, turn);
        return Next::Again;
    }
    let child = spawn_test(&repo.repo_top, first);
    for rule in rules.values_mut().filter(|r| r.command == command) {
        rule.receipt = None;
        if rule.state == State::Queued {
            rule.state = if child.is_ok() {
                rule.pending_turn = None;
                State::Running
            } else {
                State::Failed(Failure::Launch)
            };
        } else if matches!(
            rule.state,
            State::Passed(_) | State::Reused(_) | State::Failed(_)
        ) {
            rule.state = State::Unverified;
        }
    }
    match child {
        Ok(child) => {
            activity::record(
                &mut ledger.history,
                command.clone(),
                changes,
                Outcome::Started,
                turn,
            );
            Next::Run(command, key, child)
        }
        Err(_) => Next::Again,
    }
}

// Serialize Cargo within a worktree. Keep both the quiet period and Cargo
// outside the writer lock so a new edit or revoke always gets through.
pub(super) fn drain(repo: &GitRepoPaths, dir: &Path) -> Result<()> {
    if disabled() || !dir.join("tests.json").is_file() {
        return Ok(());
    }
    let worker = lockfile(dir, "worker.lock")?;
    if worker.try_lock().is_err() {
        return Ok(());
    }
    loop {
        let next = update(dir, |ledger| {
            let action = start(repo, ledger);
            if matches!(action, Next::Idle) {
                // A later enqueue must be able to start its own worker.
                worker.unlock()?;
            }
            Ok(action)
        })?;
        let (command, key, child) = match next {
            Next::Idle => return Ok(()),
            Next::Again => continue,
            Next::Wait(ms) => {
                std::thread::sleep(std::time::Duration::from_millis(ms));
                continue;
            }
            Next::Run(command, key, child) => (command, key, child),
        };
        let outcome = crate::runner::test_receipt(child);
        update(dir, |ledger| {
            let rules = &mut ledger.rules;
            let superseded = rules
                .values()
                .any(|r| r.command == command && r.state == State::Queued)
                || snapshot(repo, rules, &command).as_ref() != Some(&key);
            let mut result = if rules
                .values()
                .any(|r| r.command == command && matches!(r.state, State::Running | State::Queued))
            {
                Outcome::Superseded
            } else {
                Outcome::Revoked
            };
            for (source, rule) in rules.iter_mut() {
                if rule.state != State::Running || rule.command != command {
                    continue;
                }
                rule.state = if let Err(state) = current(repo, source, rule) {
                    state
                } else if superseded {
                    State::Unverified
                } else {
                    rule.receipt = Some(Receipt {
                        snapshot: key.clone(),
                        passed: outcome.as_ref().ok().copied(),
                    });
                    match &outcome {
                        Ok(count) => {
                            result = Outcome::Passed;
                            State::Passed(*count)
                        }
                        Err(_) => {
                            result = Outcome::Failed;
                            State::Failed(Failure::Check)
                        }
                    }
                };
            }
            activity::finish(&mut ledger.history, &command, result, outcome.ok());
            Ok(())
        })?;
    }
}

// Cache only for this read. A shared suite can have dozens of approved sources.
pub(super) fn stale_results<'a>(
    repo: &'a GitRepoPaths,
    rules: &'a Rules,
) -> impl FnMut(&Rule) -> bool + 'a {
    let mut snapshots = BTreeMap::new();
    move |rule| {
        rules
            .values()
            .any(|r| r.command == rule.command && r.state == State::Queued)
            || rule.receipt.as_ref().is_some_and(|last| {
                snapshots
                    .entry(rule.command.clone())
                    .or_insert_with(|| snapshot(repo, rules, &rule.command))
                    .as_ref()
                    != Some(&last.snapshot)
            })
    }
}

pub(super) fn status(repo: &GitRepoPaths, dir: &Path) -> Result<()> {
    let rules = load(dir)?.rules;
    if rules.is_empty() {
        println!("No trials or approvals. Discover tests with muninn auto list.");
    }
    if disabled() {
        println!("Automatic runs disabled by MUNINN_AUTO=off");
    }
    let mut stale = stale_results(repo, &rules);
    for (source, rule) in &rules {
        let check = current(repo, source, rule);
        let label = match &rule.state {
            State::Passed(_) | State::Reused(_) | State::Failed(_)
                if check.is_err() || stale(rule) =>
            {
                "unverified, previous result expired".into()
            }
            State::Trial => "trial passed, not enabled".into(),
            State::Watching => "enabled, waiting for edit".into(),
            State::Queued => "queued".into(),
            State::Running => "running".into(),
            State::Unverified => "unverified, waiting for edit".into(),
            State::Passed(n) => format!("{n} passed"),
            State::Reused(n) => format!("{n} passed (reused)"),
            State::Failed(Failure::Check) => "failed: test did not confirm a pass".into(),
            State::Failed(Failure::Launch) => "failed: could not launch Cargo".into(),
            State::Failed(Failure::Worker) => "failed: could not start worker".into(),
            State::Paused => "paused, run a fresh trial".into(),
        };
        let changed = if check.is_ok() {
            ""
        } else {
            " (inputs changed)"
        };
        println!(
            "{source} -> {} | {label}{changed}\n  muninn auto revoke {source}",
            rule.command
        );
    }
    Ok(())
}

pub(crate) fn warning(repo: &GitRepoPaths, home: &Path) -> Option<String> {
    next_warning(repo, home, |_, _| true)
}

pub(super) fn next_warning(
    repo: &GitRepoPaths,
    home: &Path,
    mut fresh: impl FnMut(&str, i64) -> bool,
) -> Option<String> {
    if disabled() || !home.join(AUTO_DIR).is_dir() {
        return None;
    }
    let rules = load(&directory(repo, home).ok()?).ok()?.rules;
    let mut stale = stale_results(repo, &rules);
    rules.iter().find_map(|(path, rule)| {
        if !learned::source_path(path) || !learned::source_path(&rule.test) {
            return None;
        }
        let hint = match rule.state {
            State::Failed(_) if current(repo, path, rule).is_ok() && !stale(rule) => Some(format!(
                "[auto test failed] {path} -> {} | muninn auto status",
                rule.test
            )),
            State::Paused => Some(format!(
                "[auto test paused] {path} | muninn auto try {path}"
            )),
            _ => None,
        }?;
        fresh(&hint, rule.queued_at_ms).then_some(hint)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approval_read_during_transition() {
        use std::sync::mpsc;
        use std::time::Duration;

        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let path = dir.join("tests.json");
        let writer = lockfile(dir, "writer.lock").unwrap();
        writer.lock().unwrap();
        store::publish(
            &path,
            br#"{"a.rs":{"command":"a","test":"a","inputs":"","source_hash":"","state":"queued"}}"#,
        )
        .unwrap();
        std::thread::scope(|scope| {
            let (send, recv) = mpsc::channel();
            scope.spawn(move || send.send(load(dir).unwrap().rules.len()).unwrap());
            let early = recv.recv_timeout(Duration::from_millis(100));
            store::publish(&path, &serde_json::to_vec(&Ledger::default()).unwrap()).unwrap();
            writer.unlock().unwrap();
            assert_eq!(early, Err(mpsc::RecvTimeoutError::Timeout));
            assert_eq!(recv.recv().unwrap(), 0);
        });
    }

    #[test]
    fn latest_edit_delays_only_its_command_and_legacy_queues_are_ready() {
        let mut rules: Rules = serde_json::from_value(serde_json::json!({
            "a.rs": {"command":"shared","test":"a","inputs":"","source_hash":"","state":"queued"},
            "b.rs": {"command":"shared","test":"a","inputs":"","source_hash":"","state":"queued","queued_at_ms":950},
            "c.rs": {"command":"other","test":"c","inputs":"","source_hash":"","state":"queued"}
        })).unwrap();
        assert_eq!(next_command(&rules, 1000), Some(("other", 0)));
        rules.remove("c.rs");
        assert_eq!(next_command(&rules, 1000), Some(("shared", 450)));
        assert_eq!(next_command(&rules, 1450), Some(("shared", 0)));
        rules.remove("b.rs");
        assert_eq!(next_command(&rules, 1000), Some(("shared", 0)));
    }
}
