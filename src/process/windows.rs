use super::*;
use std::{
    ffi::OsStr,
    fs::File,
    io::Read,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{
        DUPLICATE_SAME_ACCESS, DuplicateHandle, ERROR_BROKEN_PIPE, ERROR_HANDLE_EOF, ERROR_NO_DATA,
        GENERIC_READ, HANDLE, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, SetHandleInformation,
        WAIT_OBJECT_0, WAIT_TIMEOUT,
    },
    Security::SECURITY_ATTRIBUTES,
    Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    },
    System::{
        Console::{GetStdHandle, STD_HANDLE, STD_INPUT_HANDLE},
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject, TerminateJobObject,
        },
        Pipes::{CreatePipe, PeekNamedPipe},
        SystemInformation::{GetSystemDirectoryW, GetWindowsDirectoryW},
        Threading::{
            CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW,
            DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess,
            GetExitCodeProcess, InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROCESS_INFORMATION, ResumeThread,
            STARTF_USESTDHANDLES, STARTUPINFOEXW, TerminateProcess, UpdateProcThreadAttribute,
            WaitForSingleObject,
        },
    },
};

#[cfg(target_pointer_width = "64")]
use windows_sys::Win32::System::{
    Console::{STD_ERROR_HANDLE, STD_OUTPUT_HANDLE},
    JobObjects::IsProcessInJob,
    Threading::INFINITE,
};

pub(super) struct Child {
    process: OwnedHandle,
    job: OwnedHandle,
    stopped: bool,
    pub(super) stdout: Option<Pipe>,
    pub(super) stderr: Pipe,
}

impl Child {
    pub(super) fn spawn(spec: &ProcessSpec) -> io::Result<Self> {
        let (stdout, out_child) = Pipe::new()?;
        let (stderr, err_child) = Pipe::new()?;
        let stdin = stdin_handle(spec.inherit_stdin)?;
        let environment =
            environment_block(spec.bundle_dir.as_deref(), spec.fastsh_root.as_deref())?;
        let job = create_job()?;
        let (process, primary) = spawn_suspended(
            &spec.program,
            &spec.args,
            &spec.cwd,
            &environment,
            [&stdin, &out_child, &err_child],
        )?;
        // The child cannot spawn descendants before joining its job.
        if unsafe { AssignProcessToJobObject(job.as_raw_handle(), process.as_raw_handle()) } == 0 {
            let error = io::Error::last_os_error();
            // Attachment failed, so dropping the empty job cannot stop this suspended child.
            unsafe { TerminateProcess(process.as_raw_handle(), 1) };
            return Err(error);
        }
        resume(&primary)?;
        Ok(Self {
            process,
            job,
            stopped: false,
            stdout: Some(stdout),
            stderr,
        })
    }

    pub(super) fn wait_status(&mut self) -> io::Result<Option<Option<i32>>> {
        // Waiting for the signal first distinguishes a legitimate status of 259 from STILL_ACTIVE.
        match unsafe { WaitForSingleObject(self.process.as_raw_handle(), 0) } {
            WAIT_OBJECT_0 => Ok(Some(Some(exit_code(&self.process)? as i32))),
            WAIT_TIMEOUT => Ok(None),
            _ => Err(io::Error::last_os_error()),
        }
    }

    pub(super) fn stop(&mut self) -> io::Result<()> {
        if !self.stopped {
            // SAFETY: the job is exclusively owned and contains only this execution tree.
            if unsafe { TerminateJobObject(self.job.as_raw_handle(), 1) } == 0 {
                return Err(io::Error::last_os_error());
            }
            self.stopped = true;
        }
        Ok(())
    }
}

#[cfg(target_pointer_width = "64")]
pub(super) fn require_host_job() -> io::Result<()> {
    // SAFETY: GetCurrentProcess returns a pseudo-handle valid in this process.
    let current = unsafe { GetCurrentProcess() };
    require_job_membership(
        in_job(current)?,
        "host-supervised execution requires an existing Windows Job",
    )
}

