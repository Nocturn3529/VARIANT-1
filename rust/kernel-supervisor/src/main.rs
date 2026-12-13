use std::env;
use std::fs;
use std::io::{self, BufReader, Write};
use std::path::Path;
use std::process::{self, Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};
use variant1_kernel_supervisor::repl::{
    parse_frame, read_frame, Direction, DEFAULT_MAX_FRAME_BYTES,
};

const CONTROL: &str = "variant1.kernel-supervisor.v1";

fn remove_host_settings(command: &mut Command, keys: impl Iterator<Item = std::ffi::OsString>) {
    const PREFIX: &[u8] = b"VARIANT1_RUST_";
    for key in keys {
        let bytes = key.as_encoded_bytes();
        if bytes.eq_ignore_ascii_case(b"VARIANT1_SECRETSTORE_KEY")
            || bytes
                .get(..PREFIX.len())
                .is_some_and(|s| s.eq_ignore_ascii_case(PREFIX))
        {
            command.env_remove(key);
        }
    }
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn send_host(bytes: &[u8]) -> io::Result<()> {
    let mut out = io::stdout().lock();
    out.write_all(bytes)?;
    out.flush()
}

fn requests(mut worker: ChildStdin, limit: usize) -> io::Result<()> {
    let mut input = io::stdin().lock();
    let mut line = Vec::new();
    while read_frame(&mut input, &mut line, limit)? {
        let frame = parse_frame(&line, Direction::Request, limit)?;
        worker.write_all(&line)?;
        worker.flush()?;
        match frame.kind.as_str() {
            "execute" => {
                let receipt = serde_json::json!({
                    "schema": CONTROL, "type": "written", "id": frame.id,
                });
                send_host(format!("{receipt}\n").as_bytes())?;
            }
            "shutdown" => return Ok(()),
            _ => {}
        }
    }
    Err(io::Error::new(
        io::ErrorKind::UnexpectedEof,
        "host input closed",
    ))
}

fn events(worker: ChildStdout, limit: usize) -> io::Result<()> {
    let mut input = BufReader::new(worker);
    let mut line = Vec::new();
    while read_frame(&mut input, &mut line, limit)? {
        parse_frame(&line, Direction::Event, limit)?;
        send_host(&line)?;
    }
    Ok(())
}

#[cfg(unix)]
fn host_lost(owner: u32) -> bool {
    unsafe { libc::getppid() as u32 != owner }
}

#[cfg(windows)]
fn host_lost(_: u32) -> bool {
    false
}

fn wait_for_ownership(owner: u32) -> io::Result<()> {
    let gate = env::var_os("VARIANT1_KERNEL_GATE_FILE")
        .ok_or_else(|| invalid("missing ownership gate"))?;
    let token = env::var("VARIANT1_KERNEL_GATE_TOKEN")
        .ok()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid("missing ownership token"))?;
    let timeout = env::var("VARIANT1_KERNEL_GATE_TIMEOUT_S")
        .ok()
        .and_then(|s| s.parse().ok())
        .and_then(|s| Duration::try_from_secs_f64(s).ok())
        .unwrap_or(Duration::from_secs(30));
    let start = Instant::now();
    while start.elapsed() < timeout {
        if host_lost(owner) {
            return Err(invalid("host exited before ownership was established"));
        }
        match fs::read(&gate) {
            Ok(bytes) if bytes == token.as_bytes() => return Ok(()),
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => thread::sleep(Duration::from_millis(5)),
        }
    }
    Err(invalid("ownership gate timed out"))
}

