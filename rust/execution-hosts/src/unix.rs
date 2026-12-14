use crate::{SpawnError, SpawnSpec, Stream, Transport};
use libc::{c_char, c_int, pid_t};
use std::collections::BTreeSet;
use std::ffi::CString;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::process::{self, Command};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

const TERMINATION_LIMIT: Duration = Duration::from_secs(3);
const TERMINATION_POLL: Duration = Duration::from_millis(5);

fn checked(value: c_int) -> io::Result<c_int> {
    if value < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(value)
    }
}

fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(|err| err.into_inner())
}

fn pointers(values: &[CString], storage: &mut [usize]) -> *const *const c_char {
    for (ptr, value) in storage.iter_mut().zip(values) {
        *ptr = value.as_ptr() as usize;
    }
    storage.as_ptr().cast()
}

fn close_on_exec(limit: c_int) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    if unsafe {
        libc::syscall(
            libc::SYS_close_range,
            3u32,
            u32::MAX,
            libc::CLOSE_RANGE_CLOEXEC,
        )
    } == 0
    {
        return Ok(());
    }
    for fd in 3..limit {
        if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::EBADF) {
                return Err(error);
            }
        }
    }
    Ok(())
}

fn command(spec: &SpawnSpec) -> io::Result<Command> {
    let argv = if spec.shell {
        vec!["/bin/sh", "-c", &spec.argv[0]]
    } else {
        spec.argv.iter().map(String::as_str).collect()
    };
    let program = argv[0];
    let candidates = if program.contains('/') {
        vec![CString::new(program)?]
    } else {
        let path = spec.env.get("PATH").map_or("/bin:/usr/bin", String::as_str);
        path.split(':')
            .map(|dir| {
                CString::new(if dir.is_empty() {
                    program.to_owned()
                } else {
                    format!("{dir}/{program}")
                })
            })
            .collect::<Result<Vec<_>, _>>()?
    };
    let args = argv
        .into_iter()
        .map(CString::new)
        .collect::<Result<Vec<_>, _>>()?;
    let env = spec
        .env
        .iter()
        .map(|(name, value)| CString::new(format!("{name}={value}")))
        .collect::<Result<Vec<_>, _>>()?;
    let mut argv_storage = vec![0; args.len() + 1];
    let mut env_storage = vec![0; env.len() + 1];
    let pty = spec.transport == Transport::Pty;
    let mut command = Command::new(program);
    command.env_clear().current_dir(&spec.cwd);
    let max_fd = checked(unsafe { libc::getdtablesize() })?;
    unsafe {
        command.pre_exec(move || {
            close_on_exec(max_fd)?;
            checked(libc::setsid())?;
            if pty {
                checked(libc::ioctl(0, libc::TIOCSCTTY as _, 0))?;
            }
            let argv = pointers(&args, &mut argv_storage);
            let envp = pointers(&env, &mut env_storage);
            let mut failure = libc::ENOENT;
            for path in &candidates {
                libc::execve(path.as_ptr(), argv, envp);
                let err = io::Error::last_os_error();
                match err.raw_os_error() {
                    Some(libc::ENOENT | libc::ENOTDIR) => (),
                    Some(libc::EACCES) => failure = libc::EACCES,
                    _ => return Err(err),
                }
            }
            Err(io::Error::from_raw_os_error(failure))
        });
    }
    Ok(command)
}

fn nonblocking(fd: impl Into<OwnedFd>) -> io::Result<File> {
    let file = File::from(fd.into());
    unsafe {
        let flags = checked(libc::fcntl(file.as_raw_fd(), libc::F_GETFL))?;
        checked(libc::fcntl(
            file.as_raw_fd(),
            libc::F_SETFL,
            flags | libc::O_NONBLOCK,
        ))?;
    }
    Ok(file)
}

fn window(cols: u16, rows: u16) -> libc::winsize {
    libc::winsize {
        ws_col: cols,
        ws_row: rows,
        ws_xpixel: 0,
        ws_ypixel: 0,
    }
}

fn pty_error(error: io::Error) -> SpawnError {
    match error.raw_os_error() {
        Some(
            libc::ENODEV
            | libc::ENXIO
            | libc::ENOENT
            | libc::ENOSYS
            | libc::EOPNOTSUPP
            | libc::ENOSPC
            | libc::EAGAIN,
        ) => SpawnError::PtyUnavailable(error),
        _ => SpawnError::Failed(error),
    }
}

