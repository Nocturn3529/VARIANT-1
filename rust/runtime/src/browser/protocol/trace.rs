use super::{field, guid, Wire, INVALID};
use crate::artifacts::ArtifactStore;
use crate::bridge::Cancellation;
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{Read, Seek};
use std::time::Duration;
use tempfile::TempDir;
use tokio::time::Instant;

const MAX_BYTES: u64 = 256 * 1024 * 1024;

pub enum TraceControl {
    Start {
        id: String,
        screenshots: bool,
        snapshots: bool,
        discard: Cancellation,
    },
    Stop {
        id: String,
    },
}

impl TraceControl {
    pub(in crate::browser) fn action(&self) -> &'static str {
        match self {
            Self::Start { .. } => "trace_start",
            Self::Stop { .. } => "trace_stop",
        }
    }

    pub(in crate::browser) fn validate(&self) -> Result<()> {
        let id = match self {
            Self::Start { id, discard, .. } => {
                ensure!(!discard.is_cancelled(), INVALID);
                id
            }
            Self::Stop { id } => id,
        };
        ensure!(
            id.len() == 48 && id.bytes().all(|b| b.is_ascii_hexdigit()),
            INVALID
        );
        Ok(())
    }
}

pub struct TraceArchive {
    chat: String,
    run: String,
    id: String,
    file: File,
    size: u64,
    sha256: String,
}

impl TraceArchive {
    fn checked(mut file: File, chat: String, run: String, id: String) -> Result<Self> {
        let size = file.metadata()?.len();
        ensure!((4..=MAX_BYTES).contains(&size), INVALID);
        let mut signature = [0u8; 4];
        file.read_exact(&mut signature)?;
        ensure!(&signature == b"PK\x03\x04", INVALID);
        let mut hash = Sha256::new();
        hash.update(signature);
        ensure!(std::io::copy(&mut file, &mut hash)? + 4 == size, INVALID);
        file.rewind()?;
        Ok(Self {
            chat,
            run,
            id,
            file,
            size,
            sha256: format!("{:x}", hash.finalize()),
        })
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    pub fn digest(&self) -> &str {
        &self.sha256
    }

    pub fn publish(self, store: &ArtifactStore, chat: &str, run: &str, id: &str) -> Result<String> {
        ensure!(
            chat == self.chat && run == self.run && id == self.id,
            INVALID
        );
        store.put_checked_file(
            self.file,
            "application/zip",
            "browser_trace",
            chat,
            MAX_BYTES,
            Some((&self.sha256, self.size)),
        )
    }
}

#[derive(Clone)]
pub(in crate::browser) struct Signal {
    discard: Cancellation,
    expires: Instant,
}

impl Signal {
    pub(in crate::browser) async fn expired(current: Option<Self>) {
        let Some(signal) = current else {
            return std::future::pending().await;
        };
        tokio::select! {
            _ = signal.discard.cancelled() => (),
            _ = tokio::time::sleep_until(signal.expires) => (),
        }
    }

    fn live(&self) -> bool {
        !self.discard.is_cancelled() && Instant::now() < self.expires
    }
}

struct Active {
    run: String,
    id: String,
    signal: Signal,
}

#[derive(Default)]
pub(super) struct Tracing {
    channel: Option<(String, String)>,
    active: Option<Active>,
    path: Option<TempDir>,
}

impl Wire {
    pub(in crate::browser) fn trace_directory(&mut self) -> Result<Value> {
        ensure!(self.managed && self.tracing.path.is_none(), INVALID);
        let mut builder = tempfile::Builder::new();
        builder.prefix("variant1-browser-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(std::fs::Permissions::from_mode(0o700));
        }
        let dir = builder.tempdir()?;
        let value = Value::from(dir.path().to_str().context(INVALID)?);
        self.tracing.path = Some(dir);
        Ok(value)
    }

    pub(super) fn track_trace(&mut self, params: &Value) -> Result<()> {
        if self.tracing.path.is_some() && params["type"] == "BrowserContext" {
            let context = guid(params)?;
            let channel = guid(&params["initializer"]["tracing"])?;
            ensure!(
                self.tracing.channel.replace((context, channel)).is_none(),
                INVALID
            );
        }
        Ok(())
    }

    pub(in crate::browser) fn trace_signal(&self) -> Option<Signal> {
        self.tracing.active.as_ref().map(|t| t.signal.clone())
    }

    fn tracing_id(&self) -> Result<String> {
        let (context, tracing) = self.tracing.channel.as_ref().context(INVALID)?;
        ensure!(
            self.managed && context == &self.events.context && self.tracing.path.is_some(),
            INVALID
        );
        Ok(tracing.clone())
    }