fn supervise(child: &mut Child, owner: u32, limit: usize) -> io::Result<()> {
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| invalid("missing worker input"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| invalid("missing worker output"))?;
    let started = serde_json::json!({
        "schema": CONTROL, "type": "started", "pid": process::id(),
    });
    send_host(format!("{started}\n").as_bytes())?;
    let (end, rx) = mpsc::channel();
    let failed = end.clone();
    thread::Builder::new()
        .name("requests".into())
        .spawn(move || {
            if let Err(e) = requests(stdin, limit) {
                let _ = failed.send(Err(e));
            }
        })?;
    thread::Builder::new()
        .name("events".into())
        .spawn(move || {
            let _ = end.send(events(stdout, limit));
        })?;

    let mut exit = None;
    loop {
        if host_lost(owner) {
            return Err(invalid("host exited"));
        }
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(result) => {
                result?;
                break;
            }
            Err(RecvTimeoutError::Disconnected) => return Err(invalid("pipe readers stopped")),
            Err(RecvTimeoutError::Timeout) => {
                if child.try_wait()?.is_some()
                    && exit.get_or_insert_with(Instant::now).elapsed() > Duration::from_secs(2)
                {
                    return Err(invalid("worker output remained open after exit"));
                }
            }
        }
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if let Some(status) = child.try_wait()? {
            return if status.success() {
                Ok(())
            } else {
                Err(io::Error::other(format!("worker exited with {status}")))
            };
        }
        thread::sleep(Duration::from_millis(10));
    }
    Err(invalid("worker closed its output without exiting"))
}

fn run() -> io::Result<()> {
    let mut args = env::args_os().skip(1);
    if args.next().as_deref() != Some("--".as_ref()) {
        return Err(invalid("expected -- followed by the kernel command"));
    }
    let program = args
        .next()
        .filter(|p| Path::new(p).is_absolute())
        .ok_or_else(|| invalid("expected an absolute worker path"))?;
    let owner = env::var("VARIANT1_KERNEL_PARENT_PID")
        .ok()
        .and_then(|p| p.parse::<u32>().ok())
        .filter(|&p| p > 0)
        .ok_or_else(|| invalid("missing host PID"))?;
    let limit = env::var("VARIANT1_REPL_MAX_FRAME_BYTES")
        .ok()
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(DEFAULT_MAX_FRAME_BYTES)
        .clamp(1024, DEFAULT_MAX_FRAME_BYTES);
    #[cfg(unix)]
    if unsafe { libc::getsid(0) } != process::id() as libc::pid_t {
        return Err(invalid("supervisor requires a dedicated session"));
    }

    wait_for_ownership(owner)?;
    let mut command = Command::new(program);
    remove_host_settings(&mut command, env::vars_os().map(|(key, _)| key));
    command
        .args(args)
        .env("VARIANT1_KERNEL_PARENT_PID", process::id().to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command.spawn()?;
    let result = supervise(&mut child, owner, limit);
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    #[cfg(unix)]
    if host_lost(owner)
        || result.as_ref().is_err_and(|e| {
            matches!(
                e.kind(),
                io::ErrorKind::UnexpectedEof | io::ErrorKind::BrokenPipe
            )
        })
    {
        unsafe {
            libc::killpg(0, libc::SIGKILL);
        }
    }
    result
}

fn main() -> process::ExitCode {
    match run() {
        Ok(()) => process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("VARIANT-1 kernel supervisor: {error}");
            process::ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supervisor_drops_host_settings_without_removing_ownership_or_gate_bindings() {
        let hidden = [
            "VarianT1_Rust_Host_Mode",
            "VARIANT1_RUST_MODEL_CREDENTIALS",
            "variant1_SECRETSTORE_KEY",
        ];
        let retained = [
            "VARIANT1_KERNEL_GATE_FILE",
            "VARIANT1_KERNEL_GATE_TOKEN",
            "VARIANT1_KERNEL_GATE_TIMEOUT_S",
            "VARIANT1_KERNEL_PARENT_PID",
            "VARIANT1_BACKEND_INSTANCE_ID",
            "VARIANT1_KERNEL_BRIDGE_SECRET",
        ];
        let mut command = Command::new("fixture");
        command.envs(
            hidden
                .into_iter()
                .chain(retained)
                .map(|name| (name, "synthetic")),
        );
        remove_host_settings(
            &mut command,
            hidden.into_iter().chain(retained).map(Into::into),
        );
        for (key, value) in command.get_envs() {
            assert_eq!(value.is_some(), retained.contains(&key.to_str().unwrap()));
        }
        assert_eq!(command.get_envs().count(), hidden.len() + retained.len());
    }
}
