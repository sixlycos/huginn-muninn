use std::collections::VecDeque;
use std::io::{self, Read};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::Instant;

use anyhow::{ensure, Context, Result};
use serde::Serialize;

use crate::diagnostic::{Issue, Report, Scan};

mod lines;
use lines::Lines;

const MAX_COMMANDS: usize = 16;
const MAX_LIMIT: usize = 65_536;
const USAGE: &str =
    "muninn run [--flow] [--focus] [--jobs N] [--limit N] [--json | --receipt] [--] PROGRAM [ARG...] [::: PROGRAM ...]";

#[derive(Serialize)]
pub(crate) struct Outcome {
    pub index: usize,
    pub exit: i32,
    pub elapsed_ms: u128,
    pub bytes: usize,
    pub truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_lines: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub visible_lines: Option<usize>,
    pub stdout: String,
    pub stderr: String,
    #[serde(skip)]
    pub issue: Option<Issue>,
    #[serde(skip)]
    pub check: Option<crate::memory::Check>,
    #[serde(skip)]
    pub(crate) history_hint: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub inconclusive: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub incomplete: bool,
}

impl Outcome {
    pub(crate) fn add_hint(&mut self, hint: &str, limit: usize) {
        if self.stdout.len() + self.stderr.len() + 1 + hint.len() <= limit {
            let body = if !self.stderr.is_empty() {
                &mut self.stderr
            } else {
                &mut self.stdout
            };
            body.push('\n');
            body.push_str(hint);
            self.history_hint = true;
        }
    }
}

// Each pipe can borrow the other's unused budget once both reach EOF.
struct Capture {
    bytes: usize,
    lines: Option<usize>,
    head: String,
    tail: VecDeque<u8>,
    report: Report,
}

impl Capture {
    fn drain(mut pipe: impl Read, limit: usize, scan: bool, count: bool) -> io::Result<Self> {
        let mut lines = count.then(Lines::default);
        let mut scanner = Scan::default();
        let mut head = Vec::new();
        let mut tail = VecDeque::new();
        let mut bytes = 0;
        let mut buf = [0; 8192];
        loop {
            let n = match pipe.read(&mut buf) {
                Ok(0) => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                other => other?,
            };
            bytes += n;
            if let Some(lines) = &mut lines {
                lines.push(&buf[..n]);
            }
            if scan {
                scanner.push(&buf[..n]);
            }
            head.extend_from_slice(&buf[..n.min(limit - head.len())]);
            let chunk = &buf[n.saturating_sub(limit)..n];
            tail.drain(..(tail.len() + chunk.len()).saturating_sub(limit));
            tail.extend(chunk);
        }
        let head = String::from_utf8_lossy(&head).into_owned();
        Ok(Self {
            bytes,
            lines: lines.and_then(Lines::finish),
            head,
            tail,
            report: scanner.finish(),
        })
    }

    fn preview(mut self, budget: usize) -> (String, bool, Option<usize>) {
        let head = self.head;
        if self.bytes <= budget && head.len() <= budget {
            return (head, false, self.lines);
        }
        let marker = "…";
        if budget < marker.len() {
            return (String::new(), true, self.lines.map(|_| 0));
        }
        let keep = budget - marker.len();
        let bytes = self.tail.make_contiguous();
        let tail = String::from_utf8_lossy(bytes);
        let left = head.floor_char_boundary(keep / 2);
        let right = tail.ceil_char_boundary(tail.len() - keep.div_ceil(2));
        let (first, last) = (&head[..left], &tail[right..]);
        let visible = self.lines.map(|_| lines::visible(first, last, bytes));
        (format!("{first}{marker}{last}"), true, visible)
    }
}

fn compact(text: &str, limit: usize) -> String {
    if text.is_empty() || limit == 0 {
        return String::new();
    }
    let clean = muninn_recorder::signals::scrub_secrets(text);
    if clean.len() <= limit {
        return clean;
    }
    if limit < 3 {
        return String::new();
    }
    format!("{}…", &clean[..clean.floor_char_boundary(limit - 3)])
}

