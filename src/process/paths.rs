//! Select the first N complete paths from ripgrep's NUL-delimited byte stream.
//! The reader retains at most one stream budget, even for a long unterminated path.

pub(super) struct PathCapture {
    remaining: usize,
    separator: u8,
    committed: usize,
    partial: bool,
    bytes_exceeded: bool,
    pub(super) more: bool,
}

impl PathCapture {
    pub(super) fn new((count, null): (usize, bool)) -> Self {
        Self {
            remaining: count,
            separator: if null { 0 } else { b'\n' },
            committed: 0,
            partial: false,
            bytes_exceeded: false,
            more: false,
        }
    }

    pub(super) fn push(&mut self, input: &[u8], out: &mut Vec<u8>, budget: usize) {
        for part in input.split_inclusive(|&b| b == 0) {
            self.partial = !part.ends_with(&[0]);
            if self.remaining == 0 {
                if !self.partial {
                    self.more = true;
                    break;
                }
                continue;
            }
            if !self.bytes_exceeded {
                if part.len() > budget - out.len() {
                    self.bytes_exceeded = true;
                    out.truncate(self.committed);
                } else {
                    out.extend_from_slice(part);
                    if !self.partial {
                        *out.last_mut().unwrap() = self.separator;
                        self.committed = out.len();
                    }
                }
            }
            if !self.partial {
                self.remaining -= 1;
            }
        }
    }

    // A partial (N+1)th path does not establish that another result exists.
    // Only a clean, complete walk can establish that none were omitted.
    pub(super) fn finish(self, out: &mut Vec<u8>, complete: bool) -> (bool, Option<bool>) {
        out.truncate(self.committed);
        let truncated = self.bytes_exceeded || (self.partial && self.remaining > 0);
        let more = if self.more {
            Some(true)
        } else if complete && !self.partial {
            Some(false)
        } else {
            None
        };
        (truncated, more)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_independent_of_pipe_chunk_size_and_utf8() {
        let input = b"a\nb\0c\xff\0third\0extra\0";
        for width in 1..=input.len() {
            for null in [false, true] {
                let mut paths = PathCapture::new((2, null));
                let mut out = Vec::new();
                for part in input.chunks(width) {
                    paths.push(part, &mut out, 7);
                    if paths.more {
                        break;
                    }
                }
                assert_eq!(paths.finish(&mut out, true), (false, Some(true)));
                assert_eq!(out, if null { &input[..7] } else { b"a\nb\nc\xff\n" });
            }
        }
    }

    #[test]
    fn byte_limit_never_returns_a_partial_path_or_skips_an_earlier_path() {
        for budget in 0..=12 {
            let mut paths = PathCapture::new((3, false));
            let mut out = Vec::new();
            for part in b"xy\0abcdef\0z\0".chunks(2) {
                paths.push(part, &mut out, budget);
                assert!(out.len() <= budget);
            }
            assert_eq!(paths.finish(&mut out, true), (budget < 12, Some(false)));
            let expected = match budget {
                0..=2 => "",
                3..=9 => "xy\n",
                10..=11 => "xy\nabcdef\n",
                _ => "xy\nabcdef\nz\n",
            };
            assert_eq!(out, expected.as_bytes());
        }
    }

    #[test]
    fn failures_and_unterminated_paths_do_not_claim_exhaustion() {
        for (count, end, truncated, more) in [
            (1, "", false, None),
            (2, "unfinished", true, None),
            (1, "unfinished", false, None),
            (1, "finished\0", false, Some(true)),
        ] {
            let mut paths = PathCapture::new((count, true));
            let mut out = Vec::new();
            paths.push(b"a\0", &mut out, 128);
            paths.push(end.as_bytes(), &mut out, 128);
            assert_eq!(paths.finish(&mut out, false), (truncated, more));
            assert_eq!(out, b"a\0");
        }
    }
}
