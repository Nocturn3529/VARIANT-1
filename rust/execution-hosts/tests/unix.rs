#![cfg(unix)]

use std::fs;
use std::io::{self, ErrorKind};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::PermissionsExt;
use std::thread;
use std::time::{Duration, Instant};
use variant1_execution_hosts::{JobLimits, Process, SpawnSpec, Stream, Transport};

fn spec(argv: &[&str], transport: Transport) -> SpawnSpec {
    SpawnSpec {
        argv: argv.iter().map(|s| s.to_string()).collect(),
        cwd: "/tmp".into(),
        env: [("PATH".into(), "/bin:/usr/bin".into())].into(),
        shell: false,
        transport,
        cols: 80,
        rows: 24,
    }
}

#[track_caller]
fn until(mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ready() {
        assert!(Instant::now() < deadline, "child operation timed out");
        thread::sleep(Duration::from_millis(5));
    }
}

#[track_caller]
fn output(child: &Process, stream: Stream, needle: Option<&str>) -> String {
    let mut out = Vec::new();
    let mut buf = [0; 1024];
    until(|| match child.read(stream, &mut buf) {
        Ok(0) => true,
        Ok(n) => {
            out.extend_from_slice(&buf[..n]);
            needle.is_some_and(|s| String::from_utf8_lossy(&out).contains(s))
        }
        Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => false,
        Err(e) => panic!("failed to read output: {e}"),
    });
    let out = String::from_utf8(out).unwrap();
    if let Some(s) = needle {
        assert!(out.contains(s), "missing {s:?} in {out:?}");
    }
    out
}

#[track_caller]
fn wait(child: &Process, expected: i64) {
    until(|| child.try_wait().unwrap().is_some());
    assert_eq!(child.try_wait().unwrap(), Some(expected));
}

#[test]
fn windows_job_settings_do_not_change_unix_child_limits() {
    let limits = JobLimits {
        process_memory_bytes: 1,
        job_memory_bytes: 1,
        max_processes: 1,
        cpu_percent: 1,
    };
    let child = Process::spawn_with_limits(
        spec(
            &["/bin/sh", "-c", "/bin/echo ready; exit 17"],
            Transport::Pipe,
        ),
        limits,
    )
    .unwrap();
    assert_eq!(output(&child, Stream::Stdout, None), "ready\n");
    wait(&child, 17);
    let invalid = Process::spawn_with_limits(spec(&[], Transport::Pipe), limits)
        .err()
        .unwrap();
    assert_eq!(invalid.kind(), ErrorKind::InvalidInput);
}

#[test]
fn literal_argv_clean_environment_and_working_directory() {
    fn send_sync<T: Send + Sync>() {}
    send_sync::<Process>();
    let literal = "a b * ; $HOME $(printf shell) 'नमस्ते'";
    let child = Process::spawn(spec(&["printf", "%s", literal], Transport::Pipe)).unwrap();
    assert_eq!(output(&child, Stream::Stdout, None), literal);
    wait(&child, 0);
    let mut clean = spec(&["/usr/bin/env"], Transport::Pipe);
    clean.env = [("CONTROL".into(), "hello world".into())].into();
    let child = Process::spawn(clean).unwrap();
    assert_eq!(
        output(&child, Stream::Stdout, None),
        "CONTROL=hello world\n"
    );
    let child = Process::spawn(spec(&["/bin/pwd"], Transport::Pipe)).unwrap();
    assert_eq!(
        output(&child, Stream::Stdout, None).trim(),
        fs::canonicalize("/tmp").unwrap().to_str().unwrap()
    );
}

#[test]
fn shell_requires_explicit_selection_and_exec_failures_are_reported() {
    let path = std::env::temp_dir().join(format!("variant1-no-header-{}", std::process::id()));
    fs::write(&path, "exit 0\n").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    let error = Process::spawn(spec(&[path.to_str().unwrap()], Transport::Pipe)).err();
    fs::remove_file(path).unwrap();
    assert_eq!(error.unwrap().raw_os_error(), Some(libc::ENOEXEC));
    for transport in [Transport::Pipe, Transport::PipeFallback, Transport::Pty] {
        let request = spec(&["/no/such/variant1-program"], transport);
        assert_eq!(
            Process::spawn(request).err().unwrap().kind(),
            ErrorKind::NotFound
        );
    }
}

