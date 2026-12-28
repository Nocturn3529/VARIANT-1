use super::{field, guid, page_error, PageFailure, Wire, INVALID};
use crate::artifacts::ArtifactStore;
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::{collections::HashSet, fs::File, time::Duration};
use tokio::io::{AsyncSeekExt, AsyncWriteExt};
use tokio::time::{timeout_at, Instant};

const MAX_FILES: usize = 8;
const MAX_BYTES: u64 = 256 * 1024 * 1024;
const CHUNK: usize = 512 * 1024;
const LABEL: &str = "download";

pub struct BrowserDownload {
    chat: String,
    tab: String,
    name: String,
    file: Option<File>,
}

impl BrowserDownload {
    pub fn publish(self, store: &ArtifactStore, chat: &str, tab: &str) -> Result<Value> {
        ensure!(
            !chat.is_empty() && self.chat == chat && !tab.is_empty() && self.tab == tab,
            INVALID
        );
        let mut value = json!({"suggested_filename":self.name,"state":"failed","bytes":0,
            "artifact_ref":Value::Null,"sha256":Value::Null});
        if let Some(file) = self.file {
            let bytes = file.metadata()?.len();
            let reference = store.put_open_file(
                file,
                "application/octet-stream",
                "browser_download",
                chat,
                MAX_BYTES,
            )?;
            value["state"] = "completed".into();
            value["bytes"] = bytes.into();
            value["sha256"] = reference
                .strip_prefix("artifact://sha256/")
                .context(INVALID)?
                .into();
            value["artifact_ref"] = reference.into();
        }
        Ok(value)
    }
}

struct Pending {
    guid: String,
    name: String,
}

#[derive(Default)]
pub(super) struct Downloads {
    enabled: bool,
    collect: bool,
    bound: Option<(String, u64)>,
    available: HashSet<String>,
    queue: Vec<Pending>,
    output: Vec<BrowserDownload>,
}

fn filename(raw: &str) -> String {
    let hidden = |ch: char| {
        ch.is_control()
            || matches!(ch,
                '\u{061C}' | '\u{200B}'..='\u{200F}' | '\u{2028}'..='\u{202E}'
                | '\u{2060}'..='\u{206F}' | '\u{FEFF}')
    };
    if raw.trim() != raw
        || raw.is_empty()
        || raw.len() > 240
        || raw.starts_with('.')
        || raw.ends_with('.')
        || raw.contains(['/', '\\', ':', '<', '>', '"', '|', '?', '*'])
        || raw.chars().any(hidden)
    {
        return LABEL.into();
    }
    raw.to_owned()
}

impl Wire {
    pub fn collect_downloads(&mut self, requested: bool) {
        self.downloads.enabled = self.managed && requested;
    }

    pub fn downloads_enabled(&self) -> bool {
        self.downloads.enabled
    }

    pub fn prepare_downloads(&mut self, requested: bool) {
        let d = &mut self.downloads;
        d.collect = requested && d.enabled;
        d.bound = None;
    }

    pub fn take_downloads(&mut self, chat: &str, tab: &str) -> Vec<BrowserDownload> {
        self.downloads.bound = None;
        for file in &mut self.downloads.output {
            file.chat = chat.into();
            file.tab = tab.into();
        }
        std::mem::take(&mut self.downloads.output)
    }

    pub(in crate::browser) fn recover_page(&mut self, page: &str) -> Result<()> {
        ensure!(
            self.managed
                && self.live()
                && self.events.contexts.contains(&self.events.context)
                && self
                    .page(page)
                    .is_none_or(|p| self.owns_document(page, p.epoch))
                && self.downloads.queue.is_empty()
                && self.downloads.output.is_empty(),
            INVALID
        );
        self.downloads.bound = None;
        Ok(())
    }

    pub(super) fn track_artifact(&mut self, sender: &str, params: &Value) -> Result<()> {
        if self.downloads.enabled && sender == self.events.context && params["type"] == "Artifact" {
            ensure!(
                self.downloads.available.len() < 64
                    && self.downloads.available.insert(guid(params)?),
                INVALID
            );
        }
        Ok(())
    }

    pub(super) fn forget_artifact(&mut self, id: &str) {
        self.downloads.available.remove(id);
    }

    pub(super) fn begin_downloads(&mut self, page: &str, epoch: u64) {
        if self.downloads.collect && self.owns_document(page, epoch) {
            self.downloads.bound = Some((page.into(), epoch));
        }
    }

