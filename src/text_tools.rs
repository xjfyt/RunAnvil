//! Small read-only text commands run inside the supervised worker.
//! Buffer a bounded reply so a bad later operand cannot look like a complete result.

use std::borrow::Cow;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Component, Path};

const MAX_FILES: usize = 32;
const MAX_LINE: usize = 256 * 1024;
pub(crate) const MAX_INPUT: usize = 16 * 1024 * 1024;
const MAX_OUTPUT: usize = 1024 * 1024;
const SLICE: &str = "slice [--batch] [-C N | --context N] [-N | --no-line-number] [--] FILE:START-END|FILE:LINE ...";
const COMPACT: &str = "compact [--] FILE ...";

pub fn run(command: &str, args: &[String]) -> Result<(), String> {
    let label = if command == "slice-batch" {
        "slice"
    } else {
        command
    };
    let root = std::env::current_dir().map_err(|e| format!("{label}: {e}"))?;
    let output = render(&root, command, args).map_err(|e| format!("{label}: {e}"))?;
    let mut stdout = io::stdout().lock();
    stdout
        .write_all(output.as_bytes())
        .and_then(|()| stdout.flush())
        .map_err(|e| format!("{label}: {e}"))
}

fn render(root: &Path, command: &str, args: &[String]) -> Result<String, String> {
    if command == "compact-lines" {
        let [file] = args else {
            return Err("expected one file".into());
        };
        let root = root.canonicalize().map_err(|e| e.to_string())?;
        return numbered_compact(&root, file);
    }
    let usage = match command {
        "slice" | "slice-batch" => SLICE,
        "compact" => COMPACT,
        _ => return Err("unknown text command".into()),
    };
    let mut context = 10;
    let mut numbers = true;
    let mut positional = false;
    let mut files = Vec::new();
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        if positional || !arg.starts_with('-') {
            if files.len() >= MAX_FILES {
                return Err("at most 32 files or ranges per request".into());
            }
            files.push(arg);
        } else if arg == "--" {
            positional = true;
        } else if matches!(arg, "-h" | "--help") {
            return Ok(format!("usage: {usage}\n"));
        } else if command == "compact" {
            return Err(usage.into());
        } else if matches!(arg, "-N" | "--no-line-number") {
            numbers = false;
        } else {
            let value = match arg {
                "-C" | "--context" => args.next(),
                _ => arg
                    .strip_prefix("-C")
                    .or_else(|| arg.strip_prefix("--context=")),
            };
            context = value.and_then(decimal).ok_or(usage)?;
        }
    }
    if files.is_empty() {
        return Err(usage.into());
    }

    let root = root.canonicalize().map_err(|e| e.to_string())?;
    if command != "compact" {
        return render_slices(&root, &files, context, numbers, command == "slice-batch");
    }
    let mut budget = MAX_INPUT;
    let mut output = String::new();
    let mut fold = Fold::default();
    for operand in files {
        scan(&root, operand, &mut budget, 1, |_, line| {
            fold.push(&mut output, &clean(line))
        })?;
    }
    fold.flush(&mut output)?;
    // The last logical line is terminated once, including when it is empty.
    if output == "\n" || output.ends_with("\n\n") {
        output.pop();
    }
    Ok(output)
}

struct Section<'a> {
    name: &'a str,
    start: usize,
    end: usize,
    total: usize,
    body: String,
}

