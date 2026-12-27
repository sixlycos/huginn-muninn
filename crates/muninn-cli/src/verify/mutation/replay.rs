//! Freeze the selected import closure once. Each run gets a fresh tree.
//! Never execute a package lifecycle, build, install or a fallback command.
use super::*;
use muninn_polyglot::{causal::is_test_rel_path, flow};

fn safe(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 240
        && !path.contains(['\\', ':'])
        && !path.chars().any(char::is_control)
        && path.split('/').all(|s| {
            !s.is_empty()
                && !s.starts_with('.')
                && !crate::hook::eligibility::private(s)
                && !s.eq_ignore_ascii_case("node_modules")
        })
        && !contains_secret(path)
}

pub(super) fn supported(v: &AffectedVerifier, test: &str) -> bool {
    if !safe(test)
        || !is_test_rel_path(test)
        || !(v.cwd_rel == "." || v.cwd_rel.is_empty() || safe(&v.cwd_rel))
    {
        return false;
    }
    let Some((file, mut args)) = v.args.split_last() else {
        return false;
    };
    let local = file.strip_prefix("./").unwrap_or(file);
    if !safe(local)
        || (if matches!(v.cwd_rel.as_str(), "" | ".") {
            local != test
        } else {
            format!("{}/{local}", v.cwd_rel) != test
        })
    {
        return false;
    }
    let mut direct = false;
    while let Some((arg, rest)) = args.split_first() {
        args = rest;
        match arg.as_str() {
            "--test" if !direct => direct = true,
            muninn_polyglot::causal::NODE_TEST_REPORTER => {}
            "--import"
                if args
                    .first()
                    .is_some_and(|s| matches!(s.as_str(), "tsx" | "tsx/esm" | "tsx/cjs")) =>
            {
                args = &rest[1..]
            }
            "--test-concurrency" if args.first().is_some_and(|s| s.parse::<u16>().is_ok()) => {
                args = &rest[1..]
            }
            s if s
                .strip_prefix("--test-concurrency=")
                .is_some_and(|s| s.parse::<u16>().is_ok()) => {}
            _ => return false,
        }
    }
    direct
}

// Project scripts have already been resolved to a concrete argv. Only
// retain package fields needed by Node module resolution in a copy.
fn runtime_input(path: &Path, code: String) -> Option<String> {
    if code.contains('\0') || muninn_rules::local_safety::find_live_secret_line(&code).is_some() {
        return None;
    }
    let reduced = if path.file_name()?.to_str()? == "package.json" {
        let mut manifest: serde_json::Value = serde_json::from_str(&code).ok()?;
        manifest.as_object_mut()?.retain(|key, _| {
            matches!(
                key.as_str(),
                "name" | "type" | "main" | "exports" | "imports" | "module"
            )
        });
        serde_json::to_string(&manifest).ok()?
    } else if is_test_rel_path(&path.to_string_lossy()) {
        code
    } else {
        flow::runtime_source(path, code)
    };
    (!contains_secret(&reduced)).then_some(reduced)
}

pub(super) struct Snapshot {
    files: BTreeMap<String, String>,
    deps: Vec<(PathBuf, PathBuf)>,
    pub sites: Vec<(String, usize)>,
    pub connections: Vec<[usize; 3]>,
    pub fields: Vec<flow::FieldSite>,
    session: tempfile::TempDir,
}

