use super::{oauth, INVALID};
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::path::{Component, Path, PathBuf};
use zeroize::Zeroizing;

#[derive(Clone)]
pub struct Source {
    pub(super) client: oauth::Client,
    pub(super) binding: String,
    file: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fields<'a> {
    client_id: &'a str,
    client_secret: &'a str,
}

fn private(path: &Path) -> Result<Zeroizing<Vec<u8>>> {
    ensure!(
        path.is_absolute()
            && path
                .components()
                .all(|part| matches!(part, Component::Normal(_) | Component::RootDir))
            && path.canonicalize().ok().as_deref() == Some(path),
        INVALID
    );
    #[cfg(unix)]
    return crate::credentials::unix::read_private(path).context(INVALID);
    #[cfg(not(unix))]
    anyhow::bail!(INVALID)
}

impl Source {
    pub fn selected(profile_only: bool) -> Option<Self> {
        if profile_only || !cfg!(unix) {
            return None;
        }
        let path = std::env::var_os("VARIANT1_RUST_GOOGLE_OAUTH_CLIENT")?;
        Self::read(Path::new(&path)).ok()
    }

    pub(super) fn read(path: &Path) -> Result<Self> {
        let raw = private(path)?;
        ensure!(raw.trim_ascii_start().starts_with(b"{"), INVALID);
        let fields: Fields<'_> = serde_json::from_slice(&raw).ok().context(INVALID)?;
        let client = oauth::Client::new(fields.client_id, fields.client_secret)?;
        Ok(Self {
            client,
            file: path.into(),
            binding: format!("{:x}", Sha256::digest(raw.as_slice())),
        })
    }

    pub fn id(&self) -> &str {
        self.client.id()
    }

    pub(crate) fn guard_secret(&self) -> &str {
        self.client.secret()
    }

    pub fn current(&self) -> bool {
        private(&self.file)
            .is_ok_and(|raw| format!("{:x}", Sha256::digest(raw.as_slice())) == self.binding)
    }
}
