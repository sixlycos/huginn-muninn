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

pub(crate) fn after_edit(repo: &GitRepoPaths, home: &Path, paths: &[&str]) -> Result<Vec<String>> {
    if disabled() || !home.join("auto").is_dir() {
        return Ok(Vec::new());
    }
    let dir = directory(repo, home)?;
    if !dir.join("tests.json").is_file() {
        return Ok(Vec::new());
    }
    let (handled, queued) = edit(&dir, |rules| {
        let mut handled = Vec::new();
        let mut queued = false;
        for &source in paths {
            let Some(rule) = rules.get_mut(source) else {
                continue;
            };
            if matches!(rule.state, State::Trial | State::Paused) {
                continue;
            }
            let Ok(hash) = digest(&repo.repo_top, source) else {
                rule.state = State::Paused;
                continue;
            };
            handled.push(source.to_owned());
            if rule.source_hash != hash || rule.state == State::Unverified {
                rule.source_hash = hash;
                rule.state = State::Queued;
                queued = true;
            }
        }
        Ok((handled, queued))
    })?;
    if queued && launch(repo).is_err() {
        edit(&dir, |rules| {
            for rule in rules.values_mut().filter(|r| r.state == State::Queued) {
                rule.state = State::Failed("could not start worker".into());
            }
            Ok(())
        })?;
        bail!("Could not start auto test worker")
    }
    Ok(handled)
}

// Serialize Cargo within a worktree. The writer lock covers authorization and
// process creation, never compilation or tests. Revoke can always remove a rule.
pub(super) fn drain(repo: &GitRepoPaths, dir: &Path) -> Result<()> {
    if disabled() || !dir.join("tests.json").is_file() {
        return Ok(());
    }
    let worker = lockfile(dir, "worker.lock")?;
    if worker.try_lock().is_err() {
        return Ok(());
    }
    loop {
        let next = edit(dir, |rules| {
            let mut job = None;
            for (source, rule) in rules.iter_mut() {
                if rule.state != State::Queued {
                    continue;
                }
                if let Err(state) = current(repo, source, rule) {
                    rule.state = state;
                    continue;
                }
                match spawn_test(&repo.repo_top, rule) {
                    Ok(child) => {
                        job = Some((rule.command.clone(), child));
                        rule.state = State::Running;
                        break;
                    }
                    Err(_) => rule.state = State::Failed("could not launch Cargo".into()),
                }
            }
            if let Some((command, _)) = &job {
                for (source, rule) in rules.iter_mut() {
                    if rule.state == State::Queued && rule.command == *command {
                        rule.state = current(repo, source, rule).err().unwrap_or(State::Running);
                    }
                }
            } else {
                // A new enqueue after this point must be able to start its own worker.
                worker.unlock()?;
            }
            Ok(job)
        })?;
        let Some((command, child)) = next else {
            return Ok(());
        };
        let outcome = crate::runner::test_receipt(child);
        edit(dir, |rules| {
            for (source, rule) in rules.iter_mut() {
                if rule.state != State::Running || rule.command != command {
                    continue;
                }
                rule.state = if let Err(state) = current(repo, source, rule) {
                    state
                } else {
                    match &outcome {
                        Ok(count) => State::Passed(*count),
                        Err(err) => State::Failed(err.to_string()),
                    }
                };
            }
            Ok(())
        })?;
    }
}

pub(super) fn status(repo: &GitRepoPaths, dir: &Path) -> Result<()> {
    let rules = load(dir)?;
    if rules.is_empty() {
        println!("No trials or approvals. Discover tests with muninn auto list.");
    }
    if disabled() {
        println!("Automatic runs disabled by MUNINN_AUTO=off");
    }
    for (source, rule) in rules {
        let label = match &rule.state {
            State::Trial => "trial passed, not enabled".into(),
            State::Watching => "enabled, waiting for edit".into(),
            State::Queued => "queued".into(),
            State::Running => "running".into(),
            State::Unverified => "unverified, waiting for edit".into(),
            State::Passed(n) => format!("{n} passed"),
            State::Failed(msg) => format!("failed: {msg}"),
            State::Paused => "paused, run a fresh trial".into(),
        };
        let changed = if current(repo, &source, &rule).is_ok() {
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
    if disabled() || !home.join("auto").is_dir() {
        return None;
    }
    let rules = load(&directory(repo, home).ok()?).ok()?;
    rules.iter().find_map(|(path, rule)| {
        if !learned::source_path(path) || !learned::source_path(&rule.test) {
            return None;
        }
        match rule.state {
            State::Failed(_) => Some(format!(
                "[auto test failed] {path} -> {} | muninn auto status",
                rule.test
            )),
            State::Paused => Some(format!(
                "[auto test paused] {path} | muninn auto try {path}"
            )),
            _ => None,
        }
    })
}
