use super::{request, Link, STOPPING};
use crate::gateway::{
    ingress,
    media::{Destination, LIMIT, MAX_BYTES},
    text,
};
use anyhow::{ensure, Context, Result};
use reqwest::{header::CONTENT_TYPE, StatusCode, Url};
use serde_json::{json, Value};
use std::sync::atomic::Ordering;
use zeroize::Zeroizing;

pub(super) struct Source {
    id: String,
    url: Option<Url>,
    name: String,
    mime: String,
    size: Option<u64>,
}

fn mime(raw: &str) -> String {
    let value = raw.split(';').next().unwrap_or_default().trim();
    if value.len() <= 128
        && value.contains('/')
        && value
            .bytes()
            .all(|v| v.is_ascii_alphanumeric() || b"./_+-".contains(&v))
    {
        value.to_ascii_lowercase()
    } else {
        String::new()
    }
}

fn size(data: &Value, key: &str) -> Option<Option<u64>> {
    match data.get(key) {
        None => Some(None),
        Some(value) => Some(Some(value.as_u64()?)),
    }
}

pub(super) fn telegram(m: &Value) -> Option<Vec<Source>> {
    let mut rows = vec![];
    for (key, extension) in [
        ("photo", ".jpg"),
        ("document", ""),
        ("audio", ".mp3"),
        ("video", ".mp4"),
        ("animation", ".mp4"),
        ("voice", ".ogg"),
        ("video_note", ".mp4"),
        ("sticker", ""),
    ] {
        let Some(item) = m.get(key) else { continue };
        let item = if key == "photo" {
            item.as_array()?.last()?
        } else {
            item
        };
        let id = text(item, "file_id");
        if id.is_empty()
            || id.len() > 512
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_=".contains(&b))
        {
            return None;
        }
        let mut name = text(item, "file_name").to_owned();
        if name.is_empty() {
            name = format!("{key}-{}{extension}", rows.len() + 1);
        }
        if name.len() > 4096 {
            return None;
        }
        let mut media = mime(text(item, "mime_type"));
        if media.is_empty() && key == "photo" {
            media = "image/jpeg".into();
        }
        rows.push(Source {
            id: id.into(),
            name,
            mime: media,
            url: None,
            size: size(item, "file_size")?,
        });
    }
    Some(rows)
}

fn cdn(raw: &str, channel: &str, id: &str) -> Option<Url> {
    if raw.len() > 8192 || raw.bytes().any(|b| b.is_ascii_control() || b == b'\\') {
        return None;
    }
    let url = Url::parse(raw).ok()?;
    if url.scheme() != "https"
        || !matches!(
            url.host_str(),
            Some("cdn.discordapp.com" | "media.discordapp.net")
        )
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    let mut path = url.path_segments()?;
    if !matches!(path.next(), Some("attachments" | "ephemeral-attachments"))
        || path.next() != Some(channel)
        || path.next() != Some(id)
        || path.next()?.is_empty()
        || path.next().is_some()
    {
        return None;
    }
    Some(url)
}

pub(super) fn discord(m: &Value) -> Option<Vec<Source>> {
    let Some(raw) = m.get("attachments") else {
        return Some(vec![]);
    };
    let items = raw.as_array()?;
    if items.len() > LIMIT {
        return None;
    }
    items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let id = super::discord::snowflake(text(item, "id")).ok()?;
            let url = cdn(text(item, "url"), text(m, "channel_id"), id)?;
            let mut name = text(item, "filename").to_owned();
            if name.is_empty() {
                name = format!("attachment-{}", index + 1);
            }
            if name.len() > 4096 {
                return None;
            }
            Some(Source {
                id: id.to_owned(),
                url: Some(url),
                name,
                mime: mime(text(item, "content_type")),
                size: size(item, "size")?,
            })
        })
        .collect()
}

fn valid_size(size: Option<u64>) -> bool {
    size.is_none_or(|v| (1..=MAX_BYTES as u64).contains(&v))
}

fn accepted(code: StatusCode) -> Result<bool> {
    ensure!(
        !code.is_server_error() && code != StatusCode::TOO_MANY_REQUESTS,
        "temporary media failure"
    );
    Ok(code == StatusCode::OK)
}

fn telegram_path(path: &str) -> bool {
    path.len() <= 1024
        && path.split('/').all(|s| {
            !s.is_empty()
                && !matches!(s, "." | "..")
                && s.bytes()
                    .all(|v| v.is_ascii_alphanumeric() || b"._-".contains(&v))
        })
}

enum Download {
    Received(String, Vec<u8>),
    Omitted,
    Retired,
}

struct Incoming<'a> {
    link: &'a Link,
    raw: Value,
    cursor: Option<i64>,
    sources: Vec<Value>,
}