fn render_slices(
    root: &Path,
    files: &[&str],
    context: usize,
    numbers: bool,
    batch: bool,
) -> Result<String, String> {
    // Keep input order for rendering. Only identical path spellings share a
    // scan, so every distinct operand still passes through open_file.
    let mut sections = Vec::with_capacity(files.len());
    let mut groups: Vec<(&str, Vec<usize>)> = Vec::new();
    for (i, operand) in files.iter().enumerate() {
        let (name, start, end) =
            range(operand, context).ok_or_else(|| format!("invalid spec '{operand}'"))?;
        sections.push(Section {
            name,
            start,
            end,
            total: 0,
            body: String::new(),
        });
        if let Some((_, group)) = groups.iter_mut().find(|(path, _)| *path == name) {
            group.push(i);
        } else {
            groups.push((name, vec![i]));
        }
    }

    let mut budget = MAX_INPUT;
    let mut remaining = MAX_OUTPUT;
    for (name, mut group) in groups {
        // Ordinary slice counts every requested range, even on a shared scan.
        let copies = if batch { 1 } else { group.len() };
        group.sort_unstable_by_key(|&i| sections[i].start);
        let mut pending = group.iter().copied().peekable();
        let mut active = Vec::new();
        let total = scan(root, name, &mut budget, copies, |index, line| {
            while let Some(i) = pending.next_if(|&i| sections[i].start <= index) {
                active.push(i);
            }
            active.retain(|&i| sections[i].end >= index);
            if active.is_empty() {
                // scan still validates the unselected tail and counts lines.
                return Ok(());
            }
            let prefix = if numbers {
                format!("{index}: ")
            } else {
                String::new()
            };
            let cost = (prefix.len() + line.len() + 1) * active.len();
            remaining = remaining.checked_sub(cost).ok_or("output exceeds 1 MiB")?;
            for &i in &active {
                let body = &mut sections[i].body;
                body.push_str(&prefix);
                body.push_str(line);
                body.push('\n');
            }
            Ok(())
        })?;
        for i in group {
            sections[i].total = total;
        }
    }

    // Recheck with headers and separators included before writing any bytes.
    let mut output = String::new();
    for Section {
        name,
        start,
        end,
        total,
        body,
    } in sections
    {
        if !output.is_empty() {
            append(&mut output, "\n")?;
        }
        let (last, suffix) = if start > total {
            (end, ", past EOF")
        } else {
            (end.min(total), "")
        };
        append(
            &mut output,
            &format!("==> {name}:{start}-{last} (of {total}{suffix}) <==\n"),
        )?;
        append(&mut output, &body)?;
    }
    Ok(output)
}

/// Keep line identity before display cleanup. Do not collapse differing
/// progress lines, merge separated runs, or parse a marker from the input.
fn numbered_compact(root: &Path, file: &str) -> Result<String, String> {
    fn emit(out: &mut String, first: usize, last: usize, line: &str) -> Result<(), String> {
        if first == last {
            append(out, &format!("{first}: "))?;
        } else {
            append(out, &format!("{first}-{last} (x{}): ", last - first + 1))?;
        }
        let text = clean(line);
        // A bare CR must not erase the line number during terminal cleanup.
        if text.contains('\r') {
            append(out, &text.replace('\r', "\\r"))?;
        } else {
            append(out, &text)?;
        }
        append(out, "\n")
    }

    let mut budget = MAX_INPUT;
    let mut output = String::new();
    let mut first = 0;
    let mut prior = String::new();
    let mut repeated = false;
    let count = scan(root, file, &mut budget, 1, |number, line| {
        if first == 0 || prior != line {
            if first != 0 {
                emit(&mut output, first, number - 1, &prior)?;
            }
            first = number;
            prior.clear();
            prior.push_str(line);
        } else {
            repeated = true;
        }
        Ok(())
    })?;
    if count != 0 {
        emit(&mut output, first, count, &prior)?;
    }
    if repeated {
        append(
            &mut output,
            "[xN = identical source rows. Distinct operations and rate unknown.]\n",
        )?;
    }
    append(&mut output, &format!("[sourceLines={count}]\n"))?;
    Ok(output)
}

fn decimal(s: &str) -> Option<usize> {
    if s.bytes().all(|b| b.is_ascii_digit()) {
        s.parse().ok()
    } else {
        None
    }
}

fn range(spec: &str, context: usize) -> Option<(&str, usize, usize)> {
    let (name, spec) = spec.rsplit_once(':')?;
    if let Some((a, b)) = spec.split_once('-') {
        let (start, end) = (decimal(a)?, decimal(b)?);
        (start > 0 && start <= end).then_some((name, start, end))
    } else {
        let center = decimal(spec).filter(|n| *n > 0)?;
        Some((
            name,
            center.saturating_sub(context).max(1),
            center.checked_add(context)?,
        ))
    }
}

pub(crate) fn append(out: &mut String, text: &str) -> Result<(), String> {
    if text.len() > MAX_OUTPUT - out.len() {
        return Err("output exceeds 1 MiB".into());
    }
    out.push_str(text);
    Ok(())
}

fn linked(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    meta.is_symlink()
}

