//! Bounded byte capture with one owner for the direct process and its descendants.

use std::{
    ffi::OsString,
    io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

mod paths;
#[cfg_attr(all(unix, not(target_os = "windows")), path = "process/unix.rs")]
#[cfg_attr(windows, path = "process/windows.rs")]
mod platform;

const POLL_INTERVAL: Duration = Duration::from_millis(2);
const EXIT_DRAIN_GRACE: Duration = Duration::from_millis(150);
const STOP_GRACE: Duration = Duration::from_millis(150);

pub struct ProcessSpec {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub cwd: PathBuf,
    /// Verified command aliases for Windows subprocesses. None leaves PATH empty.
    pub bundle_dir: Option<PathBuf>,
    pub fastsh_root: Option<PathBuf>,
    pub inherit_stdin: bool,
    pub timeout: Duration,
    pub output_limit: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Termination {
    Exited,
    TimedOut,
    Cancelled,
}

#[derive(Debug)]
pub struct ProcessOutput {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub exit_code: Option<i32>,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
    /// True when the child exited and both requested streams finished before forced cleanup.
    pub capture_complete: bool,
    pub termination: Termination,
}

#[derive(Default)]
struct Capture {
    bytes: Vec<u8>,
    truncated: bool,
    eof: bool,
    paths: Option<paths::PathCapture>,
}

impl Capture {
    fn poll_stdout(&mut self, child: &mut platform::Child, limit: usize) -> io::Result<bool> {
        let Some(pipe) = &child.stdout else {
            return Ok(false);
        };
        let progressed = self.poll(pipe, limit)?;
        if self.paths.as_ref().is_some_and(|p| p.more) {
            // ripgrep treats a closed reader as a graceful stop. Keep draining
            // stderr and wait for its real exit status, even on traversal errors.
            child.stdout.take();
            self.eof = true;
        }
        Ok(progressed)
    }

    fn poll(&mut self, pipe: &platform::Pipe, limit: usize) -> io::Result<bool> {
        let mut buffer = [0; 8192];
        let mut progressed = false;
        // Keep both streams and cancellation responsive under a continuous flood.
        for _ in 0..8 {
            if self.eof {
                break;
            }
            match pipe.read_available(&mut buffer)? {
                Some(0) => self.eof = true,
                Some(n) => {
                    progressed = true;
                    if let Some(paths) = &mut self.paths {
                        paths.push(&buffer[..n], &mut self.bytes, limit);
                        if paths.more {
                            break;
                        }
                    } else {
                        let keep = n.min(limit.saturating_sub(self.bytes.len()));
                        self.bytes.extend_from_slice(&buffer[..keep]);
                        self.truncated |= n > keep;
                    }
                }
                None => break,
            }
        }
        Ok(progressed)
    }
}

/// Run one fully resolved executable. The output limit applies independently to each stream.
pub fn execute(spec: ProcessSpec, cancel: &AtomicBool) -> io::Result<ProcessOutput> {
    execute_captured(spec, cancel, None).map(|(out, _)| out)
}

pub(crate) fn execute_captured(
    spec: ProcessSpec,
    cancel: &AtomicBool,
    file_limit: Option<(usize, bool)>,
) -> io::Result<(ProcessOutput, Option<bool>)> {
    validate_launch_paths(&spec.program, &spec.cwd, spec.bundle_dir.as_deref())?;
    let deadline = Instant::now()
        .checked_add(spec.timeout)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "process deadline overflow"))?;
    let mut stdout = Capture {
        paths: file_limit.map(paths::PathCapture::new),
        ..Capture::default()
    };
    let mut stderr = Capture::default();
    let mut exit_code = None;
    let mut termination = Termination::Exited;
    let mut capture_complete = false;

    if cancel.load(Ordering::Acquire) {
        termination = Termination::Cancelled;
    } else if Instant::now() >= deadline {
        termination = Termination::TimedOut;
    } else {
        let mut child = platform::Child::spawn(&spec)?;
        let mut drain_deadline = None;
        let mut process_exited = false;
        loop {
            let now = Instant::now();
            if cancel.load(Ordering::Acquire) {
                termination = Termination::Cancelled;
                break;
            }
            if !process_exited && let Some(code) = child.wait_status()? {
                process_exited = true;
                exit_code = code;
                drain_deadline = now.checked_add(EXIT_DRAIN_GRACE);
            }
            let out_progress = stdout.poll_stdout(&mut child, spec.output_limit)?;
            let err_progress = stderr.poll(&child.stderr, spec.output_limit)?;
            if process_exited && stdout.eof && stderr.eof {
                capture_complete = true;
                break;
            }
            if now >= deadline {
                if !process_exited {
                    termination = Termination::TimedOut;
                }
                break;
            }
            if drain_deadline.is_some_and(|limit| now >= limit) {
                break;
            }
            if !(out_progress || err_progress) {
                std::thread::sleep(POLL_INTERVAL.min(deadline.saturating_duration_since(now)));
            }
        }
        child.stop()?;
        // Keep any bytes already in the pipes after forced cleanup. Even if the
        // pipes reach EOF here, the writer may have had more data to produce.
        if !capture_complete {
            let stop_deadline = Instant::now() + STOP_GRACE;
            while !(stdout.eof && stderr.eof) && Instant::now() < stop_deadline {
                let out_progress = stdout.poll_stdout(&mut child, spec.output_limit)?;
                let err_progress = stderr.poll(&child.stderr, spec.output_limit)?;
                if !(out_progress || err_progress) {
                    std::thread::sleep(POLL_INTERVAL);
                }
            }
        }
    }

    let more = stdout.paths.take().and_then(|paths| {
        let complete = capture_complete && matches!(exit_code, Some(0 | 1));
        let (truncated, more) = paths.finish(&mut stdout.bytes, complete);
        stdout.truncated = truncated;
        more
    });
    Ok((
        ProcessOutput {
            stdout: stdout.bytes,
            stderr: stderr.bytes,
            exit_code,
            stdout_truncated: stdout.truncated,
            stderr_truncated: stderr.truncated,
            capture_complete,
            termination,
        },
        more,
    ))
}