impl Incoming<'_> {
    async fn permitted(&self) -> Result<Option<Destination>> {
        let raw = self.raw.clone();
        let cursor = self.cursor;
        let sources = self.sources.clone();
        let binding = self.link.transport.binding.clone();
        self.link
            .transport
            .run(move |state, adapter| {
                ensure!(
                    binding.health.phase.load(Ordering::SeqCst) != STOPPING,
                    "adapter stopped"
                );
                ingress::preflight(state, adapter, &raw, cursor, &sources)
            })
            .await
    }

    async fn fetch(&self, source: &Source) -> Result<Download> {
        if !valid_size(source.size) {
            return Ok(Download::Omitted);
        }
        let link = self.link;
        let mut expected = source.size;
        let url = if let Some(cdn) = &source.url {
            ensure!(!link.telegram(), "wrong attachment provider");
            let base = link
                .endpoints
                .http(cdn.origin().ascii_serialization().as_str());
            Zeroizing::new(format!(
                "{base}{}{}",
                cdn.path(),
                cdn.query().map(|q| format!("?{q}")).unwrap_or_default()
            ))
        } else {
            ensure!(link.telegram(), "wrong attachment provider");
            let (status, data) = request(
                link.client
                    .get(super::telegram::url(link, "getFile").as_str())
                    .query(&[("file_id", source.id.as_str())]),
            )
            .await?;
            let item = &data["result"];
            let path = text(item, "file_path");
            if !accepted(status)?
                || data["ok"] != true
                || !telegram_path(path)
                || item.get("file_id").is_some_and(|value| *value != source.id)
            {
                return Ok(Download::Omitted);
            }
            if let Some(size) = item.get("file_size") {
                let Some(size) = size.as_u64() else {
                    return Ok(Download::Omitted);
                };
                if !valid_size(Some(size)) || expected.is_some_and(|n| n != size) {
                    return Ok(Download::Omitted);
                }
                expected = Some(size);
            }
            if self.permitted().await?.is_none() {
                return Ok(Download::Retired);
            }
            Zeroizing::new(format!(
                "{}/file/bot{}/{path}",
                link.endpoints.http("https://api.telegram.org"),
                link.credential.as_str()
            ))
        };
        let mut response = link
            .client
            .get(url.as_str())
            .send()
            .await
            .ok()
            .context("attachment request unavailable")?;
        if !accepted(response.status())? || !valid_size(response.content_length()) {
            return Ok(Download::Omitted);
        }
        let media = if source.mime.is_empty() {
            let kind = mime(
                response
                    .headers()
                    .get(CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or_default(),
            );
            if kind.is_empty() {
                "application/octet-stream".into()
            } else {
                kind
            }
        } else {
            source.mime.clone()
        };
        let mut raw = vec![];
        while let Some(chunk) = response
            .chunk()
            .await
            .ok()
            .context("attachment interrupted")?
        {
            if raw.len() + chunk.len() > MAX_BYTES
                || expected.is_some_and(|n| raw.len() + chunk.len() > n as usize)
            {
                return Ok(Download::Omitted);
            }
            raw.extend_from_slice(&chunk);
        }
        if raw.is_empty() || expected.is_some_and(|n| n != raw.len() as u64) {
            return Ok(Download::Omitted);
        }
        Ok(Download::Received(media, raw))
    }
}

pub(super) async fn receive(
    link: &Link,
    (raw, files): (Value, Vec<Source>),
    cursor: Option<i64>,
) -> Result<()> {
    if files.is_empty() {
        link.transport
            .receive_with_cursor(&*link.proof, &raw, cursor)
            .await?;
        return Ok(());
    }
    link.transport.authenticate(&*link.proof)?;
    ensure!(files.len() <= LIMIT, "too many attachments");
    let incoming = Incoming {
        link,
        raw,
        cursor,
        sources: files.iter().map(|f|json!({"source_id":f.id,"name":crate::gateway::media::safe_name(&f.name),"mime":f.mime,"size":f.size})).collect(),
    };
    let mut staged = vec![];
    let mut omitted = false;
    for item in files {
        if incoming.permitted().await?.is_none() {
            return Ok(());
        }
        let (mime, bytes) = match incoming.fetch(&item).await? {
            Download::Retired => return Ok(()),
            Download::Omitted => {
                omitted = true;
                continue;
            }
            Download::Received(mime, bytes) => (mime, bytes),
        };
        let Some(dest) = incoming.permitted().await? else {
            return Ok(());
        };
        staged.push(
            tokio::task::spawn_blocking(move || dest.stage(&bytes, &item.name, &mime, &item.id))
                .await??,
        );
    }
    let binding = link.transport.binding.clone();
    link.transport
        .run(move |state, adapter| {
            ensure!(
                binding.health.phase.load(Ordering::SeqCst) != STOPPING,
                "adapter stopped"
            );
            ingress::receive_media(
                state,
                adapter,
                &incoming.raw,
                cursor,
                staged,
                omitted.then_some(incoming.sources.as_slice()),
            )
        })
        .await
}