pub(crate) fn open_file(root: &Path, name: &str) -> io::Result<File> {
    let invalid = || io::Error::other("expected a relative regular file without links");
    if name.is_empty()
        || name == "-"
        || name.starts_with(['/', '\\'])
        || matches!(name.rsplit(['/', '\\']).next(), Some("" | "."))
        || name.contains(':')
        || name.chars().any(char::is_control)
        || name.split(['/', '\\']).any(|part| part == "..")
    {
        return Err(invalid());
    }
    let mut path = root.to_path_buf();
    for part in Path::new(name).components() {
        match part {
            Component::CurDir => continue,
            Component::Normal(part) => path.push(part),
            _ => return Err(invalid()),
        }
        if linked(&path.symlink_metadata()?) {
            return Err(invalid());
        }
    }
    if !path.metadata()?.is_file() || !path.canonicalize()?.starts_with(root) {
        return Err(invalid());
    }
    let mut options = File::options();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(&path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || linked(&metadata) {
        return Err(invalid());
    }
    Ok(file)
}

// Charge actual bytes as they arrive, without allocating a whole file or
// trusting its initial length while another process may be writing.
pub(crate) fn scan(
    root: &Path,
    name: &str,
    budget: &mut usize,
    copies: usize,
    mut visit: impl FnMut(usize, &str) -> Result<(), String>,
) -> Result<usize, String> {
    let file = open_file(root, name).map_err(|e| format!("{name}: {e}"))?;
    #[cfg(test)]
    tests::SCANS.with(|n| n.set(n.get() + 1));
    let mut reader = BufReader::new(file.take((*budget / copies + 1) as u64));
    let mut bytes = Vec::new();
    let mut count = 0;
    loop {
        bytes.clear();
        let read = reader
            .by_ref()
            .take((MAX_LINE + 1) as u64)
            .read_until(b'\n', &mut bytes)
            .map_err(|e| format!("{name}: {e}"))?;
        if read == 0 {
            return Ok(count);
        }
        let charge = read * copies;
        if charge > *budget {
            return Err("total input exceeds 16 MiB".into());
        }
        if read > MAX_LINE {
            return Err(format!("{name}: line exceeds 256 KiB"));
        }
        *budget -= charge;
        let text = std::str::from_utf8(&bytes)
            .ok()
            .filter(|s| !s.contains('\0'))
            .ok_or_else(|| format!("{name}: expected UTF-8 text without NUL"))?;
        let line = text
            .strip_suffix('\n')
            .map_or(text, |s| s.strip_suffix('\r').unwrap_or(s));
        count += 1;
        visit(count, line)?;
    }
}

// Strip complete ANSI CSI sequences. A malformed escape must not eat later text.
fn clean(line: &str) -> Cow<'_, str> {
    if !line.contains("\x1b[") {
        return Cow::Borrowed(line);
    }
    let mut out = String::with_capacity(line.len());
    let mut remaining = line;
    while let Some((prefix, suffix)) = remaining.split_once("\x1b[") {
        out.push_str(prefix);
        let tail = suffix.trim_start_matches(|c| (' '..='?').contains(&c));
        if tail.starts_with(|c| ('@'..='~').contains(&c)) {
            remaining = &tail[1..];
        } else {
            out.push_str("\x1b[");
            remaining = suffix;
        }
    }
    out.push_str(remaining);
    Cow::Owned(out)
}

// A message merely starting with "Checking" may be a diagnostic. Accept a
// package name and optional Cargo version/path, never arbitrary trailing text.
fn build_progress(line: &str) -> bool {
    let Some(("Compiling" | "Checking" | "Fresh", detail)) = line.trim_start().split_once(' ')
    else {
        return false;
    };
    let (package, rest) = detail.split_once(' ').unwrap_or((detail, ""));
    if package.is_empty()
        || !package
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
    {
        return false;
    }
    if rest.is_empty() {
        return true;
    }
    let (version, path) = rest.split_once(' ').unwrap_or((rest, ""));
    matches!(version.as_bytes(), [b'v', b'0'..=b'9', ..])
        && (path.is_empty() || (path.starts_with('(') && path.ends_with(')')))
}

#[derive(Default)]
struct Fold {
    lines: Vec<String>,
    count: usize,
    progress: bool,
}

