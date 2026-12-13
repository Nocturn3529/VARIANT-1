use super::{contract::Invocation, Extensions, MAX_MESSAGE};
use crate::artifacts::files::Directory;
use crate::extensions::store::stable;
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::io::{ErrorKind, Write};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::time::{Duration, Instant};
use tokio::sync::{oneshot, watch};
use variant1_execution_hosts::{Process, SpawnSpec, Stream, Transport};
use variant1_kernel_supervisor::bridge::parse_payload;

const SCHEMA: &str = "variant1.extension-worker.protocol.v1";
const SOURCE: &str = include_str!("../../../../../backend/extensions/source_manifest.py");
const ENTRY: &str = include_str!("../../../../../backend/extensions/worker_entry.py");
const BOOT:&str="import sys, types\nmanifest = sys.modules['source_manifest'] = types.ModuleType('source_manifest')\nexec(compile(sys.argv.pop(1), 'source_manifest.py', 'exec'), manifest.__dict__)\nexec(compile(sys.argv.pop(1), 'worker_entry.py', 'exec'))";

pub(super) fn frame(request: &Invocation, correlation: &str) -> Result<Vec<u8>> {
    line(
        &json!({"schema":SCHEMA,"operation":"invoke","id":correlation,
        "package_digest":request.digest,"handler":request.handler,"arguments":request.arguments,"context":request.context}),
    )
}

fn line(value: &Value) -> Result<Vec<u8>> {
    let mut data = stable(value)?.into_bytes();
    ensure!(
        data.len() < MAX_MESSAGE,
        "extension worker request exceeds 4 MiB"
    );
    data.push(b'\n');
    Ok(data)
}

type Response = oneshot::Sender<Value>;
enum Control {
    Request(String, Vec<u8>, Response),
    Cancel(String),
    Shutdown,
}

#[derive(Clone, Copy)]
enum State {
    Starting,
    Ready(u32),
    Retiring,
    Stopped,
}

pub(super) struct Worker {
    pub generation: u64,
    pub digest: String,
    pub kind: String,
    tx: Sender<Control>,
    status: watch::Receiver<State>,
}

impl Worker {
    pub fn spawn(ext: Extensions, invocation: &Invocation, generation: u64) -> Result<Self> {
        let (tx, rx) = mpsc::channel();
        let (notify, status) = watch::channel(State::Starting);
        let config = invocation.config.clone();
        let digest = invocation.digest.clone();
        let kind = invocation.kind.clone();
        std::thread::Builder::new()
            .name(format!("plugin-{}", &digest[..12]))
            .spawn(move || {
                let _ = run(ext, config, rx, &notify);
                notify.send_replace(State::Stopped);
            })?;
        Ok(Self {
            tx,
            status,
            generation,
            digest,
            kind,
        })
    }
    pub fn available(&self) -> bool {
        matches!(*self.status.borrow(), State::Starting | State::Ready(_))
    }
    pub fn stopped(&self) -> bool {
        matches!(*self.status.borrow(), State::Stopped) || self.status.has_changed().is_err()
    }
    pub fn state(&self) -> Value {
        let pid = if let State::Ready(pid) = *self.status.borrow() {
            Some(pid)
        } else {
            None
        };
        json!({"package_digest":self.digest,"generation":self.generation,"pid":pid,"alive":pid.is_some()})
    }
    pub async fn ready(&self) -> Result<()> {
        let mut status = self.status.clone();
        let state = *status.wait_for(|s| !matches!(s, State::Starting)).await?;
        ensure!(
            matches!(state, State::Ready(_)),
            "plugin worker launch failed"
        );
        Ok(())
    }
    pub async fn request(
        &self,
        id: String,
        frame: Vec<u8>,
        timeout: Duration,
        mut cancel: watch::Receiver<bool>,
    ) -> Result<Value> {
        let (tx, mut rx) = oneshot::channel();
        self.tx
            .send(Control::Request(id.clone(), frame, tx))
            .map_err(|_| anyhow::anyhow!("plugin worker closed"))?;
        let cancelled = tokio::select! {
            biased;
            _=cancel.wait_for(|flag|*flag)=>true,
            result=&mut rx=>return result.context("plugin worker lost"),
            _=tokio::time::sleep(timeout)=>false,
        };
        let _ = self.tx.send(Control::Cancel(id));
        let _ = tokio::time::timeout(Duration::from_millis(250), rx).await;
        if cancelled {
            bail!("plugin invocation was cancelled");
        }
        bail!("plugin invocation deadline expired")
    }
    pub async fn shutdown(&self) {
        let _ = self.tx.send(Control::Shutdown);
        let _ = self
            .status
            .clone()
            .wait_for(|s| matches!(s, State::Stopped))
            .await;
    }
}