#[cfg(target_pointer_width = "64")]
pub(super) fn execute_host_supervised(
    program: &Path,
    args: &[OsString],
    cwd: &Path,
    bundle_dir: Option<&Path>,
    fastsh_root: Option<&Path>,
    file_limit: Option<(usize, bool)>,
    stream: Option<&mut StreamSink<'_>>,
) -> io::Result<u32> {
    let stdin = stdin_handle(false)?;
    let environment = environment_block(bundle_dir, fastsh_root)?;
    let launch = |stdout: &OwnedHandle, stderr: &OwnedHandle| {
        let (process, primary) =
            spawn_suspended(program, args, cwd, &environment, [&stdin, stdout, stderr])?;
        let start = in_job(process.as_raw_handle()).and_then(|assigned| {
            require_job_membership(assigned, "backend did not inherit a Windows Job")?;
            resume(&primary)
        });
        if let Err(error) = start {
            // A rejected child is still suspended and may not belong to the host's job.
            if unsafe { TerminateProcess(process.as_raw_handle(), 1) } != 0 {
                unsafe { WaitForSingleObject(process.as_raw_handle(), INFINITE) };
            }
            return Err(error);
        }
        Ok(process)
    };
    if let Some(stream) = stream {
        // Neither the protocol input nor its output can reach the backend.
        let (stdout, out_writer) = Pipe::new()?;
        let (stderr, err_writer) = Pipe::new()?;
        let process = launch(&out_writer, &err_writer)?;
        drop((out_writer, err_writer, stdin));
        let forwarded = stream_output(&process, stdout, stderr, file_limit, stream);
        // A transport failure makes the result indeterminate. Never report a
        // nominal success or reuse the session after losing either stream.
        if forwarded.is_err() {
            unsafe { TerminateProcess(process.as_raw_handle(), 125) };
        }
        return wait_host(&process, forwarded);
    }
    let stdout = duplicate_std_handle(STD_OUTPUT_HANDLE)?
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "host stdout is unavailable"))?;
    let stderr = duplicate_std_handle(STD_ERROR_HANDLE)?
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "host stderr is unavailable"))?;
    // All ordinary commands inherit the host handles directly. A limited
    // listing alone needs a reader to forward complete path records.
    let relay = file_limit
        .map(|limit| Pipe::new().map(|(reader, writer)| (reader, writer, limit)))
        .transpose()?;
    let child_stdout = relay.as_ref().map_or(&stdout, |(_, writer, _)| writer);
    let process = launch(child_stdout, &stderr)?;
    drop((stdin, stderr));
    let forwarded = if let Some((reader, writer, limit)) = relay {
        // Close our copy before reading so a short listing can reach EOF.
        drop(writer);
        paths::forward(io::BufReader::new(reader), File::from(stdout), limit)
    } else {
        drop(stdout);
        Ok(())
    };
    wait_host(&process, forwarded)
}

#[cfg(target_pointer_width = "64")]
fn wait_host(process: &OwnedHandle, forwarded: io::Result<()>) -> io::Result<u32> {
    // The reader has closed on success, limit or error. Always reap the
    // backend, keeping the host Job in charge of cancellation and deadlines.
    if unsafe { WaitForSingleObject(process.as_raw_handle(), INFINITE) } != WAIT_OBJECT_0 {
        return Err(io::Error::last_os_error());
    }
    forwarded?;
    exit_code(process)
}

#[cfg(target_pointer_width = "64")]
fn stream_output(
    process: &OwnedHandle,
    stdout: Pipe,
    stderr: Pipe,
    limit: Option<(usize, bool)>,
    stream: &mut StreamSink<'_>,
) -> io::Result<()> {
    let mut paths = limit.map(paths::PathForwarder::new);
    let mut pipes = [("stdout", Some(stdout)), ("stderr", Some(stderr))];
    let mut buffer = [0; 8192];
    let mut exited = false;
    while pipes.iter().any(|(_, pipe)| pipe.is_some()) {
        let mut progressed = false;
        // Drain fairly so a full stderr pipe cannot block a stdout producer.
        for (name, slot) in &mut pipes {
            let Some(pipe) = slot else { continue };
            let Some(n) = pipe.read_available(&mut buffer)? else {
                continue;
            };
            progressed = true;
            if n == 0 {
                slot.take();
            } else if *name == "stdout"
                && let Some(paths) = &mut paths
            {
                paths.push(&buffer[..n], |path| stream("stdout", path))?;
                if paths.done() {
                    // Stop reading at N. Still drain stderr and wait for rg's actual status.
                    slot.take();
                }
            } else {
                stream(name, &buffer[..n])?;
            }
        }
        if !progressed {
            if exited {
                std::thread::sleep(POLL_INTERVAL);
            } else {
                // Wake immediately on short commands. The host owns the overall deadline.
                match unsafe {
                    WaitForSingleObject(process.as_raw_handle(), POLL_INTERVAL.as_millis() as u32)
                } {
                    WAIT_OBJECT_0 => exited = true,
                    WAIT_TIMEOUT => (),
                    _ => return Err(io::Error::last_os_error()),
                }
            }
        }
    }
    paths.map_or(Ok(()), |paths| paths.finish())
}

