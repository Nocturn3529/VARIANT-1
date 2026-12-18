use super::{release::Asset, tag, Progress};
use anyhow::{ensure, Context, Result};
use reqwest::{Client, Response, Url};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use variant1_runtime::artifacts::files::{Directory, Stage};

fn allowed(url: &Url) -> bool {
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && url.fragment().is_none()
        && matches!(
            url.host_str(),
            Some("release-assets.githubusercontent.com" | "objects.githubusercontent.com")
        )
}

async fn request(asset: &Asset) -> Result<Response> {
    let client = Client::builder()
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(Duration::from_secs(12))
        .read_timeout(Duration::from_secs(60))
        .user_agent("Variant1-runtime-installer")
        .build()?;
    let mut url = Url::parse(&format!(
        "https://github.com/ggml-org/llama.cpp/releases/download/{}/{}",
        tag(),
        asset.name
    ))?;
    for _ in 0..4 {
        let reply = client
            .get(url.clone())
            .send()
            .await
            .map_err(|e| e.without_url())?;
        if reply.status().is_redirection() {
            let dest = reply
                .headers()
                .get(reqwest::header::LOCATION)
                .context("missing release location")?
                .to_str()?;
            url = url
                .join(dest)
                .map_err(|_| anyhow::anyhow!("bad release location"))?;
            ensure!(allowed(&url), "unrecognized release origin");
            continue;
        }
        ensure!(
            reply.status() == reqwest::StatusCode::OK
                && reply
                    .content_length()
                    .is_none_or(|bytes| bytes == asset.size),
            "unexpected release response"
        );
        return Ok(reply);
    }
    anyhow::bail!("too many release redirects")
}

pub(super) async fn obtain(
    dir: &Directory,
    asset: &Asset,
    base: u64,
    progress: &Progress,
    repair: bool,
) -> Result<File> {
    let alternate = format!(".verified-{}", asset.hash);
    let present = |name: &str| -> Result<bool> {
        match dir.path.join(name).symlink_metadata() {
            Ok(info) => {
                ensure!(info.is_file(), "invalid release cache entry");
                Ok(true)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e.into()),
        }
    };
    if present(&alternate)? {
        return dir.read(&alternate);
    }
    let name = if present(&asset.name)? {
        let mut source = dir.read(&asset.name)?;
        if !repair {
            return Ok(source);
        }
        let pin = asset.clone();
        let token = progress.cancel.clone();
        let verified = tokio::task::spawn_blocking(move || {
            super::verify_bytes(&mut source, &pin.hash, pin.size, &|| token.is_cancelled())
        })
        .await?;
        progress.check()?;
        if let Ok(valid) = verified {
            return Ok(valid);
        }
        &alternate
    } else {
        &asset.name
    };
    let mut stage = Stage::new(dir)?;
    let mut writer = tokio::fs::File::from_std(stage.writer().try_clone()?);
    let mut reply = request(asset).await?;
    let mut received = 0;
    let mut hash = Sha256::new();
    while let Some(chunk) = reply.chunk().await.map_err(|e| e.without_url())? {
        received += chunk.len() as u64;
        ensure!(received <= asset.size, "release exceeds its pinned size");
        hash.update(&chunk);
        writer.write_all(&chunk).await?;
        progress.report("Downloading llama.cpp", base + received)?;
    }
    ensure!(
        received == asset.size && format!("{:x}", hash.finalize()) == asset.hash,
        "incorrect release digest"
    );
    writer.flush().await?;
    writer.sync_all().await?;
    drop(writer);
    progress.check()?;
    stage.publish(dir, name.as_ref(), false)?;
    dir.read(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redirects_stay_at_release_storage_without_credentials() {
        for good in [
            "https://release-assets.githubusercontent.com/x?pin=y",
            "https://objects.githubusercontent.com/x",
        ] {
            assert!(allowed(&Url::parse(good).unwrap()));
        }
        for bad in [
            "http://objects.githubusercontent.com/",
            "https://release-assets.githubusercontent.com.invalid/",
            "https://x@release-assets.githubusercontent.com/",
            "https://objects.githubusercontent.com:444/",
            "https://127.0.0.1/",
        ] {
            assert!(!allowed(&Url::parse(bad).unwrap()));
        }
    }
}
