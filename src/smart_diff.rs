//! Compact, exact-line move detection for a supervised worker. This is a
//! location report, not a patch. No syntax guesses or whitespace normalization.
use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::path::Path;

const MAX_BYTES: usize = 4 * 1024 * 1024;
const MAX_LINES: usize = 100_000;
const MAX_ROWS: usize = 60;
const MAX_REPORT: usize = 12 * 1024;
const MAX_SNIPPET: usize = 120;

fn input(root: &Path, name: &str) -> Result<String, String> {
    let mut bytes = Vec::new();
    crate::text_tools::open_file(root, name)
        .and_then(|f| f.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes))
        .map_err(|e| e.to_string())?;
    if bytes.len() > MAX_BYTES {
        return Err("file exceeds 4 MiB".into());
    }
    String::from_utf8(bytes)
        .ok()
        .filter(|s| !s.contains('\0'))
        .ok_or_else(|| "expected UTF-8 text without NUL".into())
}

pub fn run(args: &[String]) -> Result<i32, String> {
    let [before, after] = args else {
        return Err("expected two files".into());
    };
    let root = std::env::current_dir()
        .and_then(|dir| dir.canonicalize())
        .map_err(|e| e.to_string())?;
    let before = input(&root, before)?;
    let after = input(&root, after)?;
    let report = compare(&before, &after)?;
    if report.is_empty() {
        return Ok(0);
    }
    let mut stdout = io::stdout().lock();
    stdout
        .write_all(report.as_bytes())
        .and_then(|()| stdout.flush())
        .map_err(|e| e.to_string())?;
    Ok(1)
}

fn lines(text: &str) -> Result<Vec<&str>, String> {
    let result: Vec<_> = text.split_inclusive('\n').take(MAX_LINES + 1).collect();
    if result.len() > MAX_LINES {
        return Err("file exceeds 100000 lines".into());
    }
    Ok(result)
}

// None in the index means ambiguous. Extend unique matches over adjacent
// duplicates in both directions without ever assigning a line twice.
fn pairing(a: &[&str], b: &[&str]) -> (Vec<Option<usize>>, Vec<bool>) {
    fn unique<'a>(lines: &[&'a str]) -> HashMap<&'a str, Option<usize>> {
        let mut index = HashMap::with_capacity(lines.len());
        for (i, &line) in lines.iter().enumerate() {
            index
                .entry(line)
                .and_modify(|v| *v = None)
                .or_insert(Some(i));
        }
        index
    }
    let mut target = vec![None; a.len()];
    let mut taken = vec![false; b.len()];
    {
        let right = unique(b);
        for (line, i) in unique(a) {
            if let (Some(i), Some(&Some(j))) = (i, right.get(line)) {
                target[i] = Some(j);
                taken[j] = true;
            }
        }
    }
    for i in 0..a.len() {
        if target[i].is_none()
            && let Some(j) = if i == 0 {
                Some(0)
            } else {
                target[i - 1].map(|j| j + 1)
            }
            && j < b.len()
            && !taken[j]
            && a[i] == b[j]
        {
            target[i] = Some(j);
            taken[j] = true;
        }
    }
    for i in (0..a.len()).rev() {
        if target[i].is_none()
            && let Some(end) = if i + 1 == a.len() {
                Some(b.len())
            } else {
                target[i + 1]
            }
            && end > 0
            && !taken[end - 1]
            && a[i] == b[end - 1]
        {
            target[i] = Some(end - 1);
            taken[end - 1] = true;
        }
    }
    (target, taken)
}

// Keep exact pairs at their original positions. Find a longest increasing
// subsequence inside each remaining gap. A global LIS alone can report
// the middle of A B C -> C B A as "move 2 -> 2". O(lines log lines).
fn stationary(target: &[Option<usize>], right_len: usize) -> Vec<bool> {
    let mut tails: Vec<usize> = Vec::new();
    let mut previous = vec![None; target.len()];
    let mut keep = vec![false; target.len()];
    let mut start = 0;
    for end in 0..=target.len() {
        if end < target.len() {
            if target[end] != Some(end) {
                continue;
            }
            keep[end] = true;
        }
        let right_end = if end == target.len() { right_len } else { end };
        tails.clear();
        for i in start..end {
            let j = target[i];
            if !j.is_some_and(|k| (start..right_end).contains(&k)) {
                continue;
            }
            let pos = tails.partition_point(|&k| target[k] < j);
            if pos != 0 {
                previous[i] = Some(tails[pos - 1]);
            }
            if let Some(tail) = tails.get_mut(pos) {
                *tail = i;
            } else {
                tails.push(i);
            }
        }
        let mut current = tails.pop();
        while let Some(i) = current {
            keep[i] = true;
            current = previous[i];
        }
        start = end + 1;
    }
    keep
}