fn run(
    ext: Extensions,
    config: Value,
    rx: Receiver<Control>,
    state: &watch::Sender<State>,
) -> Result<()> {
    let python = ext
        .python
        .context("plugin execution requires a configured Python interpreter")?;
    let dir = Directory::open(&ext.root.join("workers"), true)?;
    let mut launch = tempfile::NamedTempFile::new_in(&dir.path)?;
    launch.write_all(stable(&config)?.as_bytes())?;
    launch.flush()?;
    let spec = SpawnSpec {
        argv: vec![
            python.display().to_string(),
            "-I".into(),
            "-B".into(),
            "-u".into(),
            "-c".into(),
            BOOT.into(),
            SOURCE.into(),
            ENTRY.into(),
            "--config".into(),
            launch.path().display().to_string(),
        ],
        cwd: config["source"]
            .as_str()
            .context("worker source missing")?
            .to_owned(),
        env: std::env::vars_os()
            .filter_map(|(k, v)| {
                let name = k.into_string().ok()?;
                let upper = name.to_ascii_uppercase();
                if ["KEY", "TOKEN", "SECRET", "PASSWORD", "PASSWD", "CREDENTIAL"]
                    .iter()
                    .any(|marker| upper.contains(marker))
                {
                    return None;
                }
                Some((name, v.into_string().ok()?))
            })
            .collect(),
        shell: false,
        transport: Transport::Pipe,
        cols: 80,
        rows: 24,
    };
    let proc = Process::spawn(spec)?;
    let mut session = Session::default();
    let result = pump(&mut session, &proc, &config["package_digest"], &rx, state);
    state.send_replace(State::Retiring);
    let _ = proc.terminate(true);
    let _ = proc.close_input();
    result
}

#[derive(Default)]
struct Session {
    input: Vec<u8>,
    output: VecDeque<Vec<u8>>,
    offset: usize,
    pending: HashMap<String, Response>,
    cancelled: HashMap<String, Instant>,
    ready: bool,
    stop: Option<Instant>,
}

impl Session {
    fn receive(&mut self, op: Control, state: &watch::Sender<State>) -> Result<()> {
        match op {
            Control::Request(id, data, tx) => {
                if self.stop.is_none() && self.cancelled.is_empty() {
                    ensure!(
                        self.pending.insert(id, tx).is_none(),
                        "duplicate plugin request"
                    );
                    self.output.push_back(data);
                }
            }
            Control::Cancel(id) => {
                if self.pending.contains_key(&id) {
                    self.output.push_back(line(
                        &json!({"schema":SCHEMA,"operation":"cancel","id":id}),
                    )?);
                    self.cancelled.insert(id, Instant::now());
                    state.send_replace(State::Retiring);
                }
            }
            Control::Shutdown => {
                if self.stop.is_none() {
                    state.send_replace(State::Retiring);
                    self.output.push_back(line(
                        &json!({"schema":SCHEMA,"operation":"shutdown","id":"shutdown"}),
                    )?);
                    self.stop = Some(Instant::now());
                }
            }
        }
        Ok(())
    }

