use std::sync::OnceLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

mod suites;

const MAX_LINE: usize = 2048;

/// One unambiguous compiler location. The diagnostic body never leaves the process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Issue {
    pub code: String,
    pub path: String,
    pub line: usize,
    pub column: usize,
    pub types: Option<String>,
}

#[derive(Default)]
pub(crate) struct Scan {
    partial: Vec<u8>,
    oversized: bool,
    pub report: Report,
}

#[derive(Default)]
pub(crate) struct Report {
    pub issue: Option<Issue>,
    errors: usize,
    headline: Option<String>,
    failed_test: Option<String>,
    warning: Option<String>,
    suites: suites::Suites,
}

impl Scan {
    pub fn push(&mut self, bytes: &[u8]) {
        let mut start = 0;
        for end in memchr::memchr2_iter(b'\n', b'\r', bytes) {
            let line = &bytes[start..end];
            if self.partial.is_empty() && !self.oversized {
                self.report.inspect(line);
            } else {
                self.extend(line);
                self.flush();
            }
            start = end + 1;
        }
        self.extend(&bytes[start..]);
    }

    // Only copy the line that crosses a read boundary.
    fn extend(&mut self, fragment: &[u8]) {
        self.oversized |= fragment.len() > MAX_LINE - self.partial.len();
        if !self.oversized {
            self.partial.extend_from_slice(fragment);
        }
    }

    fn flush(&mut self) {
        if !self.oversized {
            self.report.inspect(&self.partial);
        }
        self.oversized = false;
        self.partial.clear();
    }

    pub fn finish(mut self) -> Report {
        self.flush();
        self.report
    }
}

impl Report {
    fn inspect(&mut self, bytes: &[u8]) {
        if bytes.is_empty()
            || bytes.len() > MAX_LINE
            || bytes.starts_with(b"    Checking ")
            || bytes.starts_with(b"   Compiling ")
            || (bytes.starts_with(b"test ") && bytes.ends_with(b" ... ok"))
        {
            return;
        }
        let line = String::from_utf8_lossy(bytes);
        if line.contains('\x1b') {
            static ANSI: OnceLock<Regex> = OnceLock::new();
            let ansi = ANSI.get_or_init(|| Regex::new(r"\x1b\[[0-9;:]*m").unwrap());
            self.line(ansi.replace_all(&line, "").trim());
        } else {
            self.line(line.trim());
        }
    }
    fn line(&mut self, line: &str) {
        if line.is_empty() {
            return;
        }
        if line.contains("error[E") || line.contains("error TS") {
            static DIAGNOSTIC: OnceLock<Regex> = OnceLock::new();
            let re = DIAGNOSTIC.get_or_init(|| {
                Regex::new(concat!(
                    r"^(?:(.+?\.(?:rs|tsx?))(\([0-9]+,[0-9]+\)|:[0-9]+:[0-9]+)\s*[:-]\s*)?",
                    r"error(?:\[(E[0-9]{4})\]| (TS[0-9]{4})):\s*(.*)$"
                ))
                .unwrap()
            });
            if let Some(c) = re.captures(line) {
                self.errors += 1;
                if self.errors == 1 {
                    let (row, col) = c
                        .get(2)
                        .and_then(|p| {
                            p.as_str()
                                .trim_matches(['(', ')', ':'])
                                .split_once([',', ':'])
                        })
                        .unwrap_or_default();
                    self.issue = Some(Issue {
                        code: c.get(3).or_else(|| c.get(4)).unwrap().as_str().into(),
                        path: c
                            .get(1)
                            .map_or(String::new(), |p| p.as_str().replace('\\', "/")),
                        line: row.parse().unwrap_or_default(),
                        column: col.parse().unwrap_or_default(),
                        types: mismatch(&c[5]).unwrap_or_default(),
                    });
                    self.headline = Some(c[5].into());
                }
                return;
            }
        }
        if let Some(issue) = self.issue.as_mut().filter(|_| self.errors == 1) {
            if let Some(place) = line.strip_prefix("--> ") {
                let mut parts = place.rsplitn(3, ':');
                if let (Some(col), Some(row), Some(file)) =
                    (parts.next(), parts.next(), parts.next())
                {
                    if !issue.path.is_empty() {
                        self.errors += 1;
                        return;
                    }
                    issue.path = file.replace('\\', "/");
                    issue.line = row.parse().unwrap_or_default();
                    issue.column = col.parse().unwrap_or_default();
                }
            }
            if issue.types.is_none() && line.starts_with('|') && line.contains("expected ") {
                issue.types = mismatch(line).unwrap_or_default();
            }
        }
        self.suites.inspect(line);
        self.test_failure(line);
        if self.headline.is_none()
            && (line.starts_with("error")
                || line.starts_with("Error:")
                || line.starts_with("FAIL")
                || line.starts_with("npm ERR!")
                || line.starts_with("fatal:")
                || line.contains("panicked at ")
                || line.contains("Error: ")
                || line.ends_with("... FAILED"))
        {
            self.headline = Some(line.into());
        }
        if self.warning.is_none()
            && (line.starts_with("warning")
                || line.starts_with("WARN")
                || line.starts_with("Warning:")
                || line.starts_with("npm warn"))
        {
            self.warning = Some(line.into());
        }
    }

