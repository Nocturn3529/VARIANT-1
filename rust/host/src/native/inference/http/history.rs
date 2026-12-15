mod live;

pub(in crate::native) const FINISHED_LIMIT: usize = 512;

pub(in crate::native) use live::{Metrics, RUNTIME_ID};

use super::{now, Path, Value};
use anyhow::{ensure, Result};
use serde_json::json;
use std::{
    ffi::OsStr,
    io::{ErrorKind, Read, Write},
    sync::{Arc, Mutex},
};
use tokio::sync::{mpsc, oneshot, watch};
use variant1_host::models::{ChatEvent, Usage};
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

#[derive(Clone)]
pub(in crate::native) struct History {
    tx: mpsc::Sender<WriteEntry>,
    live: Arc<Mutex<live::Live>>,
    changes: watch::Sender<()>,
}

impl History {
    pub(in crate::native) fn open(profile: &Path) -> Self {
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
        Self {
            tx,
            live: Default::default(),
            changes: watch::channel(()).0,
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, live::Live> {
        self.live.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(in crate::native) fn changes(&self) -> watch::Receiver<()> {
        self.changes.subscribe()
    }

    pub(in crate::native) fn snapshot(&self, engine: &Value) -> Value {
        self.state().snapshot(engine, now().unwrap_or_default())
    }

    pub(in crate::native) fn begin(&self, model: &str, source: &'static str) -> Receipt {
        let key = self.state().begin(model, source, now().unwrap_or_default());
        self.changes.send_replace(());
        Receipt {
            history: self.clone(),
            key,
        }
    }

    pub(in crate::native) async fn stop(&self) {
        let _ = self
            .tx
            .send(WriteEntry {
                row: None,
                done: None,
            })
            .await;
        self.tx.closed().await;
    }
}

pub(in crate::native) struct Receipt {
    history: History,
    key: u64,
}

impl Receipt {
    fn update(&self, update: impl FnOnce(&mut live::Request)) {
        if let Some(request) = self.history.state().active.get_mut(&self.key) {
            update(request);
        }
        self.history.changes.send_replace(());
    }

    pub(in crate::native) fn token(&self) {
        self.update(live::Request::token);
    }

    pub(in crate::native) fn observe(&self, usage: &Usage, timings: &Value) {
        self.update(|request| {
            request.sample.usage(usage);
            request.sample.timings(timings);
        });
    }

    pub(super) fn metadata(&self, metadata: &Value) {
        let mut usage = Usage::default();
        usage.merge(&metadata["usage"]);
        self.observe(&usage, &metadata["timings"]);
    }

    pub(super) fn event(&self, event: ChatEvent) {
        self.metadata(&event.metadata);
        if event.delta.is_some_and(|delta| !delta.content.is_empty()) {
            self.token();
        }
    }

    fn take(&mut self, status: &'static str) -> Option<Value> {
        let row = self
            .history
            .state()
            .finish(self.key, status, now().unwrap_or_default())?;
        self.history.changes.send_replace(());
        Some(row)
    }

    pub(in crate::native) async fn finish(&mut self, status: &'static str) {
        let _ = self.finish_with_metrics(status).await;
    }

    pub(in crate::native) async fn finish_with_metrics(
        &mut self,
        status: &'static str,
    ) -> Option<Metrics> {
        let row = self.take(status)?;
        let metrics = Metrics::from_row(&row);
        let (done, finished) = oneshot::channel();
        if self
            .history
            .tx
            .send(WriteEntry {
                row: Some(row),
                done: Some(done),
            })
            .await
            .is_ok()
        {
            let _ = finished.await;
        }
        Some(metrics)
    }
}

impl Drop for Receipt {
    fn drop(&mut self) {
        if let Some(row) = self.take("cancelled") {
            let _ = self.history.tx.try_send(WriteEntry {
                row: Some(row),
                done: None,
            });
        }
    }
}
