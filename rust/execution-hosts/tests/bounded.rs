use std::env;
use std::io::{self, BufRead, Read, Write};
use std::net::TcpListener;
use std::process::{self, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};
use variant1_execution_hosts::bounded::{run_bounded, Limits};
use variant1_execution_hosts::{SpawnSpec, Transport};

const MODE: &str = "VARIANT1_BOUNDED_TEST_CHILD";
const CHILD: &[&str] = &["--exact", "child_fixture", "--nocapture", "--ignored"];
const LARGE: usize = 2 * 1024 * 1024;

fn spec(mode: &str) -> SpawnSpec {
    let mut argv = vec![env::current_exe().unwrap().to_string_lossy().into_owned()];
    argv.extend(CHILD.iter().map(|s| s.to_string()));
    let mut spec = SpawnSpec {
        argv,
        cwd: env::current_dir().unwrap().to_string_lossy().into_owned(),
        env: env::vars().collect(),
        shell: false,
        transport: Transport::Pipe,
        cols: 0,
        rows: 0,
    };
    spec.env.insert(MODE.into(), mode.into());
    spec
}

#[test]
#[ignore = "subprocess fixture invoked by run_bounded"]
fn child_fixture() {
    let Ok(mode) = env::var(MODE) else { return };
    match mode.as_str() {
        "echo" => {
            let mut bytes = Vec::new();
            io::stdin().read_to_end(&mut bytes).unwrap();
            io::stderr().write_all(&bytes).unwrap();
        }
        "duplex" | "overflow" => {
            let writer = thread::spawn(|| io::stderr().write_all(&vec![0xee; LARGE]).unwrap());
            io::stdout().write_all(&vec![0xff; LARGE]).unwrap();
            writer.join().unwrap();
            if mode == "overflow" {
                thread::sleep(Duration::from_secs(15));
            } else {
                let mut bytes = Vec::new();
                io::stdin().read_to_end(&mut bytes).unwrap();
                assert_eq!(bytes.len(), LARGE);
                assert!(bytes.iter().all(|&x| x == 42));
            }
        }
        "sleep" => thread::sleep(Duration::from_secs(15)),
        "ignore" => io::stderr().write_all(b"no input").unwrap(),
        "launcher" | "late-launcher" => {
            let late = mode == "late-launcher";
            let mut child = Command::new(env::current_exe().unwrap())
                .args(CHILD)
                .env(MODE, if late { "late" } else { "descendant" })
                .stdin(Stdio::null())
                .stdout(if late {
                    Stdio::inherit()
                } else {
                    Stdio::null()
                })
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let mut line = String::new();
            io::BufReader::new(child.stderr.take().unwrap())
                .read_line(&mut line)
                .unwrap();
            io::stderr().write_all(line.as_bytes()).unwrap();
            process::exit(23);
        }
        "late" => {
            writeln!(io::stderr(), "started").unwrap();
            thread::sleep(Duration::from_millis(80));
            io::stdout().write_all(b"late output\n").unwrap();
            process::exit(17);
        }
        "descendant" => {
            let held = TcpListener::bind(("127.0.0.1", 0)).unwrap();
            writeln!(io::stderr(), "{}", held.local_addr().unwrap()).unwrap();
            thread::sleep(Duration::from_secs(15));
        }
        _ => panic!("unknown fixture"),
    }
    process::exit(23);
}

#[test]
fn cancellation_before_spawn_never_launches() {
    let mut invalid = spec("sleep");
    invalid.argv.clear();
    let result = run_bounded(invalid, b"", &Limits::default(), || true).unwrap();
    assert_eq!(result.returncode, -1);
    assert!(result.cancelled && !result.timed_out);
    assert!(result.stdout.is_empty() && result.stderr.is_empty());
}

#[test]
fn only_direct_pipe_commands_are_admitted() {
    let mut invalid = spec("ignore");
    invalid.transport = Transport::PipeFallback;
    let error = run_bounded(invalid, b"", &Limits::default(), || false).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    let mut shell = spec("ignore");
    shell.shell = true;
    shell.argv = vec!["exit 0".into()];
    let error = run_bounded(shell, b"", &Limits::default(), || false).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
}

