use super::{now, Path, Value};
use anyhow::{ensure, Result};
use serde_json::json;
use std::{
    ffi::OsStr,
    io::{ErrorKind, Read, Write},
    time::Instant,
};
use tokio::sync::{mpsc, oneshot};
use variant1_host::models::ChatEvent;
use variant1_runtime::artifacts::files::{Directory, Stage};

const HISTORY: &str = "request_history.json";
const MAX_BYTES: usize = 8 * 1024 * 1024;

fn load(dir: &Directory) -> Result<Option<Vec<u8>>> {
    let file = match dir.read(HISTORY) {
        Ok(file) => file,
        Err(e)
            if e.downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == ErrorKind::NotFound) =>
        {
            return Ok(None)
        }
        Err(e) => return Err(e),
    };
    let mut bytes = Vec::new();
    file.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= MAX_BYTES, "Oversize inference history");
    Ok(Some(bytes))
}

fn record(root: &Path, entry: Value) -> Result<()> {
    let dir = Directory::open(root, false)?
        .child("data", true)?
        .child("inference", true)?;
    let before = load(&dir)?;
    let mut saved = match &before {
        None => json!({"version":1,"items":[]}),
        Some(bytes) => serde_json::from_slice(bytes)?,
    };
    ensure!(saved["version"] == 1, "Unsupported inference history");
    let items = saved["items"]
        .as_array_mut()
        .ok_or_else(|| anyhow::anyhow!("Invalid inference history"))?;
    ensure!(
        items.len() <= 8192 && items.iter().all(Value::is_object),
        "Invalid inference records"
    );
    items.push(entry);
    items.drain(..items.len().saturating_sub(2000));
    let data = serde_json::to_vec(&saved)?;
    ensure!(data.len() <= MAX_BYTES, "Oversize inference history");
    let mut stage = Stage::new(&dir)?;
    stage.writer().write_all(&data)?;
    ensure!(
        load(&dir)? == before,
        "Inference history changed externally"
    );
    stage.publish(&dir, OsStr::new(HISTORY), before.is_some())
}

struct WriteEntry {
    row: Option<Value>,
    done: Option<oneshot::Sender<()>>,
}

pub(super) struct History(mpsc::Sender<WriteEntry>);

impl History {
    pub(super) fn open(profile: &Path) -> Self {
        let (tx, mut rx) = mpsc::channel::<WriteEntry>(32);
        let profile = profile.to_owned();
        tokio::spawn(async move {
            while let Some(next) = rx.recv().await {
                let Some(row) = next.row else { break };
                let path = profile.clone();
                if !matches!(
                    tokio::task::spawn_blocking(move || record(&path, row)).await,
                    Ok(Ok(()))
                ) {
                    eprintln!("Unable to save local inference history");
                }
                if let Some(done) = next.done {
                    let _ = done.send(());
                }
            }
        });
        Self(tx)
    }

    pub(super) fn begin(&self, model: &str) -> Receipt {
        Receipt {
            sink: Some(self.0.clone()),
            model: model.to_owned(),
            wall: now().unwrap_or_default(),
            start: Instant::now(),
            first: None,
            chunks: 0,
            prompt: 0,
            output: None,
        }
    }

    pub(in crate::native::inference) async fn stop(&self) {
        let _ = self
            .0
            .send(WriteEntry {
                row: None,
                done: None,
            })
            .await;
        self.0.closed().await;
    }
}

pub(super) struct Receipt {
    sink: Option<mpsc::Sender<WriteEntry>>,
    model: String,
    wall: f64,
    start: Instant,
    first: Option<f64>,
    chunks: u64,
    prompt: u64,
    output: Option<u64>,
}

impl Receipt {
    pub(super) fn usage(&mut self, usage: &Value) {
        if let Some(count) = usage["prompt_tokens"].as_u64() {
            self.prompt = count;
        }
        if let Some(count) = usage["completion_tokens"].as_u64() {
            self.output = Some(count);
        }
    }

    pub(super) fn event(&mut self, event: ChatEvent) {
        self.usage(&event.metadata["usage"]);
        if event.delta.is_some_and(|delta| !delta.content.is_empty()) {
            self.first
                .get_or_insert_with(|| self.start.elapsed().as_secs_f64());
            self.chunks += 1;
        }
    }

    fn row(&self, status: &str) -> Option<Value> {
        let id = crate::secret().ok()?;
        let elapsed = self.start.elapsed().as_secs_f64();
        let first = self.first.unwrap_or(elapsed);
        let output = self.output.unwrap_or(self.chunks);
        Some(json!({
            "request_id":format!("GW-{}",id[..12].to_ascii_uppercase()),
            "started_at":self.wall,"finished_at":now().ok()?,"status":status,
            "model":self.model,"runtime_id":"llamacpp","runtime_name":"llama.cpp",
            "prompt_tokens":self.prompt,"output_tokens":output,"latency_ms":elapsed*1000.0,
            "ttft_ms":first*1000.0,"source":"gateway",
            "decode_tps":if first<elapsed{output.saturating_sub(1) as f64/(elapsed-first)}else{0.0},
            "error":if status=="complete"{""}else{"Request incomplete"}
        }))
    }

    pub(super) async fn finish(&mut self, status: &str) {
        if let (Some(tx), Some(row)) = (self.sink.take(), self.row(status)) {
            let (done, finished) = oneshot::channel();
            if tx
                .send(WriteEntry {
                    row: Some(row),
                    done: Some(done),
                })
                .await
                .is_ok()
            {
                let _ = finished.await;
            }
        }
    }
}

impl Drop for Receipt {
    fn drop(&mut self) {
        if let Some(tx) = self.sink.take() {
            if let Some(row) = self.row("cancelled") {
                let _ = tx.try_send(WriteEntry {
                    row: Some(row),
                    done: None,
                });
            }
        }
    }
}
