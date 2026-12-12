//! One read-only snapshot for the supervised helper. Project only process
//! names and IDs. Never fetch arguments or the environment. On Linux the
//! executable link is used only to extract its basename.

use std::io::{self, Write};

use serde::Serialize;

const USAGE: &str = "processes [--name TEXT] [--pid PID] [--limit 1..200] [--json]";

struct Query {
    name: Option<String>,
    pid: Option<u32>,
    limit: usize,
    json: bool,
}

impl Query {
    fn parse(args: &[String]) -> Result<Self, String> {
        fn number(value: Option<&str>) -> Result<u32, &'static str> {
            value
                .filter(|v| v.bytes().all(|c| c.is_ascii_digit()))
                .and_then(|v| v.parse().ok())
                .ok_or(USAGE)
        }

        let mut args = args.iter().map(String::as_str);
        let (mut name, mut pid, mut limit, mut json) = (None, None, None, false);
        while let Some(flag) = args.next() {
            match flag {
                "--json" if !json => json = true,
                "--name" if name.is_none() => {
                    let value = args.next().ok_or(USAGE)?;
                    if value.trim().is_empty()
                        || value.starts_with("--")
                        || value.chars().any(char::is_control)
                    {
                        return Err(USAGE.into());
                    }
                    name = Some(value.to_lowercase());
                }
                "--pid" if pid.is_none() => pid = Some(number(args.next())?),
                "--limit" if limit.is_none() => {
                    let n = number(args.next())?;
                    if !(1..=200).contains(&n) {
                        return Err(USAGE.into());
                    }
                    limit = Some(n as usize);
                }
                _ => return Err(USAGE.into()),
            }
        }
        Ok(Self {
            name,
            pid,
            limit: limit.unwrap_or(50),
            json,
        })
    }
}

#[derive(Serialize)]
struct Process {
    pid: u32,
    ppid: u32,
    name: String,
}

#[derive(Default, Serialize)]
struct Report {
    processes: Vec<Process>,
    matched: usize,
    truncated: bool,
}

impl Report {
    fn add(&mut self, query: &Query, pid: u32, ppid: u32, name: &str) {
        if query.pid.is_some_and(|wanted| wanted != pid) {
            return;
        }
        let name = name
            .rsplit(std::path::is_separator)
            .next()
            .unwrap_or_default();
        if let Some(needle) = &query.name
            && !name.to_lowercase().contains(needle)
        {
            return;
        }
        self.matched += 1;
        self.truncated = self.matched > query.limit;
        // Snapshots have no guaranteed order. Keep only the lowest N PIDs.
        let index = self.processes.partition_point(|p| p.pid < pid);
        if index >= query.limit {
            return;
        }
        if self.processes.len() == query.limit {
            self.processes.pop();
        }
        // A process name on Unix can contain tabs, newlines or terminal escapes.
        let name = name.replace(
            |c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'),
            "?",
        );
        self.processes.insert(index, Process { pid, ppid, name });
    }

    fn write(&self, mut out: impl Write, json: bool) -> io::Result<()> {
        if json {
            serde_json::to_writer(&mut out, self)?;
            return writeln!(out);
        }
        writeln!(out, "PID\tPPID\tNAME")?;
        for row in &self.processes {
            writeln!(out, "{}\t{}\t{}", row.pid, row.ppid, row.name)?;
        }
        Ok(())
    }
}

pub fn run(args: &[String]) -> Result<(), String> {
    let query = Query::parse(args)?;
    let mut report = Report::default();
    snapshot(&query, &mut report).map_err(|e| format!("process snapshot failed: {e}"))?;
    report
        .write(io::stdout().lock(), query.json)
        .map_err(|e| e.to_string())
}

