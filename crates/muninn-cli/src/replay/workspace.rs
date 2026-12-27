//! Only trusted executables chosen on the CLI and fixed Git setup commands
//! run. Hook responses (including replacement commands) are inert data.
use super::pack::{self, Case, Event, Files};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::fs;
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub(super) struct Workspace {
    root: PathBuf,
    home: PathBuf,
    pub(super) files: Files,
    turn: usize,
    _tmp: tempfile::TempDir,
}

impl Workspace {
    pub fn create(case: &Case) -> Result<Self> {
        let mut builder = tempfile::Builder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        let tmp = builder.tempdir()?;
        let root = tmp.path().join("work");
        let home = tmp.path().join("home");
        fs::create_dir(&root)?;
        fs::create_dir(&home)?;
        // The event cwd must match the hook's current_dir exactly. Resolve
        // Unix temp symlinks without adding a Windows verbatim path prefix.
        #[cfg(unix)]
        let root = root.canonicalize()?;
        let this = Self {
            root,
            home: home.canonicalize()?,
            files: case.base.clone(),
            turn: 1,
            _tmp: tmp,
        };
        this.git(&["init", "-q", "--template="])?;
        for path in this.files.keys() {
            this.write(path)?;
        }
        this.git(&["add", "-f", "--", "."])?;
        this.git(&[
            "-c",
            "user.name=Replay",
            "-c",
            "user.email=replay@example.invalid",
            "commit",
            "-qm",
            "base",
            "--allow-empty",
        ])?;
        Ok(this)
    }
    fn write(&self, path: &str) -> Result<()> {
        let dest = self.root.join(path);
        fs::create_dir_all(dest.parent().context("Missing directory")?)?;
        fs::write(dest, &self.files[path])?;
        Ok(())
    }
    fn command(&self, exe: &Path) -> Command {
        let mut c = Command::new(exe);
        c.current_dir(&self.root).env_clear();
        for name in ["SystemRoot", "WINDIR", "PATHEXT", "COMSPEC"] {
            if let Some(value) = std::env::var_os(name) {
                c.env(name, value);
            }
        }
        if let Some(path) = std::env::var_os("PATH") {
            if let Ok(path) =
                std::env::join_paths(std::env::split_paths(&path).filter(|d| d.is_absolute()))
            {
                c.env("PATH", path);
            }
        }
        for key in ["HOME", "USERPROFILE", "TMPDIR", "TMP", "TEMP"] {
            c.env(key, &self.home);
        }
        c.env("MUNINN_HOME", self.home.join("state"))
            .env("MUNINN_AUTOPILOT", "off")
            .env("MUNINN_LEARN", "off")
            .env("GIT_CONFIG_GLOBAL", self.home.join("empty.gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_CEILING_DIRECTORIES", self.root.parent().unwrap())
            .env("GIT_CONFIG_COUNT", "2")
            .env("GIT_CONFIG_KEY_0", "core.hooksPath")
            .env("GIT_CONFIG_VALUE_0", self.home.join("no-hooks"))
            .env("GIT_CONFIG_KEY_1", "core.autocrlf")
            .env("GIT_CONFIG_VALUE_1", "false")
            .env("NO_COLOR", "1")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(Stdio::null());
        c
    }
    fn git(&self, args: &[&str]) -> Result<()> {
        ensure!(
            self.command(Path::new("git"))
                .args(args)
                .status()?
                .success(),
            "Temporary Git setup failed"
        );
        Ok(())
    }

    pub fn play(&mut self, exe: &Path, i: usize, event: &Event) -> Result<(Value, u64)> {
        let mut body = json!({"cwd":self.root,"session_id":"offline","turn_id":self.turn.to_string(),"tool_use_id":i.to_string(),"tool_target_is_remote":false});
        match event {
            Event::Edit {
                patch, no_newline, ..
            } => {
                for path in pack::apply(&mut self.files, patch, no_newline)? {
                    self.write(&path)?;
                }
                body["hook_event_name"] = json!("PostToolUse");
                body["tool_name"] = json!("apply_patch");
                body["tool_input"] = json!({"command":patch});
                body["tool_response"] = json!("Exit code: 0\nOutput:\nSuccess.");
            }
            Event::Shell { command, .. } => {
                body["hook_event_name"] = json!("PreToolUse");
                body["tool_name"] = json!("Bash");
                body["tool_input"] = json!({"command":command});
            }
            Event::Stop {} => {
                body["hook_event_name"] = json!("Stop");
                body["stop_hook_active"] = json!(false);
                self.turn += 1;
            }
            Event::Missing { .. } => anyhow::bail!("Cannot replay an absent event"),
        }
        // Use anonymous files, so a missing or broken adapter cannot block
        // the caller on stdin or fill a pipe before the deadline.
        let mut input = tempfile::tempfile_in(&self.home)?;
        serde_json::to_writer(&mut input, &body)?;
        input.flush()?;
        input.rewind()?;
        let mut out = tempfile::tempfile_in(&self.home)?;
        let mut cmd = self.command(exe);
        if std::env::var_os("MUNINN_TEST_HOME").is_some() {
            cmd.env("MUNINN_TEST_HOME", &self.home);
        }
        cmd.arg("codex-hook").stdin(input).stdout(out.try_clone()?);
        let start = Instant::now();
        let mut child = cmd
            .spawn()
            .context("Could not start the selected hook binary")?;
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if start.elapsed() >= Duration::from_secs(5) {
                let _ = child.kill();
                let _ = child.wait();
                anyhow::bail!("Hook timeout");
            }
            std::thread::sleep(Duration::from_micros(500));
        };
        let elapsed = start.elapsed().as_micros() as u64;
        ensure!(
            status.success() && out.metadata()?.len() <= 65536,
            "Hook failed or returned too much data"
        );
        out.rewind()?;
        let v: Value = serde_json::from_reader(out.take(65537))
            .map_err(|_| anyhow::anyhow!("Invalid hook response"))?;
        ensure!(
            v.is_object()
                && (v.get("systemMessage").is_none() || matches!(event, Event::Stop {}))
                && (v.as_object().unwrap().is_empty()
                    || v["hookSpecificOutput"].is_object()
                    || v["systemMessage"].is_string()),
            "Unsupported hook response"
        );
        Ok((v, elapsed))
    }
}