impl Snapshot {
    pub fn capture(
        root: &Path,
        v: &AffectedVerifier,
        reads: &[String],
    ) -> Result<Self, &'static str> {
        let mut files = BTreeMap::new();
        let mut sites = Vec::new();
        let mut wiring = flow::Wiring::default();
        let mut deps = Vec::new();
        let mut size = 0;
        if v.cone_files.len() > 256 || reads.len() > 256 {
            return Err("too many files in the test closure");
        }
        // A directory watch is an invalidation hint, never permission to
        // copy an entire directory. Include concrete runtime reads instead.
        let mut inputs = v
            .cone_files
            .iter()
            .chain(reads)
            .filter(|p| !p.starts_with("dir:"))
            .cloned()
            .collect::<BTreeSet<_>>();
        for dir in Path::new(&v.cwd_rel)
            .ancestors()
            .filter(|d| *d != Path::new("."))
        {
            for manifest in ["package.json", "tsconfig.json", "jsconfig.json"] {
                let rel = dir.join(manifest);
                if root.join(&rel).is_file() {
                    inputs.insert(
                        rel.to_str()
                            .ok_or("invalid manifest path")?
                            .replace('\\', "/"),
                    );
                }
            }
            let modules = dir.join("node_modules");
            if root.join(&modules).is_dir() {
                deps.push((
                    modules.clone(),
                    root.join(&modules)
                        .canonicalize()
                        .map_err(|_| "dependencies inaccessible")?,
                ));
            }
        }
        for rel in inputs {
            if !safe(&rel) {
                return Err("private or unsupported path in the test closure");
            }
            let (name, path) = resolve_confined_workspace_file(root, &rel)
                .ok_or("file missing or outside the workspace")?;
            if name != rel {
                return Err("noncanonical test dependency");
            }
            let len = path
                .metadata()
                .map_err(|_| "dependency inaccessible")?
                .len();
            if len > 512 * 1024 || size + len > 8 * 1024 * 1024 {
                return Err("test closure exceeds replay size limit");
            }
            size += len;
            let code = fs::read_to_string(&path).map_err(|_| "unreadable test dependency")?;
            let code = runtime_input(Path::new(&name), code)
                .ok_or("sensitive or unsupported test dependency")?;
            let code = if name == v.display_target_labels()[0] {
                flow::observe_assertions(Path::new(&name), &code).unwrap_or(code)
            } else {
                code
            };
            let modified = if !is_test_rel_path(&name) {
                flow::instrument_module(Path::new(&name), &code, sites.len(), &mut wiring)
            } else {
                None
            };
            let contents = if let Some((out, lines)) = modified {
                sites.extend(lines.into_iter().map(|line| (name.clone(), line)));
                out
            } else {
                code
            };
            files.insert(name, contents);
        }
        if !files.contains_key(&v.display_target_labels()[0]) {
            return Err("test missing from the import closure");
        }
        let session = tempfile::Builder::new()
            .rand_bytes(24)
            .tempdir()
            .map_err(|_| "cannot create replay session")?;
        Ok(Self {
            files,
            sites,
            connections: wiring.connections(),
            fields: wiring.fields,
            deps,
            session,
        })
    }

    fn prepare(&self, dir: &Path) -> io::Result<()> {
        fs::create_dir(dir.join("observed"))?;
        fs::write(dir.join("probe.cjs"), include_str!("probe.cjs"))?;
        for (rel, src) in &self.files {
            let out = dir.join("work").join(rel);
            fs::create_dir_all(out.parent().unwrap())?;
            fs::write(out, src)?;
        }
        // Dependencies are resolved without installing anything. Create links
        // only after the last write to the project copy.
        #[cfg(unix)]
        for (name, source) in &self.deps {
            std::os::unix::fs::symlink(source, dir.join("work").join(name))?;
        }
        #[cfg(not(unix))]
        if !self.deps.is_empty() {
            return Err(io::ErrorKind::Unsupported.into());
        }
        Ok(())
    }

    pub fn run(
        &self,
        v: &AffectedVerifier,
        target: &str,
        subset: &[String],
        timeout: u64,
        r: &mut Report,
    ) -> Result<(i32, Suite, Trace), &'static str> {
        let scratch = tempfile::tempdir_in(self.session.path())
            .map_err(|_| "temporary directory unavailable")?;
        let dir = scratch
            .path()
            .canonicalize()
            .map_err(|_| "temporary path unavailable")?;
        self.prepare(&dir)
            .map_err(|_| "cannot stage a fresh test copy")?;
        let selection = serde_json::to_vec(&(subset, &self.connections))
            .map_err(|_| "cannot encode replay selection")?;
        fs::write(dir.join("selection.json"), selection)
            .map_err(|_| "cannot stage replay selection")?;
        let mut cmd = node(&dir).ok_or("replay isolation unavailable")?;
        cmd.current_dir(dir.join("work").join(&v.cwd_rel))
            .arg("--require")
            .arg(dir.join("probe.cjs"))
            .args(&v.args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &dir)
            .env("TMPDIR", &dir)
            .env("TMP", &dir)
            .env("TEMP", &dir)
            .env("CI", "1")
            .env("NO_COLOR", "1")
            .env("TSX_DISABLE_CACHE", "1")
            .env("MUNINN_AUTO", "off")
            .env(
                "MUNINN_FLOW_SESSION",
                self.session.path().file_name().unwrap(),
            )
            .env("MUNINN_FLOW_TARGET", target);
        for key in ["LANG", "LC_ALL", "TZ", "NODE_ENV", "SYSTEMROOT"] {
            if let Some(value) = std::env::var_os(key) {
                cmd.env(key, value);
            }
        }
        r.replays += 1;
        let (status, _, out) =
            run_bounded(cmd, Instant::now(), timeout.min(15_000), "node", "mutation")
                .map_err(|_| "could not run diagnostic")?;
        if status == 124 {
            return Err("diagnostic timed out");
        }
        let suite = Suite::read(&out).ok_or("diagnostic test transcript incomplete")?;
        let trace = self
            .read(&dir)
            .ok_or("missing, ambiguous or truncated flow observations")?;
        Ok((status, suite, trace))
    }
    fn read(&self, dir: &Path) -> Option<Trace> {
        let mut entries = fs::read_dir(dir.join("observed")).ok()?;
        let path = entries.next()?.ok()?.path();
        if entries.next().is_some() || !path.canonicalize().ok()?.starts_with(dir) {
            return None;
        }
        let meta = path.symlink_metadata().ok()?;
        if !meta.is_file() || meta.len() > 128 * 1024 {
            return None;
        }
        let trace: Trace = serde_json::from_slice(&fs::read(&path).ok()?).ok()?;
        let mut pairs = BTreeSet::new();
        if trace.overflow
            || trace.fields.len() > 128
            || trace.fields.iter().any(|r| {
                let (Some(a), Some(b)) = (self.fields.get(r.from), self.fields.get(r.to)) else {
                    return true;
                };
                !a.output
                    || b.output
                    || a.key != b.key
                    || a.function >= self.sites.len()
                    || b.function >= self.sites.len()
                    || !(1..=50000).contains(&r.count)
                    || r.same > r.count
                    || r.matched > r.count
                    || r.path.len() > 4
                    || r.path.iter().enumerate().any(|(i, op)| {
                        let next = r.path.get(i + 1).map_or(r.from, |v| v.site);
                        let (Some(source), Some(output)) =
                            (self.fields.get(op.site), self.fields.get(next))
                        else {
                            return true;
                        };
                        !source.output
                            || source.function >= self.sites.len()
                            || !output.inputs.contains(&Some(source.key))
                            || op.retained > r.count
                            || op.converted > r.count
                    })
                    || !pairs.insert((
                        r.from,
                        r.to,
                        r.path.iter().map(|p| p.site).collect::<Vec<_>>(),
                    ))
            })
            || trace.unobserved.len() > 64
            || trace
                .unobserved
                .iter()
                .any(|v| !self.connections.contains(v))
            || trace.observed.len() > 128
            || trace.observed.iter().any(|e| {
                e.from >= self.sites.len()
                    || e.to >= self.sites.len()
                    || e.from == e.to
                    || e.distinct > 4096
                    || e.calls > 50000
                    || e.distinct > e.calls
                    || e.changes > e.calls
                    || e.signature.len() != 64
                    || e.changed > e.distinct
                    || e.changed > e.changes
                    || e.weak > e.distinct
                    || e.compared > e.distinct - e.weak
                    || (e.line == 0) != (e.weak == 0)
                    || e.line > 300 * 1024
                    || e.subset.len() > 128
                    || (!e.subset.is_empty() && e.subset.len() != e.weak)
                    || e.subset.iter().any(|v| {
                        v.len() > 64
                            || v.is_empty()
                            || !v.bytes().all(|b| b.is_ascii_hexdigit() || b == b'o')
                    })
            })
        {
            return None;
        }
        Some(trace)
    }
}