#[cfg(windows)]
fn snapshot(query: &Query, report: &mut Report) -> io::Result<()> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::{
        Foundation::{ERROR_NO_MORE_FILES, INVALID_HANDLE_VALUE},
        System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS,
        },
    };

    // SAFETY: this flag snapshots the local process list; no process handles are opened.
    let handle = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the fresh snapshot is valid and its only owner closes it on all returns.
    let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    // SAFETY: the handle stays live and entry carries the correct structure size.
    let mut found = unsafe { Process32FirstW(handle.as_raw_handle(), &mut entry) };
    while found != 0 {
        let pid = entry.th32ProcessID;
        if query.pid.is_none_or(|wanted| wanted == pid) {
            let name = entry.szExeFile.split(|&unit| unit == 0).next().unwrap();
            report.add(
                query,
                pid,
                entry.th32ParentProcessID,
                &String::from_utf16_lossy(name),
            );
            if query.pid.is_some() {
                return Ok(());
            }
        }
        // SAFETY: same snapshot and writable buffer as Process32FirstW.
        found = unsafe { Process32NextW(handle.as_raw_handle(), &mut entry) };
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
        Ok(())
    } else {
        Err(error)
    }
}

#[cfg(any(target_os = "linux", test))]
fn parse_stat(bytes: &[u8]) -> Option<(&[u8], u32)> {
    // /proc/PID/stat puts comm in parentheses. It may itself contain ')' or a newline.
    let start = bytes.iter().position(|&b| b == b'(')? + 1;
    let end = bytes.iter().rposition(|&b| b == b')')?;
    let fields = std::str::from_utf8(&bytes[end + 1..]).ok()?;
    let ppid = fields.split_ascii_whitespace().nth(1)?.parse().ok()?;
    Some((bytes.get(start..end)?, ppid))
}

// The kernel comm field is a mutable thread name. Runtimes such as Node
// can rename the main thread, so prefer the executable when accessible.
#[cfg(any(target_os = "linux", test))]
fn linux_name<'a>(exe: Option<&'a std::path::Path>, comm: &'a [u8]) -> std::borrow::Cow<'a, str> {
    exe.and_then(|path| path.file_name())
        .map(|name| name.to_string_lossy())
        .unwrap_or_else(|| String::from_utf8_lossy(comm))
}

