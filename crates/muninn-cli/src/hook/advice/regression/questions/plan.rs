//! A bounded description of intent. Never split arbitrary shell or infer
//! execution from a conjunction. Unsupported segments invalidate the plan.
use super::*;

fn path(s: &str) -> Option<&str> {
    let rel = s.strip_prefix("./").unwrap_or(s);
    (!s.starts_with('-') && safe(rel)).then_some(rel)
}

pub(super) enum Check<'a> {
    Static(Option<&'a str>),
    Suite(bool),
    Delivery(Delivery, Vec<&'a str>),
    Test(&'a str),
    Inline(&'static str, &'a str),
}
fn classify(cmd: &str) -> Option<Check<'_>> {
    if cmd.len() > 8192 {
        return None;
    }
    for (prefix, file) in [
        ("node --input-type=module -e ", "check.mjs"),
        ("node -e ", "check.mjs"),
        ("python3 -c ", "check.py"),
        ("python -c ", "check.py"),
    ] {
        if let Some(arg) = cmd.strip_prefix(prefix) {
            let quote = arg.chars().next()?;
            let body = arg.strip_prefix(quote)?.strip_suffix(quote)?;
            if !matches!(quote, '\'' | '"')
                || body.contains(quote)
                || (quote == '"' && body.contains(['$', '`', '\\']))
                || contains_secret(body)
            {
                return None;
            }
            return Some(Check::Inline(file, body));
        }
    }
    if cmd.len() > 256
        || !cmd
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b" -_./".contains(&b))
    {
        return None;
    }
    let words = cmd.split_ascii_whitespace().collect::<Vec<_>>();
    match words.as_slice() {
        ["node", "--check", file] if script(file) => Some(Check::Static(Some(path(file)?))),
        ["python" | "python3", "-m", "py_compile", file] if file.ends_with(".py") => {
            Some(Check::Static(Some(path(file)?)))
        }
        ["tsc", "--noEmit"]
        | ["npx" | "pnpm", "tsc", "--noEmit"]
        | ["npm" | "pnpm" | "bun" | "yarn", "run", "typecheck"]
        | ["pnpm" | "yarn", "typecheck"] => Some(Check::Static(None)),
        ["pytest"]
        | ["pytest", "-q"]
        | ["python" | "python3", "-m", "pytest"]
        | ["python" | "python3", "-m", "pytest", "-q"] => Some(Check::Suite(true)),
        ["node", "--test"]
        | ["npm" | "pnpm" | "yarn" | "bun", "test"]
        | ["npm" | "pnpm" | "yarn" | "bun", "run", "test"] => Some(Check::Suite(false)),
        _ => None,
    }
}

// Ordinary standalone delivery commands have already used diff_hint and its
// shared index snapshot. Do not query Git twice or bypass higher-priority hints.
pub(super) fn parse(cmd: &str) -> Option<Vec<Check<'_>>> {
    // Quoted inline programs are accepted only as single invocations.
    if cmd.len() > 2048
        || !cmd
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b" -_./&".contains(&b))
    {
        return Some(vec![classify(cmd)?]);
    }
    let mut checks = vec![];
    for (i, part) in cmd.split("&&").enumerate() {
        if i >= 6 || part.len() > 512 {
            return None;
        }
        let part = part.trim();
        if part.contains('&') {
            return None;
        }
        if let Some(c) = classify(part) {
            checks.push(c);
            continue;
        }
        let words = part.split_ascii_whitespace().collect::<Vec<_>>();
        match words.as_slice() {
            ["node", "--test", tests @ ..]
            | ["pytest", tests @ ..]
            | ["python" | "python3", "-m", "pytest", tests @ ..] => {
                let python = words[0] != "node";
                let tests = match tests {
                    ["-q", rest @ ..] if python => rest,
                    _ => tests,
                };
                if tests.is_empty() || checks.len() + tests.len() > 6 {
                    return None;
                }
                for arg in tests {
                    let test = path(arg)?;
                    let supported = if python {
                        test.ends_with(".py")
                    } else {
                        script(test)
                    };
                    if !supported || !is_test_rel_path(test) {
                        return None;
                    }
                    checks.push(Check::Test(test));
                }
            }
            ["git", "diff", "--check", tail @ ..] => {
                let (scope, rest) = match tail {
                    ["HEAD", rest @ ..] => (Delivery::Head, rest),
                    ["--cached" | "--staged", rest @ ..] => (Delivery::Staged, rest),
                    _ => (Delivery::Working, tail),
                };
                let paths = match rest {
                    [] if cmd.contains("&&") || matches!(scope, Delivery::Staged) => vec![],
                    ["--", paths @ ..] if (1..=4).contains(&paths.len()) => {
                        paths.iter().map(|p| path(p)).collect::<Option<Vec<_>>>()?
                    }
                    _ => return None,
                };
                checks.push(Check::Delivery(scope, paths));
            }
            // Read-only metadata cannot create a signal.
            ["git", "status" | "log", options @ ..]
                if options.iter().all(|s| {
                    matches!(
                        *s,
                        "-s" | "-b"
                            | "-sb"
                            | "--short"
                            | "--branch"
                            | "--porcelain"
                            | "--oneline"
                            | "--stat"
                    ) || s
                        .strip_prefix('-')
                        .is_some_and(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
                }) => {}
            _ => return None,
        }
    }
    (1..=6).contains(&checks.len()).then_some(checks)
}

