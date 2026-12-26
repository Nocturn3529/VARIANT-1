#[cfg(test)]
pub(super) mod action_tests;
mod frame;

use crate::{Grants, Shared};
use anyhow::{anyhow, ensure, Context, Result};
use frame::Frame;
use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader, Read, Write},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

const LIMIT: u64 = 65536;
const INIT_TIMEOUT: Duration = Duration::from_secs(3);
const ACTION_TIMEOUT: Duration = Duration::from_secs(20);
const CLOSED: &str = "Desktop driver disconnected.";
const CANCELLED: &str = "Desktop operation interrupted.";
const INVALID: &str = "Unexpected desktop driver response.";

struct Flight {
    expected: AtomicU64,
    broken: AtomicBool,
}

struct Message {
    frame: Vec<u8>,
    written: SyncSender<bool>,
}

pub(super) struct Proxy {
    child: Child,
    responses: Receiver<Value>,
    requests: SyncSender<Message>,
    flight: Arc<Flight>,
    id: u64,
    actions: bool,
}

fn frames(stream: impl Read, limit: u64, send: impl FnMut(Value) -> bool) {
    let mut send = send;
    let mut lines = BufReader::new(stream);
    let mut blanks = 0;
    loop {
        let mut buffer = Vec::new();
        match (&mut lines).take(limit + 1).read_until(b'\n', &mut buffer) {
            Ok(len) if len > 0 && len <= limit as usize && buffer.last() == Some(&b'\n') => {}
            _ => return,
        }
        if buffer.iter().all(u8::is_ascii_whitespace) {
            blanks += 1;
            if blanks > 32 {
                return;
            }
            continue;
        }
        blanks = 0;
        let Ok(value) = frame::parse(&buffer) else {
            return;
        };
        if !send(value) {
            return;
        }
    }
}

fn read(stream: impl Read, flight: Arc<Flight>, output: SyncSender<Value>, actions: bool) {
    let limit = if actions { frame::REPLY as u64 } else { LIMIT };
    let mut skipped = 0;
    frames(stream, limit, |mut frame| {
        if frame["jsonrpc"] != "2.0" || flight.broken.load(Ordering::Acquire) {
            return false;
        }
        if frame.get("id").is_none()
            && frame["method"].is_string()
            && frame.get("result").is_none()
            && frame.get("error").is_none()
        {
            skipped += 1;
            return skipped <= 32;
        }
        let Some(id) = frame["id"].as_u64().filter(|id| *id > 0) else {
            return false;
        };
        if !actions && id < flight.expected.load(Ordering::Acquire) {
            skipped += 1;
            return skipped <= 32;
        }
        if frame.get("method").is_some()
            || frame.get("error").is_some()
            || !frame["result"].is_object()
            || flight
                .expected
                .compare_exchange(id, 0, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
        {
            return false;
        }
        skipped = 0;
        output.try_send(frame["result"].take()).is_ok()
    });
    flight.broken.store(true, Ordering::Release);
}

struct Wait<'a> {
    shared: &'a Shared,
    cancelled: &'a dyn Fn() -> bool,
    until: Instant,
}

impl<'a> Wait<'a> {
    fn new(shared: &'a Shared, cancelled: &'a dyn Fn() -> bool, timeout: Duration) -> Self {
        Self {
            shared,
            cancelled,
            until: Instant::now() + timeout,
        }
    }
    fn check(&self) -> Result<Duration> {
        ensure!(!self.shared.closed() && !(self.cancelled)(), CANCELLED);
        let remaining = self.until.saturating_duration_since(Instant::now());
        ensure!(!remaining.is_zero(), "Desktop driver timed out.");
        Ok(remaining.min(Duration::from_millis(25)))
    }
    fn receive<T>(&self, rx: &Receiver<T>) -> Result<T> {
        loop {
            match rx.recv_timeout(self.check()?) {
                Ok(value) => {
                    self.check()?;
                    return Ok(value);
                }
                Err(RecvTimeoutError::Timeout) => (),
                Err(RecvTimeoutError::Disconnected) => return Err(anyhow!(CLOSED)),
            }
        }
    }
}

