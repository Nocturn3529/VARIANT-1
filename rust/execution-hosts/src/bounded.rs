use crate::{invalid, Process, SpawnSpec, Stream, Transport};
use std::io::{self, ErrorKind};
use std::thread;
use std::time::{Duration, Instant};

const CHUNK: usize = 64 * 1024;
const DEFAULT_CAP: usize = 16 * 1024 * 1024;
const DRAIN_TIMEOUT: Duration = Duration::from_secs(2);
const OVERFLOW_DRAIN: Duration = Duration::from_millis(10);
const POLL: Duration = Duration::from_millis(2);

#[derive(Clone, Debug)]
pub struct Limits {
    pub timeout: Duration,
    pub max_stdout_bytes: usize,
    pub max_stderr_bytes: usize,
    pub terminate_on_overflow: bool,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(30),
            max_stdout_bytes: DEFAULT_CAP,
            max_stderr_bytes: DEFAULT_CAP,
            terminate_on_overflow: true,
        }
    }
}

#[derive(Debug, Default)]
pub struct BoundedResult {
    pub returncode: i64,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub timed_out: bool,
    pub cancelled: bool,
    pub stdout_limit_exceeded: bool,
    pub stderr_limit_exceeded: bool,
}

impl BoundedResult {
    pub fn output_limit_exceeded(&self) -> bool {
        self.stdout_limit_exceeded || self.stderr_limit_exceeded
    }
}

#[derive(Default)]
struct Capture {
    bytes: Vec<u8>,
    exceeded: bool,
    eof: bool,
}

impl Capture {
    fn read(
        &mut self,
        process: &Process,
        stream: Stream,
        chunk: &mut [u8],
        limit: usize,
    ) -> io::Result<bool> {
        if self.eof {
            return Ok(false);
        }
        let count = match process.read(stream, chunk) {
            Ok(n) => n,
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {
                return Ok(false)
            }
            Err(e) if e.kind() == ErrorKind::BrokenPipe => 0,
            Err(e) => return Err(e),
        };
        self.eof = count == 0;
        let keep = count.min(limit - self.bytes.len());
        if keep > self.bytes.capacity() - self.bytes.len() {
            let capacity = self.bytes.capacity().saturating_mul(2).min(limit);
            let additional = keep.max(capacity - self.bytes.len());
            self.bytes
                .try_reserve_exact(additional)
                .map_err(io::Error::other)?;
        }
        self.bytes.extend_from_slice(&chunk[..keep]);
        self.exceeded |= count > keep;
        Ok(count != 0)
    }
}

fn feed(process: &Process, pending: &mut Option<&[u8]>) -> io::Result<bool> {
    let Some(mut bytes) = *pending else {
        return Ok(false);
    };
    if !bytes.is_empty() {
        match process.write(&bytes[..bytes.len().min(CHUNK)]) {
            Ok(0) => return Ok(false),
            Ok(n) => bytes = &bytes[n..],
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {
                return Ok(false)
            }
            Err(e) if e.kind() == ErrorKind::BrokenPipe => bytes = &[],
            Err(e) => return Err(e),
        }
    }
    if bytes.is_empty() {
        process.close_input()?;
        *pending = None;
    } else {
        *pending = Some(bytes);
    }
    Ok(true)
}

pub fn run_bounded(
    spec: SpawnSpec,
    input: &[u8],
    limits: &Limits,
    cancelled: impl Fn() -> bool,
) -> io::Result<BoundedResult> {
    run_gated(spec, input, limits, cancelled, || Ok(()))
}

pub fn run_gated(
    spec: SpawnSpec,
    input: &[u8],
    limits: &Limits,
    cancelled: impl Fn() -> bool,
    release: impl FnOnce() -> io::Result<()>,
) -> io::Result<BoundedResult> {
    if cancelled() {
        return Ok(BoundedResult {
            returncode: -1,
            cancelled: true,
            ..Default::default()
        });
    }
    if spec.transport != Transport::Pipe || spec.shell {
        return Err(invalid(
            "bounded execution requires a direct argv and separate pipes",
        ));
    }
    let process = Process::spawn(spec)?;
    release()?;
    let start = Instant::now();
    let timeout = limits.timeout.max(Duration::from_millis(100));
    let mut pending = Some(input);
    let mut stdout = Capture::default();
    let mut stderr = Capture::default();
    let mut chunk = vec![0; CHUNK];
    let mut result = BoundedResult {
        returncode: -1,
        ..Default::default()
    };
    let mut exited = None;
    let mut overflow = None;
    let mut terminated: Option<Instant> = None;

    loop {
        let mut progress = stdout.read(
            &process,
            Stream::Stdout,
            &mut chunk,
            limits.max_stdout_bytes,
        )?;
        progress |= stderr.read(
            &process,
            Stream::Stderr,
            &mut chunk,
            limits.max_stderr_bytes,
        )?;
        if exited.is_none() {
            if let Some(code) = process.try_wait()? {
                result.returncode = code;
                exited = Some(Instant::now());
                if pending.take().is_some() {
                    process.close_input()?;
                }
            }
        }
        if exited.is_some() && stdout.eof && stderr.eof {
            break;
        }
        if let Some(stopped) = terminated {
            if stopped.elapsed() >= DRAIN_TIMEOUT {
                break;
            }
        } else {
            let over = limits.terminate_on_overflow && (stdout.exceeded || stderr.exceeded);
            let stop_overflow = over
                && ((stdout.exceeded || stdout.eof) && (stderr.exceeded || stderr.eof)
                    || overflow.get_or_insert_with(Instant::now).elapsed() >= OVERFLOW_DRAIN);
            result.cancelled = cancelled();
            let expired = start.elapsed() >= timeout;
            result.timed_out = expired && !result.cancelled && !over && exited.is_none();
            if result.cancelled
                || stop_overflow
                || expired
                || exited.is_some_and(|t| t.elapsed() >= DRAIN_TIMEOUT)
            {
                process.terminate(true)?;
                terminated = Some(Instant::now());
                continue;
            }
            if !over {
                progress |= feed(&process, &mut pending)?;
            }
        }
        if !progress {
            thread::sleep(POLL);
        }
    }
    if terminated.is_none() {
        process.terminate(true)?;
    }
    result.stdout = stdout.bytes;
    result.stderr = stderr.bytes;
    result.stdout_limit_exceeded = stdout.exceeded;
    result.stderr_limit_exceeded = stderr.exceeded;
    Ok(result)
}