#[derive(Default)]
pub(super) struct Scope {
    pub static_check: bool,
    pub targeted: bool,
    pub delivery: bool,
    pub suite: bool,
    pub direct: bool,
}

impl Scope {
    pub fn for_file(file: &str, checks: &[Check<'_>], entries: &[u8]) -> Option<Self> {
        let mut scope = Self::default();
        let py = file.ends_with(".py");
        for check in checks {
            match check {
                Check::Delivery(kind, paths) if paths.is_empty() || paths.contains(&file) => {
                    scope.delivery |= entries.split(|b| *b == 0).any(|e| {
                        e.get(3..) == Some(file.as_bytes())
                            && match kind {
                                Delivery::Working => &e[..2] == b" M",
                                Delivery::Head => matches!(&e[..2], b"M " | b" M" | b"MM"),
                                Delivery::Staged => &e[..2] == b"M ",
                            }
                    });
                }
                Check::Static(Some(name)) if *name == file => {
                    scope.static_check = true;
                    scope.targeted = true;
                }
                Check::Static(None) if !py => scope.static_check = true,
                Check::Suite(python) if *python == py => scope.suite = true,
                Check::Test(test) | Check::Inline(test, _) if test.ends_with(".py") == py => {
                    scope.direct = true
                }
                _ => (),
            }
        }
        (scope.static_check || scope.delivery || scope.suite || scope.direct).then_some(scope)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_join_bounded_literal_plans_in_the_same_directory() {
        for text in [
            "true && pytest",
            "node --check lib.js && cd sub && git diff --check",
            "git diff --check -- ../lib.js",
            "git diff --check -- src/*.js",
            "git diff --check -- :/lib.js",
            "git diff --check -- --other",
            "git diff --check || node --check lib.js",
            "node --check lib.js & git status",
            "git status && git log --oneline",
            "git diff --check && git log --output=file",
            "node --test a.test.js && npm test | cat",
            "pytest -q tests/test_x.py src.py",
            "node --check x.py",
            "python -m py_compile x.js",
            "pytest tests/x.js",
            "node --test a.test.js && unknown",
            "git diff --check --cached -- src/../foo.js",
            "pytest && pytest && pytest && pytest && pytest && pytest && pytest",
        ] {
            assert!(parse(text).is_none(), "{text}");
        }
        let checks =
            parse("python3 -m pytest -q ./test_a.py test_b.py && git diff --check HEAD -- a.py")
                .unwrap();
        assert_eq!(checks.len(), 3);
        let a = Scope::for_file("a.py", &checks, b"MM a.py\0 M b.py\0").unwrap();
        assert!(a.direct && a.delivery);
        let b = Scope::for_file("b.py", &checks, b" M b.py\0").unwrap();
        assert!(b.direct && !b.delivery);
        let cached = parse("git diff --check --cached -- a.py").unwrap();
        assert!(Scope::for_file("a.py", &cached, b"MM a.py\0").is_none());
        assert!(
            Scope::for_file("a.py", &cached, b"M  a.py\0")
                .unwrap()
                .delivery
        );
    }
}
