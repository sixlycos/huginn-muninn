//! Confirm Python failures from one stream. Header text alone is not a verdict.
use regex::Regex;
use std::sync::LazyLock;

#[derive(Default)]
pub(super) struct Failures {
    next: Next,
    unittest: Cases,
    sympy: Cases,
}

#[derive(Default)]
enum Next {
    #[default]
    Any,
    UnittestCase,
    UnittestResult,
    SympyDuration,
}

// Keep the beginning and end of a long failure list without buffering the log.
#[derive(Default)]
struct Cases(Vec<String>);

impl Cases {
    fn add(&mut self, name: &str) {
        if self.0.iter().any(|s| s == name) {
            return;
        }
        self.0.truncate(2);
        self.0.push(name.to_owned());
    }

    fn finish(&mut self, failed: bool) -> Option<String> {
        let cases = std::mem::take(&mut self.0);
        failed.then(|| format!("FAIL {}", cases.join("\nFAIL ")))
    }
}

impl Failures {
    pub(super) fn inspect(&mut self, line: &str) -> Option<String> {
        static RAN: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^Ran [0-9]+ tests? in [0-9]+(?:\.[0-9]+)?s$").unwrap());
        static CASE: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"^(?:FAIL|ERROR): (test[a-zA-Z0-9_]* \([a-zA-Z_][a-zA-Z0-9_.]*\))(?: |$)")
                .unwrap()
        });
        static TRACEBACK: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(concat!(
                r"^_{3,} ((?:[A-Za-z0-9_][A-Za-z0-9_.-]*/)*",
                r"[A-Za-z0-9_][A-Za-z0-9_.-]*\.py):(test[A-Za-z0-9_]+) _{3,}$"
            ))
            .unwrap()
        });
        match std::mem::take(&mut self.next) {
            Next::UnittestResult => {
                if failed_unittest(line) {
                    // A class-level setup error need not identify a test method.
                    if self.unittest.0.is_empty() {
                        return Some("FAIL unittest".into());
                    }
                    return self.unittest.finish(true);
                }
                self.unittest.0.clear();
            }
            Next::UnittestCase => {
                // Never include arguments or values printed after a subtest's name.
                if let Some(c) = CASE.captures(line) {
                    self.unittest.add(&c[1]);
                }
            }
            Next::SympyDuration => {
                if let Some(result) = self
                    .sympy
                    .finish(duration(line.trim_end_matches('=').trim_end()))
                {
                    return Some(result);
                }
            }
            Next::Any => {}
        }

        if line.starts_with("Ran ") && RAN.is_match(line) {
            self.next = Next::UnittestResult;
        } else if line.len() == 70 && line.bytes().all(|b| b == b'=') {
            self.next = Next::UnittestCase;
        } else if line.starts_with("___") {
            if let Some(c) = TRACEBACK.captures(line) {
                // Keep the test visible even when a long path exceeds the budget.
                self.sympy.add(&format!("{} ({})", &c[2], &c[1]));
            }
        } else if !self.sympy.0.is_empty() {
            let summary = line
                .trim_matches('=')
                .trim()
                .strip_prefix("tests finished: ")?;
            let (counts, time) = summary.rsplit_once(',').unwrap_or_default();
            let failed = failed_sympy(counts);
            if failed && time.is_empty() {
                // A long footer wraps immediately before the duration.
                self.next = Next::SympyDuration;
            } else {
                return self.sympy.finish(failed && duration(time.trim()));
            }
        }
        None
    }
}

fn duration(line: &str) -> bool {
    static DURATION: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^in [0-9]+(?:\.[0-9]+)? seconds$").unwrap());
    DURATION.is_match(line)
}

fn failed_sympy(counts: &str) -> bool {
    let mut failed = false;
    for item in counts.split(", ") {
        let Some((n, label)) = item.split_once(' ') else {
            return false;
        };
        let Ok(n) = n.parse::<usize>() else {
            return false;
        };
        match label {
            "failed" | "exceptions" => failed |= n > 0,
            "passed" | "skipped" | "expected to fail" | "unexpectedly passed" => (),
            _ => return false,
        }
    }
    failed
}

fn failed_unittest(line: &str) -> bool {
    let Some(body) = line
        .strip_prefix("FAILED (")
        .and_then(|s| s.strip_suffix(')'))
    else {
        return false;
    };
    let mut failed = false;
    for item in body.split(", ") {
        let Some((label, n)) = item.split_once('=') else {
            return false;
        };
        let Ok(n) = n.parse::<usize>() else {
            return false;
        };
        match label {
            "failures" | "errors" | "unexpected successes" => failed |= n > 0,
            "skipped" | "expected failures" => (),
            _ => return false,
        }
    }
    failed
}
