use std::fmt;
use std::sync::OnceLock;

use regex::Regex;

pub(super) fn is_panic(line: &str) -> bool {
    line.starts_with("thread '") && (line.contains("panicked at ") || line.ends_with("panicked at"))
}

pub(super) struct Panic<'a> {
    pub name: &'a str,
    pub site: Option<&'a str>,
    bare_site: bool,
}

fn sensitive_label(text: &str) -> bool {
    static LABEL: OnceLock<Regex> = OnceLock::new();
    LABEL
        .get_or_init(|| {
            Regex::new(concat!(
                r"(?i:password|passwd|passcode|(?:api|access|private)[_-]?key|credential|secret|token|length)",
                r"|(?:^|[^A-Za-z0-9])(?i:pin|len|otp|cvv|cvc)(?:$|[^A-Za-z0-9])",
                r"|(?:^|[^A-Z])(?:Pin|Len|Otp|Cvv|Cvc|PIN|LEN|OTP|CVV|CVC)(?:$|[^a-z])",
            ))
            .unwrap()
        })
        .is_match(text)
}

pub(super) fn panic(line: &str) -> Option<Panic<'_>> {
    if !is_panic(line) {
        return None;
    }
    static HEADER: OnceLock<Regex> = OnceLock::new();
    let header = HEADER.get_or_init(|| {
        Regex::new(
            r"^thread '(<unnamed>|[\pL\pM\pN_-]+(?:::[\pL\pM\pN_-]+)*)'(?: \([0-9]+\))? panicked at (.*)$",
        )
        .unwrap()
    });
    static SITE: OnceLock<Regex> = OnceLock::new();
    let site = SITE.get_or_init(|| {
        Regex::new(r"^((?:[A-Za-z]:)?[\pL\pM\pN_./\\ ()-]+\.rs:[1-9][0-9]*:[1-9][0-9]*)(:|$)(.*)$")
            .unwrap()
    });
    let header = header.captures(line)?;
    let place = site.captures(header.get(2)?.as_str());
    let name = header.get(1)?.as_str();
    Some(Panic {
        name,
        site: place.as_ref().and_then(|p| p.get(1)).map(|m| m.as_str()),
        bare_site: place.is_some_and(|p| {
            &p[2] == ":" && p[3].is_empty() && !sensitive_label(name) && !sensitive_label(&p[1])
        }),
    })
}

enum Scalar {
    Integer(i16),
    Bool(bool),
}

impl Scalar {
    fn parse(input: &str) -> Option<Self> {
        match input {
            "true" => return Some(Self::Bool(true)),
            "false" => return Some(Self::Bool(false)),
            _ => {}
        }
        let digits = input.strip_prefix('-').unwrap_or(input);
        if digits.is_empty()
            || digits.len() > 3
            || (digits.starts_with('0') && input != "0")
            || !digits.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        Some(Self::Integer(input.parse().ok()?))
    }
}

impl fmt::Display for Scalar {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Integer(value) => value.fmt(f),
            Self::Bool(value) => value.fmt(f),
        }
    }
}

struct Pair(Scalar, Scalar);

enum Block {
    Header,
    Left,
    Right(Scalar),
    End(Pair),
    Complete(Pair),
    Omitted,
}

#[derive(Default)]
pub(super) struct Assertion(Option<Block>);

impl Assertion {
    pub fn seen(&self) -> bool {
        self.0.is_some()
    }

    // Any competing marker makes attribution ambiguous, even after a complete block.
    pub fn inspect(&mut self, exact: Option<&str>, line: &str) {
        let marker = is_panic(line)
            || line.starts_with("assertion `left")
            || line.starts_with("left:")
            || line.starts_with("right:");
        self.0 = match self.0.take() {
            None if !marker => None,
            None if exact.and_then(panic).is_some_and(|p| p.bare_site) => Some(Block::Header),
            Some(Block::Header) if exact == Some("assertion `left == right` failed") => {
                Some(Block::Left)
            }
            Some(Block::Left) => exact
                .and_then(|s| s.strip_prefix("  left: "))
                .and_then(Scalar::parse)
                .map(Block::Right)
                .or(Some(Block::Omitted)),
            Some(Block::Right(left)) => exact
                .and_then(|s| s.strip_prefix(" right: "))
                .and_then(Scalar::parse)
                .map(|right| Block::End(Pair(left, right)))
                .or(Some(Block::Omitted)),
            Some(Block::End(pair))
                if exact.is_some_and(|s| {
                    s.is_empty()
                        || s.starts_with("note: run with `RUST_BACKTRACE=")
                        || s == "stack backtrace:"
                }) =>
            {
                Some(Block::Complete(pair))
            }
            Some(Block::Complete(pair)) if !marker => Some(Block::Complete(pair)),
            _ => Some(Block::Omitted),
        };
    }

    pub fn ambiguous_boundary(&mut self) {
        if self.seen() {
            self.0 = Some(Block::Omitted);
        }
    }

    pub fn pair(&self) -> Option<String> {
        let Block::Complete(Pair(left, right)) = self.0.as_ref()? else {
            return None;
        };
        Some(format!("left: {left}, right: {right}"))
    }
}