impl Fold {
    fn push(&mut self, output: &mut String, line: &str) -> Result<(), String> {
        let progress = build_progress(line);
        if self.count != 0 && (self.progress != progress || (!progress && self.lines[0] != line)) {
            self.flush(output)?;
        }
        self.progress = progress;
        // Keep only enough originals to emit an unfolded short sequence.
        if self.count == 0 || (progress && self.count < 4) {
            self.lines.push(line.to_owned());
        }
        self.count += 1;
        Ok(())
    }

    fn flush(&mut self, output: &mut String) -> Result<(), String> {
        let n = self.count;
        if self.progress && n >= 5 {
            append(
                output,
                &format!("[folded {n} build/compile progress lines]\n"),
            )?;
        } else {
            for line in &self.lines {
                append(output, line)?;
                append(output, "\n")?;
            }
            if !self.progress && n == 2 {
                append(output, &self.lines[0])?;
                append(output, "\n")?;
            } else if !self.progress && n >= 3 {
                append(output, &format!("... [repeated {} more times]\n", n - 1))?;
            }
        }
        self.lines.clear();
        self.count = 0;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    thread_local! {
        pub(super) static SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let dir = std::env::temp_dir().join(format!(
                "runanvil-text-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&dir).unwrap();
            Self(dir)
        }

        fn file(&self, name: &str, text: impl AsRef<[u8]>) {
            fs::write(self.0.join(name), text).unwrap();
        }

        fn call(&self, command: &str, args: &[&str]) -> Result<String, String> {
            render(
                &self.0,
                command,
                &args.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
            )
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn slice_preserves_multi_file_headers_and_utf8() {
        let fix = Fixture::new();
        fix.file("source.txt", "alpha\r\nbeta\r\ngamma");
        fix.file("中文 数据.txt", "A 10\nB 20\n");
        fix.file("a'b.txt", "abc\n");
        assert_eq!(
            fix.call("slice", &["source.txt:2-3", "中文 数据.txt:1-1"])
                .unwrap(),
            "==> source.txt:2-3 (of 3) <==\n2: beta\n3: gamma\n\n==> 中文 数据.txt:1-1 (of 2) <==\n1: A 10\n"
        );
        assert_eq!(
            fix.call("slice", &["a'b.txt:1-1"]).unwrap(),
            "==> a'b.txt:1-1 (of 1) <==\n1: abc\n"
        );
    }

    #[test]
    fn slice_reports_actual_counts_and_context() {
        let fix = Fixture::new();
        fix.file("-f", "x\n\ny\n");
        fix.file("empty", "");
        assert_eq!(
            fix.call("slice", &["-N", "-C", "1", "--", "-f:3"]).unwrap(),
            "==> -f:2-3 (of 3) <==\n\ny\n"
        );
        assert_eq!(
            fix.call("slice", &["--context=0", "--", "-f:2"]).unwrap(),
            "==> -f:2-2 (of 3) <==\n2: \n"
        );
        assert_eq!(
            fix.call("slice", &["empty:9-12"]).unwrap(),
            "==> empty:9-12 (of 0, past EOF) <==\n"
        );
        assert_eq!(range("p:20", 10), Some(("p", 10, 30)));
        assert_eq!(range("p:1", usize::MAX), None);
        for spec in [
            "p",
            "p:0",
            "p:1-",
            "p:-1",
            "p:4-2",
            "p:1-2-3",
            "p:+9",
            "p:18446744073709551616",
        ] {
            assert!(
                fix.call("slice", &[spec])
                    .unwrap_err()
                    .contains("invalid spec"),
                "{spec}"
            );
        }
    }

    #[test]
    fn slices_scan_once_per_exact_name_but_emit_in_request_order() {
        let fix = Fixture::new();
        fix.file("a", "一\r\n二\n三");
        fix.file("b", "x\n");
        for command in ["slice", "slice-batch"] {
            SCANS.set(0);
            assert_eq!(
                fix.call(command, &["-C1", "a:3", "b:1-1", "a:1-2", "a:3", "a:7-9"])
                    .unwrap(),
                concat!(
                    "==> a:2-3 (of 3) <==\n2: 二\n3: 三\n\n",
                    "==> b:1-1 (of 1) <==\n1: x\n\n",
                    "==> a:1-2 (of 3) <==\n1: 一\n2: 二\n\n",
                    "==> a:2-3 (of 3) <==\n2: 二\n3: 三\n\n",
                    "==> a:7-9 (of 3, past EOF) <==\n",
                )
            );
            assert_eq!(SCANS.get(), 2);
            SCANS.set(0);
            assert_eq!(
                fix.call(command, &["-N", "--", "a:3-3", "./a:1-1", "a:2-2"])
                    .unwrap(),
                concat!(
                    "==> a:3-3 (of 3) <==\n三\n\n",
                    "==> ./a:1-1 (of 3) <==\n一\n\n",
                    "==> a:2-2 (of 3) <==\n二\n",
                )
            );
            assert_eq!(SCANS.get(), 2);
        }
    }

    #[test]
    fn shared_scans_validate_the_unselected_tail_before_returning() {
        let fix = Fixture::new();
        fix.file("first", "valid\n");
        for command in ["slice", "slice-batch"] {
            let args = ["first:1-1", "tail:1-1", "tail:1-1"];
            for invalid in [0, 0xff] {
                fix.file("tail", [b'x', b'\n', invalid]);
                assert!(fix.call(command, &args).unwrap_err().contains("UTF-8"));
            }
            fix.file("tail", format!("x\n{}\n", "a".repeat(MAX_LINE)));
            assert!(fix.call(command, &args).unwrap_err().contains("256 KiB"));
            assert!(
                fix.call(command, &["first:1-1"; MAX_FILES + 1])
                    .unwrap_err()
                    .contains("32")
            );
        }
    }

    #[test]
    fn batch_counts_distinct_spellings_and_ordinary_slice_counts_ranges() {
        let fix = Fixture::new();
        let line = "a".repeat(MAX_LINE - 1) + "\n";
        fix.file("half", line.repeat(MAX_INPUT / MAX_LINE / 2));
        fix.file("extra", "x");
        let same = ["half:40-41"; 2];
        assert!(fix.call("slice", &same).is_ok());
        let err = fix
            .call("slice", &["half:40-41", "extra:9-9", "half:40-41"])
            .unwrap_err();
        assert!(err.contains("16 MiB"), "{err}");
        SCANS.set(0);
        let reply = fix.call("slice-batch", &["half:40-41"; MAX_FILES]).unwrap();
        assert_eq!(SCANS.get(), 1);
        assert_eq!(reply.matches("past EOF").count(), MAX_FILES);
        assert!(
            fix.call("slice-batch", &["half:40-41", "./half:40-41", "half:40-41"])
                .is_ok()
        );
        let err = fix
            .call("slice-batch", &["half:40-41", "./half:40-41", "extra:9-9"])
            .unwrap_err();
        assert!(err.contains("16 MiB"), "{err}");
    }

    #[test]
    fn batch_shares_the_output_limit_across_sections_and_headers() {
        let fix = Fixture::new();
        let line = "a".repeat(MAX_LINE - 1) + "\n";
        fix.file("line", &line);
        fix.file("other", &line);
        // Four unnumbered bodies fit exactly, their headers do not.
        let args = ["-N", "line:1", "other:1", "line:1", "other:1"];
        assert!(
            fix.call("slice-batch", &args)
                .unwrap_err()
                .contains("output")
        );
        assert!(
            fix.call("slice-batch", &["line:1"; MAX_FILES])
                .unwrap_err()
                .contains("output")
        );
    }

    #[test]
    fn numbered_runs_keep_positions_and_reject_partial_evidence() {
        let fix = Fixture::new();
        fix.file("events", "中\r\n中\r\n\n... [repeated 9 more times]\n中");
        assert_eq!(
            fix.call("compact-lines", &["events"]).unwrap(),
            concat!(
                "1-2 (x2): 中\n3: \n4: ... [repeated 9 more times]\n5: 中\n",
                "[xN = identical source rows. Distinct operations and rate unknown.]\n",
                "[sourceLines=5]\n"
            )
        );
        fix.file("events", "");
        assert_eq!(
            fix.call("compact-lines", &["events"]).unwrap(),
            "[sourceLines=0]\n"
        );
        fix.file("events", b"a\nb\n\xff");
        assert!(fix.call("compact-lines", &["events"]).is_err());
        assert!(fix.call("compact-lines", &["../events"]).is_err());
    }

    #[test]
    fn compact_keeps_diagnostics_and_folds_only_adjacent_runs() {
        let fix = Fixture::new();
        let mut log = String::new();
        for i in 0..5 {
            log.push_str(&format!("   Compiling crate{i} v0.1\r\n"));
        }
        log.push_str("\x1b[31merror: major issue\x1b[0m\n");
        fix.file("build.log", &log);
        assert_eq!(
            fix.call("compact", &["build.log"]).unwrap(),
            "[folded 5 build/compile progress lines]\nerror: major issue\n"
        );
        fix.file(
            "other",
            "中文\n\x1b[1;32m中文\x1b[0m\n中文\nChecking abc failed\n中文\n中文",
        );
        assert_eq!(
            fix.call("compact", &["other"]).unwrap(),
            "中文\n... [repeated 2 more times]\nChecking abc failed\n中文\n中文\n"
        );
        assert!(!build_progress("Checking abc failed"));
        assert_eq!(clean("x\x1b[12中文"), "x\x1b[12中文");
        fix.file("short", "   Fresh a v1.2.3 (/path one)\nChecking c\n");
        assert_eq!(
            fix.call("compact", &["short"]).unwrap(),
            "   Fresh a v1.2.3 (/path one)\nChecking c\n"
        );
        fix.file("first", "one\none");
        fix.file("second", "one\ntwo\n");
        assert_eq!(
            fix.call("compact", &["first", "second"]).unwrap(),
            "one\n... [repeated 2 more times]\ntwo\n"
        );
    }

    #[test]
    fn invalid_inputs_produce_no_partial_reply() {
        let fix = Fixture::new();
        fix.file("good", "good\n");
        fix.file("bad", [b'a', b'\n', 0xff]);
        fix.file("data.bin", [0]);
        for invalid in [
            "-",
            ".",
            "good/",
            "good/.",
            "missing",
            "../outside",
            "a/../good",
            "a\\..\\good",
            "C:good",
            "good:stream",
            "/good",
            "\\\\server\\file",
            "bad",
            "data.bin",
        ] {
            assert!(
                fix.call("compact", &["--", "good", invalid]).is_err(),
                "{invalid}"
            );
        }
        assert!(
            fix.call("slice", &["bad:1-1"])
                .unwrap_err()
                .contains("UTF-8")
        );
        assert!(fix.call("compact", &[]).is_err());
        assert!(fix.call("compact", &["--bad", "good"]).is_err());
        assert!(fix.call("slice", &["--context", "oops", "good:1"]).is_err());
        assert!(fix.call("compact", &["good"; MAX_FILES + 1]).is_err());
    }

    #[test]
    fn file_and_directory_links_are_refused() {
        let fix = Fixture::new();
        let other = Fixture::new();
        other.file("outside", "text");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(other.0.join("outside"), fix.0.join("link")).unwrap();
            std::os::unix::fs::symlink(&other.0, fix.0.join("dir")).unwrap();
        }
        #[cfg(windows)]
        {
            // Some Windows accounts do not have permission to create symbolic links.
            if let Err(error) =
                std::os::windows::fs::symlink_file(other.0.join("outside"), fix.0.join("link"))
            {
                if error.raw_os_error() == Some(1314) {
                    return;
                }
                panic!("could not create test link: {error}");
            }
            std::os::windows::fs::symlink_dir(&other.0, fix.0.join("dir")).unwrap();
        }
        assert!(fix.call("slice", &["link:1"]).is_err());
        assert!(fix.call("compact", &["dir/outside"]).is_err());
    }

    #[test]
    fn budgets_include_newlines_unselected_bytes_and_repeated_reads() {
        let fix = Fixture::new();
        fix.file("long", "a".repeat(MAX_LINE) + "\n");
        assert!(
            fix.call("slice", &["long:2-3"])
                .unwrap_err()
                .contains("256 KiB")
        );
        let line = "b".repeat(MAX_LINE - 1) + "\n";
        fix.file("text", line.repeat(4));
        assert!(
            fix.call("slice", &["text:1-4"])
                .unwrap_err()
                .contains("output")
        );
        assert!(
            fix.call("slice", &["text:1-1"; 4])
                .unwrap_err()
                .contains("output")
        );
        let err = fix.call("slice", &["text:5-6"; 17]).unwrap_err();
        assert!(err.contains("16 MiB"), "{err}");
        assert_eq!(
            fix.call("compact", &["text"]).unwrap(),
            line + "... [repeated 3 more times]\n"
        );
    }
}