    pub(super) async fn download(&mut self, sender: &str, params: &Value) -> Result<()> {
        let artifact = guid(&params["artifact"])?;
        ensure!(self.downloads.available.remove(&artifact), INVALID);
        if self
            .downloads
            .bound
            .as_ref()
            .is_some_and(|(page, epoch)| page == sender && self.owns_document(sender, *epoch))
        {
            ensure!(self.downloads.queue.len() < MAX_FILES, INVALID);
            self.downloads.queue.push(Pending {
                guid: artifact,
                name: filename(field(params, "suggestedFilename")),
            });
        } else {
            self.dispatch(&artifact, "cancel", json!({})).await?;
            self.dispatch(&artifact, "delete", json!({})).await?;
        }
        Ok(())
    }

    async fn read_stream(&mut self, stream: &str, remaining: &mut u64) -> Result<Option<File>> {
        let mut file = tokio::fs::File::from_std(tempfile::tempfile()?);
        loop {
            let response = self.call(stream, "read", json!({"size":CHUNK})).await?;
            let data = response["binary"]
                .as_str()
                .filter(|s| s.len() <= CHUNK.div_ceil(3) * 4)
                .context(INVALID)?;
            if data.is_empty() {
                file.flush().await?;
                file.rewind().await?;
                return Ok(Some(file.into_std().await));
            }
            let data = STANDARD.decode(data)?;
            ensure!(!data.is_empty() && data.len() <= CHUNK, INVALID);
            let Some(left) = remaining.checked_sub(data.len() as u64) else {
                *remaining = 0;
                return Ok(None);
            };
            *remaining = left;
            file.write_all(&data).await?;
        }
    }

    pub(in crate::browser) async fn take_file(
        &mut self,
        artifact: &str,
        remaining: &mut u64,
    ) -> Result<Option<File>> {
        let reply = self.reply(artifact, "saveAsStream", json!({})).await?;
        let file = if reply.get("error").is_none() {
            let stream = guid(&reply["result"]["stream"])?;
            let file = self.read_stream(&stream, remaining).await;
            self.call(&stream, "close", json!({})).await?;
            file?
        } else {
            None
        };
        self.call(artifact, "delete", json!({})).await?;
        Ok(file)
    }

    pub(super) async fn finish_downloads(&mut self, wait: Duration) -> Result<bool> {
        let Some((page, epoch)) = self.downloads.bound.clone() else {
            return Ok(false);
        };
        let until = Instant::now() + wait;
        while self.downloads.queue.is_empty()
            && self.owns_document(&page, epoch)
            && Instant::now() < until
        {
            let Ok(msg) = timeout_at(until, self.driver.recv()).await else {
                break;
            };
            self.event(msg?).await?;
        }
        self.downloads.bound = None;
        let queue = std::mem::take(&mut self.downloads.queue);
        let mut remaining = MAX_BYTES;
        for file in queue {
            let data = self.take_file(&file.guid, &mut remaining).await?;
            self.downloads.output.push(BrowserDownload {
                chat: String::new(),
                tab: String::new(),
                name: file.name,
                file: data,
            });
        }
        Ok(!self.downloads.output.is_empty())
    }

    pub async fn navigate(&mut self, page: &str, frame: &str, params: Value) -> Result<bool> {
        let epoch = self.page(page).context(INVALID)?.epoch;
        self.begin_downloads(page, epoch);
        let reply = self.reply(frame, "goto", params).await?;
        let attachment = reply.get("error").is_some();
        if attachment {
            let message = reply
                .pointer("/error/error/message")
                .and_then(Value::as_str)
                .context(INVALID)?;
            if !message.lines().next().is_some_and(|line| {
                line == "Download is starting" || line.starts_with("Download is starting at ")
            }) {
                ensure!(self.managed && page_error(&reply), INVALID);
                anyhow::bail!(PageFailure::Unconfirmed);
            }
        }
        let delay = if attachment {
            Duration::from_secs(1)
        } else {
            Duration::ZERO
        };
        let downloaded = self.finish_downloads(delay).await?;
        ensure!(
            !attachment || downloaded && self.owns_document(page, epoch),
            INVALID
        );
        Ok(attachment)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn suggested_names_are_only_display_labels() {
        for value in [
            "",
            ".",
            "..",
            "../name",
            "C:\\temp\\name",
            "/private/file",
            "a\u{202e}b.exe",
            "a:b",
            "a\nb",
            "xy.",
        ] {
            assert_eq!(filename(value), LABEL);
        }
        assert_eq!(filename("café 請求.pdf"), "café 請求.pdf");
    }
}
