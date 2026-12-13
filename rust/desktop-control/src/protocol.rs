use crate::{Grants, Shared};
use anyhow::{anyhow, ensure, Result};
use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader, Read, Write},
    process::{Child, Command, Stdio},
    sync::mpsc::{sync_channel, Receiver, RecvTimeoutError},
    thread,
    time::{Duration, Instant},
};

const LIMIT: u64 = 65536;

pub(super) struct Proxy {
    child: Child,
    responses: Receiver<Value>,
    id: u64,
}

fn frames(stream: impl Read, send: impl Fn(Value) -> bool) {
    let mut lines = BufReader::new(stream);
    loop {
        let mut buffer = Vec::new();
        match (&mut lines).take(LIMIT + 1).read_until(b'\n', &mut buffer) {
            Ok(len) if len > 0 && len <= LIMIT as usize && buffer.last() == Some(&b'\n') => {}
            _ => return,
        }
        if buffer.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let Ok(value) = serde_json::from_slice::<Value>(&buffer) else {
            return;
        };
        if !send(value) {
            return;
        }
    }
}

impl Proxy {
    pub fn open(command: &mut Command, expected: &str, shared: &Shared) -> Result<Self> {
        ensure!(!shared.closed(), "Desktop control has stopped.");
        let child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let (tx, rx) = sync_channel(8);
        let mut proxy = Self {
            child,
            responses: rx,
            id: 0,
        };
        let stdout = proxy
            .child
            .stdout
            .take()
            .ok_or_else(|| anyhow!("No driver response pipe."))?;
        thread::Builder::new()
            .name("driver-response".to_owned())
            .spawn(move || frames(stdout, |v| tx.send(v).is_ok()))?;
        let info = proxy.request(
            "initialize",
            json!({
                "protocolVersion":"2025-06-18",
                "capabilities":{},
                "clientInfo":{"name":"variant1","version":"0.1"}
            }),
            shared,
        )?;
        let version = info["serverInfo"]["version"].as_str().unwrap_or_default();
        ensure!(
            expected.is_empty() || expected == version,
            "The driver version differs from the installation."
        );
        proxy.write(&json!({"jsonrpc":"2.0","method":"notifications/initialized","params":{}}))?;
        Ok(proxy)
    }

    fn write(&mut self, msg: &Value) -> Result<()> {
        let pipe = self
            .child
            .stdin
            .as_mut()
            .ok_or_else(|| anyhow!("Driver is disconnected."))?;
        let mut bytes = serde_json::to_vec(msg)?;
        bytes.push(b'\n');
        pipe.write_all(&bytes)?;
        pipe.flush()?;
        Ok(())
    }

    fn request(&mut self, method: &str, params: Value, shared: &Shared) -> Result<Value> {
        ensure!(!shared.closed(), "Desktop control has stopped.");
        self.id += 1;
        self.write(&json!({"jsonrpc":"2.0","id":self.id,"method":method,"params":params}))?;
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            ensure!(!shared.closed(), "Desktop control has stopped.");
            let wait = deadline.saturating_duration_since(Instant::now());
            ensure!(!wait.is_zero(), "Driver request timed out.");
            match self
                .responses
                .recv_timeout(wait.min(Duration::from_millis(50)))
            {
                Ok(mut frame) if frame["id"] == self.id => {
                    ensure!(
                        frame["jsonrpc"] == "2.0"
                            && frame.get("method").is_none()
                            && frame.get("error").is_none()
                            && frame["result"].is_object(),
                        "Unexpected driver response."
                    );
                    return Ok(frame["result"].take());
                }
                Ok(_) | Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Err(anyhow!("Driver disconnected.")),
            }
        }
    }

    pub fn grants(&mut self, shared: &Shared) -> Result<Grants> {
        let reply = self.request(
            "tools/call",
            json!({"name":"check_permissions","arguments":{"prompt":false}}),
            shared,
        )?;
        decode(&reply)
    }
}
impl Drop for Proxy {
    fn drop(&mut self) {
        self.child.stdin.take();
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn decode(reply: &Value) -> Result<Grants> {
    ensure!(
        reply.get("isError").is_none_or(|v| v == false),
        "Permission status unavailable."
    );
    let result = if reply["structuredContent"].is_object() {
        reply["structuredContent"].clone()
    } else {
        reply["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|v| v["type"] == "text")
            .find_map(|v| {
                serde_json::from_str::<Value>(v["text"].as_str()?)
                    .ok()
                    .filter(Value::is_object)
            })
            .unwrap_or_else(|| reply.clone())
    };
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
        let status = decode(&json!({"structuredContent":value})).unwrap();
        assert_eq!(
            status,
            Grants {
                accessibility: Some(true),
                recording: None
            }
        );
        assert!(!status.complete());
        let msg = json!({"content":[{"type":"text","text":value.to_string()}]});
        assert_eq!(decode(&msg).unwrap(), status);
        assert!(decode(&json!({"isError":true,"structuredContent":value})).is_err());
        assert_eq!(
            decode(&json!({"accessibility":false,"screen_recording":false}))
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
            frames(input.as_bytes(), |_| {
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
