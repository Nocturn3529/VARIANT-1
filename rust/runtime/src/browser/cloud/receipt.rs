use super::provider::{Auth, Provider};
use crate::artifacts::files::{Directory, Stage};
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use hmac::Mac;
use serde::{Deserialize, Serialize};
use std::ffi::OsStr;
use std::io::{Error, ErrorKind, Read, Write};
use std::path::Path;

const NAME: &str = "cloud-lease.json";
const MAX_SIZE: u64 = 4096;
const BAD_RECEIPT: &str =
    "Invalid cloud browser receipt. Check the provider's sessions before reconnecting.";

#[derive(Deserialize, Serialize, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "lowercase")]
pub(super) enum State {
    Creating,
    Unknown,
    Active,
    Closed,
}

fn present<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Option<String>, D::Error> {
    String::deserialize(input).map(Some)
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Receipt {
    provider: Provider,
    state: State,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    id: Option<String>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    proof: Option<String>,
}

pub(super) fn valid_id(id: &str) -> bool {
    (1..=256).contains(&id.len())
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}

pub(super) struct Journal {
    dir: Directory,
    current: Option<Receipt>,
    provider: Provider,
}

fn read(dir: &Directory) -> Result<Option<Receipt>> {
    let file = match dir.read(NAME) {
        Ok(file) => file,
        Err(error)
            if error
                .downcast_ref::<Error>()
                .is_some_and(|e| e.kind() == ErrorKind::NotFound) =>
        {
            return Ok(None)
        }
        Err(_) => anyhow::bail!(BAD_RECEIPT),
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(file.metadata()?.nlink() == 1, BAD_RECEIPT);
    }
    let mut bytes = Vec::new();
    file.take(MAX_SIZE + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= MAX_SIZE, BAD_RECEIPT);
    let receipt: Receipt = serde_json::from_slice(&bytes).ok().context(BAD_RECEIPT)?;
    ensure!(receipt.id.as_deref().is_none_or(valid_id), BAD_RECEIPT);
    match receipt.state {
        State::Creating => ensure!(receipt.id.is_none() && receipt.proof.is_none(), BAD_RECEIPT),
        State::Closed => ensure!(receipt.proof.is_none(), BAD_RECEIPT),
        State::Active => ensure!(receipt.id.is_some(), BAD_RECEIPT),
        State::Unknown => ensure!(receipt.id.is_some() == receipt.proof.is_some(), BAD_RECEIPT),
    }
    Ok(Some(receipt))
}

pub(in crate::browser) fn outstanding_provider(dir: &Directory) -> Result<Option<&'static str>> {
    Ok(read(dir)?
        .filter(|row| row.state != State::Closed)
        .map(|row| row.provider.name()))
}

impl Journal {
    pub(super) fn open(root: &Path, provider: Provider) -> Result<Self> {
        let dir = Directory::open(root, false)?;
        let current = read(&dir)?;
        ensure!(
            current.as_ref().is_none_or(|r| r.provider == provider),
            "Cloud browser receipt belongs to another provider."
        );
        Ok(Self {
            dir,
            current,
            provider,
        })
    }

    pub(super) fn scope(&self) -> Result<&str> {
        self.dir
            .path
            .file_name()
            .and_then(OsStr::to_str)
            .context(BAD_RECEIPT)
    }

    pub(super) fn state(&self) -> State {
        self.current.as_ref().map_or(State::Closed, |r| r.state)
    }

    pub(super) fn id(&self) -> Option<&str> {
        self.current.as_ref()?.id.as_deref()
    }

    pub(super) fn check(&self) -> Result<()> {
        ensure!(
            read(&self.dir)? == self.current,
            "Cloud browser receipt changed. Reopen this profile."
        );
        Ok(())
    }

    pub(super) fn verified(&self, auth: &Auth) -> Result<bool> {
        let Some(proof) = self.current.as_ref().and_then(|r| r.proof.as_deref()) else {
            return Ok(false);
        };
        let tag = URL_SAFE_NO_PAD.decode(proof).ok().context(BAD_RECEIPT)?;
        let mac = auth.receipt_mac(self.state(), self.id().context(BAD_RECEIPT)?);
        ensure!(mac.verify_slice(&tag).is_ok(), "Cannot verify this cloud browser lease. Restore its original profile, project and credential before reconnecting.");
        Ok(true)
    }

    pub(super) fn save(&mut self, state: State, owned: Option<(&Auth, &str)>) -> Result<()> {
        let next = Receipt {
            state,
            provider: self.provider,
            id: if state == State::Closed {
                self.id().map(str::to_owned)
            } else {
                owned.map(|(_, id)| id.to_owned())
            },
            proof: owned.map(|(auth, id)| {
                URL_SAFE_NO_PAD.encode(auth.receipt_mac(state, id).finalize().into_bytes())
            }),
        };
        let mut staged = Stage::new(&self.dir)?;
        serde_json::to_writer(staged.writer(), &next)?;
        staged.writer().write_all(b"\n")?;
        self.check()?;
        staged.publish(&self.dir, OsStr::new(NAME), self.current.is_some())?;
        self.current = Some(next);
        Ok(())
    }
}