    fn process_line(
        &mut self,
        proc: &Process,
        digest: &Value,
        state: &watch::Sender<State>,
    ) -> Result<()> {
        let frame = parse_payload(&self.input)?;
        self.input.clear();
        ensure!(frame["schema"] == SCHEMA, "invalid worker protocol");
        if !self.ready {
            ensure!(
                frame["type"] == "ready"
                    && frame["package_digest"] == *digest
                    && frame["pid"] == proc.pid(),
                "invalid plugin handshake"
            );
            self.ready = true;
            if self.stop.is_none() {
                state.send_replace(State::Ready(proc.pid()));
            }
            return Ok(());
        }
        if frame["type"] == "shutdown" && self.stop.is_some() {
            return Ok(());
        }
        let id = frame["id"]
            .as_str()
            .context("missing plugin correlation ID")?;
        ensure!(
            frame["type"] == "result"
                && (frame["ok"] == true && frame.get("result").is_some()
                    || frame["ok"] == false && frame["error"].is_object()),
            "invalid worker response"
        );
        let response = self
            .pending
            .remove(id)
            .context("unknown plugin correlation ID")?;
        let _ = response.send(frame);
        Ok(())
    }

    fn read(
        &mut self,
        proc: &Process,
        digest: &Value,
        state: &watch::Sender<State>,
    ) -> Result<bool> {
        let mut busy = false;
        let mut buf = [0_u8; 32768];
        for stream in [Stream::Stdout, Stream::Stderr] {
            for _ in 0..8 {
                let n = match proc.read(stream, &mut buf) {
                    Ok(0) if stream == Stream::Stdout => bail!("plugin worker disconnected"),
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e.into()),
                };
                busy = true;
                if stream == Stream::Stderr {
                    continue;
                }
                for piece in buf[..n].split_inclusive(|c| *c == b'\n') {
                    self.input.extend_from_slice(piece);
                    ensure!(
                        self.input.len() <= MAX_MESSAGE + 1,
                        "oversized plugin response"
                    );
                    if piece.ends_with(b"\n") {
                        self.input.pop();
                        self.process_line(proc, digest, state)?;
                    }
                }
            }
        }
        Ok(busy)
    }

    fn write(&mut self, proc: &Process) -> Result<bool> {
        let Some(chunk) = self.output.front() else {
            return Ok(false);
        };
        match proc.write(&chunk[self.offset..]) {
            Ok(0) => bail!("plugin worker input closed"),
            Ok(n) => {
                self.offset += n;
                if self.offset == chunk.len() {
                    self.offset = 0;
                    self.output.pop_front();
                }
                Ok(true)
            }
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {
                Ok(false)
            }
            Err(e) => Err(e.into()),
        }
    }
}

fn pump(
    session: &mut Session,
    proc: &Process,
    digest: &Value,
    rx: &Receiver<Control>,
    state: &watch::Sender<State>,
) -> Result<()> {
    let started = Instant::now();
    loop {
        loop {
            match rx.try_recv() {
                Ok(op) => session.receive(op, state)?,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return Ok(()),
            }
        }
        ensure!(
            session.ready || started.elapsed() < Duration::from_secs(10),
            "plugin startup timed out"
        );
        if session
            .stop
            .is_some_and(|start| start.elapsed() > Duration::from_millis(300))
        {
            return Ok(());
        }
        if !session.cancelled.is_empty()
            && session
                .pending
                .keys()
                .all(|id| session.cancelled.contains_key(id))
            && (session.pending.is_empty()
                || session
                    .cancelled
                    .values()
                    .all(|start| start.elapsed() > Duration::from_millis(200)))
        {
            return Ok(());
        }
        let sent = session.ready && session.write(proc)?;
        let received = session.read(proc, digest, state)?;
        if !received && proc.try_wait()?.is_some() {
            return Ok(());
        }
        if !sent && !received {
            let ms = if session.ready && session.pending.is_empty() && session.output.is_empty() {
                40
            } else {
                2
            };
            match rx.recv_timeout(Duration::from_millis(ms)) {
                Ok(op) => session.receive(op, state)?,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Ok(()),
            }
        }
    }
}