#[cfg(target_pointer_width = "64")]
fn in_job(process: HANDLE) -> io::Result<bool> {
    let mut assigned = 0;
    // SAFETY: null selects any job membership; assigned is a valid output pointer.
    if unsafe { IsProcessInJob(process, null_mut(), &mut assigned) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(assigned != 0)
}

#[cfg(target_pointer_width = "64")]
fn require_job_membership(assigned: bool, reason: &'static str) -> io::Result<()> {
    if !assigned {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, reason));
    }
    Ok(())
}

fn spawn_suspended(
    program: &Path,
    args: &[OsString],
    cwd: &Path,
    environment: &[u16],
    streams: [&OwnedHandle; 3],
) -> io::Result<(OwnedHandle, OwnedHandle)> {
    let application = wide_z(program.as_os_str())?;
    let command = std::iter::once(program.as_os_str()).chain(args.iter().map(OsString::as_os_str));
    let mut command_line = command_line(command)?;
    let cwd = wide_z(cwd.as_os_str())?;
    let handles = streams.map(AsRawHandle::as_raw_handle);
    let mut attributes = HandleList::new(&handles)?;
    let mut startup: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
    startup.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    startup.StartupInfo.hStdInput = handles[0];
    startup.StartupInfo.hStdOutput = handles[1];
    startup.StartupInfo.hStdError = handles[2];
    startup.lpAttributeList = attributes.as_mut_ptr();
    let mut information = PROCESS_INFORMATION::default();
    // SAFETY: all pointers refer to live buffers. Only the writable, NUL-terminated
    // command line is mutated. The environment block has a double-NUL terminator.
    let created = unsafe {
        CreateProcessW(
            application.as_ptr(),
            command_line.as_mut_ptr(),
            null(),
            null(),
            1,
            CREATE_NO_WINDOW
                | CREATE_SUSPENDED
                | CREATE_UNICODE_ENVIRONMENT
                | EXTENDED_STARTUPINFO_PRESENT,
            environment.as_ptr().cast(),
            cwd.as_ptr(),
            &startup.StartupInfo,
            &mut information,
        )
    };
    if created == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: successful CreateProcessW transfers ownership of both handles.
    Ok(unsafe {
        (
            OwnedHandle::from_raw_handle(information.hProcess),
            OwnedHandle::from_raw_handle(information.hThread),
        )
    })
}

