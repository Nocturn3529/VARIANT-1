use super::{catalog::Part, client::Hub};
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::mpsc;
use variant1_runtime::artifacts::files::{Directory, Stage};
use variant1_runtime::bridge::Cancellation;

struct Writer {
    base: PathBuf,
    part: Part,
    done: Arc<AtomicU64>,
    cancel: Cancellation,
}

impl Writer {
    fn stream(self, mut input: mpsc::Receiver<Vec<u8>>) -> Result<()> {
        let mut directory = Directory::open(&self.base, false)?;
        let mut path = self.part.path.split('/');
        let file = path.next_back().context("invalid filename")?;
        for name in path {
            directory = directory.child(name, true)?;
        }
        let mut stage = Stage::new(&directory)?;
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
            stage.writer().write_all(&bytes)?;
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
        stage.publish(&directory, file.as_ref(), false)?;
        Ok(())
    }
}

pub(super) async fn transfer(
    api: Hub,
    job: &Value,
    parts: Vec<Part>,
    stage: &tempfile::TempDir,
    done: Arc<AtomicU64>,
    cancel: &Cancellation,
) -> Result<()> {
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
        let writer = Writer {
            base: stage.path().to_path_buf(),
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
        handle.await??;
        result?;
    }
    Ok(())
}