#[cfg(target_os = "linux")]
fn snapshot(query: &Query, report: &mut Report) -> io::Result<()> {
    use std::{fs, io::Read};
    let mut visit = |pid| -> io::Result<()> {
        let mut buffer = [0; 4096];
        let dir = std::path::PathBuf::from(format!("/proc/{pid}"));
        let result = fs::File::open(dir.join("stat")).and_then(|mut file| file.read(&mut buffer));
        let len = match result {
            Ok(len) => len,
            // A process may disappear, or the kernel may restrict visibility.
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
                ) || e.raw_os_error() == Some(libc::ESRCH) =>
            {
                return Ok(());
            }
            Err(e) => return Err(e),
        };
        if let Some((comm, ppid)) = parse_stat(&buffer[..len]) {
            // Kernel threads have no exe. Permissions may also allow stat only.
            let exe = fs::read_link(dir.join("exe")).ok();
            report.add(query, pid, ppid, &linux_name(exe.as_deref(), comm));
        }
        Ok(())
    };
    if let Some(pid) = query.pid {
        return visit(pid);
    }
    for entry in fs::read_dir("/proc")? {
        if let Some(pid) = entry?
            .file_name()
            .to_str()
            .and_then(|name| name.parse().ok())
        {
            visit(pid)?;
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn snapshot(query: &Query, report: &mut Report) -> io::Result<()> {
    let mut visit = |pid: i32| {
        let size = size_of::<libc::proc_bsdshortinfo>() as i32;
        let mut info = std::mem::MaybeUninit::<libc::proc_bsdshortinfo>::zeroed();
        // SAFETY: libproc gets a correctly sized and aligned writable buffer.
        let read = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDT_SHORTBSDINFO,
                0,
                info.as_mut_ptr().cast(),
                size,
            )
        };
        if read != size {
            return; // Exited or unavailable to this user.
        }
        // SAFETY: libproc populated the complete structure.
        let info = unsafe { info.assume_init() };
        let name = info.pbsi_comm.map(|c| c as u8);
        let name = name.split(|&b| b == 0).next().unwrap();
        report.add(
            query,
            info.pbsi_pid,
            info.pbsi_ppid,
            &String::from_utf8_lossy(name),
        );
    };
    if let Some(pid) = query.pid {
        if let Ok(pid) = i32::try_from(pid) {
            visit(pid);
        }
        return Ok(());
    }
    // The kernel takes bytes, while proc_listallpids returns an element count.
    let mut pids = vec![0_i32; 2048];
    loop {
        let bytes = size_of_val(pids.as_slice()) as i32;
        // SAFETY: the input capacity covers exactly the writable slice.
        let count = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
        if count <= 0 {
            return Err(io::Error::last_os_error());
        }
        if (count as usize) < pids.len() {
            for &pid in &pids[..count as usize] {
                visit(pid);
            }
            return Ok(());
        }
        // A full buffer may be incomplete. Grow from 8 KiB to at most 512 KiB.
        if pids.len() >= 131_072 {
            return Err(io::Error::other(
                "process snapshot too large; filter with --pid",
            ));
        }
        pids.resize(pids.len() * 2, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query(args: &[&str]) -> Result<Query, String> {
        Query::parse(&args.iter().map(|a| a.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn options_validate_bounds_and_reject_unknown_or_duplicate_flags() {
        assert_eq!(query(&[]).unwrap().limit, 50);
        assert_eq!(query(&["--limit", "200"]).unwrap().limit, 200);
        for invalid in [
            &["--name"][..],
            &["--name", " "],
            &["--name", "--json"],
            &["--pid", "-1"],
            &["--pid", "4294967296"],
            &["--pid", "7", "--pid", "9"],
            &["--limit", "0"],
            &["--limit", "201"],
            &["--json", "--json"],
            &["--extra"],
        ] {
            assert!(query(invalid).is_err(), "{invalid:?}");
        }
    }

    #[test]
    fn filters_bound_sort_and_report_only_selected_fields() {
        let query = query(&["--name", "试tEsT", "--limit", "2", "--json"]).unwrap();
        let mut report = Report::default();
        for pid in [30, 10, 40, 20] {
            report.add(&query, pid, 4, "试Test");
            assert!(report.processes.len() <= 2);
        }
        report.add(&query, 1, 0, "other");
        let mut json = Vec::new();
        report.write(&mut json, query.json).unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&json).unwrap(),
            serde_json::json!({
                "processes":[{"pid":10,"ppid":4,"name":"试Test"},{"pid":20,"ppid":4,"name":"试Test"}],
                "matched": 4, "truncated": true
            })
        );
    }

    #[test]
    fn pid_and_name_intersect_and_names_cannot_inject_rows() {
        let query = query(&["--pid", "5", "--name", "task"]).unwrap();
        let mut report = Report::default();
        report.add(&query, 5, 1, "other");
        report.add(&query, 6, 1, "task");
        report.add(&query, 5, 1, "dir/task\titem\n\x1b");
        let mut text = Vec::new();
        report.write(&mut text, query.json).unwrap();
        assert_eq!(text, b"PID\tPPID\tNAME\n5\t1\ttask?item??\n");
        assert_eq!(report.matched, 1);
    }

    #[test]
    fn parses_linux_kernel_names_containing_parentheses_and_invalid_bytes() {
        assert_eq!(
            parse_stat(b"12 (a) b\n\xff) R 7 42 0"),
            Some((&b"a) b\n\xff"[..], 7))
        );
        assert!(parse_stat(b"invalid").is_none());
        assert!(parse_stat(b"12 (truncated) R").is_none());
    }

    #[test]
    fn linux_uses_only_the_executable_basename_or_falls_back_to_comm() {
        use std::path::Path;
        let node = Path::new("/opt/bin/node");
        assert_eq!(linux_name(Some(node), b"MainThread"), "node");
        assert_eq!(linux_name(None, b"worker"), "worker");
        assert_eq!(linux_name(Some(Path::new("/")), b"worker"), "worker");
    }

    #[cfg(unix)]
    #[test]
    fn unix_names_can_include_backslashes() {
        let query = query(&["--name", "tool"]).unwrap();
        let mut report = Report::default();
        report.add(&query, 5, 1, r"tool\worker");
        assert_eq!(report.processes[0].name, r"tool\worker");
    }

    #[test]
    fn current_process_is_visible_by_pid() {
        let pid = std::process::id();
        let query = query(&["--pid", &pid.to_string()]).unwrap();
        let mut report = Report::default();
        snapshot(&query, &mut report).unwrap();
        assert_eq!(report.matched, 1);
        assert_eq!(report.processes[0].pid, pid);
        assert!(!report.processes[0].name.is_empty());
        assert!(!report.truncated);
    }
}