fn focused(out: &Report, err: &Report, exit: i32, limit: usize) -> Option<(String, String)> {
    if exit != 0
        || out.error_count() + err.error_count() > 0
        || out.has_test_failure()
        || err.has_test_failure()
    {
        let rank = |r: &Report| {
            (
                r.has_rust_location(),
                r.error_count(),
                r.has_test_failure(),
                r.has_assertion(),
            )
        };
        let err_message = err.highlight();
        let from_stdout = rank(out) > rank(err) || err_message.is_none();
        let (message, selected, other) = if from_stdout {
            (out.highlight(), out, err)
        } else {
            (err_message, err, out)
        };
        let Some(message) = message else {
            // An unrecognized or incomplete assertion must not expose its raw preview.
            return (out.has_assertion() || err.has_assertion()).then(Default::default);
        };
        let mut compacted = compact(&message, limit);
        if compacted == message {
            if let Some(pair) = selected
                .assertion_pair(other)
                .filter(|pair| compacted.len() + 2 + pair.len() <= limit)
            {
                compacted.push_str("  ");
                compacted.push_str(&pair);
            }
        }
        return Some(if from_stdout {
            (compacted, String::new())
        } else {
            (String::new(), compacted)
        });
    }
    let stdout = out.summary();
    let stderr = err.summary();
    let share = stdout
        .len()
        .min((limit / 2).max(limit.saturating_sub(stderr.len())));
    Some((compact(&stdout, share), compact(&stderr, limit - share)))
}

/// Only fixed CLI entry points are valid here. Pass the worktree separately
/// so even a path with spaces never needs command-line quoting.
pub(crate) enum BackgroundTask {
    Kernel,
    AutoDrain,
}

impl BackgroundTask {
    pub(crate) fn spawn(self, worktree: &std::path::Path) -> Result<()> {
        let exe = std::env::current_exe()?;
        let args = match self {
            Self::Kernel => ["kernel", "--serve"],
            Self::AutoDrain => ["auto", "--drain"],
        };

        #[cfg(windows)]
        // Redirecting stdio alone can leave other copies of the parent's pipe
        // handles open until the worker exits. Disable inheritance entirely.
        let _worker = winsafe::CreateProcess(
            Some(exe.to_str().context("invalid executable path")?),
            Some(&format!("muninn {} {}", args[0], args[1])),
            None,
            None,
            false,
            winsafe::co::CREATE::NO_WINDOW,
            &[],
            Some(worktree.to_str().context("invalid worktree path")?),
            &mut winsafe::STARTUPINFO::default(),
        )?;

        #[cfg(not(windows))]
        Command::new(exe)
            .current_dir(worktree)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        Ok(())
    }
}

fn launch(
    program: impl AsRef<std::ffi::OsStr>,
    argv: &[String],
) -> io::Result<std::process::Child> {
    Command::new(program)
        .args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
}

#[cfg(windows)]
fn package_shim(argv: &[String]) -> Option<std::path::PathBuf> {
    if !matches!(argv[0].as_str(), "npm" | "pnpm" | "yarn")
        || !argv[1..].iter().all(|arg| {
            !arg.is_empty()
                && arg
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_./:@=".contains(&c))
        })
    {
        return None;
    }
    let name = format!("{}.cmd", argv[0]);
    std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|dir| dir.is_absolute() && !dir.to_string_lossy().contains(['%', '!']))
        .map(|dir| dir.join(&name))
        .find(|path| path.is_file())
}

fn collect(
    mut child: std::process::Child,
    limit: usize,
    scan: bool,
    count: bool,
) -> io::Result<(i32, usize, Capture, Capture)> {
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let (out, err) = thread::scope(|scope| {
        let out = scope.spawn(|| Capture::drain(stdout, limit, scan, count));
        let err = Capture::drain(stderr, limit, scan, count);
        (out.join().expect("stdout reader panicked"), err)
    });
    let exit = child.wait()?.code().unwrap_or(1);
    let (out, err) = (out?, err?);
    Ok((exit, out.bytes + err.bytes, out, err))
}

/// Only recognized, nonempty Cargo test results can authorize later runs.
pub(crate) fn test_receipt(child: std::process::Child) -> Result<usize> {
    let (exit, _, out, err) = collect(child, 0, true, false)?;
    if exit != 0 || out.report.contradicts_success() || err.report.contradicts_success() {
        let reason = if out.report.error_count() + err.report.error_count() > 0 {
            "compiler reported errors"
        } else if out.report.has_test_failure() || err.report.has_test_failure() {
            "Rust test failed"
        } else {
            "no confirmed Rust test pass"
        };
        anyhow::bail!("exit {exit}, {reason}");
    }
    out.report.rust_passed().context("no passing Rust tests")
}