    fn test_failure(&mut self, line: &str) {
        if let Some(thread) = line.strip_prefix("thread '") {
            let Some((name, tail)) = thread.split_once('\'') else {
                return;
            };
            let Some((_, site)) = tail.split_once("panicked at ") else {
                return;
            };
            let name = format!("FAIL {name}");
            if self.failed_test.as_ref().is_none_or(|t| *t == name) {
                self.failed_test = Some(format!(
                    "{name} {}",
                    site.trim_end_matches(':').replace('\\', "/")
                ));
            }
            return;
        }
        if let Some(test) = self.failed_test.as_mut() {
            let Some((path, tail)) = line.split_once("_test.go:") else {
                return;
            };
            let Some((n, _)) = tail.split_once(':') else {
                return;
            };
            if !test.contains(".go:")
                && !path.contains(char::is_whitespace)
                && n.parse::<u32>().is_ok()
            {
                test.push_str(&format!(" {path}_test.go:{n}"));
            }
            return;
        }
        let name = line
            .strip_prefix("test ")
            .and_then(|s| s.strip_suffix(" ... FAILED"))
            .or_else(|| {
                line.strip_prefix("FAILED ")
                    .and_then(|s| s.split_whitespace().next())
                    .filter(|s| s.contains("::"))
            })
            .or_else(|| {
                line.strip_prefix("--- FAIL: ")
                    .and_then(|s| s.split_whitespace().next())
            })
            .or_else(|| {
                line.strip_prefix("FAIL ")
                    .map(str::trim)
                    .filter(|s| s.contains(".test.") || s.contains(".spec."))
            });
        self.failed_test = name.map(|s| format!("FAIL {s}"));
    }

    pub fn single_issue(&self) -> Option<&Issue> {
        self.issue
            .as_ref()
            .filter(|i| self.errors == 1 && i.line > 0 && i.column > 0 && !i.path.is_empty())
    }

    // A shortened shell report can identify a file, but never proves a particular edit.
    pub fn file_only(&self, body: &str) -> Option<Issue> {
        let issue = self.issue.as_ref()?;
        if self.errors != 1 || !issue.path.is_empty() || !issue.code.starts_with('E') {
            return None;
        }
        static PATH: OnceLock<Regex> = OnceLock::new();
        let path = PATH.get_or_init(|| Regex::new(r"(?m)(?:^|\s)([\w./\\-]+\.rs)\b").unwrap());
        let mut mentions = path.captures_iter(body);
        let file = mentions.next()?.get(1)?.as_str();
        if mentions.next().is_some() || !self.headline.as_deref()?.contains(file) {
            return None;
        }
        Some(Issue {
            code: issue.code.clone(),
            path: file.replace('\\', "/"),
            line: 0,
            column: 0,
            types: None,
        })
    }

    pub fn error_count(&self) -> usize {
        self.errors
    }

    pub fn rust_passed(&self) -> Option<usize> {
        self.suites.rust_passed()
    }

    pub fn contradicts_success(&self) -> bool {
        self.errors != 0 || self.failed_test.is_some() || self.suites.contradicts_success()
    }

    pub fn has_test_failure(&self) -> bool {
        self.failed_test.is_some()
    }

    pub fn highlight(&self) -> Option<String> {
        let Some(issue) = &self.issue else {
            return self.failed_test.clone().or_else(|| self.headline.clone());
        };
        let message = self.headline.as_deref()?;
        let mut text = issue.code.clone();
        if !issue.path.is_empty() {
            text.push_str(&format!(" {}:{}:{}", issue.path, issue.line, issue.column));
        }
        if let Some(pair) = &issue.types {
            text.push_str(&format!("  {pair}"));
        } else {
            text.push_str(&format!("  {message}"));
        }
        if self.errors > 1 {
            text.push_str(&format!(" (+{} more)", self.errors - 1));
        }
        Some(text)
    }

    pub fn summary(&self) -> String {
        [self.suites.summary(), self.warning.clone()]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join("\n")
    }
}