impl Proxy {
    pub fn open(command: &mut Command, expected: &str, shared: &Shared) -> Result<Self> {
        Self::start(command, expected, shared, &|| false, false)
    }

    pub(super) fn actions(
        command: &mut Command,
        expected: &str,
        shared: &Shared,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Self> {
        Self::start(command, expected, shared, cancelled, true)
    }

    fn start(
        command: &mut Command,
        expected: &str,
        shared: &Shared,
        cancelled: &dyn Fn() -> bool,
        actions: bool,
    ) -> Result<Self> {
        let pending = Wait::new(
            shared,
            cancelled,
            if actions {
                ACTION_TIMEOUT
            } else {
                INIT_TIMEOUT
            },
        );
        pending.check()?;
        let child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()
            .context("Desktop driver could not start.")?;
        let (answers, responses) = sync_channel(1);
        let (requests, jobs) = sync_channel::<Message>(1);
        let flight = Arc::new(Flight {
            expected: AtomicU64::new(0),
            broken: AtomicBool::new(false),
        });
        let mut proxy = Self {
            child,
            responses,
            requests,
            flight: flight.clone(),
            id: 0,
            actions,
        };
        let stdout = proxy.child.stdout.take().context(CLOSED)?;
        let mut stdin = proxy.child.stdin.take().context(CLOSED)?;
        let reader = flight.clone();
        thread::Builder::new()
            .name("driver-response".to_owned())
            .spawn(move || read(stdout, reader, answers, actions))?;
        thread::Builder::new()
            .name("driver-request".to_owned())
            .spawn(move || {
                while let Ok(job) = jobs.recv() {
                    if flight.broken.load(Ordering::Acquire) {
                        break;
                    }
                    let ok = stdin
                        .write_all(&job.frame)
                        .and_then(|_| stdin.flush())
                        .is_ok();
                    if job.written.try_send(ok).is_err() || !ok {
                        break;
                    }
                }
            })?;
        let info = proxy.request(
            None,
            &json!({
                "protocolVersion":"2025-06-18",
                "capabilities":{},
                "clientInfo":{"name":"variant1","version":"0.1"}
            }),
            &pending,
            &mut false,
        )?;
        let version = info["serverInfo"]["version"].as_str().unwrap_or_default();
        ensure!(
            expected.is_empty() || expected == version,
            "The driver version differs from the installation."
        );
        if actions {
            ensure!(
                info["protocolVersion"] == "2025-06-18",
                "Desktop driver protocol version mismatch."
            );
        }
        proxy.write(
            b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\",\"params\":{}}\n"
                .to_vec(),
            &pending,
            &mut false,
        )?;
        Ok(proxy)
    }

    fn write(&mut self, frame: Vec<u8>, wait: &Wait<'_>, queued: &mut bool) -> Result<()> {
        wait.check()?;
        ensure!(!self.flight.broken.load(Ordering::Acquire), CLOSED);
        let (written, done) = sync_channel(1);
        self.requests
            .try_send(Message { frame, written })
            .map_err(|_| anyhow!(CLOSED))?;
        // From here a cancellation or lost pipe cannot prove absence of input.
        *queued = true;
        ensure!(wait.receive(&done)?, CLOSED);
        Ok(())
    }

    fn request(
        &mut self,
        name: Option<&str>,
        args: &Value,
        wait: &Wait<'_>,
        queued: &mut bool,
    ) -> Result<Value> {
        let result = (|| {
            wait.check()?;
            ensure!(args.is_object(), INVALID);
            self.id = self.id.checked_add(1).context(CLOSED)?;
            let bytes = Frame::encode(self.id, name, args)
                .ok()
                .context("Desktop driver request is too large.")?;
            ensure!(
                self.flight
                    .expected
                    .compare_exchange(0, self.id, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok(),
                INVALID
            );
            self.write(bytes, wait, queued)?;
            wait.receive(&self.responses)
        })();
        if result.is_err() {
            self.stop();
        }
        result
    }

    pub fn grants(&mut self, shared: &Shared) -> Result<Grants> {
        self.permissions(shared, &|| false)
    }

    pub(super) fn permissions(
        &mut self,
        shared: &Shared,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Grants> {
        let reply = self.request(
            Some("check_permissions"),
            &json!({"prompt":false}),
            &Wait::new(shared, cancelled, INIT_TIMEOUT),
            &mut false,
        )?;
        decode(reply)
    }

    pub(super) fn call(
        &mut self,
        name: &str,
        args: &Value,
        shared: &Shared,
        cancelled: &dyn Fn() -> bool,
        queued: &mut bool,
    ) -> Result<Value> {
        ensure!(
            self.actions && !name.contains("permission") && args.get("prompt").is_none(),
            INVALID
        );
        let wait = Wait::new(shared, cancelled, ACTION_TIMEOUT);
        let reply = self.request(Some(name), args, &wait, queued)?;
        let result = frame::payload(reply).and_then(|value| {
            wait.check()?;
            Ok(value)
        });
        if result.is_err() {
            self.stop();
        }
        result
    }

    fn stop(&mut self) {
        self.flight.broken.store(true, Ordering::Release);
        self.child.stdin.take();
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}
impl Drop for Proxy {
    fn drop(&mut self) {
        self.stop();
    }
}

fn decode(reply: Value) -> Result<Grants> {
    ensure!(
        reply.get("isError").is_none_or(|v| v == false),
        "Permission status unavailable."
    );
    let result = frame::payload(reply)?;
    Ok(Grants {
        accessibility: result["accessibility"].as_bool(),
        recording: result["screen_recording"].as_bool(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reports_only_explicit_booleans() {
        let value = json!({"accessibility":true,"screen_recording":"true"});
        let status = decode(json!({"structuredContent":value})).unwrap();
        assert_eq!(
            status,
            Grants {
                accessibility: Some(true),
                recording: None
            }
        );
        assert!(!status.complete());
        let msg = json!({"content":[{"type":"text","text":value.to_string()}]});
        assert_eq!(decode(msg).unwrap(), status);
        assert!(decode(json!({"isError":true,"structuredContent":value})).is_err());
        assert_eq!(
            decode(json!({"accessibility":false,"screen_recording":false}))
                .unwrap()
                .recording,
            Some(false)
        );
    }
    #[test]
    fn stops_on_unknown_or_unbounded_frames() {
        use std::cell::Cell;
        for input in [
            "123".to_owned(),
            "x\n".into(),
            " ".repeat(LIMIT as usize) + "{}\n",
        ] {
            let count = Cell::new(0);
            frames(input.as_bytes(), LIMIT, |_| {
                count.set(count.get() + 1);
                true
            });
            assert_eq!(count.get(), 0);
        }
    }
    #[cfg(unix)]
    #[test]
    fn inert_pipe_correlates_initialization_and_status_only() {
        let script = r#"
            read -r init
            case "$init" in *'"method":"initialize"'*) ;; *) exit 3 ;; esac
            printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"serverInfo":{"version":"0.57.0"}}}'
            read -r note
            case "$note" in *'"method":"notifications/initialized"'*) ;; *) exit 4 ;; esac
            read -r cmd
            case "$cmd" in *'"prompt":false'*'"name":"check_permissions"'*|*'"name":"check_permissions"'*'"prompt":false'*) ;; *) exit 5 ;; esac
            printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{}}' '{"jsonrpc":"2.0","method":"notification"}' '{"jsonrpc":"2.0","id":2,"result":{"structuredContent":{"accessibility":true,"screen_recording":true}}}'
        "#;
        let shared = Shared::default();
        let mut fixture = Command::new("/bin/sh");
        fixture.env_clear().args(["-c", script]);
        assert!(Proxy::open(&mut fixture, "0.0.1", &shared).is_err());
        let mut proxy = Proxy::open(&mut fixture, "0.57.0", &shared).unwrap();
        assert!(proxy.grants(&shared).unwrap().complete());
        assert!(proxy.grants(&shared).is_err());
    }
}