fn run_one(index: usize, argv: &[String], limit: usize, focus: bool) -> Result<Outcome> {
    let start = Instant::now();
    let check = crate::memory::start_run(argv);
    let scan = focus || check.is_some();
    let count = !focus && lines::git(&argv[0]);
    let child = launch(&argv[0], argv);
    #[cfg(windows)]
    let child = child.or_else(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            if let Some(path) = package_shim(argv) {
                return launch(path, argv);
            }
        }
        Err(error)
    });
    let (exit, bytes, out, err) = match child {
        Ok(child) => collect(child, limit, scan, count)?,
        Err(e) => (
            127,
            0,
            Capture::drain(io::empty(), limit, false, false)?,
            Capture::drain(format!("spawn: {e}").as_bytes(), limit, false, false)?,
        ),
    };
    let incomplete = muninn_recorder::signals::is_incomplete_verify(
        &argv[0],
        argv.get(1).map_or("", String::as_str),
        exit,
    );
    let inconclusive =
        exit == 0 && (out.report.contradicts_success() || err.report.contradicts_success());
    let issue = if out.report.error_count() + err.report.error_count() == 1 {
        out.report
            .single_issue()
            .or_else(|| err.report.single_issue())
            .cloned()
    } else {
        None
    };
    let selected = (focus && !incomplete)
        .then(|| focused(&out.report, &err.report, exit, limit))
        .flatten();
    let total_lines = out.lines.zip(err.lines).map(|(a, b)| a + b);
    let (stdout, stderr, truncated, visible_lines) = if let Some((stdout, stderr)) = selected {
        let omitted = out.bytes != stdout.len()
            || err.bytes != stderr.len()
            || out.head != stdout
            || err.head != stderr;
        (stdout, stderr, omitted, None)
    } else {
        let out_budget = out
            .head
            .len()
            .min((limit / 2).max(limit.saturating_sub(err.head.len())));
        let (stdout, cut_out, out_lines) = out.preview(out_budget);
        let (stderr, cut_err, err_lines) = err.preview(limit - out_budget);
        (
            stdout,
            stderr,
            cut_out || cut_err,
            out_lines.zip(err_lines).map(|(a, b)| a + b),
        )
    };
    Ok(Outcome {
        index,
        exit,
        elapsed_ms: start.elapsed().as_millis(),
        bytes,
        truncated,
        total_lines,
        visible_lines,
        stdout,
        stderr,
        issue,
        check,
        history_hint: false,
        inconclusive,
        incomplete,
    })
}

fn validate(commands: &[&[String]], jobs: usize, limit: usize) -> Result<()> {
    ensure!(
        (1..=MAX_COMMANDS).contains(&jobs),
        "--jobs must be in 1..={MAX_COMMANDS}"
    );
    ensure!(
        (1..=MAX_LIMIT).contains(&limit),
        "--limit must be in 1..={MAX_LIMIT}"
    );
    ensure!(
        (1..=MAX_COMMANDS).contains(&commands.len()),
        "expected 1..={MAX_COMMANDS} commands"
    );
    for argv in commands {
        ensure!(
            argv.first().is_some_and(|p| !p.trim().is_empty()),
            "empty command: {USAGE}"
        );
    }
    Ok(())
}

pub(crate) fn execute(
    commands: &[&[String]],
    jobs: usize,
    limit: usize,
    focus: bool,
) -> Result<Vec<Outcome>> {
    if jobs == 1 || commands.len() == 1 {
        return commands
            .iter()
            .enumerate()
            .map(|(i, cmd)| run_one(i + 1, cmd, limit, focus))
            .collect();
    }
    let next = AtomicUsize::new(0);
    let (tx, rx) = mpsc::channel();
    thread::scope(|scope| {
        for _ in 0..jobs.min(commands.len()) {
            scope.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(cmd) = commands.get(i) else { break };
                tx.send(run_one(i + 1, cmd, limit, focus))
                    .expect("result receiver alive");
            });
        }
    });
    drop(tx);
    let mut results = rx.into_iter().collect::<Result<Vec<_>>>()?;
    results.sort_unstable_by_key(|r| r.index);
    Ok(results)
}