fn terminal(
    command: &mut Command,
    spec: &SpawnSpec,
) -> Result<(File, File, Option<File>), SpawnError> {
    let mut size = window(spec.cols, spec.rows);
    let (mut master, mut slave) = (-1, -1);
    let (master, slave) = unsafe {
        checked(libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &raw mut size,
        ))
        .map_err(pty_error)?;
        (File::from_raw_fd(master), File::from_raw_fd(slave))
    };
    for file in [&master, &slave] {
        checked(unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) })?;
    }
    let master = nonblocking(master)?;
    command
        .stdin(slave.try_clone()?)
        .stdout(slave.try_clone()?)
        .stderr(slave);
    Ok((master.try_clone()?, master, None))
}

fn pipes(command: &mut Command, merged: bool) -> io::Result<(File, File, Option<File>)> {
    let (stdin, input) = io::pipe()?;
    let (output, stdout) = io::pipe()?;
    let errors = if merged {
        command.stderr(stdout.try_clone()?);
        None
    } else {
        let (errors, stderr) = io::pipe()?;
        command.stderr(stderr);
        Some(nonblocking(errors)?)
    };
    command.stdin(stdin).stdout(stdout);
    Ok((nonblocking(input)?, nonblocking(output)?, errors))
}

#[cfg(target_os = "macos")]
fn session_members(session: pid_t) -> io::Result<Vec<pid_t>> {
    let mut capacity = 1024;
    loop {
        let mut pids = vec![0; capacity];
        let bytes = std::mem::size_of_val(pids.as_slice()) as c_int;
        let count =
            checked(unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) })? as usize;
        if count == 0 {
            return Err(io::Error::last_os_error());
        }
        if count < capacity {
            pids.truncate(count);
            pids.retain(|&pid| {
                pid > 1 && pid != session && unsafe { libc::getsid(pid) } == session
            });
            return Ok(pids);
        }
        capacity *= 2;
    }
}

#[cfg(not(target_os = "macos"))]
fn session_members(session: pid_t) -> io::Result<Vec<pid_t>> {
    let mut pids = Vec::new();
    for entry in std::fs::read_dir("/proc")? {
        let entry = entry?;
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<pid_t>().ok())
        else {
            continue;
        };
        if pid <= 1 || pid == session || unsafe { libc::getsid(pid) } != session {
            continue;
        }
        let stat = match std::fs::read(entry.path().join("stat")) {
            Ok(stat) => stat,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        let state = stat.rsplit(|&c| c == b')').next().and_then(|s| s.get(1));
        if !matches!(state, Some(b'Z' | b'X')) {
            pids.push(pid);
        }
    }
    Ok(pids)
}

