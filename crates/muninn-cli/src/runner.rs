use std::collections::VecDeque;
use std::io::{self, Read};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::Instant;

use anyhow::{ensure, Context, Result};
use serde::Serialize;

const MAX_COMMANDS: usize = 16;
const MAX_LIMIT: usize = 65_536;
const USAGE: &str =
    "muninn run [--jobs N] [--limit N] [--json] [--] PROGRAM [ARG...] [::: PROGRAM ...]";

#[derive(Serialize)]
pub(crate) struct Outcome {
    pub index: usize,
    pub exit: i32,
    pub elapsed_ms: u128,
    pub bytes: usize,
    pub truncated: bool,
    pub stdout: String,
    pub stderr: String,
}

// Each pipe can borrow the other's unused budget once both reach EOF.
struct Capture {
    bytes: usize,
    head: String,
    tail: VecDeque<u8>,
}

impl Capture {
    fn drain(mut pipe: impl Read, limit: usize) -> io::Result<Self> {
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
            head.extend_from_slice(&buf[..n.min(limit - head.len())]);
            let chunk = &buf[n.saturating_sub(limit)..n];
            tail.drain(..(tail.len() + chunk.len()).saturating_sub(limit));
            tail.extend(chunk);
        }
        let head = String::from_utf8_lossy(&head).into_owned();
        Ok(Self { bytes, head, tail })
    }

    fn preview(mut self, budget: usize) -> (String, bool) {
        let head = self.head;
        if self.bytes <= budget && head.len() <= budget {
            return (head, false);
        }
        let marker = "…";
        if budget < marker.len() {
            return (String::new(), true);
        }
        let keep = budget - marker.len();
        let tail = String::from_utf8_lossy(self.tail.make_contiguous());
        let left = head.floor_char_boundary(keep / 2);
        let right = tail.ceil_char_boundary(tail.len() - keep.div_ceil(2));
        (format!("{}{marker}{}", &head[..left], &tail[right..]), true)
    }
}

fn run_one(index: usize, argv: &[String], limit: usize) -> Result<Outcome> {
    let start = Instant::now();
    let child = Command::new(&argv[0])
        .args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let (exit, bytes, out, err) = match child {
        Ok(mut child) => {
            let stdout = child.stdout.take().expect("piped stdout");
            let stderr = child.stderr.take().expect("piped stderr");
            let (out, err) = thread::scope(|scope| {
                let out = scope.spawn(|| Capture::drain(stdout, limit));
                let err = Capture::drain(stderr, limit);
                (out.join().expect("stdout reader panicked"), err)
            });
            let exit = child.wait()?.code().unwrap_or(1);
            let (out, err) = (out?, err?);
            (exit, out.bytes + err.bytes, out, err)
        }
        Err(e) => (
            127,
            0,
            Capture::drain(io::empty(), limit)?,
            Capture::drain(format!("spawn: {e}").as_bytes(), limit)?,
        ),
    };
    let out_budget = out
        .head
        .len()
        .min((limit / 2).max(limit.saturating_sub(err.head.len())));
    let (stdout, cut_out) = out.preview(out_budget);
    let (stderr, cut_err) = err.preview(limit - out_budget);
    Ok(Outcome {
        index,
        exit,
        elapsed_ms: start.elapsed().as_millis(),
        bytes,
        truncated: cut_out || cut_err,
        stdout,
        stderr,
    })
}

pub(crate) fn execute(commands: &[&[String]], jobs: usize, limit: usize) -> Result<Vec<Outcome>> {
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
    if jobs == 1 || commands.len() == 1 {
        return commands
            .iter()
            .enumerate()
            .map(|(i, cmd)| run_one(i + 1, cmd, limit))
            .collect();
    }
    let next = AtomicUsize::new(0);
    let (tx, rx) = mpsc::channel();
    thread::scope(|scope| {
        for _ in 0..jobs.min(commands.len()) {
            scope.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(cmd) = commands.get(i) else { break };
                tx.send(run_one(i + 1, cmd, limit))
                    .expect("result receiver alive");
            });
        }
    });
    drop(tx);
    let mut results = rx.into_iter().collect::<Result<Vec<_>>>()?;
    results.sort_unstable_by_key(|r| r.index);
    Ok(results)
}

pub(crate) fn run(args: &[String]) -> Result<i32> {
    let mut jobs = 4;
    let mut limit = 2048;
    let mut json = false;
    let mut rest = args.iter();
    while let Some(flag) = rest.as_slice().first() {
        let dest = match flag.as_str() {
            "--jobs" => &mut jobs,
            "--limit" => &mut limit,
            "--json" => {
                json = true;
                rest.next();
                continue;
            }
            "--" => {
                rest.next();
                break;
            }
            "-h" | "--help" => {
                println!("{USAGE}\nRun up to 16 independent, non-interactive commands with 4 workers by default.\nEach command shares 2048 UTF-8 bytes across stdout and stderr, plus report metadata.\nUse --limit 1..65536 to change that budget. No stdin or timeout. Reserve ::: for separators.");
                return Ok(0);
            }
            _ => {
                ensure!(!flag.starts_with('-'), "{USAGE}");
                break;
            }
        };
        rest.next();
        *dest = rest.next().context(USAGE)?.parse().context(USAGE)?;
    }
    let commands: Vec<_> = rest.as_slice().split(|arg| arg == ":::").collect();
    let start = Instant::now();
    let results = execute(&commands, jobs, limit)?;
    crate::memory::observe_batch(&commands, &results);
    if json {
        println!(
            "{}",
            serde_json::json!({"elapsed_ms":start.elapsed().as_millis(), "results":results})
        );
    } else {
        for r in &results {
            let cut = if r.truncated { " truncated" } else { "" };
            println!(
                "[{}] exit={} {}ms {}B{cut}",
                r.index, r.exit, r.elapsed_ms, r.bytes
            );
            if !r.stdout.is_empty() {
                println!("{}", r.stdout.trim_end_matches(['\n', '\r']));
            }
            if !r.stderr.is_empty() {
                println!("stderr: {}", r.stderr.trim_end_matches(['\n', '\r']));
            }
        }
    }
    Ok(results
        .iter()
        .map(|r| r.exit)
        .find(|&e| e != 0)
        .unwrap_or(0))
}