fn receipt(results: &[Outcome], total: usize) -> String {
    let failed = results
        .iter()
        .filter(|r| r.exit != 0 && !r.incomplete)
        .count();
    let incomplete = results.iter().filter(|r| r.incomplete).count();
    let uncertain = results.iter().filter(|r| r.inconclusive).count();
    let hints = results.iter().filter(|r| r.history_hint).count();
    let mut parts = vec![format!(
        "{} succeeded",
        results.len() - failed - uncertain - incomplete
    )];
    for (count, label) in [
        (failed, "failed"),
        (incomplete, "incomplete"),
        (uncertain, "inconclusive"),
        (total - results.len(), "skipped"),
        (
            hints,
            if hints == 1 {
                "history hint shown"
            } else {
                "history hints shown"
            },
        ),
    ] {
        if count != 0 {
            parts.push(format!("{count} {label}"));
        }
    }
    format!("Huginn & Muninn | {}", parts.join(", "))
}

pub(crate) fn run(args: &[String]) -> Result<i32> {
    let mut jobs = 4;
    let mut limit = None;
    let mut focus = false;
    let mut flow = false;
    let mut json = false;
    let mut show_receipt = false;
    let mut codex_turn = None;
    let mut rest = args.iter();
    while let Some(flag) = rest.as_slice().first() {
        match flag.as_str() {
            "--codex-turn" => {
                rest.next();
                let id = rest.next().context(USAGE)?;
                ensure!(
                    codex_turn.is_none()
                        && id.len() == 32
                        && id.bytes().all(|b| b.is_ascii_hexdigit()),
                    "{USAGE}"
                );
                codex_turn = Some(id);
            }
            "--jobs" | "--limit" => {
                let is_jobs = flag == "--jobs";
                rest.next();
                let value = rest.next().context(USAGE)?.parse().context(USAGE)?;
                if is_jobs {
                    jobs = value;
                } else {
                    limit = Some(value);
                }
            }
            "--focus" | "--flow" | "--json" | "--receipt" => {
                focus |= flag == "--focus";
                flow |= flag == "--flow";
                json |= flag == "--json";
                show_receipt |= flag == "--receipt";
                rest.next();
            }
            "--" => {
                rest.next();
                break;
            }
            "-h" | "--help" => {
                println!(
                    "{USAGE}
Up to 16 commands, 4 workers by default. No stdin or timeout.
Separate independent commands with :::. With --flow, :then: starts the next group
only if the current group passes. Later commands are reported as skipped on failure.
--focus summarizes checks and prioritizes diagnostics (384 bytes instead of 2048).
With --flow --focus an inconclusive check (e.g. zero tests) stops the flow with exit 3.
--limit 1..65536 sets the UTF-8 budget per command, shared by stdout and stderr.
--receipt enables --focus and adds one line with command outcomes and history hints.
--json includes original byte counts, elapsed time and truncation flags.
Git previews count complete visible lines / total lines when known.
A missing match in truncated output does not prove absence."
                );
                return Ok(0);
            }
            _ => {
                ensure!(!flag.starts_with('-'), "{USAGE}");
                break;
            }
        }
    }
    ensure!(!json || !show_receipt, "choose either --receipt or --json");
    focus |= show_receipt;
    let limit = limit.unwrap_or(if focus { 384 } else { 2048 });
    let mut commands = Vec::new();
    let mut ends = Vec::new();
    for group in rest.as_slice().split(|arg| flow && arg == ":then:") {
        commands.extend(group.split(|arg| arg == ":::"));
        ends.push(commands.len());
    }
    validate(&commands, jobs, limit)?;
    let codex = if let Some(turn) = codex_turn {
        let cwd = std::env::current_dir()?;
        let repo = muninn_recorder::git_store::discover_git_repo(&cwd)
            .filter(|r| r.repo_top == cwd)
            .context("Codex check requires a Git root")?;
        ensure!(
            focus
                && !flow
                && !json
                && !show_receipt
                && commands.len() == 1
                && !commands[0].iter().any(|s| s.contains(char::is_whitespace))
                && crate::memory::codex_check(&commands[0].join(" "), &cwd),
            "Expected a single recognized Codex check"
        );
        let candidate = crate::hook::advice::regression::questions::inspect(
            &repo,
            &muninn_protocol::resolve_muninn_home(),
            turn,
            &commands[0].join(" "),
        );
        Some((repo, turn, candidate))
    } else {
        None
    };
    let start = Instant::now();
    let mut results = Vec::with_capacity(commands.len());
    let witness = format!(
        "run:{}:{}",
        std::process::id(),
        chrono::Utc::now().timestamp_micros()
    );
    let mut exit = 0;
    for end in ends {
        let offset = results.len();
        let mut group = execute(&commands[offset..end], jobs, limit, focus)?;
        for row in &mut group {
            row.index += offset;
        }
        exit = group
            .iter()
            .find(|r| r.exit != 0 && !r.incomplete)
            .or_else(|| group.iter().find(|r| r.incomplete))
            .map_or(0, |r| r.exit);
        if exit == 0 && flow && focus && group.iter().any(|r| r.inconclusive) {
            exit = 3;
        }
        crate::memory::observe_batch(&witness, &mut group, focus.then_some(limit));
        results.append(&mut group);
        if exit != 0 {
            break;
        }
    }
    if let Some((repo, turn, candidate)) = codex {
        let row = &results[0];
        // Receipt storage may be read-only in the host sandbox.
        let _ = crate::memory::auto::turn::focused(
            &repo,
            &muninn_protocol::resolve_muninn_home(),
            turn,
            commands[0],
            row,
        );
        if row.exit == 0 && !row.inconclusive {
            if let Some(before) = candidate.filter(|_| !row.incomplete) {
                let home = muninn_protocol::resolve_muninn_home();
                let after = crate::hook::advice::regression::questions::inspect(
                    &repo,
                    &home,
                    turn,
                    &commands[0].join(" "),
                );
                if after.as_ref() == Some(&before) {
                    if let Some(note) = before.deliver(&repo, &home, turn, true) {
                        println!("{note}");
                    }
                }
            }
            return Ok(exit);
        }
    }
    if json {
        let mut report =
            serde_json::json!({"elapsed_ms":start.elapsed().as_millis(), "results":results});
        if flow {
            report["skipped"] = (results.len() + 1..=commands.len())
                .collect::<Vec<_>>()
                .into();
        }
        println!("{report}");
    } else {
        for r in &results {
            if focus {
                let note = if r.incomplete {
                    " incomplete"
                } else if r.inconclusive {
                    " inconclusive"
                } else if r.truncated {
                    " summary"
                } else {
                    ""
                };
                println!("[{}] exit={}{note}", r.index, r.exit);
                for part in [&r.stdout, &r.stderr].into_iter().filter(|s| !s.is_empty()) {
                    println!("{}", part.trim_end_matches(['\n', '\r']));
                }
                continue;
            }
            let cut = if r.truncated { " truncated" } else { "" };
            let coverage = match (r.visible_lines, r.total_lines) {
                (Some(n), Some(total)) => format!(" {n}/{total} lines"),
                _ => String::new(),
            };
            println!(
                "[{}] exit={} {}ms {}B{cut}{coverage}",
                r.index, r.exit, r.elapsed_ms, r.bytes
            );
            if r.total_lines.is_some() {
                // Preserve blank rows, including the ones at the end of a pipe.
                for (label, body) in [("", &r.stdout), ("stderr: ", &r.stderr)] {
                    if !body.is_empty() {
                        let end = if body.ends_with('\n') { "" } else { "\n" };
                        print!("{label}{body}{end}");
                    }
                }
                continue;
            }
            if !r.stdout.is_empty() {
                println!("{}", r.stdout.trim_end_matches(['\n', '\r']));
            }
            if !r.stderr.is_empty() {
                println!("stderr: {}", r.stderr.trim_end_matches(['\n', '\r']));
            }
        }
        if results.len() < commands.len() {
            println!("skipped [{}..={}]", results.len() + 1, commands.len());
        }
        if show_receipt {
            println!("{}", receipt(&results, commands.len()));
        }
    }
    Ok(exit)
}
