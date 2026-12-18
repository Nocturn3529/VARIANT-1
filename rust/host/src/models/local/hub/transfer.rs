use super::{catalog::Part, client::Hub, library::Stamp, storage::incomplete};
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::mpsc;
use variant1_runtime::bridge::Cancellation;

struct Writer {
    base: PathBuf,
    expected: String,
    part: Part,
    done: Arc<AtomicU64>,
    cancel: Cancellation,
}

impl Writer {
    fn stream(self, mut input: mpsc::Receiver<Vec<u8>>) -> Result<Stamp> {
        let mut file = incomplete::writer(&self.base, &self.part.path, &self.expected)?;
        let mut sha = Sha256::new();
        let mut size = 0u64;
        let mut magic = Vec::new();
        while let Some(bytes) = input.blocking_recv() {
            ensure!(!self.cancel.is_cancelled(), "download cancelled");
            size = size
                .checked_add(bytes.len() as u64)
                .context("length overflow")?;
            ensure!(size <= self.part.bytes, "file exceeded catalog size");
            if magic.len() < 4 {
                magic.extend(bytes.iter().take(4 - magic.len()).copied());
                ensure!(b"GGUF".starts_with(&magic), "invalid GGUF header");
            }
            sha.update(&bytes);
            file.write_all(&bytes)?;
            self.done.fetch_add(bytes.len() as u64, Ordering::Relaxed);
        }
        ensure!(
            size == self.part.bytes && !self.cancel.is_cancelled(),
            "incomplete file"
        );
        ensure!(
            self.part.sha256.is_empty() || format!("{:x}", sha.finalize()) == self.part.sha256,
            "download checksum mismatch"
        );
        file.sync_all()?;
        Stamp::file(&self.base.join(self.part.path))
    }
}

pub(super) async fn transfer(
    api: Hub,
    job: &Value,
    parts: Vec<Part>,
    stage: &std::path::Path,
    done: Arc<AtomicU64>,
    cancel: &Cancellation,
) -> Result<BTreeMap<String, Stamp>> {
    let mut stamps = BTreeMap::new();
    let repo = job["repo"].as_str().context("missing repository")?;
    let revision = job["revision"].as_str().context("missing revision")?;
    for part in parts {
        let mut response = tokio::select! {
            biased;
            _ = cancel.cancelled()=> anyhow::bail!("cancelled"),
            response = api.fetch(repo,revision,&part.path)=> response?,
        };
        ensure!(
            response.content_length().is_none_or(|n| n == part.bytes),
            "incorrect response size"
        );
        let name = part.path.clone();
        let writer = Writer {
            expected: job["native_stage"]["files"][&name]["id"]
                .as_str()
                .context("missing part identity")?
                .to_owned(),
            base: stage.to_path_buf(),
            part,
            done: done.clone(),
            cancel: cancel.clone(),
        };
        let (out, input) = mpsc::channel(4);
        let handle = tokio::task::spawn_blocking(move || writer.stream(input));
        let pipe = async move {
            while let Some(chunk) = response.chunk().await? {
                for block in chunk.chunks(1 << 20) {
                    out.send(block.to_vec())
                        .await
                        .map_err(|_| anyhow::anyhow!("staging failed"))?;
                }
            }
            Ok::<_, anyhow::Error>(())
        };
        let result = tokio::select! {
            biased;
            _ = cancel.cancelled()=>Err(anyhow::anyhow!("cancelled")),
            result = pipe=>result,
        };
        stamps.insert(name, handle.await??);
        result?;
    }
    Ok(stamps)
}
