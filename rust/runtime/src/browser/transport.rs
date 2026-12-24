mod layout;
#[cfg(test)]
mod tests;

use anyhow::{anyhow, ensure, Context, Result};
pub use layout::PlaywrightLayout;
use layout::Runtime;
use serde_json::Value;
use std::{
    collections::VecDeque,
    io::{self, ErrorKind, Write},
    path::Path,
    time::{Duration, Instant},
};
use tempfile::TempDir;
use tokio::{task, time::sleep};
use variant1_execution_hosts::{Process, SpawnSpec, Stream};
use variant1_kernel_supervisor::bridge::parse_payload;

const MAX: usize = 64 * 1024 * 1024;
const CHUNK: usize = 32 * 1024;
const POLL: Duration = Duration::from_millis(3);
const UNAVAILABLE: &str = "The pinned Playwright driver is unavailable.";
const CLOSED: &str = "Playwright driver connection closed.";
const MALFORMED: &str = "Playwright driver returned an invalid frame.";
const CLEANUP: &str = "Playwright driver cleanup did not complete.";

struct Frame {
    bytes: Vec<u8>,
    limit: usize,
}

impl Write for Frame {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.limit.saturating_sub(self.bytes.len()) {
            return Err(ErrorKind::WriteZero.into());
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn encode(value: &Value, limit: usize) -> Result<Vec<u8>> {
    let mut frame = Frame {
        bytes: vec![0; 4],
        limit: limit + 4,
    };
    serde_json::to_writer(&mut frame, value)
        .map_err(|_| anyhow!("Playwright message exceeds the frame limit."))?;
    let length = (frame.bytes.len() - 4) as u32;
    frame.bytes[..4].copy_from_slice(&length.to_le_bytes());
    Ok(frame.bytes)
}

fn decode(pending: &mut VecDeque<u8>) -> Result<Option<Value>> {
    if pending.len() < 4 {
        return Ok(None);
    }
    let bytes = pending.make_contiguous();
    let length = u32::from_le_bytes(bytes[..4].try_into().unwrap()) as usize;
    ensure!((1..=MAX).contains(&length), MALFORMED);
    if bytes.len() < length + 4 {
        return Ok(None);
    }
    let message = parse_payload(&bytes[4..length + 4]).map_err(|_| anyhow!(MALFORMED))?;
    pending.drain(..length + 4);
    if pending.is_empty() && pending.capacity() > CHUNK * 4 {
        *pending = VecDeque::new();
    }
    Ok(Some(message))
}

fn discard(process: &Process, stream: Stream) -> io::Result<()> {
    let mut bytes = [0u8; 8192];
    for _ in 0..8 {
        match process.read(stream, &mut bytes) {
            Ok(0) => break,
            Ok(_) => (),
            Err(e) if e.kind() == ErrorKind::WouldBlock => break,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn read(process: &Process, pending: &mut VecDeque<u8>) -> Result<bool> {
    let capacity = (MAX + 4 - pending.len()).min(CHUNK);
    ensure!(
        capacity > 0,
        "Playwright driver backlog exceeds the frame limit."
    );
    let mut bytes = [0u8; CHUNK];
    match process.read(Stream::Stdout, &mut bytes[..capacity]) {
        Ok(0) => anyhow::bail!(CLOSED),
        Ok(n) => {
            pending.extend(&bytes[..n]);
            Ok(true)
        }
        Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => Ok(false),
        Err(_) => anyhow::bail!(CLOSED),
    }
}

struct Session {
    process: Process,
    directory: TempDir,
}

impl Session {
    fn stop(self) -> Result<()> {
        let _ = self.process.close_input();
        let started = Instant::now();
        let mut interrupts = 0;
        let mut forced = false;
        loop {
            let _ = discard(&self.process, Stream::Stderr);
            let _ = discard(&self.process, Stream::Stdout);
            if self.process.try_wait()?.is_some() && self.process.active_process_count()? == 0 {
                break;
            }
            let elapsed = started.elapsed();
            ensure!(elapsed < Duration::from_secs(5), CLEANUP);
            if !forced && elapsed >= Duration::from_secs(3) {
                self.process.terminate(true)?;
                forced = true;
            } else if !forced && interrupts < 2 && elapsed >= Duration::from_secs(1 + interrupts) {
                let _ = self.process.interrupt();
                interrupts += 1;
            }
            std::thread::sleep(POLL);
        }
        drop(self.process);
        self.directory.close()?;
        Ok(())
    }
}

pub(crate) struct Driver {
    session: Option<Session>,
    #[cfg(windows)]
    pub(super) chromium: Option<String>,
    pending: VecDeque<u8>,
    failed: bool,
    #[cfg(test)]
    pub(super) sent: Option<Vec<Value>>,
}

impl Drop for Driver {
    fn drop(&mut self) {
        let Some(session) = self.session.take() else {
            return;
        };
        let _ = session.process.close_input();
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn_blocking(move || session.stop());
        } else {
            let _ = session.stop();
        }
    }
}

impl Driver {
    pub(crate) fn availability(app_root: &Path, installed: bool) -> Option<(bool, bool, bool)> {
        Runtime::discover(app_root, installed)
            .ok()?
            .availability()
            .ok()
    }

    pub(super) async fn start(
        config: &super::core::Config,
        home: &Path,
        _options: &Value,
    ) -> Result<Self> {
        let (root, installed) = (config.app.clone(), config.installed);
        #[cfg(windows)]
        let bundled = layout::bundled_chromium(installed, _options);
        // Chromium stages downloads under TEMP before moving them into Playwright's artifacts.
        #[cfg(windows)]
        let home = if bundled.is_some() || (!installed && _options["mode"] == "managed") {
            &config.profiles
        } else {
            home
        };
        let base = home.to_owned();
        task::spawn_blocking(move || {
            let runtime = Runtime::discover(&root, installed)?;
            let (spec, directory) = runtime.prepare(&base)?;
            #[cfg(windows)]
            if let Some(headless) = bundled {
                let path = runtime.copy_chromium(directory.path(), headless)?;
                let mut driver = Self::spawn(spec, directory)?;
                driver.chromium = Some(path);
                return Ok(driver);
            }
            Self::spawn(spec, directory)
        })
        .await
        .map_err(|_| anyhow!(UNAVAILABLE))?
        .map_err(|_| anyhow!(UNAVAILABLE))
    }

    fn spawn(spec: SpawnSpec, directory: TempDir) -> Result<Self> {
        let process = Process::spawn(spec)?;
        Ok(Self {
            session: Some(Session { process, directory }),
            #[cfg(windows)]
            chromium: None,
            pending: VecDeque::new(),
            failed: false,
            #[cfg(test)]
            sent: None,
        })
    }

    #[cfg(test)]
    pub(super) fn scripted(frames: Vec<Value>) -> Result<Self> {
        let mut pending = VecDeque::new();
        for frame in frames {
            pending.extend(encode(&frame, MAX)?);
        }
        Ok(Self {
            session: None,
            #[cfg(windows)]
            chromium: None,
            pending,
            failed: false,
            sent: Some(Vec::new()),
        })
    }

    pub(crate) async fn send(&mut self, message: &Value) -> Result<()> {
        ensure!(!self.failed, CLOSED);
        #[cfg(test)]
        if let Some(sent) = &mut self.sent {
            sent.push(message.clone());
            return Ok(());
        }
        let process = &self.session.as_ref().context(CLOSED)?.process;
        let frame = encode(message, MAX)?;
        self.failed = true;
        let mut bytes = frame.as_slice();
        while !bytes.is_empty() {
            task::consume_budget().await;
            discard(process, Stream::Stderr).map_err(|_| anyhow!(CLOSED))?;
            match process.write(&bytes[..bytes.len().min(CHUNK)]) {
                Ok(0) => anyhow::bail!(CLOSED),
                Ok(n) => bytes = &bytes[n..],
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {
                    if !read(process, &mut self.pending)? {
                        sleep(POLL).await;
                    }
                }
                Err(_) => anyhow::bail!(CLOSED),
            }
        }
        self.failed = false;
        Ok(())
    }

    pub(crate) async fn recv(&mut self) -> Result<Value> {
        ensure!(!self.failed, CLOSED);
        #[cfg(test)]
        if self.sent.is_some() {
            return decode(&mut self.pending)?.context(CLOSED);
        }
        let process = &self.session.as_ref().context(CLOSED)?.process;
        loop {
            task::consume_budget().await;
            self.failed = true;
            if let Some(message) = decode(&mut self.pending)? {
                self.failed = false;
                return Ok(message);
            }
            discard(process, Stream::Stderr).map_err(|_| anyhow!(CLOSED))?;
            let progress = read(process, &mut self.pending)?;
            self.failed = false;
            if !progress {
                sleep(POLL).await;
            }
        }
    }

    pub(crate) async fn shutdown(&mut self) -> Result<()> {
        let Some(session) = self.session.take() else {
            return Ok(());
        };
        self.pending = VecDeque::new();
        task::spawn_blocking(move || session.stop())
            .await
            .map_err(|_| anyhow!(CLEANUP))?
            .map_err(|_| anyhow!(CLEANUP))
    }
}
