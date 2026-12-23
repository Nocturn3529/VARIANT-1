#![cfg(windows)]

use std::env;
use std::io::{self, Read};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::process::{Command, Stdio};
use std::ptr::{null, null_mut};
use std::thread;
use std::time::{Duration, Instant};
use variant1_execution_hosts::{JobLimits, Process, SpawnSpec, Stream, Transport};
use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::System::Console::{
    GetConsoleMode, GetConsoleScreenBufferInfo, GetStdHandle, ReadConsoleW, SetConsoleMode,
    CONSOLE_SCREEN_BUFFER_INFO, ENABLE_ECHO_INPUT, ENABLE_LINE_INPUT, ENABLE_PROCESSED_INPUT,
    STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
};
use windows_sys::Win32::System::JobObjects::IsProcessInJob;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE,
};

const HELPER_ARGS: [&str; 4] = ["--ignored", "--nocapture", "--exact", "child_fixture"];
const ARGS: [&str; 8] = [
    "",
    "abc def",
    "α東京",
    "a\tb",
    "space and slash\\",
    "a\\\\\"b",
    "%COMSPEC%",
    "a&b|c",
];

fn spec(mode: &str, transport: Transport) -> SpawnSpec {
    let mut argv = vec![env::current_exe()
        .unwrap()
        .into_os_string()
        .into_string()
        .unwrap()];
    argv.extend(HELPER_ARGS.map(str::to_owned));
    let cwd = env::temp_dir().into_os_string().into_string().unwrap();
    SpawnSpec {
        argv,
        env: [
            ("SystemRoot".into(), env::var("SystemRoot").unwrap()),
            ("TMP".into(), cwd.clone()),
            ("V1_CHILD".into(), mode.into()),
            ("V1_VALUE".into(), "κόσμος東京".into()),
        ]
        .into(),
        cwd,
        shell: false,
        transport,
        cols: 80,
        rows: 24,
    }
}

