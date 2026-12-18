use super::{error, path_text, protocol, suffix, MutationWorkerClient};
use crate::{identity, kernel::ScratchDirectory};
use anyhow::Result;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, ErrorKind, Write},
    path::Path,
    thread,
    time::{Duration, Instant},
};
use tokio::time::sleep;
use variant1_execution_hosts::{Process, SpawnSpec, Stream, Transport};
use variant1_kernel_supervisor::bridge::{canonicalize, parse_payload};

#[cfg(test)]
mod source_tests;

const POLL: Duration = Duration::from_millis(2);

pub(super) struct Worker {
    process: Process,
    directory: ScratchDirectory,
    pending: Vec<u8>,
    stderr: Vec<u8>,
    pub limit: usize,
}

struct Frame {
    bytes: Vec<u8>,
    limit: usize,
}

impl Write for Frame {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() >= self.limit.saturating_sub(self.bytes.len()) {
            return Err(ErrorKind::WriteZero.into());
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(super) fn frame(value: &mut Value, limit: usize, reason: &str) -> Result<Vec<u8>> {
    canonicalize(value).map_err(|_| protocol("invalid mutation worker JSON"))?;
    let mut output = Frame {
        bytes: Vec::new(),
        limit,
    };
    serde_json::to_writer(&mut output, value).map_err(|_| error("worker_frame_quota", reason))?;
    output.bytes.push(b'\n');
    Ok(output.bytes)
}

impl MutationWorkerClient {
    fn launch_spec(
        &self,
        cwd: String,
        gate: &Path,
        token: &str,
        inherited: impl Iterator<Item = (String, String)>,
    ) -> Result<SpawnSpec> {
        let mut env: BTreeMap<_, _> = inherited
            .filter(|(key, _)| key != "PYTHONNOUSERSITE")
            .collect();
        if self.source_python {
            env.retain(|key, _| {
                !matches!(
                    key.to_ascii_uppercase().as_str(),
                    "PYTHONHOME"
                        | "PYTHONPATH"
                        | "PYTHONEXECUTABLE"
                        | "__PYVENV_LAUNCHER__"
                        | "PYTHONUSERBASE"
                        | "PYTHONNOUSERSITE"
                        | "VIRTUAL_ENV"
                        | "CONDA_PREFIX"
                        | "CONDA_DEFAULT_ENV"
                )
            });
            env.insert("PYTHONNOUSERSITE".into(), "1".into());
        }
        for (key, value) in [
            ("VARIANT1_KERNEL_GATE_FILE", path_text(gate)?),
            ("VARIANT1_KERNEL_GATE_TOKEN", token.to_owned()),
            ("VARIANT1_KERNEL_GATE_TIMEOUT_S", "10".into()),
            ("PYTHONUNBUFFERED", "1".into()),
            ("PYTHONUTF8", "1".into()),
            ("PYTHONIOENCODING", "utf-8".into()),
            ("TEMP", cwd.clone()),
            ("TMP", cwd.clone()),
        ] {
            env.insert(key.into(), value);
        }
        Ok(SpawnSpec {
            argv: self.command.clone(),
            cwd,
            env,
            shell: false,
            transport: Transport::Pipe,
            cols: 0,
            rows: 0,
        })
    }
}

impl Worker {
    pub(super) fn spawn(client: MutationWorkerClient) -> Result<Self> {
        let directory = client.root.mutation()?;
        let cwd = path_text(directory.path())?;
        let gate = directory.path().join("parent-owned.gate");
        let mut random = [0u8; 32];
        getrandom::fill(&mut random)
            .map_err(|_| error("worker_unavailable", "mutation gate not available"))?;
        let token = URL_SAFE_NO_PAD.encode(random);
        let spec = client.launch_spec(
            cwd,
            &gate,
            &token,
            variant1_execution_hosts::inherited_environment(),
        )?;
        directory.check()?;
        let process = Process::spawn_with_limits(spec, client.limits.job())?;
        #[cfg(windows)]
        if !process.active_process_ids()?.contains(&process.pid()) {
            return Err(error(
                "worker_cleanup",
                "mutation worker ownership check failed",
            ));
        }
        directory.publish("parent-owned.gate", token.as_bytes())?;
        Ok(Self {
            process,
            directory,
            pending: Vec::new(),
            stderr: Vec::new(),
            limit: client.limits.max_frame_bytes,
        })
    }