#[derive(Default)]
struct Report {
    text: String,
    rows: usize,
    omitted: usize,
}

impl Report {
    fn row(&mut self, render: impl FnOnce() -> String) {
        if self.omitted == 0 && self.rows < MAX_ROWS {
            let value = render();
            if self.text.len() + value.len() < MAX_REPORT - 64 {
                self.text.push_str(&value);
                self.text.push('\n');
                self.rows += 1;
                return;
            }
        }
        self.omitted += 1;
    }

    fn finish(mut self) -> String {
        if self.omitted != 0 {
            self.text
                .push_str(&format!("... {} more changes; use diff -u\n", self.omitted));
        }
        self.text
    }
}

// Keep common context implicit. Both columns are one-based UTF-8 byte
// offsets. Never split a code point, even for two similar Unicode scalars.
fn edit(i: usize, j: usize, a: &str, b: &str) -> String {
    let prefix: usize = a
        .chars()
        .zip(b.chars())
        .take_while(|(x, y)| x == y)
        .map(|(x, _)| x.len_utf8())
        .sum();
    let a = &a[prefix..];
    let b = &b[prefix..];
    let suffix: usize = a
        .chars()
        .rev()
        .zip(b.chars().rev())
        .take_while(|(x, y)| x == y)
        .map(|(x, _)| x.len_utf8())
        .sum();
    let column = prefix + 1;
    let removed = snippet(&a[..a.len() - suffix]);
    let added = snippet(&b[..b.len() - suffix]);
    format!(
        "change {}:{column} {removed} -> {}:{column} {added}",
        i + 1,
        j + 1
    )
}

fn snippet(value: &str) -> String {
    let end = value.floor_char_boundary(MAX_SNIPPET);
    let head = &value[..end];
    if end == value.len() {
        format!("{head:?}")
    } else {
        format!("{head:?}...(+{} bytes)", value.len() - end)
    }
}

fn span(start: usize, len: usize) -> String {
    if len == 1 {
        (start + 1).to_string()
    } else {
        format!("{}-{}", start + 1, start + len)
    }
}

