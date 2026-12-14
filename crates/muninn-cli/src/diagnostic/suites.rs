use std::sync::OnceLock;

use regex::Regex;

#[derive(Default)]
pub(super) struct Suites {
    tests: Option<[usize; 4]>,
    packages: Option<usize>,
    tap: bool,
    no_tests: bool,
    summary: Option<String>,
}

impl Suites {
    pub fn rust_passed(&self) -> Option<usize> {
        self.tests
            .filter(|[passed, failed, ..]| !self.tap && *passed > 0 && *failed == 0)
            .map(|v| v[0])
    }

    pub fn inspect(&mut self, line: &str) {
        if let Some(result) = line.strip_prefix("test result: ") {
            static RUST: OnceLock<Regex> = OnceLock::new();
            let re = RUST.get_or_init(|| {
                Regex::new(concat!(
                    r"^(?:ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored; ",
                    r"\d+ measured; (\d+) filtered out"
                ))
                .unwrap()
            });
            if let Some(c) = re.captures(result) {
                for (i, n) in self.tests.get_or_insert([0; 4]).iter_mut().enumerate() {
                    *n = n.saturating_add(c[i + 1].parse().unwrap_or(0));
                }
            }
        } else if line.starts_with("TAP version ") {
            self.tap = true;
        } else if self.tap && line.starts_with("# ") {
            if let Some((label, count)) = line[2..].split_once(' ') {
                let index = match label {
                    "pass" => 0,
                    "fail" | "cancelled" => 1,
                    "skipped" | "todo" => 2,
                    _ => return,
                };
                if let Ok(n) = count.parse::<usize>() {
                    let total = &mut self.tests.get_or_insert([0; 4])[index];
                    *total = total.saturating_add(n);
                }
            }
        } else if line.starts_with("?\t") || line.starts_with("? ") || line.starts_with("ok") {
            // Go reports packages. A module may have both empty packages and real tests.
            if let Some((status, _)) = line.split_once('\t') {
                match status.trim_end() {
                    "?" if line.ends_with("[no test files]") => {
                        self.packages.get_or_insert(0);
                    }
                    "ok" => {
                        *self.packages.get_or_insert(0) +=
                            usize::from(!line.ends_with("[no tests to run]"))
                    }
                    _ => {}
                }
            }
        } else if line.contains("no tests ran")
            || line.contains("No tests found")
            || line.contains("No test files found")
        {
            self.no_tests = true;
            self.summary = Some(line.into());
        } else if let Some(counts) = line.strip_prefix("Tests:").or_else(|| pytest_counts(line)) {
            // Jest and pytest print comma-separated counts. Treat skipped-only as unverified.
            let mut passed = false;
            let mut failed = false;
            let mut known = false;
            for item in counts.split(',') {
                let Some((count, label)) = item.trim().split_once(' ') else {
                    continue;
                };
                let Ok(n) = count.parse::<usize>() else {
                    continue;
                };
                match label {
                    "passed" => passed |= n > 0,
                    "failed" | "error" | "errors" => failed |= n > 0,
                    "total" | "skipped" | "deselected" | "xfailed" | "xpassed" | "todo" => {}
                    _ => continue,
                }
                known = true;
            }
            self.no_tests |= known && (!passed || failed);
            self.summary = Some(line.into());
        } else if line.starts_with("Test Suites:")
            || (line.contains(" passed")
                && (line.starts_with('=') || line.starts_with(|c: char| c.is_ascii_digit())))
        {
            self.summary = Some(line.into());
        }
    }

    pub fn contradicts_success(&self) -> bool {
        self.no_tests
            || self.packages == Some(0)
            || self
                .tests
                .is_some_and(|[passed, failed, ..]| passed == 0 || failed != 0)
    }

    pub fn summary(&self) -> Option<String> {
        if let Some([passed, failed, ignored, filtered]) = self.tests {
            let mut total = format!("{passed} passed");
            let label = if self.tap { "skipped" } else { "ignored" };
            for (n, label) in [(failed, "failed"), (ignored, label), (filtered, "filtered")] {
                if n != 0 {
                    total.push_str(&format!(", {n} {label}"));
                }
            }
            return Some(total);
        }
        if let Some(n) = self.packages {
            let unit = if n == 1 { "package" } else { "packages" };
            return Some(format!("{n} {unit} passed"));
        }
        self.summary.clone()
    }
}

fn pytest_counts(line: &str) -> Option<&str> {
    let line = line.trim_start_matches('=').trim_start();
    if !line.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    let (counts, duration) = line.rsplit_once(" in ")?;
    let seconds = duration.split_whitespace().next()?.strip_suffix('s')?;
    seconds.parse::<f64>().ok()?;
    Some(counts)
}