// Include only public primitive and standard library type names in transferable evidence.
// Distinguish a prompt without a signature from one containing private or ambiguous types.
pub(crate) fn mismatch(line: &str) -> Result<Option<String>, ()> {
    if !line.contains("expected ") && !line.contains("not assignable to type") {
        return Ok(None);
    }
    static TYPES: OnceLock<Regex> = OnceLock::new();
    let re=TYPES.get_or_init(||Regex::new(
        r"expected \x60([^\x60]+)\x60, found \x60([^\x60]+)\x60|Type '([^']+)' is not assignable to type '([^']+)'"
    ).unwrap());
    let mut pairs = re.captures_iter(line);
    let Some(c) = pairs.next() else {
        return if line.contains("expected \x60") || line.contains("not assignable to type") {
            Err(())
        } else {
            Ok(None)
        };
    };
    if pairs.next().is_some() {
        return Err(());
    }
    let (found, expected) = if c.get(1).is_some() {
        (&c[2], &c[1])
    } else {
        (&c[3], &c[4])
    };
    let pair = format!("{found} -> {expected}");
    known_types(&pair).then_some(Some(pair)).ok_or(())
}

pub(crate) fn known_types(pair: &str) -> bool {
    let known = |name: &str| {
        matches!(
            name,
            "String"
                | "&str"
                | "&String"
                | "usize"
                | "isize"
                | "u8"
                | "u16"
                | "u32"
                | "u64"
                | "i8"
                | "i16"
                | "i32"
                | "i64"
                | "f32"
                | "f64"
                | "bool"
                | "char"
                | "string"
                | "boolean"
                | "number"
                | "undefined"
                | "null"
                | "unknown"
        )
    };
    pair.split_once(" -> ")
        .is_some_and(|(from, to)| known(from) && known(to))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(body: &str) -> Report {
        let mut scan = Scan::default();
        scan.push(body.as_bytes());
        scan.finish()
    }

    #[test]
    fn empty_or_failing_suites_cannot_verify_a_command_just_by_exiting_zero() {
        for text in [
            "?   \tproject/lib\t[no test files]",
            "ok  \tproject/lib\t0.125s [no tests to run]",
            "TAP version 13\n1..0\n# tests 0\n# pass 0\n# fail 0",
            "TAP version 13\n# tests 2\n# pass 1\n# fail 1",
            "TAP version 13\n# tests 1\n# pass 0\n# skipped 1",
            "1 skipped in 0.01s",
            "===== 2 failed, 12 passed in 0.02s =====",
            "Tests:       1 skipped, 1 total",
            "Tests:       1 failed, 2 passed, 3 total",
            "No test files found, exiting with code 0",
        ] {
            let report = read(text);
            assert!(report.contradicts_success(), "{text}");
            assert!(!report.summary().is_empty(), "{text}");
        }
    }

    #[test]
    fn mixed_suites_count_real_work_and_ignore_unrelated_numbers() {
        for (body, expected) in [
            (
                "ok  \tproject\t(cached)\n?   \tproject/lib\t[no test files]",
                "1 package passed",
            ),
            (
                "?   \tproject/lib\t[no test files]\nok  \tproject\t0.214s",
                "1 package passed",
            ),
            (
                "TAP version 13\n# tests 8\n# pass 7\n# fail 0\n# skipped 1",
                "7 passed",
            ),
            ("1 passed, 7 skipped in 0.02s", "1 passed"),
            ("Tests:       2 passed, 1 skipped, 3 total", "2 passed"),
            (
                "# fail 2\n# pass 0\n0 skipped in changelog\nTests: last week's notes",
                "",
            ),
        ] {
            let report = read(body);
            assert!(!report.contradicts_success(), "{body}");
            assert!(report.summary().contains(expected), "{body}");
        }
    }

    #[test]
    fn byte_boundaries_never_change_a_diagnostic_or_split_utf8() {
        let text = format!(
            "{}\r\n\x1b[31msrc/类型.ts(12,7): error TS2322: Type 'number' is not assignable to type 'string'.\x1b[0m",
            "x".repeat(MAX_LINE + 1)
        );
        for chunk in [1, 2, 3, 19, MAX_LINE, MAX_LINE + 2, text.len()] {
            let mut scan = Scan::default();
            for bytes in text.as_bytes().chunks(chunk) {
                scan.push(bytes);
                assert!(scan.partial.len() <= MAX_LINE);
            }
            let report = scan.finish();
            assert_eq!(report.single_issue().unwrap().path, "src/类型.ts");
            assert_eq!(
                report.highlight().unwrap(),
                "TS2322 src/类型.ts:12:7  number -> string"
            );
        }
    }
}