pub(crate) const HOST_SUPERVISED_SUPPORTED: bool = cfg!(all(windows, target_pointer_width = "64"));

pub(crate) fn require_host_supervision() -> io::Result<()> {
    #[cfg(all(windows, target_pointer_width = "64"))]
    return platform::require_host_job();
    #[cfg(not(all(windows, target_pointer_width = "64")))]
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "host-supervised execution requires 64-bit Windows",
    ))
}

pub(crate) type StreamSink<'a> = dyn FnMut(&'static str, &[u8]) -> io::Result<()> + 'a;

pub(crate) fn execute_host_supervised(
    program: &Path,
    args: &[OsString],
    cwd: &Path,
    bundle_dir: Option<&Path>,
    fastsh_root: Option<&Path>,
    file_limit: Option<(usize, bool)>,
    stream: Option<&mut StreamSink<'_>>,
) -> io::Result<u32> {
    validate_launch_paths(program, cwd, bundle_dir)?;
    #[cfg(all(windows, target_pointer_width = "64"))]
    return platform::execute_host_supervised(
        program,
        args,
        cwd,
        bundle_dir,
        fastsh_root,
        file_limit,
        stream,
    );
    #[cfg(not(all(windows, target_pointer_width = "64")))]
    {
        let _ = (args, fastsh_root, file_limit, stream);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "host-supervised execution requires 64-bit Windows",
        ))
    }
}

fn validate_launch_paths(program: &Path, cwd: &Path, bundle_dir: Option<&Path>) -> io::Result<()> {
    if !program.is_absolute() || !cwd.is_absolute() || bundle_dir.is_some_and(Path::is_relative) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "program, working directory and component directory must be absolute",
        ));
    }
    Ok(())
}