    fn drain(&mut self) -> Result<()> {
        let mut buf = [0u8; 8192];
        for _ in 0..8 {
            match self.process.read(Stream::Stderr, &mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    self.stderr.extend_from_slice(&buf[..n]);
                    let n = self.stderr.len().saturating_sub(16_000);
                    self.stderr.drain(..n);
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }

    pub(super) async fn write(&mut self, mut bytes: &[u8]) -> Result<()> {
        while !bytes.is_empty() {
            self.drain()?;
            match self.process.write(bytes) {
                Ok(0) => return Err(error("worker_crash", "mutation worker input closed")),
                Ok(n) => bytes = &bytes[n..],
                Err(e) if e.kind() == ErrorKind::WouldBlock => sleep(POLL).await,
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }

    pub(super) async fn read(&mut self) -> Result<Value> {
        let mut buf = [0u8; 16384];
        let mut scanned = 0;
        loop {
            if let Some(offset) = self.pending[scanned..]
                .iter()
                .position(|&byte| byte == b'\n')
            {
                let len = scanned + offset + 1;
                let mut value = parse_payload(&self.pending[..len])
                    .map_err(|_| protocol("mutation worker emitted a non-protocol frame"))?;
                self.pending.drain(..len);
                canonicalize(&mut value).map_err(|_| protocol("invalid mutation worker JSON"))?;
                return Ok(value);
            }
            scanned = self.pending.len();
            if scanned >= self.limit {
                return Err(error("worker_frame_quota", "worker response is too large"));
            }
            self.drain()?;
            let count = (self.limit - scanned).min(buf.len());
            match self.process.read(Stream::Stdout, &mut buf[..count]) {
                Ok(0) => {
                    if !self.pending.is_empty() {
                        return Err(protocol("truncated mutation worker frame"));
                    }
                    self.drain()?;
                    let diagnostic = String::from_utf8_lossy(&self.stderr);
                    return Err(error(
                        "worker_crash",
                        format!(
                            "mutation worker closed without a result: {}",
                            suffix(&diagnostic, 4000)
                        ),
                    ));
                }
                Ok(n) => self.pending.extend_from_slice(&buf[..n]),
                Err(e) if e.kind() == ErrorKind::WouldBlock => sleep(POLL).await,
                Err(_) => return Err(protocol("mutation worker response stream failed")),
            }
        }
    }

    pub(super) fn retire(self, pids: BTreeSet<u32>) -> Result<()> {
        let input = self.process.close_input();
        let tree = retire_tree(&self.process);
        drop(self.process);
        let named = wait_named(pids);
        let cleanup = remove_workspace(self.directory);
        input.and(tree).and(named).and(cleanup).map_err(|err| {
            error(
                "worker_cleanup",
                format!("mutation worker retirement failed: {err}"),
            )
        })
    }
}

fn retire_tree(process: &Process) -> io::Result<()> {
    process.terminate(true)?;
    let deadline = Instant::now() + Duration::from_secs(5);
    while process.active_process_count()? > 0 || process.try_wait()?.is_none() {
        if Instant::now() >= deadline {
            return Err(ErrorKind::TimedOut.into());
        }
        thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

fn retry_workspace_remove(error: &io::Error) -> bool {
    #[cfg(windows)]
    {
        error.kind() == ErrorKind::PermissionDenied
            || error.raw_os_error()
                == Some(windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION as i32)
    }
    #[cfg(not(windows))]
    {
        error.kind() == ErrorKind::PermissionDenied
    }
}

fn remove_workspace(directory: ScratchDirectory) -> io::Result<()> {
    let mut result = directory.remove();
    for attempt in 0..15 {
        match result {
            Err(ref e) if retry_workspace_remove(e) => {
                thread::sleep(Duration::from_millis(if attempt == 0 { 250 } else { 500 }));
                result = directory.remove()
            }
            Err(ref e) if e.kind() == ErrorKind::NotFound => return Ok(()),
            _ => break,
        }
    }
    result
}

fn wait_named(mut pids: BTreeSet<u32>) -> io::Result<()> {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !pids.is_empty() {
        pids.retain(|pid| !identity::birth(*pid).is_err_and(|e| e.kind() == ErrorKind::NotFound));
        if pids.is_empty() {
            break;
        }
        if Instant::now() >= deadline {
            return Err(io::Error::other(format!(
                "candidate-named process survived retirement: {:?}",
                pids.iter().take(32).collect::<Vec<_>>()
            )));
        }
        thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

pub(super) fn named_pids(message: &Value) -> BTreeSet<u32> {
    fn named(value: &Value, found: &mut BTreeSet<u32>) {
        match value {
            Value::Number(n) => {
                if let Some(pid) = n.as_u64().filter(|pid| (1..10_000_000).contains(pid)) {
                    found.insert(pid as u32);
                }
            }
            Value::Array(items) => items.iter().for_each(|item| named(item, found)),
            Value::Object(entries) => {
                for (key, item) in entries {
                    if matches!(key.to_ascii_lowercase().as_str(), "pid" | "process_id") {
                        named(item, found)
                    }
                }
            }
            _ => {}
        }
    }
    fn collect(value: &Value, found: &mut BTreeSet<u32>, depth: u8) {
        match value {
            Value::Object(entries) => {
                for (key, item) in entries {
                    if matches!(
                        key.to_ascii_lowercase().as_str(),
                        "pid" | "pids" | "process_id" | "process_ids"
                    ) {
                        named(item, found)
                    } else if depth < 4 {
                        collect(item, found, depth + 1)
                    }
                }
            }
            Value::Array(items) if depth < 4 => items
                .iter()
                .for_each(|item| collect(item, found, depth + 1)),
            _ => {}
        }
    }
    let mut found = BTreeSet::new();
    collect(&message["result"], &mut found, 0);
    found
}