#[test]
fn eof_binary_input_and_exact_cap_do_not_signal_overflow() {
    for data in [b"".as_slice(), b"\x00a\xff\n\r\x00"] {
        let limits = Limits {
            max_stderr_bytes: data.len(),
            ..Limits::default()
        };
        let result = run_bounded(spec("echo"), data, &limits, || false).unwrap();
        assert_eq!(result.returncode, 23);
        assert_eq!(result.stderr, data);
        assert!(!result.output_limit_exceeded());
        assert!(!result.timed_out && !result.cancelled);
    }
}

#[test]
fn zero_cap_records_only_the_stream_that_overflowed() {
    let limits = Limits {
        max_stderr_bytes: 0,
        terminate_on_overflow: false,
        ..Limits::default()
    };
    let result = run_bounded(spec("echo"), b"abc", &limits, || false).unwrap();
    assert_eq!(result.returncode, 23);
    assert!(result.stderr.is_empty() && result.stderr_limit_exceeded);
    assert!(!result.stdout_limit_exceeded);
}

#[test]
fn simultaneous_large_io_drains_both_streams_after_truncation() {
    let limits = Limits {
        timeout: Duration::from_secs(10),
        max_stdout_bytes: 4096,
        max_stderr_bytes: 2048,
        terminate_on_overflow: false,
    };
    let result = run_bounded(spec("duplex"), &vec![42; LARGE], &limits, || false).unwrap();
    assert_eq!(result.returncode, 23);
    assert!(result.stdout_limit_exceeded && result.stderr_limit_exceeded);
    assert_eq!(result.stdout.len(), 4096);
    assert!(result.stdout.ends_with(&[0xff; 2048]));
    assert_eq!(result.stderr, [0xee; 2048]);
    assert!(!result.timed_out && !result.cancelled);
}

#[test]
fn timeout_and_cancellation_interrupt_a_full_input_pipe() {
    for cancel in [false, true] {
        let delay = Duration::from_millis(150);
        let limits = Limits {
            timeout: if cancel {
                Duration::from_secs(10)
            } else {
                delay
            },
            ..Limits::default()
        };
        let start = Instant::now();
        let result = run_bounded(spec("sleep"), &vec![0; LARGE], &limits, || {
            cancel && start.elapsed() >= delay
        })
        .unwrap();
        assert!(start.elapsed() < Duration::from_secs(3));
        assert_eq!(result.cancelled, cancel);
        assert_eq!(result.timed_out, !cancel);
        assert!(!result.output_limit_exceeded());
        assert_ne!(result.returncode, 0);
    }
}

#[test]
fn overflow_terminates_a_child_that_never_reads_input() {
    let limits = Limits {
        max_stdout_bytes: 4096,
        max_stderr_bytes: 2048,
        ..Limits::default()
    };
    let start = Instant::now();
    let result = run_bounded(spec("overflow"), &vec![0; LARGE], &limits, || false).unwrap();
    assert!(start.elapsed() < Duration::from_secs(3));
    assert!(result.stdout_limit_exceeded && result.stderr_limit_exceeded);
    assert_eq!(result.stdout.len(), 4096);
    assert_eq!(result.stderr, [0xee; 2048]);
    assert!(!result.timed_out && !result.cancelled);
}

#[test]
fn early_stdin_close_preserves_child_exit_status_and_output() {
    let data = vec![0; LARGE];
    let result = run_bounded(spec("ignore"), &data, &Limits::default(), || false).unwrap();
    assert_eq!(result.returncode, 23);
    assert_eq!(result.stderr, b"no input");
}

#[test]
fn launcher_exit_drains_trailing_output_without_replacing_its_status() {
    let result = run_bounded(spec("late-launcher"), b"", &Limits::default(), || false).unwrap();
    assert_eq!(result.returncode, 23);
    assert_eq!(result.stderr, b"started\n");
    assert!(result.stdout.ends_with(b"late output\n"));
    assert!(!result.timed_out && !result.cancelled);
}

#[test]
fn launcher_exit_releases_descendants_even_without_inherited_pipes() {
    let result = run_bounded(spec("launcher"), b"", &Limits::default(), || false).unwrap();
    assert_eq!(result.returncode, 23);
    let address = std::str::from_utf8(&result.stderr).unwrap().trim();
    assert!(address.starts_with("127.0.0.1:"));
    let start = Instant::now();
    while let Err(err) = TcpListener::bind(address) {
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "descendant still alive: {err}"
        );
        thread::sleep(Duration::from_millis(10));
    }
}
