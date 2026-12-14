use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io;
use std::path::Path;

pub mod bounded;
mod ffi;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
use unix as platform;
#[cfg(windows)]
use windows as platform;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Transport {
    Pipe,
    PipeFallback,
    Pty,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Stream {
    Stdout,
    Stderr,
    Terminal,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpawnSpec {
    pub argv: Vec<String>,
    pub cwd: String,
    pub env: BTreeMap<String, String>,
    pub shell: bool,
    pub transport: Transport,
    pub cols: u16,
    pub rows: u16,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct JobLimits {
    pub process_memory_bytes: u64,
    pub job_memory_bytes: u64,
    pub max_processes: u32,
    pub cpu_percent: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct JobLimitReport {
    pub requested: JobLimits,
    pub applied: Option<JobLimits>,
}

fn invalid(reason: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, reason)
}

fn dimensions(cols: u16, rows: u16) -> io::Result<()> {
    if cols < 2 || rows == 0 || cols > i16::MAX as u16 || rows > i16::MAX as u16 {
        return Err(invalid("invalid terminal dimensions"));
    }
    Ok(())
}

pub fn child_variable(key: &str) -> bool {
    const SELECTOR: &str = "VARIANT1_RUST_";
    !key.eq_ignore_ascii_case("VARIANT1_SECRETSTORE_KEY")
        && !key
            .get(..SELECTOR.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(SELECTOR))
}

pub fn inherited_environment() -> impl Iterator<Item = (String, String)> {
    std::env::vars_os().filter_map(|(key, value)| {
        let key = key.into_string().ok()?;
        if key.is_empty() || key.contains('=') || !child_variable(&key) {
            return None;
        }
        Some((key, value.into_string().ok()?))
    })
}

impl SpawnSpec {
    pub fn validate(&self) -> io::Result<()> {
        if self.argv.first().is_none_or(String::is_empty)
            || self.argv.iter().any(|arg| arg.contains('\0'))
        {
            return Err(invalid("invalid executable or argument"));
        }
        if self.shell && (self.transport != Transport::Pipe || self.argv.len() != 1) {
            return Err(invalid("shell requires one explicit command"));
        }
        if !Path::new(&self.cwd).is_absolute() || self.cwd.contains('\0') {
            return Err(invalid("execution requires an absolute working directory"));
        }
        if self
            .env
            .iter()
            .any(|(key, value)| key.is_empty() || key.contains(['=', '\0']) || value.contains('\0'))
        {
            return Err(invalid("invalid environment entry"));
        }
        if self.transport != Transport::Pipe {
            dimensions(self.cols, self.rows)?;
        }
        Ok(())
    }
}

pub struct Process {
    child: platform::Child,
    transport: Transport,
    limits: JobLimitReport,
}

#[derive(Debug)]
enum SpawnError {
    PtyUnavailable(io::Error),
    Failed(io::Error),
}

impl From<io::Error> for SpawnError {
    fn from(error: io::Error) -> Self {
        Self::Failed(error)
    }
}

impl From<SpawnError> for io::Error {
    fn from(error: SpawnError) -> Self {
        match error {
            SpawnError::PtyUnavailable(source) | SpawnError::Failed(source) => source,
        }
    }
}

impl Process {
    pub fn spawn(spec: SpawnSpec) -> io::Result<Self> {
        Self::spawn_with_limits(spec, JobLimits::default())
    }

    pub fn spawn_with_limits(spec: SpawnSpec, limits: JobLimits) -> io::Result<Self> {
        Self::start(spec, limits).map_err(Into::into)
    }

    pub fn try_spawn_pty(spec: SpawnSpec) -> io::Result<Option<Self>> {
        if spec.transport != Transport::Pty {
            return Err(invalid("expected a PTY launch"));
        }
        match Self::start(spec, JobLimits::default()) {
            Ok(process) => Ok(Some(process)),
            Err(SpawnError::PtyUnavailable(_)) => Ok(None),
            Err(SpawnError::Failed(error)) => Err(error),
        }
    }

    fn start(mut spec: SpawnSpec, limits: JobLimits) -> Result<Self, SpawnError> {
        spec.validate()?;
        spec.env.retain(|key, _| child_variable(key));
        let applied = cfg!(windows).then_some(JobLimits {
            cpu_percent: limits.cpu_percent.min(100),
            ..limits
        });
        let child = platform::Child::spawn(&spec, applied.unwrap_or_default())?;
        Ok(Self {
            child,
            transport: spec.transport,
            limits: JobLimitReport {
                requested: limits,
                applied,
            },
        })
    }

    pub fn job_limits(&self) -> JobLimitReport {
        self.limits
    }

    pub fn pty_available() -> bool {
        #[cfg(windows)]
        {
            platform::pty_available()
        }
        #[cfg(unix)]
        {
            true
        }
    }

    pub fn pid(&self) -> u32 {
        self.child.pid()
    }

    pub fn transport(&self) -> Transport {
        self.transport
    }

    pub fn try_wait(&self) -> io::Result<Option<i64>> {
        self.child.try_wait()
    }

    pub fn active_process_count(&self) -> io::Result<u32> {
        self.child.active_process_count()
    }

    pub fn active_process_ids(&self) -> io::Result<Vec<u32>> {
        let mut ids = self.child.active_process_ids()?;
        ids.sort_unstable();
        ids.dedup();
        Ok(ids)
    }

    pub fn read(&self, stream: Stream, buf: &mut [u8]) -> io::Result<usize> {
        if (self.transport == Transport::Pipe) == (stream == Stream::Terminal) {
            return Err(invalid("output stream is unavailable on this transport"));
        }
        if buf.is_empty() {
            return Err(invalid("empty output buffer"));
        }
        self.child.read(stream, buf)
    }

    pub fn write(&self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        self.child.write(buf)
    }

    pub fn close_input(&self) -> io::Result<()> {
        self.child.close_input()
    }

    pub fn resize(&self, cols: u16, rows: u16) -> io::Result<bool> {
        if self.transport != Transport::Pty {
            return Ok(false);
        }
        dimensions(cols, rows)?;
        self.child.resize(cols, rows)
    }

    pub fn interrupt(&self) -> io::Result<bool> {
        self.child.interrupt()
    }

    pub fn terminate(&self, force: bool) -> io::Result<()> {
        self.child.terminate(force)
    }
}
