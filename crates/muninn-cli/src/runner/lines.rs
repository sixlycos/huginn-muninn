//! Count physical source rows. Never infer coverage by matching the preview's text.
use memchr::{memchr, memchr_iter};

pub(super) fn git(program: &str) -> bool {
    let name = program.rsplit(['/', '\\']).next().unwrap_or_default();
    name.eq_ignore_ascii_case("git") || name.eq_ignore_ascii_case("git.exe")
}

#[derive(Default)]
pub(super) struct Lines {
    breaks: usize,
    open: bool,
    invalid: bool,
    // A UTF-8 character can span two reads. Keep at most three bytes between reads on stack.
    partial: [u8; 7],
    partial_len: u8,
}

impl Lines {
    pub(super) fn push(&mut self, bytes: &[u8]) {
        if self.invalid || bytes.is_empty() {
            return;
        }
        if memchr(0, bytes).is_some() {
            self.invalid = true;
            return;
        }
        self.breaks += memchr_iter(b'\n', bytes).count();
        self.open = !bytes.ends_with(b"\n");

        let mut rest = bytes;
        let plen = self.partial_len as usize;
        if plen > 0 {
            let take = rest.len().min(4);
            self.partial[plen..plen + take].copy_from_slice(&rest[..take]);
            let total = plen + take;
            match std::str::from_utf8(&self.partial[..total]) {
                Ok(_) => {
                    self.partial_len = 0;
                    rest = &rest[take..];
                }
                Err(e) if e.error_len().is_some() => {
                    self.invalid = true;
                    return;
                }
                Err(e) => {
                    let valid = e.valid_up_to();
                    if valid == 0 {
                        self.partial_len = total as u8;
                        return;
                    }
                    let Some(consumed_from_rest) = valid.checked_sub(plen) else {
                        self.invalid = true;
                        return;
                    };
                    self.partial_len = 0;
                    rest = &rest[consumed_from_rest..];
                }
            }
        }

        if !rest.is_empty() {
            if let Err(e) = std::str::from_utf8(rest) {
                if e.error_len().is_some() {
                    self.invalid = true;
                } else {
                    let tail = &rest[e.valid_up_to()..];
                    self.partial[..tail.len()].copy_from_slice(tail);
                    self.partial_len = tail.len() as u8;
                }
            }
        }
    }

    pub(super) fn finish(self) -> Option<usize> {
        (!self.invalid && self.partial_len == 0).then_some(self.breaks + usize::from(self.open))
    }
}

pub(super) fn visible(first: &str, last: &str, raw_tail: &[u8]) -> usize {
    // A clipped prefix only contains complete rows up to its last LF.
    let head = memchr_iter(b'\n', first.as_bytes()).count();
    if last.is_empty() {
        return head;
    }
    // The suffix is always shorter than the retained tail. Check the ORIGINAL
    // preceding byte, not the ellipsis or a reconstructed string.
    let start = raw_tail.len() - last.len();
    let partial = raw_tail[start - 1] != b'\n';
    let tail = memchr_iter(b'\n', last.as_bytes()).count() + usize::from(!last.ends_with('\n'));
    head + tail - usize::from(partial)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::Capture;

    #[test]
    fn preview_counts_occurrences_and_preserves_line_boundaries() {
        for input in [
            "",
            "\n",
            "a\n".repeat(10).as_str(),
            "one very long line with no LF",
            "x\r\nx\r\n\r\nz",
            "一\n🦅\n最後",
            "ab\n\nc\n…\nx\n",
        ] {
            for limit in 1..=input.len() + 1 {
                let capture = Capture::drain(input.as_bytes(), limit, false, true).unwrap();
                assert_eq!(capture.lines, Some(input.split_inclusive('\n').count()));
                let (text, cut, n) = capture.preview(limit);
                assert!(text.len() <= limit);
                let (a, b) = if input.len() <= limit {
                    (input.len(), 0)
                } else if limit < 3 {
                    (0, 0)
                } else {
                    let keep = limit - 3;
                    (
                        input.floor_char_boundary(keep / 2),
                        input.len() - input.ceil_char_boundary(input.len() - keep.div_ceil(2)),
                    )
                };
                let mut start = 0;
                let expected = input
                    .split_inclusive('\n')
                    .filter(|row| {
                        let end = start + row.len();
                        let complete = end <= a || start >= input.len() - b;
                        start = end;
                        complete
                    })
                    .count();
                assert_eq!(n, Some(expected), "{input:?} at {limit}: {text:?}");
                assert_eq!(cut, input.len() > limit);
            }
        }
    }

    #[test]
    fn validate_the_whole_stream_including_hidden_bytes() {
        for invalid in [b"hi\0x".as_slice(), b"\xff", b"\xe2", b"ok\n\xc0\n"] {
            let mut lines = Lines::default();
            lines.push(invalid);
            assert_eq!(lines.finish(), None);
        }
        let mut lines = Lines::default();
        for byte in "a\n🦅\n終".as_bytes() {
            lines.push(&[*byte]);
        }
        assert_eq!(lines.finish(), Some(3));
        assert!(git("/usr/bin/git") && git(r"C:\bin\git.exe") && !git("git-lfs"));
    }
}