#[test]
fn inherited_host_descriptors_are_closed_in_every_child() {
    let file = fs::File::open("/dev/null").unwrap();
    let fd = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_DUPFD, 80) };
    assert!(fd >= 80);
    let held = unsafe { OwnedFd::from_raw_fd(fd) };
    let path = format!("/dev/fd/{fd}");
    for transport in [Transport::Pipe, Transport::PipeFallback, Transport::Pty] {
        let child = Process::spawn(spec(&["test", "!", "-e", &path], transport)).unwrap();
        wait(&child, 0);
    }
    assert_eq!(unsafe { libc::fcntl(held.as_raw_fd(), libc::F_GETFD) }, 0);
}

#[test]
fn terminal_close_input_is_safe_after_exit_or_termination() {
    let child = Process::spawn(spec(&["/bin/sh", "-c", "exit 0"], Transport::Pty)).unwrap();
    wait(&child, 0);
    child.close_input().unwrap();
    child.close_input().unwrap();
    let child = Process::spawn(spec(&["sleep", "15"], Transport::Pty)).unwrap();
    child.terminate(true).unwrap();
    child.close_input().unwrap();
    assert_eq!(child.active_process_count().unwrap(), 0);
}

#[test]
fn separate_pipes_and_explicit_shell_have_nonblocking_io_and_eof() {
    let mut request = spec(
        &["read data; printf '%s' \"$data\"; printf err >&2; exit 7"],
        Transport::Pipe,
    );
    request.shell = true;
    let child = Process::spawn(request).unwrap();
    let pid = child.pid() as libc::pid_t;
    assert_eq!(unsafe { libc::getsid(pid) }, pid);
    assert_eq!(unsafe { libc::getpgid(pid) }, pid);
    assert_eq!(
        child.read(Stream::Stdout, &mut [0]).unwrap_err().kind(),
        ErrorKind::WouldBlock
    );
    assert_eq!(child.write(b"data\n").unwrap(), 5);
    child.close_input().unwrap();
    child.close_input().unwrap();
    assert_eq!(child.write(b"x").unwrap_err().kind(), ErrorKind::BrokenPipe);
    wait(&child, 7);
    assert_eq!(output(&child, Stream::Stdout, None), "data");
    assert_eq!(output(&child, Stream::Stderr, None), "err");
    assert_eq!(child.active_process_count().unwrap(), 0);
    assert!(!child.interrupt().unwrap());
    child.terminate(true).unwrap();
}