fn until<T>(mut poll: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(value) = poll() {
            return value;
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "timed out polling process"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

fn output(process: &Process, stream: Stream, marker: Option<&str>) -> String {
    let mut bytes = Vec::new();
    let mut buf = [0; 2048];
    until(|| match process.read(stream, &mut buf) {
        Ok(0) => {
            assert!(
                marker.is_none(),
                "early EOF {:?}",
                String::from_utf8_lossy(&bytes)
            );
            Some(())
        }
        Ok(n) => {
            bytes.extend_from_slice(&buf[..n]);
            marker
                .filter(|s| String::from_utf8_lossy(&bytes).contains(*s))
                .map(|_| ())
        }
        Err(err) if err.kind() == io::ErrorKind::WouldBlock => None,
        Err(err) => panic!("{err}"),
    });
    String::from_utf8_lossy(&bytes).into_owned()
}

#[test]
#[ignore = "child process for Windows integration tests"]
fn child_fixture() {
    let Ok(mode) = env::var("V1_CHILD") else {
        return;
    };
    let mut owned = 0;
    assert_ne!(
        unsafe { IsProcessInJob(GetCurrentProcess(), null_mut(), &mut owned) },
        0
    );
    assert_ne!(owned, 0);
    match mode.as_str() {
        "argv" => {
            assert_eq!(
                env::args().skip(HELPER_ARGS.len() + 2).collect::<Vec<_>>(),
                ARGS
            );
            assert_eq!(env::var("V1_VALUE").unwrap(), "κόσμος東京");
            assert_eq!(
                env::current_dir().unwrap().canonicalize().unwrap(),
                env::temp_dir().canonicalize().unwrap()
            );
            let mut input = Vec::new();
            io::stdin().read_to_end(&mut input).unwrap();
            assert_eq!(input, b"in\0put");
            println!("stdout-result");
            eprintln!("stderr-result");
        }
        "launch" => {
            let descendant = Command::new(env::current_exe().unwrap())
                .args(HELPER_ARGS)
                .env("V1_CHILD", "sleep")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            println!("descendant={} ready", descendant.id());
            drop(descendant);
        }
        "leaf" => println!("descendant-started"),
        "probe" => {
            let nested = Command::new(env::current_exe().unwrap())
                .args(HELPER_ARGS)
                .env("V1_CHILD", "leaf")
                .output();
            let started = nested.is_ok_and(|out| {
                String::from_utf8_lossy(&out.stdout).contains("descendant-started")
            });
            println!("descendant-ran={started}");
        }
        "sleep" => thread::sleep(Duration::from_secs(30)),
        "raw" => unsafe {
            let input = GetStdHandle(STD_INPUT_HANDLE);
            let mut mode = 0;
            assert_ne!(GetConsoleMode(input, &mut mode), 0);
            let raw = mode & !(ENABLE_PROCESSED_INPUT | ENABLE_LINE_INPUT | ENABLE_ECHO_INPUT);
            assert_ne!(SetConsoleMode(input, raw), 0);
            println!("raw-ready");
            let mut key = 0u16;
            let mut count = 0;
            assert_ne!(
                ReadConsoleW(input, (&raw mut key).cast(), 1, &mut count, null()),
                0
            );
            assert_eq!((key, count), (3, 1));
            until(|| {
                let mut info = CONSOLE_SCREEN_BUFFER_INFO::default();
                assert_ne!(
                    GetConsoleScreenBufferInfo(GetStdHandle(STD_OUTPUT_HANDLE), &mut info),
                    0
                );
                let window = info.srWindow;
                let size = (
                    window.Right - window.Left + 1,
                    window.Bottom - window.Top + 1,
                );
                (size == (120, 34)).then_some(())
            });
            eprintln!("raw-interrupt-received");
        },
        mode => panic!("unknown mode {mode}"),
    }
}

#[test]
fn job_process_limit_is_in_effect_before_the_first_child_instruction() {
    for max_processes in [1, 2] {
        let limits = JobLimits {
            process_memory_bytes: 512 * 1024 * 1024,
            job_memory_bytes: 1024 * 1024 * 1024,
            max_processes,
            ..Default::default()
        };
        let child = Process::spawn_with_limits(spec("probe", Transport::Pipe), limits).unwrap();
        assert_eq!(until(|| child.try_wait().unwrap()), 0);
        let stdout = output(&child, Stream::Stdout, None);
        assert!(
            stdout.contains(&format!("descendant-ran={}", max_processes == 2)),
            "{stdout}"
        );
    }
}

#[test]
fn pipes_preserve_exact_argv_cwd_environment_and_eof() {
    for transport in [Transport::Pipe, Transport::PipeFallback] {
        let mut request = spec("argv", transport);
        request.argv.push("--".into());
        request.argv.extend(ARGS.map(str::to_owned));
        let process = Process::spawn(request).unwrap();
        assert!(!process.interrupt().unwrap());
        assert!(!process.resize(100, 30).unwrap());
        assert_eq!(process.write(b"in\0put").unwrap(), 6);
        process.close_input().unwrap();
        process.close_input().unwrap();
        assert_eq!(
            process.write(b"late").unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
        assert_eq!(until(|| process.try_wait().unwrap()), 0);
        if transport == Transport::Pipe {
            let stdout = output(&process, Stream::Stdout, None);
            let stderr = output(&process, Stream::Stderr, None);
            assert!(stdout.contains("stdout-result") && !stdout.contains("stderr-result"));
            assert!(stderr.contains("stderr-result") && !stderr.contains("stdout-result"));
        } else {
            let merged = output(&process, Stream::Terminal, None);
            assert!(merged.contains("stdout-result") && merged.contains("stderr-result"));
        }
    }
}

#[test]
fn nonblocking_pipe_backpressure_does_not_prevent_termination() {
    let process = Process::spawn(spec("sleep", Transport::Pipe)).unwrap();
    let block = vec![0; 256 * 1024];
    until(|| match process.write(&block) {
        Ok(written) => {
            assert_ne!(written, 0);
            None
        }
        Err(err) => {
            assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
            Some(())
        }
    });
    process.terminate(true).unwrap();
    assert_ne!(process.try_wait().unwrap().unwrap(), 0);
    assert_eq!(process.active_process_count().unwrap(), 0);
    process.close_input().unwrap();
}

#[test]
fn both_termination_and_drop_stop_descendants_after_launcher_exit() {
    for explicit in [true, false] {
        let process = Process::spawn(spec("launch", Transport::Pipe)).unwrap();
        assert_eq!(until(|| process.try_wait().unwrap()), 0);
        let stdout = output(&process, Stream::Stdout, Some(" ready"));
        let pid = stdout
            .split_once("descendant=")
            .unwrap()
            .1
            .split_whitespace()
            .next()
            .unwrap()
            .parse()
            .unwrap();
        // A Windows console host can remain in the same job as the descendant.
        let members = process.active_process_ids().unwrap();
        assert!(members.contains(&pid));
        assert!(!members.contains(&process.pid()));
        let handles: Vec<_> = members
            .iter()
            .map(|&member| {
                let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, member) };
                assert!(!handle.is_null());
                unsafe { OwnedHandle::from_raw_handle(handle) }
            })
            .collect();
        for handle in &handles {
            assert_eq!(
                unsafe { WaitForSingleObject(handle.as_raw_handle(), 0) },
                WAIT_TIMEOUT
            );
        }
        if explicit {
            process.terminate(true).unwrap();
            assert_eq!(process.active_process_count().unwrap(), 0);
        }
        drop(process);
        for handle in handles {
            let wait = unsafe { WaitForSingleObject(handle.as_raw_handle(), 5000) };
            assert_eq!(wait, WAIT_OBJECT_0);
        }
    }
}

#[test]
fn only_explicit_shell_uses_the_command_interpreter() {
    let mut request = spec("", Transport::Pipe);
    for name in ["script.bAt", "script.CMD"] {
        request.argv = vec![name.into()];
        assert_eq!(
            Process::spawn(request.clone()).err().unwrap().kind(),
            io::ErrorKind::InvalidInput
        );
    }
    request.shell = true;
    request.argv = vec!["echo shell-result&exit /b 37".into()];
    request.env.insert("ComSpec".into(), "invalid.exe".into());
    let process = Process::spawn(request).unwrap();
    assert_eq!(until(|| process.try_wait().unwrap()), 37);
    assert!(output(&process, Stream::Stdout, None).contains("shell-result"));
}

#[test]
fn conpty_delivers_raw_interrupt_resizes_and_drains_to_eof() {
    if !Process::pty_available() {
        return;
    }
    let process = Process::spawn(spec("raw", Transport::Pty)).unwrap();
    output(&process, Stream::Terminal, Some("raw-ready"));
    assert!(process.resize(120, 34).unwrap());
    assert!(process.interrupt().unwrap());
    let tail = output(&process, Stream::Terminal, None);
    assert!(tail.contains("raw-interrupt-received"), "{tail:?}");
    assert_eq!(until(|| process.try_wait().unwrap()), 0);
}