fn exit_code(pid: pid_t) -> io::Result<Option<i64>> {
    unsafe {
        let mut info: libc::siginfo_t = std::mem::zeroed();
        while libc::waitid(
            libc::P_PID,
            pid as _,
            &mut info,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        ) < 0
        {
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
        let status = i64::from(info.si_status());
        Ok(
            (info.si_pid() == pid).then_some(if info.si_code == libc::CLD_EXITED {
                status
            } else {
                -status
            }),
        )
    }
}

fn signal_group(group: pid_t, signal: c_int) -> io::Result<bool> {
    match checked(unsafe { libc::killpg(group, signal) }) {
        Ok(_) => Ok(true),
        Err(err) if err.raw_os_error() == Some(libc::ESRCH) => Ok(false),
        Err(err) => Err(err),
    }
}

struct Session {
    leader: process::Child,
    retired: Option<i64>,
}

impl Session {
    fn observe(&mut self, count: bool) -> io::Result<(Option<i64>, Vec<pid_t>)> {
        if self.retired.is_some() {
            return Ok((self.retired, Vec::new()));
        }
        let pid = self.leader.id() as pid_t;
        let code = exit_code(pid)?;
        if code.is_none() && !count {
            return Ok((None, Vec::new()));
        }
        let mut members = session_members(pid)?;
        if code.is_none() {
            members.push(pid);
        } else if members.is_empty() {
            self.leader.wait()?;
            self.retired = code;
        }
        Ok((code, members))
    }

    fn confirm_exit_after_denial(
        &mut self,
        deadline: Instant,
        denied: io::Error,
    ) -> io::Result<()> {
        loop {
            if self.observe(true)?.1.is_empty() {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(denied);
            }
            std::thread::sleep(TERMINATION_POLL);
        }
    }

    fn terminate(&mut self, force: bool) -> io::Result<()> {
        let deadline = Instant::now() + TERMINATION_LIMIT;
        let signal = if force { libc::SIGKILL } else { libc::SIGTERM };
        let session = self.leader.id() as pid_t;
        loop {
            let (_, members) = self.observe(true)?;
            if members.is_empty() {
                return Ok(());
            }
            let mut groups = BTreeSet::new();
            let mut denied = None;
            let mut send = |group| match signal_group(group, signal) {
                Err(err) if err.raw_os_error() == Some(libc::EPERM) => {
                    denied = Some(err);
                    Ok(())
                }
                result => result.map(|_| ()),
            };
            send(session)?;
            for pid in members {
                let group = unsafe { libc::getpgid(pid) };
                if group > 1
                    && group != session
                    && unsafe { libc::getsid(pid) } == session
                    && groups.insert(group)
                {
                    send(group)?;
                }
            }
            if let Some(err) = denied {
                return self.confirm_exit_after_denial(deadline, err);
            }
            if !force {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(io::ErrorKind::TimedOut.into());
            }
            std::thread::sleep(TERMINATION_POLL);
        }
    }
}

pub(crate) struct Child {
    pid: u32,
    session: Mutex<Session>,
    input: Mutex<Option<File>>,
    output: File,
    errors: Option<File>,
    pty: bool,
}

impl Child {
    pub(crate) fn spawn(spec: &SpawnSpec, _limits: crate::JobLimits) -> Result<Self, SpawnError> {
        let mut command = command(spec)?;
        let (input, output, errors) = match spec.transport {
            Transport::Pty => terminal(&mut command, spec)?,
            transport => pipes(&mut command, transport == Transport::PipeFallback)?,
        };
        let leader = command.spawn()?;
        Ok(Self {
            pid: leader.id(),
            session: Mutex::new(Session {
                leader,
                retired: None,
            }),
            input: Mutex::new(Some(input)),
            output,
            errors,
            pty: spec.transport == Transport::Pty,
        })
    }

    pub(crate) fn pid(&self) -> u32 {
        self.pid
    }

    pub(crate) fn try_wait(&self) -> io::Result<Option<i64>> {
        Ok(lock(&self.session).observe(false)?.0)
    }

    pub(crate) fn active_process_count(&self) -> io::Result<u32> {
        Ok(lock(&self.session).observe(true)?.1.len() as u32)
    }

    pub(crate) fn active_process_ids(&self) -> io::Result<Vec<u32>> {
        Ok(lock(&self.session)
            .observe(true)?
            .1
            .into_iter()
            .map(|id| id as u32)
            .collect())
    }

    pub(crate) fn read(&self, stream: Stream, buf: &mut [u8]) -> io::Result<usize> {
        let mut file = match stream {
            Stream::Stderr => self.errors.as_ref().ok_or(io::ErrorKind::InvalidInput)?,
            _ => &self.output,
        };
        match file.read(buf) {
            Err(err) if self.pty && err.raw_os_error() == Some(libc::EIO) => Ok(0),
            result => result,
        }
    }

    pub(crate) fn write(&self, buf: &[u8]) -> io::Result<usize> {
        lock(&self.input)
            .as_mut()
            .ok_or(io::ErrorKind::BrokenPipe)?
            .write(buf)
    }

    fn control(&self, index: usize) -> io::Result<u8> {
        unsafe {
            let mut termios: libc::termios = std::mem::zeroed();
            checked(libc::tcgetattr(self.output.as_raw_fd(), &mut termios))?;
            Ok(termios.c_cc[index])
        }
    }

    pub(crate) fn close_input(&self) -> io::Result<()> {
        let mut session = self.pty.then(|| lock(&self.session));
        let mut input = lock(&self.input);
        if let (Some(session), Some(file)) = (session.as_mut(), input.as_mut()) {
            if session.observe(false)?.0.is_none() {
                let eof = self
                    .control(libc::VEOF)
                    .and_then(|byte| file.write_all(&[byte]));
                if let Err(error) = eof {
                    if !matches!(error.raw_os_error(), Some(libc::EIO | libc::EPIPE)) {
                        return Err(error);
                    }
                }
            }
        }
        input.take();
        Ok(())
    }

    pub(crate) fn resize(&self, cols: u16, rows: u16) -> io::Result<bool> {
        if !self.pty {
            return Ok(false);
        }
        checked(unsafe {
            libc::ioctl(
                self.output.as_raw_fd(),
                libc::TIOCSWINSZ as _,
                &window(cols, rows),
            )
        })?;
        Ok(true)
    }

    pub(crate) fn interrupt(&self) -> io::Result<bool> {
        let mut session = lock(&self.session);
        let (exit, _) = session.observe(false)?;
        if session.retired.is_some() || (self.pty && exit.is_some()) {
            return Ok(false);
        }
        if self.pty {
            return match self
                .control(libc::VINTR)
                .and_then(|byte| self.write(&[byte]))
            {
                Ok(count) => Ok(count == 1),
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::BrokenPipe
                    ) || e.raw_os_error() == Some(libc::EIO) =>
                {
                    Ok(false)
                }
                Err(e) => Err(e),
            };
        }
        signal_group(self.pid as pid_t, libc::SIGINT)
    }

    pub(crate) fn terminate(&self, force: bool) -> io::Result<()> {
        lock(&self.session).terminate(force)
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        let session = self
            .session
            .get_mut()
            .unwrap_or_else(|err| err.into_inner());
        let pid = session.leader.id() as pid_t;
        if session.terminate(true).is_err() && session.retired.is_none() && exit_code(pid).is_ok() {
            let _ = signal_group(pid, libc::SIGKILL);
            let deadline = Instant::now() + TERMINATION_LIMIT;
            while matches!(session.leader.try_wait(), Ok(None)) && Instant::now() < deadline {
                std::thread::sleep(TERMINATION_POLL);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unavailable_pty_is_distinct_from_permissions_and_later_spawn_failures() {
        for code in [libc::ENOENT, libc::ENOSPC, libc::ENODEV, libc::EAGAIN] {
            let error = pty_error(io::Error::from_raw_os_error(code));
            assert!(matches!(error, SpawnError::PtyUnavailable(_)));
            assert_eq!(io::Error::from(error).raw_os_error(), Some(code));
            assert!(matches!(
                SpawnError::from(io::Error::from_raw_os_error(code)),
                SpawnError::Failed(_)
            ));
        }
        for code in [
            libc::EPERM,
            libc::EACCES,
            libc::EINVAL,
            libc::EINTR,
            libc::EIO,
        ] {
            assert!(matches!(
                pty_error(io::Error::from_raw_os_error(code)),
                SpawnError::Failed(_)
            ));
        }
    }

    fn script(source: &str) -> io::Result<Child> {
        let spec = SpawnSpec {
            argv: vec![source.into()],
            cwd: "/tmp".into(),
            env: Default::default(),
            shell: true,
            transport: Transport::Pipe,
            cols: 0,
            rows: 0,
        };
        Child::spawn(&spec, crate::JobLimits::default()).map_err(Into::into)
    }

    #[test]
    fn denied_group_signal_accepts_only_a_confirmed_session_exit() -> io::Result<()> {
        let child = script("read value; exit 23")?;
        let denied = || io::Error::from_raw_os_error(libc::EPERM);
        let result = lock(&child.session).confirm_exit_after_denial(Instant::now(), denied());
        assert_eq!(result.unwrap_err().raw_os_error(), Some(libc::EPERM));
        child.close_input()?;
        lock(&child.session)
            .confirm_exit_after_denial(Instant::now() + Duration::from_secs(3), denied())?;
        assert_eq!(child.try_wait()?, Some(23));
        assert_eq!(child.active_process_count()?, 0);
        Ok(())
    }

    #[test]
    fn denied_group_signal_preserves_errors_for_live_descendants() -> io::Result<()> {
        let child = script("/bin/sleep 15 & exit 9")?;
        let deadline = Instant::now() + Duration::from_secs(3);
        while child.try_wait()?.is_none() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        let result = lock(&child.session)
            .confirm_exit_after_denial(Instant::now(), io::Error::from_raw_os_error(libc::EPERM));
        assert_eq!(result.unwrap_err().raw_os_error(), Some(libc::EPERM));
        child.terminate(true)?;
        assert_eq!(child.try_wait()?, Some(9));
        assert_eq!(child.active_process_count()?, 0);
        Ok(())
    }
}