#[test]
fn full_input_pipe_reports_backpressure_and_force_reaps() {
    let child = Process::spawn(spec(&["sleep", "15"], Transport::Pipe)).unwrap();
    let mut sent = 0;
    loop {
        match child.write(&[0; 4096]) {
            Ok(n) => {
                sent += n;
                assert!(n > 0 && sent <= 16 * 1024 * 1024);
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => break,
            Err(e) => panic!("write failed: {e}"),
        }
    }
    assert!(sent > 0);
    child.terminate(true).unwrap();
    wait(&child, -i64::from(libc::SIGKILL));
    assert_eq!(child.active_process_count().unwrap(), 0);
}

#[test]
fn pipe_terminal_merges_streams_and_interrupts_its_group() {
    let request = spec(
        &[
            "sh",
            "-c",
            "trap 'exit 6' INT; printf one; printf two >&2; read x",
        ],
        Transport::PipeFallback,
    );
    let child = Process::spawn(request).unwrap();
    output(&child, Stream::Terminal, Some("onetwo"));
    assert!(!child.resize(100, 30).unwrap());
    assert!(child.interrupt().unwrap());
    wait(&child, 6);
}

#[test]
fn launcher_exit_keeps_its_children_owned_until_the_session_settles() {
    let child = Process::spawn(spec(&["sh", "-c", "sleep 15 & exit 7"], Transport::Pipe)).unwrap();
    wait(&child, 7);
    assert_eq!(child.active_process_count().unwrap(), 1);
    assert!(child.interrupt().unwrap());
    child.terminate(true).unwrap();
    assert_eq!(child.try_wait().unwrap(), Some(7));
    assert_eq!(child.active_process_count().unwrap(), 0);
    assert_eq!(output(&child, Stream::Stdout, None), "");
    assert!(!child.interrupt().unwrap());
}

#[test]
fn force_settles_a_separate_terminal_job_even_if_it_ignores_hangup() {
    let child = Process::spawn(spec(
        &[
            "/bin/sh",
            "-c",
            "set -m; sh -c 'trap \"\" HUP; echo $$; exec sleep 15' & wait",
        ],
        Transport::Pty,
    ))
    .unwrap();
    let job: libc::pid_t = output(&child, Stream::Terminal, Some("\n"))
        .trim()
        .parse()
        .unwrap();
    let leader = child.pid() as libc::pid_t;
    assert_eq!(unsafe { libc::getsid(job) }, leader);
    assert_ne!(unsafe { libc::getpgid(job) }, leader);
    child.terminate(true).unwrap();
    assert_eq!(child.active_process_count().unwrap(), 0);
    output(&child, Stream::Terminal, None);
}

#[test]
fn drop_reaps_the_leader_and_settles_its_descendants() {
    let child = Process::spawn(spec(
        &["sh", "-c", "sleep 15 & echo $!; wait"],
        Transport::Pipe,
    ))
    .unwrap();
    let pid = child.pid() as libc::pid_t;
    let job: libc::pid_t = output(&child, Stream::Stdout, Some("\n"))
        .trim()
        .parse()
        .unwrap();
    assert_eq!(unsafe { libc::getsid(job) }, pid);
    drop(child);
    assert_eq!(
        unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) },
        -1
    );
    assert_eq!(
        io::Error::last_os_error().raw_os_error(),
        Some(libc::ECHILD)
    );
    #[cfg(target_os = "macos")]
    until(|| unsafe { libc::getsid(job) } != pid);
}

#[test]
fn controlling_pty_resizes_and_uses_the_foreground_jobs_interrupt_character() {
    let mut request = spec(&["/bin/sh", "-i"], Transport::Pty);
    request.env.insert("PS1".into(), "prompt> ".into());
    let child = Process::spawn(request).unwrap();
    output(&child, Stream::Terminal, Some("prompt> "));
    child.write(b"stty -echo intr '^X'; stty size\n").unwrap();
    output(&child, Stream::Terminal, Some("24 80"));
    assert!(child.resize(113, 37).unwrap());
    child.write(b"stty size\n").unwrap();
    output(&child, Stream::Terminal, Some("37 113"));
    until(|| child.active_process_count().unwrap() == 1);
    assert_eq!(child.active_process_ids().unwrap(), [child.pid()]);
    child
        .write(b"sh -c 'trap \"echo job-interrupted; exit 0\" INT; echo job-\"ready\"; read -r input'\n")
        .unwrap();
    output(&child, Stream::Terminal, Some("job-ready"));
    until(|| child.active_process_count().unwrap() == 2);
    let ids = child.active_process_ids().unwrap();
    assert!(ids.contains(&child.pid()));
    assert_eq!(ids.len(), 2);
    assert!(child.interrupt().unwrap());
    let output_after_interrupt = output(&child, Stream::Terminal, Some("prompt> "));
    assert!(output_after_interrupt.contains("job-interrupted"));
    until(|| child.active_process_count().unwrap() == 1);
    assert_eq!(child.try_wait().unwrap(), None);
    child
        .write(b"echo foreground-interrupted; exit 0\n")
        .unwrap();
    let tail = output(&child, Stream::Terminal, None);
    assert!(tail.contains("foreground-interrupted"));
    wait(&child, 0);
    assert!(child.active_process_ids().unwrap().is_empty());
}