    pub(in crate::browser) fn permits_trace(
        &self,
        command: &Value,
        control: Option<&TraceControl>,
        agent: bool,
    ) -> bool {
        match (&self.tracing.active, control) {
            (None, None) => true,
            (None, Some(TraceControl::Start { discard, .. })) => {
                agent
                    && self.tracing_id().is_ok()
                    && !self.assigned.is_empty()
                    && !discard.is_cancelled()
            }
            (Some(active), Some(TraceControl::Stop { id })) => {
                agent && active.signal.live() && id == &active.id && command["run_id"] == active.run
            }
            (Some(active), None) => {
                active.signal.live()
                    && command["run_id"] == active.run
                    && (agent || command["action"] == "cleanup_run")
            }
            _ => false,
        }
    }

    pub(super) fn user_step(&self, method: &str) -> bool {
        self.tracing.active.is_some()
            && matches!(
                method,
                "goto"
                    | "reload"
                    | "goBack"
                    | "goForward"
                    | "click"
                    | "fill"
                    | "press"
                    | "hover"
                    | "selectOption"
                    | "setViewportSize"
                    | "waitForSelector"
                    | "screenshot"
            )
    }

    async fn end_trace(&mut self, archive: bool) -> Result<Option<File>> {
        let tracing = self.tracing_id()?;
        let mode = if archive { "archive" } else { "discard" };
        let stopped = self
            .call(&tracing, "tracingStopChunk", json!({"mode":mode}))
            .await?;
        self.call(&tracing, "tracingStop", json!({})).await?;
        let file = if archive {
            let id = guid(&stopped["artifact"])?;
            let mut budget = MAX_BYTES;
            self.take_file(&id, &mut budget).await?
        } else {
            None
        };
        let path = self.tracing.path.take().context(INVALID)?;
        tokio::task::spawn_blocking(move || path.close()).await??;
        self.tracing.channel = None;
        self.tracing.active = None;
        Ok(file)
    }

    pub(in crate::browser) async fn discard_trace(&mut self) -> Result<()> {
        if self.tracing.active.is_some() {
            self.end_trace(false).await?;
        }
        Ok(())
    }

    pub(in crate::browser) async fn trace_action(
        &mut self,
        command: &Value,
        control: TraceControl,
    ) -> Result<Option<TraceArchive>> {
        ensure!(self.permits_trace(command, Some(&control), true), INVALID);
        let run = field(command, "run_id").to_owned();
        match control {
            TraceControl::Start {
                id,
                screenshots,
                snapshots,
                discard,
            } => {
                let tracing = self.tracing_id()?;
                let expires = Instant::now() + Duration::from_secs(120);
                self.call(
                    &tracing,
                    "tracingStart",
                    json!({"screenshots":screenshots,"snapshots":snapshots}),
                )
                .await?;
                self.call(
                    &tracing,
                    "tracingStartChunk",
                    json!({"title":"Browser trace"}),
                )
                .await?;
                self.tracing.active = Some(Active {
                    id,
                    run,
                    signal: Signal { discard, expires },
                });
                Ok(None)
            }
            TraceControl::Stop { id } => {
                let chat = field(command, "owner_chat_id").to_owned();
                let file = self.end_trace(true).await?.context(INVALID)?;
                let archive =
                    tokio::task::spawn_blocking(move || TraceArchive::checked(file, chat, run, id))
                        .await??;
                Ok(Some(archive))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn zip_file() -> Result<File> {
        let mut file = tempfile::tempfile()?;
        file.write_all(b"PK\x03\x04fixture")?;
        file.rewind()?;
        Ok(file)
    }

    #[test]
    fn archive_identity_and_content_must_match_before_a_grant_exists() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = ArtifactStore::open(dir.path().join("store"))?;
        let archive =
            || TraceArchive::checked(zip_file()?, "chat".into(), "run".into(), "id".into());
        for (chat, run, id) in [
            ("other", "run", "id"),
            ("chat", "other", "id"),
            ("chat", "run", "other"),
        ] {
            assert!(archive()?.publish(&store, chat, run, id).is_err());
        }
        let mut replaced = archive()?;
        replaced.file.write_all(b"other")?;
        replaced.file.rewind()?;
        assert!(replaced.publish(&store, "chat", "run", "id").is_err());
        let reference = archive()?.publish(&store, "chat", "run", "id")?;
        assert_eq!(
            store.read_bytes_scoped(&reference, "chat")?,
            b"PK\x03\x04fixture"
        );
        assert!(store.read_bytes_scoped(&reference, "other").is_err());
        Ok(())
    }
}