fn resume(primary: &OwnedHandle) -> io::Result<()> {
    if unsafe { ResumeThread(primary.as_raw_handle()) } == u32::MAX {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn exit_code(process: &OwnedHandle) -> io::Result<u32> {
    let mut code = 0;
    if unsafe { GetExitCodeProcess(process.as_raw_handle(), &mut code) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(code)
}

impl Drop for Child {
    fn drop(&mut self) {
        // The job also has kill-on-close, including early return and panic paths.
        let _ = self.stop();
    }
}

pub(super) struct Pipe(File);

fn pipe_closed(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error().map(|code| code as u32),
        Some(ERROR_BROKEN_PIPE | ERROR_HANDLE_EOF | ERROR_NO_DATA)
    )
}

#[cfg(target_pointer_width = "64")]
impl Read for Pipe {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        match self.0.read(buffer) {
            Err(error) if pipe_closed(&error) => Ok(0),
            result => result,
        }
    }
}

impl Pipe {
    fn new() -> io::Result<(Self, OwnedHandle)> {
        let mut read = null_mut();
        let mut write = null_mut();
        // SAFETY: both result pointers and security attributes are valid.
        if unsafe { CreatePipe(&mut read, &mut write, &inherit_attributes(), 0) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: successful CreatePipe transfers ownership of both handles.
        let reader = unsafe { OwnedHandle::from_raw_handle(read) };
        let writer = unsafe { OwnedHandle::from_raw_handle(write) };
        if unsafe { SetHandleInformation(reader.as_raw_handle(), HANDLE_FLAG_INHERIT, 0) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((Self(File::from(reader)), writer))
    }

    pub(super) fn read_available(&self, buffer: &mut [u8]) -> io::Result<Option<usize>> {
        let mut available = 0;
        // SAFETY: the pipe is owned by this reader and unused pointers are null.
        if unsafe {
            PeekNamedPipe(
                self.0.as_raw_handle(),
                null_mut(),
                0,
                null_mut(),
                &mut available,
                null_mut(),
            )
        } == 0
        {
            let error = io::Error::last_os_error();
            return if pipe_closed(&error) {
                Ok(Some(0))
            } else {
                Err(error)
            };
        }
        if available == 0 {
            return Ok(None);
        }
        let length = (available as usize).min(buffer.len());
        // Only this reader consumes bytes. Between peek and read a writer can
        // close, but it cannot remove bytes already queued.
        (&self.0).read(&mut buffer[..length]).map(Some)
    }
}

fn stdin_handle(inherit: bool) -> io::Result<OwnedHandle> {
    if inherit && let Some(handle) = duplicate_std_handle(STD_INPUT_HANDLE)? {
        return Ok(handle);
    }
    let name = wide_z(OsStr::new("NUL"))?;
    // SAFETY: the name and attributes are initialized and remain live during the call.
    own_handle(unsafe {
        CreateFileW(
            name.as_ptr(),
            GENERIC_READ,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            &inherit_attributes(),
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            null_mut(),
        )
    })
}

fn duplicate_std_handle(kind: STD_HANDLE) -> io::Result<Option<OwnedHandle>> {
    // SAFETY: GetStdHandle returns a borrowed process handle. Duplicate it
    // without changing the parent's inherit flag or taking its ownership.
    let source = unsafe { GetStdHandle(kind) };
    if source.is_null() || source == INVALID_HANDLE_VALUE {
        return Ok(None);
    }
    let process = unsafe { GetCurrentProcess() };
    let mut duplicate = null_mut();
    if unsafe {
        DuplicateHandle(
            process,
            source,
            process,
            &mut duplicate,
            0,
            1,
            DUPLICATE_SAME_ACCESS,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    own_handle(duplicate).map(Some)
}

fn own_handle(raw: HANDLE) -> io::Result<OwnedHandle> {
    if raw.is_null() || raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: only called for handle-creating functions, with invalid returns rejected.
    Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
}

fn inherit_attributes() -> SECURITY_ATTRIBUTES {
    SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: null_mut(),
        bInheritHandle: 1,
    }
}

fn create_job() -> io::Result<OwnedHandle> {
    let job = own_handle(unsafe { CreateJobObjectW(null(), null()) })?;
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    if unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            std::mem::size_of_val(&limits) as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(job)
}

struct HandleList<'a> {
    storage: Vec<usize>,
    _handles: &'a [HANDLE],
}

impl<'a> HandleList<'a> {
    fn new(handles: &'a [HANDLE]) -> io::Result<Self> {
        let mut length = 0;
        // SAFETY: the documented sizing call receives null storage.
        unsafe { InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut length) };
        if length == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut storage = vec![0; length.div_ceil(std::mem::size_of::<usize>())];
        // SAFETY: storage is pointer-aligned and at least the requested size.
        if unsafe {
            InitializeProcThreadAttributeList(storage.as_mut_ptr().cast(), 1, 0, &mut length)
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let mut list = Self {
            storage,
            _handles: handles,
        };
        // The attribute refers to the handle array through CreateProcessW.
        if unsafe {
            UpdateProcThreadAttribute(
                list.as_mut_ptr(),
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                handles.as_ptr().cast(),
                std::mem::size_of_val(handles),
                null_mut(),
                null(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(list)
    }

    fn as_mut_ptr(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.storage.as_mut_ptr().cast()
    }
}

impl Drop for HandleList<'_> {
    fn drop(&mut self) {
        // SAFETY: only constructed after successful list initialization.
        unsafe { DeleteProcThreadAttributeList(self.as_mut_ptr()) };
    }
}

fn wide_z(value: &OsStr) -> io::Result<Vec<u16>> {
    let mut wide: Vec<u16> = value.encode_wide().collect();
    if wide.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Windows argument contains NUL",
        ));
    }
    wide.push(0);
    Ok(wide)
}

fn command_line<'a>(arguments: impl IntoIterator<Item = &'a OsStr>) -> io::Result<Vec<u16>> {
    const QUOTE: u16 = b'"' as u16;
    const BACKSLASH: u16 = b'\\' as u16;
    let mut line = Vec::new();
    for argument in arguments {
        if !line.is_empty() {
            line.push(b' ' as u16);
        }
        let wide = wide_z(argument)?;
        let units = &wide[..wide.len() - 1];
        // Microsoft Coreutils chooses GNU or DOS find from the raw command
        // line. Keep plain tokens unquoted and quote wildcards so its Windows
        // argument iterator also treats them as literal argv data.
        let needs_quotes = units.is_empty()
            || units
                .iter()
                .any(|&unit| matches!(unit, 0x09..=0x0d | 0x20 | 0x2a | 0x3f | QUOTE));
        if !needs_quotes {
            line.extend_from_slice(units);
            continue;
        }
        line.push(QUOTE);
        let mut backslashes = 0;
        for &unit in units {
            if unit == BACKSLASH {
                backslashes += 1;
                continue;
            }
            // Windows C runtime expands backslashes immediately before a quote.
            if unit == QUOTE {
                line.extend(std::iter::repeat_n(BACKSLASH, backslashes * 2 + 1));
            } else {
                line.extend(std::iter::repeat_n(BACKSLASH, backslashes));
            }
            backslashes = 0;
            line.push(unit);
        }
        line.extend(std::iter::repeat_n(BACKSLASH, backslashes * 2));
        line.push(QUOTE);
    }
    line.push(0);
    Ok(line)
}

fn system_directory(get: unsafe extern "system" fn(*mut u16, u32) -> u32) -> io::Result<OsString> {
    let mut buffer = [0; 32768];
    // SAFETY: the output buffer has the declared capacity.
    let length = unsafe { get(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    if length == 0 || length >= buffer.len() {
        return Err(io::Error::last_os_error());
    }
    Ok(OsString::from_wide(&buffer[..length]))
}

fn environment_block(
    bundle_dir: Option<&Path>,
    fastsh_root: Option<&Path>,
) -> io::Result<Vec<u16>> {
    let windows = system_directory(GetWindowsDirectoryW)?;
    let cmd = PathBuf::from(system_directory(GetSystemDirectoryW)?).join("cmd.exe");
    let mut vars = child_env(bundle_dir, fastsh_root)?;
    vars.extend([
        ("COMSPEC".into(), cmd.into_os_string()),
        ("SYSTEMROOT".into(), windows.clone()),
        ("WINDIR".into(), windows),
    ]);
    vars.sort_by(|left, right| left.0.cmp(&right.0));
    let mut block = Vec::new();
    for (mut key, value) in vars {
        key.push("=");
        key.push(value);
        block.extend(wide_z(&key)?);
    }
    block.push(0);
    Ok(block)
}
#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn host_supervision_rejects_false_job_membership() {
        let failure = require_job_membership(false, "missing host Job").unwrap_err();
        assert_eq!(failure.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(failure.to_string(), "missing host Job");
    }

    #[test]
    fn command_line_keeps_coreutils_selector_and_flags_unquoted() {
        let line = command_line(
            [
                r"C:\Program Files\coreutils.exe",
                "find",
                ".",
                "-name",
                "*.txt",
                "-printf",
                r"%f\n",
            ]
            .map(OsStr::new),
        )
        .unwrap();
        let text = String::from_utf16(&line[..line.len() - 1]).unwrap();
        assert_eq!(
            text,
            r#""C:\Program Files\coreutils.exe" find . -name "*.txt" -printf %f\n"#
        );
    }

    #[test]
    fn command_line_preserves_literal_arguments_with_no_command_shell() {
        let line = command_line(
            [
                "exe",
                "",
                "some text",
                "literal|amp&percent%",
                "file?.txt",
                r"C:\folder name\",
                r#"has"quote"#,
            ]
            .map(OsStr::new),
        )
        .unwrap();
        let text = String::from_utf16(&line[..line.len() - 1]).unwrap();
        assert_eq!(
            text,
            r#"exe "" "some text" literal|amp&percent% "file?.txt" "C:\folder name\\" "has\"quote""#
        );
    }
}
