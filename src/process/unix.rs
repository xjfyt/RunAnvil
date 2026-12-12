use super::*;
use std::{
    os::{fd::AsRawFd, unix::process::CommandExt},
    process::{Command, Stdio},
};

pub(super) struct Child {
    inner: std::process::Child,
    stopped: bool,
    pub(super) stdout: Option<Pipe>,
    pub(super) stderr: Pipe,
}

impl Child {
    pub(super) fn spawn(spec: &ProcessSpec) -> io::Result<Self> {
        let mut inner = Command::new(&spec.program)
            .args(&spec.args)
            .current_dir(&spec.cwd)
            .env_clear()
            .envs(child_env(
                spec.bundle_dir.as_deref(),
                spec.fastsh_root.as_deref(),
            )?)
            .process_group(0)
            .stdin(if spec.inherit_stdin {
                Stdio::inherit()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let stdout = inner.stdout.take().expect("configured stdout pipe");
        let stderr = inner.stderr.take().expect("configured stderr pipe");
        let child = Self {
            inner,
            stopped: false,
            stdout: Some(Pipe(Box::new(stdout))),
            stderr: Pipe(Box::new(stderr)),
        };
        child.stdout.as_ref().unwrap().make_nonblocking()?;
        child.stderr.make_nonblocking()?;
        Ok(child)
    }

    pub(super) fn wait_status(&mut self) -> io::Result<Option<Option<i32>>> {
        // Observe without reaping so the PID cannot be reused before group cleanup.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        // SAFETY: waitid writes to the initialized result structure. The child PID is owned.
        if unsafe {
            libc::waitid(
                libc::P_PID,
                self.inner.id(),
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        } != 0
        {
            let error = io::Error::last_os_error();
            return if error.kind() == io::ErrorKind::Interrupted {
                Ok(None)
            } else {
                Err(error)
            };
        }
        if unsafe { info.si_pid() } == 0 {
            return Ok(None);
        }
        // Darwin's waitid can expose more than eight bits (e.g. 258 for
        // a sh syntax error). Match waitpid and ExitStatus::code so the
        // receipt and the CLI return the same Unix exit code.
        let code = (info.si_code == libc::CLD_EXITED).then(|| {
            // SAFETY: waitid filled siginfo for this child's normal exit.
            unsafe { info.si_status() & 0xff }
        });
        Ok(Some(code))
    }

    // Darwin excludes zombies from killpg1. A group whose only remaining member
    // is the unreaped leader can return EPERM rather than ESRCH. Do not mask
    // a denial on a live process, or reap the leader before checking the group.
    #[cfg(target_os = "macos")]
    fn only_exited_leader(&mut self) -> bool {
        if !matches!(self.wait_status(), Ok(Some(_))) {
            return false;
        }
        let leader = self.inner.id() as libc::pid_t;
        let mut members = [0 as libc::pid_t; 2];
        // SAFETY: the kernel receives the exact byte size of the writable PID
        // array. libproc returns zero both on failure and for an empty group.
        let (count, errno) = unsafe {
            *libc::__error() = 0;
            let count = libc::proc_listpgrppids(
                leader,
                members.as_mut_ptr().cast(),
                std::mem::size_of_val(&members) as libc::c_int,
            );
            (count, *libc::__error())
        };
        (count == 1 && members[0] == leader) || (count == 0 && errno == 0)
    }

    pub(super) fn stop(&mut self) -> io::Result<()> {
        if !self.stopped {
            // SAFETY: the process group was created for this child and its PID
            // has not been released to the OS by a reaping wait.
            if unsafe { libc::kill(-(self.inner.id() as libc::pid_t), libc::SIGKILL) } != 0 {
                let error = io::Error::last_os_error();
                match error.raw_os_error() {
                    Some(libc::ESRCH) => {}
                    #[cfg(target_os = "macos")]
                    Some(libc::EPERM) if self.only_exited_leader() => {}
                    _ => return Err(error),
                }
            }
            self.stopped = true;
        }
        Ok(())
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        let _ = self.stop();
        let deadline = Instant::now() + STOP_GRACE;
        while matches!(self.inner.try_wait(), Ok(None)) && Instant::now() < deadline {
            std::thread::sleep(POLL_INTERVAL);
        }
    }
}

pub(super) struct Pipe(Box<dyn AsRawFd>);

impl Pipe {
    fn make_nonblocking(&self) -> io::Result<()> {
        let fd = self.0.as_raw_fd();
        // SAFETY: the pipe owns the descriptor for both fcntl calls.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub(super) fn read_available(&self, buffer: &mut [u8]) -> io::Result<Option<usize>> {
        // SAFETY: the owned pipe is nonblocking and the buffer has the declared length.
        let read =
            unsafe { libc::read(self.0.as_raw_fd(), buffer.as_mut_ptr().cast(), buffer.len()) };
        if read >= 0 {
            return Ok(Some(read as usize));
        }
        let error = io::Error::last_os_error();
        if matches!(
            error.kind(),
            io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
        ) {
            Ok(None)
        } else {
            Err(error)
        }
    }
}
