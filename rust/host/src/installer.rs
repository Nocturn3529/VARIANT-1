mod extract;
mod fetch;
mod publish;
mod release;
#[cfg(test)]
mod tests;
mod verify;

use anyhow::{ensure, Result};
pub use publish::Installed;
pub use release::{backends, recommended, tag, Plan};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{Read, Seek, Write},
    path::Path,
    time::Duration,
};
use tokio::sync::watch;
use variant1_runtime::{artifacts::files::Directory, bridge::Cancellation};

fn verify_bytes(
    source: &mut File,
    hash: &str,
    size: u64,
    cancelled: &dyn Fn() -> bool,
) -> Result<File> {
    ensure!(source.metadata()?.len() == size, "incorrect release size");
    source.rewind()?;
    let mut copy = tempfile::tempfile()?;
    let mut buf = vec![0; 128 * 1024];
    let mut count = 0;
    let mut digest = Sha256::new();
    loop {
        ensure!(!cancelled(), "installation cancelled");
        let n = source.read(&mut buf)?;
        if n == 0 {
            break;
        }
        count += n as u64;
        ensure!(count <= size, "release archive changed");
        digest.update(&buf[..n]);
        copy.write_all(&buf[..n])?;
    }
    ensure!(
        count == size && format!("{:x}", digest.finalize()) == hash,
        "release archive verification failed"
    );
    copy.rewind()?;
    Ok(copy)
}

struct Progress {
    cancel: Cancellation,
    sender: watch::Sender<Value>,
    total: u64,
}

impl Progress {
    fn check(&self) -> Result<()> {
        ensure!(!self.cancel.is_cancelled(), "installation cancelled");
        Ok(())
    }

    fn report(&self, step: &str, done: u64) -> Result<()> {
        self.check()?;
        let progress = match step {
            "Unpacking runtime" => 85,
            "Verifying llama-server" => 94,
            "Publishing runtime" => 97,
            _ => (done * 80 / self.total.max(1)).max(1),
        };
        self.sender.send_modify(|state|{
            let mut logs=state.get_mut("logs").map(Value::take).unwrap_or_else(||json!([]));
            if let Some(lines)=logs.as_array_mut() {
                if lines.len()<24 && lines.last().is_none_or(|v|v!=step) {lines.push(step.into());}
            }
            *state=json!({"step":step,"done_bytes":done,"total_bytes":self.total,"progress":progress,"logs":logs});
        });
        Ok(())
    }
}

impl Plan {
    pub async fn install(
        &self,
        profile: &Path,
        repair: bool,
        cancel: Cancellation,
        sender: watch::Sender<Value>,
    ) -> Result<Installed> {
        let progress = Progress {
            cancel,
            sender,
            total: self.size(),
        };
        let mut archives = Vec::new();
        progress.report("Checking llama.cpp release", 0)?;
        let base = Directory::open(profile, false)?
            .child("runtime", true)?
            .child("llamacpp", true)?;
        let downloads = base.child("downloads", true)?;
        let mut received = 0;
        for asset in &self.assets {
            let file = tokio::select! {
                biased;
                _=progress.cancel.cancelled()=>anyhow::bail!("installation cancelled"),
                result=tokio::time::timeout(Duration::from_secs(1800),fetch::obtain(&downloads,asset,received,&progress,repair))=>result??,
            };
            archives.push(file);
            received += asset.size;
            progress.report("Checking llama.cpp release", received)?;
        }
        let plan = self.clone();
        tokio::task::spawn_blocking(move || {
            publish::install(&base, &plan, archives, &progress, verify::executable)
        })
        .await?
    }
}