#[cfg(target_os = "macos")]
fn node(dir: &Path) -> Option<Command> {
    let mut cmd = Command::new("/usr/bin/sandbox-exec");
    let path = dir.to_str()?;
    if path.contains(['"', '\\', '\n', '\r']) {
        return None;
    }
    let policy = format!(
        r#"(version 1)(allow default)(deny network*)(deny file-write*)(allow file-write* (subpath "{path}") (literal "/dev/null"))"#
    );
    cmd.args(["-p", &policy, "node"]);
    Some(cmd)
}
#[cfg(not(target_os = "macos"))]
fn node(_: &Path) -> Option<Command> {
    Some(Command::new("node"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn freeze_only_runtime_fields_and_reject_private_inputs() {
        let src="export interface Entry { key: string }\nexport type Label = string;\nexport const key = 'public';";
        let out = runtime_input(Path::new("model.ts"), src.into()).unwrap();
        assert_eq!(out.lines().count(), 3);
        assert!(!out.contains("Entry") && out.contains("const key"));
        assert_eq!(
            runtime_input(Path::new("model.test.ts"), src.into()).unwrap(),
            src
        );
        let manifest = runtime_input(
            Path::new("package.json"),
            r#"{"type":"module","scripts":{"test":"node --test"},"keywords":["test"]}"#.into(),
        )
        .unwrap();
        assert_eq!(manifest, r#"{"type":"module"}"#);
        for name in [
            "id_rsa",
            "src/auth.json",
            "secrets/data.ts",
            "src/.env",
            "../other",
            "assets/a.pfx",
            "vendor/node_modules/other.js",
        ] {
            assert!(!safe(name));
        }
    }
}
