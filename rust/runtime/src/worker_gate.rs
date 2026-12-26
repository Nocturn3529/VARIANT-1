use crate::artifacts::files::Directory;
use anyhow::{Context, Result};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use tempfile::TempDir;

#[cfg(test)]
mod source_tests;

pub(crate) struct Gate {
    path: PathBuf,
    token: String,
    _base: TempDir,
}

impl Gate {
    pub(crate) fn prepare(root: &Path, env: &mut BTreeMap<String, String>) -> Result<Self> {
        let root = Directory::open(&root.join("workers"), true)?;
        let base = tempfile::Builder::new()
            .prefix("boot-")
            .tempdir_in(root.path)?;
        let path = base.path().join("ready");
        let mut random = [0u8; 32];
        getrandom::fill(&mut random)
            .map_err(|_| anyhow::anyhow!("worker gate entropy unavailable"))?;
        let token = format!("{:x}", Sha256::digest(random));
        env.insert(
            "VARIANT1_KERNEL_GATE_FILE".into(),
            path.to_str().context("invalid gate path")?.into(),
        );
        env.insert("VARIANT1_KERNEL_GATE_TOKEN".into(), token.clone());
        env.insert("VARIANT1_KERNEL_GATE_TIMEOUT_S".into(), "30".into());
        Ok(Self {
            path,
            token,
            _base: base,
        })
    }

    pub fn release(&self) -> io::Result<()> {
        let mut options = std::fs::OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        options.open(&self.path)?.write_all(self.token.as_bytes())
    }
}