fn compare(before: &str, after: &str) -> Result<String, String> {
    let (a, b) = (lines(before)?, lines(after)?);
    if before == after {
        return Ok(String::new());
    }
    let (target, taken) = pairing(&a, &b);
    let keep = stationary(&target, b.len());
    let mut report = Report::default();
    let mut pos = 0;
    while pos < a.len() {
        if let Some(j) = target[pos]
            && !keep[pos]
        {
            let mut n = 1;
            while pos + n < a.len() && !keep[pos + n] && target[pos + n] == Some(j + n) {
                n += 1;
            }
            report.row(|| {
                format!(
                    "move {} -> {} {}",
                    span(pos, n),
                    span(j, n),
                    snippet(a[pos].trim_end_matches(['\n', '\r']))
                )
            });
            pos += n;
        } else {
            pos += 1;
        }
    }

    // Compare only the gaps between stationary anchors. Elide moved
    // lines on both sides. Unequal gaps stay explicit additions/removals.
    let (mut left, mut right) = (0, 0);
    for i in 0..=a.len() {
        let j = if i == a.len() {
            b.len()
        } else if keep[i] {
            target[i].expect("stationary pair")
        } else {
            continue;
        };
        if i > left || j > right {
            let removed = (left..i).filter(|&k| target[k].is_none());
            let added = (right..j).filter(|&k| !taken[k]);
            if removed.clone().count() == added.clone().count() {
                for (x, y) in removed.zip(added) {
                    if a[x] != b[y] {
                        report.row(|| edit(x, y, a[x], b[y]));
                    }
                }
            } else {
                for x in removed {
                    report.row(|| format!("-{} {}", x + 1, snippet(a[x])));
                }
                for y in added {
                    report.row(|| format!("+{} {}", y + 1, snippet(b[y])));
                }
            }
        }
        left = i + 1;
        right = j + 1;
    }
    Ok(report.finish())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_moved_block_reports_its_span_without_repeating_its_body() {
        let reversed = compare("A\nB\nC\n", "C\nB\nA\n").unwrap();
        assert!(!reversed.contains("2 -> 2"));
        assert!(reversed.contains("1 -> 3") && reversed.contains("3 -> 1"));
        let a = "fn old() {\n    x();\n}\n\n";
        let b = "fn main() {\n    a();\n    b();\n}\n\n";
        let report = compare(&format!("{a}{b}"), &format!("{b}{a}")).unwrap();
        assert_eq!(report, "move 1-4 -> 6-9 \"fn old() {\"\n");
        let edit = compare(
            &format!("{a}{b}"),
            &format!("{b}{a}").replace("x();", "y();"),
        )
        .unwrap();
        assert!(edit.contains("move ") && edit.contains("y"));
    }

    #[test]
    fn whitespace_line_endings_and_partial_unicode_are_real_edits() {
        assert_eq!(
            compare("你好乙\n", "你好丙\n").unwrap(),
            "change 1:7 \"乙\" -> 1:7 \"丙\"\n"
        );
        assert_eq!(
            compare("a\r\n", "a\n").unwrap(),
            "change 1:2 \"\\r\" -> 1:2 \"\"\n"
        );
        assert!(compare("a", "a\n").unwrap().contains("\"\\n\""));
        assert!(
            compare("call()\n", "    call()\n")
                .unwrap()
                .contains("\"    \"")
        );
        assert!(
            compare("\"New York\"\n", "\"NewYork\"\n")
                .unwrap()
                .contains("1:5 \" \"")
        );
    }

    #[test]
    fn exact_equality_insertions_removals_and_duplicate_lines() {
        assert_eq!(compare("", "").unwrap(), "");
        assert_eq!(compare("a\na\n", "a\na\n").unwrap(), "");
        assert_eq!(compare("", "a\n").unwrap(), "+1 \"a\\n\"\n");
        assert_eq!(compare("b\n", "").unwrap(), "-1 \"b\\n\"\n");
        let report = compare("x\nx\ny\nx\n", "x\nx\nx\ny\nx\n").unwrap();
        assert_eq!(report, "+3 \"x\\n\"\n");
    }

    #[test]
    fn output_is_bounded_and_omissions_are_visible() {
        let many = "\u{1b}".repeat(100) + "\n";
        let report = compare("", &many.repeat(100)).unwrap();
        assert!(!report.contains('\u{1b}'));
        assert!(report.contains("more changes"));
        assert!(report.len() <= MAX_REPORT);
        let long = "你".repeat(500);
        let edit = compare(&long, "").unwrap();
        assert!(edit.contains("(+1380 bytes)"));
        assert!(compare("", &"\n".repeat(MAX_LINES + 1)).is_err());
    }

    #[test]
    fn exhaustive_small_reorders_never_lose_a_difference_or_reuse_a_pair() {
        let cases: Vec<_> = (1..64)
            .map(|n| {
                format!("{n:b}")
                    .chars()
                    .skip(1)
                    .map(|c| if c == '0' { "a\n" } else { "b\n" })
                    .collect::<String>()
            })
            .collect();
        for old in &cases {
            for new in &cases {
                assert_eq!(compare(old, new).unwrap().is_empty(), old == new);
                let (a, b) = (lines(old).unwrap(), lines(new).unwrap());
                let (target, taken) = pairing(&a, &b);
                let keep = stationary(&target, b.len());
                let mut seen = vec![false; b.len()];
                let mut last = None;
                for (i, j) in target.iter().copied().enumerate() {
                    if let Some(j) = j {
                        assert_eq!(a[i], b[j]);
                        assert!(!seen[j]);
                        seen[j] = true;
                        if keep[i] {
                            assert!(last.is_none_or(|k| k < j));
                            last = Some(j);
                        }
                    }
                }
                assert_eq!(taken, seen);
            }
        }
    }
}
