//! Small read-only text commands run inside the supervised worker.
//! Buffer a bounded reply so a bad later operand cannot look like a complete result.

use std::borrow::Cow;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Component, Path};

const MAX_FILES: usize = 32;
const MAX_LINE: usize = 256 * 1024;
const MAX_INPUT: usize = 16 * 1024 * 1024;
const MAX_OUTPUT: usize = 1024 * 1024;
const SLICE: &str =
    "slice [-C N | --context N] [-N | --no-line-number] [--] FILE:START-END|FILE:LINE ...";
const COMPACT: &str = "compact [--] FILE ...";

pub fn run(command: &str, args: &[String]) -> Result<(), String> {
    let root = std::env::current_dir().map_err(|e| format!("{command}: {e}"))?;
    let output = render(&root, command, args).map_err(|e| format!("{command}: {e}"))?;
    let mut stdout = io::stdout().lock();
    stdout
        .write_all(output.as_bytes())
        .and_then(|()| stdout.flush())
        .map_err(|e| format!("{command}: {e}"))
}

fn render(root: &Path, command: &str, args: &[String]) -> Result<String, String> {
    let usage = match command {
        "slice" => SLICE,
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
        } else if command != "slice" {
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
    let mut budget = MAX_INPUT;
    let mut output = String::new();
    let mut fold = Fold::default();
    for operand in files {
        if command == "slice" {
            let (name, start, end) =
                range(operand, context).ok_or_else(|| format!("invalid spec '{operand}'"))?;
            let mut body = String::new();
            let total = scan(&root, name, &mut budget, |index, line| {
                if (start..=end).contains(&index) {
                    if numbers {
                        append(&mut body, &format!("{index}: "))?;
                    }
                    append(&mut body, line)?;
                    append(&mut body, "\n")?;
                }
                Ok(())
            })?;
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
        } else {
            scan(&root, operand, &mut budget, |_, line| {
                fold.push(&mut output, &clean(line))
            })?;
        }
    }
    if command == "compact" {
        fold.flush(&mut output)?;
        // The last logical line is terminated once, including when it is empty.
        if output == "\n" || output.ends_with("\n\n") {
            output.pop();
        }
    }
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

fn append(out: &mut String, text: &str) -> Result<(), String> {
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

// Count each read, including repeated ranges of the same file. Never allocate a
// whole file or trust its initial length while another process may be writing.
fn scan(
    root: &Path,
    name: &str,
    budget: &mut usize,
    mut visit: impl FnMut(usize, &str) -> Result<(), String>,
) -> Result<usize, String> {
    let file = open_file(root, name).map_err(|e| format!("{name}: {e}"))?;
    let mut reader = BufReader::new(file.take((*budget + 1) as u64));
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
        if read > *budget {
            return Err("total input exceeds 16 MiB".into());
        }
        if read > MAX_LINE {
            return Err(format!("{name}: line exceeds 256 KiB"));
        }
        *budget -= read;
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