fn child_env(
    bundle_dir: Option<&Path>,
    fastsh_root: Option<&Path>,
) -> io::Result<Vec<(OsString, OsString)>> {
    #[cfg(windows)]
    let component_path = std::env::join_paths(bundle_dir)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
    #[cfg(unix)]
    let component_path = {
        // Do not inherit caller search paths or add a writable component directory.
        let _ = bundle_dir;
        OsString::from("/usr/bin:/bin")
    };
    let temporary = std::env::temp_dir().into_os_string();
    let mut vars = vec![
        ("PATH".into(), component_path),
        #[cfg(unix)]
        ("TMPDIR".into(), temporary),
        #[cfg(windows)]
        ("TEMP".into(), temporary.clone()),
        #[cfg(windows)]
        ("TMP".into(), temporary),
        #[cfg(windows)]
        ("FASTSH_NO_METRICS".into(), "1".into()),
    ];
    if let Some(root) = fastsh_root {
        vars.push(("FASTSH_ROOT".into(), root.as_os_str().to_owned()));
    }
    Ok(vars)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        path::{Path, PathBuf},
        process::{Command, Stdio},
        sync::atomic::AtomicUsize,
    };

    const ROOT: &str = "process::tests::fixture_root";
    const DESCENDANT: &str = "process::tests::fixture_descendant";
    const INPUT_HOST: &str = "process::tests::fixture_input_host";
    #[cfg(all(windows, target_pointer_width = "64"))]
    const HOSTED_BACKEND: &str = "process::tests::fixture_hosted_backend";
    const PIPE_BYTES: &[u8] = &[0x02, 0x00, 0xff, b'\r', b'\n', 0x03];
    static NEXT_DIR: AtomicUsize = AtomicUsize::new(1);

    struct Fixture(PathBuf);

    impl Fixture {
        fn new(mode: &str) -> Self {
            let base = std::env::temp_dir();
            let dir = base.join(format!(
                "runanvil-process-{}-{}-{}",
                std::process::id(),
                NEXT_DIR.fetch_add(1, Ordering::Relaxed),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos(),
            ));
            fs::create_dir(&dir).unwrap();
            fs::write(dir.join("fixture-mode"), mode).unwrap();
            Self(dir)
        }
        fn run(&self, timeout: Duration, limit: usize, cancel: &AtomicBool) -> ProcessOutput {
            execute(fixture_spec(&self.0, timeout, limit, false), cancel).unwrap()
        }
    }

    fn fixture_spec(
        cwd: &Path,
        timeout: Duration,
        limit: usize,
        inherit_stdin: bool,
    ) -> ProcessSpec {
        ProcessSpec {
            program: std::env::current_exe().unwrap(),
            args: ["--ignored", "--exact", ROOT, "--nocapture"]
                .into_iter()
                .map(Into::into)
                .collect(),
            cwd: cwd.to_owned(),
            bundle_dir: Some(cwd.to_owned()),
            fastsh_root: None,
            inherit_stdin,
            timeout,
            output_limit: limit,
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            for file in [
                "fixture-mode",
                "started",
                "descendant-started",
                "should-not-finish",
            ] {
                let _ = fs::remove_file(self.0.join(file));
            }
            let _ = fs::remove_dir(&self.0);
        }
    }

    fn wait_for_marker(path: &Path) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !path.is_file() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        path.is_file()
    }

    #[test]
    fn preserves_raw_bytes_and_nonzero_exit() {
        let result =
            Fixture::new("binary").run(Duration::from_secs(5), 4096, &AtomicBool::new(false));
        assert_eq!(result.termination, Termination::Exited);
        assert_eq!(result.exit_code, Some(7));
        assert!(
            result
                .stdout
                .windows(4)
                .any(|bytes| bytes == [0x02, 0x00, 0xff, 0x03]),
            "{result:?}"
        );
        assert!(
            result
                .stderr
                .windows(3)
                .any(|bytes| bytes == [0x04, 0xfe, 0x05]),
            "{result:?}"
        );
        assert!(result.capture_complete);
        assert!(!result.stdout_truncated && !result.stderr_truncated);
    }

    #[cfg(unix)]
    #[test]
    fn unix_child_has_a_fixed_search_path() {
        let env = child_env(Some(Path::new("/somewhere/else")), None).unwrap();
        let path = env.iter().find(|(name, _)| name == "PATH").unwrap();
        assert_eq!(path.1, "/usr/bin:/bin");
        assert!(!env.iter().any(|(name, _)| name == "FASTSH_NO_METRICS"));
    }

    #[test]
    fn zero_output_budget_drains_both_streams_without_retaining_bytes() {
        let result = Fixture::new("binary").run(Duration::from_secs(5), 0, &AtomicBool::new(false));
        assert_eq!(result.exit_code, Some(7));
        assert!(result.stdout.is_empty() && result.stderr.is_empty());
        assert!(result.stdout_truncated && result.stderr_truncated && result.capture_complete);
    }

    #[test]
    fn optional_bundle_must_be_absolute_when_supplied() {
        let executable = std::env::current_exe().unwrap();
        let cwd = std::env::current_dir().unwrap();
        validate_launch_paths(&executable, &cwd, None).unwrap();
        assert!(validate_launch_paths(&executable, &cwd, Some(Path::new("relative"))).is_err());
        #[cfg(windows)]
        {
            let vars = child_env(None, None).unwrap();
            let path = vars.iter().find(|(name, _)| name == "PATH").unwrap();
            assert!(path.1.is_empty());
        }
    }

    #[test]
    fn explicitly_inherited_stdin_preserves_binary_pipe_input() {
        use std::io::Write;
        let fixture = Fixture::new("stdin");
        let mut host = Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", INPUT_HOST, "--nocapture"])
            .current_dir(&fixture.0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        host.stdin.take().unwrap().write_all(PIPE_BYTES).unwrap();
        let result = host.wait_with_output().unwrap();
        assert!(result.status.success(), "{result:?}");
    }

    #[test]
    #[ignore = "process fixture"]
    fn fixture_input_host() {
        if !matches!(fs::read_to_string("fixture-mode").as_deref(), Ok("stdin")) {
            return;
        }
        let cwd = std::env::current_dir().unwrap();
        let spec = fixture_spec(&cwd, Duration::from_secs(5), 4096, true);
        let result = execute(spec, &AtomicBool::new(false)).unwrap();
        assert_eq!(result.exit_code, Some(0), "{result:?}");
        assert!(
            result
                .stdout
                .windows(PIPE_BYTES.len())
                .any(|bytes| bytes == PIPE_BYTES),
            "{result:?}"
        );
    }

    #[test]
    fn a_path_limit_closes_only_stdout_and_keeps_the_real_exit_status() {
        let fixture = Fixture::new("paths");
        let spec = fixture_spec(&fixture.0, Duration::from_secs(10), 8192, false);
        let (result, more) =
            execute_captured(spec, &AtomicBool::new(false), Some((1, true))).unwrap();
        assert_eq!(more, Some(true));
        assert_eq!(result.termination, Termination::Exited);
        assert_eq!(result.exit_code, Some(2));
        assert!(result.capture_complete && !result.stdout_truncated);
        assert!(result.stdout.ends_with(b"first\0"));
        assert_eq!(result.stderr, b"traversal error");
    }

    #[test]
    fn drains_large_output_on_both_streams() {
        let result =
            Fixture::new("flood").run(Duration::from_secs(5), 8192, &AtomicBool::new(false));
        assert_eq!(result.exit_code, Some(0));
        assert_eq!(result.stdout.len(), 8192);
        assert_eq!(result.stderr.len(), 8192);
        assert!(result.stdout_truncated && result.stderr_truncated && result.capture_complete);
    }

    #[test]
    fn reports_timeout_with_partial_output() {
        let fixture = Fixture::new("sleep");
        let result = fixture.run(Duration::from_millis(750), 8192, &AtomicBool::new(false));
        assert_eq!(result.termination, Termination::TimedOut);
        assert!(fixture.0.join("started").is_file());
        assert!(String::from_utf8_lossy(&result.stdout).contains("started"));
        assert!(!result.capture_complete);
    }

    #[test]
    fn cancellation_observes_start_and_reclaims_child() {
        let fixture = Fixture::new("sleep");
        let cancelled = AtomicBool::new(false);
        std::thread::scope(|threads| {
            let task = threads.spawn(|| fixture.run(Duration::from_secs(10), 8192, &cancelled));
            assert!(wait_for_marker(&fixture.0.join("started")));
            cancelled.store(true, Ordering::Release);
            assert_eq!(task.join().unwrap().termination, Termination::Cancelled);
        });
        assert!(!fixture.0.join("should-not-finish").exists());
    }

    #[cfg(unix)]
    #[test]
    fn group_cleanup_also_stops_descendants_that_closed_their_pipes() {
        let fixture = Fixture::new("silent-descendant");
        let result = fixture.run(Duration::from_secs(5), 8192, &AtomicBool::new(false));
        assert_eq!(result.exit_code, Some(0));
        assert!(result.capture_complete);
        assert!(fixture.0.join("descendant-started").exists());
        std::thread::sleep(Duration::from_millis(3100));
        assert!(!fixture.0.join("should-not-finish").exists());
    }

    #[test]
    fn exited_parent_does_not_wait_for_descendant_pipe() {
        let fixture = Fixture::new("inherit");
        let start = Instant::now();
        let result = fixture.run(Duration::from_secs(5), 8192, &AtomicBool::new(false));
        assert_eq!(result.termination, Termination::Exited);
        assert_eq!(result.exit_code, Some(0));
        assert!(start.elapsed() < Duration::from_secs(2));
        assert!(!result.capture_complete);
        assert!(fixture.0.join("descendant-started").exists());
        assert!(String::from_utf8_lossy(&result.stdout).contains("parent finished"));
        std::thread::sleep(Duration::from_millis(3100));
        assert!(!fixture.0.join("should-not-finish").exists());
    }

    #[cfg(all(windows, target_pointer_width = "64"))]
    #[test]
    fn host_job_supervises_backend_and_keeps_streams_and_exit_status() {
        let result =
            Fixture::new("hosted").run(Duration::from_secs(5), 8192, &AtomicBool::new(false));
        assert_eq!(result.termination, Termination::Exited);
        assert_eq!(result.exit_code, Some(259), "{result:?}");
        assert!(result.capture_complete);
        assert!(
            result
                .stdout
                .windows(PIPE_BYTES.len())
                .any(|bytes| bytes == PIPE_BYTES),
            "{result:?}"
        );
        assert!(
            result
                .stderr
                .windows(3)
                .any(|bytes| bytes == [0x04, 0xfe, 0x05]),
            "{result:?}"
        );
    }

    #[cfg(all(windows, target_pointer_width = "64"))]
    #[test]
    fn hosted_paths_close_the_reader_without_losing_backend_errors() {
        let result =
            Fixture::new("hosted-paths").run(Duration::from_secs(5), 4096, &AtomicBool::new(false));
        assert_eq!(result.termination, Termination::Exited);
        assert_eq!(result.exit_code, Some(2), "{result:?}");
        assert!(result.capture_complete);
        assert!(result.stdout.ends_with(b"first\n"), "{result:?}");
        assert_eq!(result.stderr, b"hosted traversal error");
    }

    #[cfg(all(windows, target_pointer_width = "64"))]
    #[test]
    fn host_deadline_interrupts_a_partial_path_read() {
        let fixture = Fixture::new("hosted-paths-sleep");
        let result = fixture.run(Duration::from_millis(750), 4096, &AtomicBool::new(false));
        assert_eq!(result.termination, Termination::TimedOut, "{result:?}");
        assert!(fixture.0.join("started").is_file(), "{result:?}");
        assert!(!String::from_utf8_lossy(&result.stdout).contains("partial path"));
        std::thread::sleep(Duration::from_millis(2500));
        assert!(!fixture.0.join("should-not-finish").exists());
    }

    #[cfg(all(windows, target_pointer_width = "64"))]
    #[test]
    fn host_deadline_reclaims_supervised_backend() {
        let fixture = Fixture::new("hosted-sleep");
        let result = fixture.run(Duration::from_millis(750), 8192, &AtomicBool::new(false));
        assert_eq!(result.termination, Termination::TimedOut, "{result:?}");
        assert!(fixture.0.join("started").is_file(), "{result:?}");
        std::thread::sleep(Duration::from_millis(2500));
        assert!(!fixture.0.join("should-not-finish").exists());
    }

    #[test]
    #[ignore = "process fixture"]
    #[allow(
        clippy::zombie_processes,
        reason = "The fixture intentionally leaves a descendant for the owning runtime to reclaim."
    )]
    fn fixture_root() {
        use std::io::Write;
        let Ok(mode) = fs::read_to_string("fixture-mode") else {
            return;
        };
        match mode.as_str() {
            "binary" => {
                use std::io::Read;
                assert_eq!(io::stdin().read(&mut [0]).unwrap(), 0);
                io::stdout().write_all(&[0x02, 0x00, 0xff, 0x03]).unwrap();
                io::stdout().flush().unwrap();
                io::stderr().write_all(&[0x04, 0xfe, 0x05]).unwrap();
                std::process::exit(7);
            }
            "stdin" => {
                io::copy(&mut io::stdin().lock(), &mut io::stdout().lock()).unwrap();
            }
            "paths" => {
                let mut out = io::stdout().lock();
                out.write_all(b"first\0second\0").unwrap();
                out.flush().unwrap();
                // Only the reader can stop this loop. A forced stop would lose
                // both the diagnostic and the chosen status.
                while out.write_all(&[0; 8192]).is_ok() {}
                io::stderr().write_all(b"traversal error").unwrap();
                std::process::exit(2);
            }
            "flood" => {
                io::stdout().write_all(&vec![b'o'; 512 * 1024]).unwrap();
                io::stderr().write_all(&vec![b'e'; 512 * 1024]).unwrap();
            }
            "sleep" => {
                fs::write("started", "").unwrap();
                println!("fixture started");
                std::thread::sleep(Duration::from_secs(4));
                fs::write("should-not-finish", "").unwrap();
            }
            "inherit" | "silent-descendant" => {
                let stream = if mode == "inherit" {
                    Stdio::inherit
                } else {
                    Stdio::null
                };
                let _child = Command::new(std::env::current_exe().unwrap())
                    .args(["--ignored", "--exact", DESCENDANT, "--nocapture"])
                    .stdin(Stdio::null())
                    .stdout(stream())
                    .stderr(stream())
                    .spawn()
                    .unwrap();
                assert!(wait_for_marker(Path::new("descendant-started")));
                println!("parent finished");
            }
            #[cfg(all(windows, target_pointer_width = "64"))]
            "hosted" | "hosted-sleep" | "hosted-paths" | "hosted-paths-sleep" => {
                require_host_supervision().unwrap();
                let argv =
                    ["--ignored", "--exact", HOSTED_BACKEND, "--nocapture"].map(OsString::from);
                let code = execute_host_supervised(
                    &std::env::current_exe().unwrap(),
                    &argv,
                    &std::env::current_dir().unwrap(),
                    None,
                    None,
                    mode.starts_with("hosted-paths").then_some((1, false)),
                    None,
                )
                .unwrap();
                std::process::exit(code as i32);
            }
            _ => panic!("unknown process fixture"),
        }
    }

    #[test]
    #[ignore = "process fixture"]
    fn fixture_descendant() {
        if matches!(
            fs::read_to_string("fixture-mode").as_deref(),
            Ok("inherit" | "silent-descendant")
        ) {
            fs::write("descendant-started", "").unwrap();
            std::thread::sleep(Duration::from_secs(3));
            fs::write("should-not-finish", "").unwrap();
        }
    }

    #[cfg(all(windows, target_pointer_width = "64"))]
    #[test]
    #[ignore = "process fixture"]
    fn fixture_hosted_backend() {
        use std::io::{Read, Write};
        let Ok(mode) = fs::read_to_string("fixture-mode") else {
            return;
        };
        require_host_supervision().unwrap();
        if mode == "hosted-paths" {
            let mut out = io::stdout().lock();
            out.write_all(b"first\0second\0").unwrap();
            out.flush().unwrap();
            // A reader that waits for EOF after reaching its limit will stall.
            while out.write_all(&[0; 8192]).is_ok() {}
            io::stderr().write_all(b"hosted traversal error").unwrap();
            std::process::exit(2);
        }
        if mode == "hosted-sleep" || mode == "hosted-paths-sleep" {
            if mode == "hosted-paths-sleep" {
                io::stdout().write_all(b"partial path").unwrap();
                io::stdout().flush().unwrap();
            }
            fs::write("started", "").unwrap();
            std::thread::sleep(Duration::from_secs(3));
            fs::write("should-not-finish", "").unwrap();
            return;
        }
        assert_eq!(mode, "hosted");
        assert_eq!(io::stdin().read(&mut [0]).unwrap(), 0);
        assert_eq!(std::env::var_os("PATH").unwrap_or_default(), "");
        io::stdout().write_all(PIPE_BYTES).unwrap();
        io::stdout().flush().unwrap();
        io::stderr().write_all(&[0x04, 0xfe, 0x05]).unwrap();
        std::process::exit(259);
    }
}
