use super::catalog::{self, Catalog};
use super::review::Review;
use anyhow::{bail, ensure, Context, Result};
use reqwest::{header, redirect, Client, Response, Url};
use serde_json::Value;
use std::time::Duration;
use zeroize::Zeroizing;

const HUB: &str = "https://huggingface.co/";
const MAX_METADATA: usize = 8 << 20;

pub(super) struct Hub {
    base: Url,
    client: Client,
    auth: Option<header::HeaderValue>,
    pub(super) review: Option<Review>,
}

fn download_origin(url: &Url) -> bool {
    if url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return false;
    }
    let name = url.host_str().unwrap_or_default();
    matches!(name, "huggingface.co" | "hf.co")
        || name.ends_with(".hf.co")
        || name.ends_with(".huggingface.co")
}

impl Hub {
    pub(super) fn new(token: Option<String>) -> Result<Self> {
        let client = Client::builder()
            .no_proxy()
            .retry(reqwest::retry::never())
            .redirect(redirect::Policy::none())
            .connect_timeout(Duration::from_secs(15))
            .read_timeout(Duration::from_secs(60))
            .build()?;
        let auth = token
            .map(Zeroizing::new)
            .filter(|s| !s.is_empty())
            .map(|s| {
                let bearer = Zeroizing::new(format!("Bearer {}", s.as_str()));
                let mut value = header::HeaderValue::from_str(&bearer)?;
                value.set_sensitive(true);
                Ok::<_, anyhow::Error>(value)
            })
            .transpose()?;
        Ok(Self {
            base: Url::parse(HUB)?,
            client,
            auth,
            review: None,
        })
    }

    #[cfg(test)]
    pub(super) fn fixture(mut self, address: std::net::SocketAddr) -> Self {
        assert!(address.ip().is_loopback());
        self.base = Url::parse(&format!("http://{address}/")).unwrap();
        self
    }

    fn get(&self, url: Url) -> reqwest::RequestBuilder {
        let same = url.origin() == self.base.origin();
        let request = self.client.get(url);
        match &self.auth {
            Some(value) if same => request.header(header::AUTHORIZATION, value.clone()),
            _ => request,
        }
    }

    pub(super) async fn request(
        &self,
        url: Url,
        catalog: bool,
        original: bool,
    ) -> Result<reqwest::RequestBuilder> {
        let Some(review) = &self.review else {
            return Ok(self.get(url));
        };
        if catalog {
            review.check().await?;
        }
        let mut request = self.client.get(url.clone());
        if let Some(resolve) = review
            .lookup
            .as_ref()
            .filter(|_| original && url.origin() == self.base.origin())
        {
            let resolve = resolve.clone();
            let secret = tokio::task::spawn_blocking(move || {
                let token = Zeroizing::new(resolve()?);
                ensure!(!token.trim().is_empty(), "empty model credential");
                Ok::<_, anyhow::Error>(token)
            })
            .await??;
            let bearer = Zeroizing::new(format!("Bearer {}", secret.as_str()));
            let mut header = header::HeaderValue::from_str(&bearer)?;
            header.set_sensitive(true);
            request = request.header(header::AUTHORIZATION, header);
        }
        Ok(request)
    }

    async fn json(&self, url: Url) -> Result<Value> {
        ensure!(url.origin() == self.base.origin(), "invalid catalog origin");
        let mut response = self
            .request(url, true, true)
            .await?
            .timeout(Duration::from_secs(20))
            .send()
            .await
            .map_err(|_| anyhow::anyhow!("catalog unavailable"))?;
        ensure!(
            response.status() == reqwest::StatusCode::OK,
            "catalog rejected"
        );
        let mut data = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| anyhow::anyhow!("catalog interrupted"))?
        {
            ensure!(
                chunk.len() <= MAX_METADATA - data.len(),
                "catalog size limit"
            );
            data.extend_from_slice(&chunk);
        }
        variant1_kernel_supervisor::bridge::parse_payload(&data)
            .map_err(|_| anyhow::anyhow!("invalid catalog response"))
    }

    pub(super) async fn search(&self, query: &str, limit: usize) -> Result<Value> {
        let limit = limit.clamp(1, 50);
        let mut url = self.base.join("api/models")?;
        url.query_pairs_mut()
            .append_pair(
                "search",
                &query.trim().chars().take(200).collect::<String>(),
            )
            .append_pair("filter", "gguf")
            .append_pair("sort", "downloads")
            .append_pair("direction", "-1")
            .append_pair("limit", &limit.to_string());
        catalog::search(&self.json(url).await?, limit)
    }

    pub(super) async fn files(&self, repo: &str, revision: &str) -> Result<Catalog> {
        let (owner, name) = catalog::repo_id(repo)?;
        catalog::revision(revision)?;
        let mut url = self.base.join("api/models")?;
        url.path_segments_mut()
            .unwrap()
            .extend([owner, name, "revision", revision]);
        url.query_pairs_mut().append_pair("blobs", "true");
        Catalog::parse(repo, revision, &self.json(url).await?)
    }

    pub(super) async fn fetch(&self, repo: &str, revision: &str, path: &str) -> Result<Response> {
        let (owner, name) = catalog::repo_id(repo)?;
        ensure!(
            revision.len() == 40 && revision.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid commit"
        );
        catalog::gguf(path)?;
        let mut url = self.base.clone();
        url.path_segments_mut()
            .unwrap()
            .extend([owner, name, "resolve", revision])
            .extend(path.split('/'));
        let mut original = true;
        for _ in 0..6 {
            let response = self
                .request(url.clone(), false, original)
                .await?
                .send()
                .await
                .map_err(|_| anyhow::anyhow!("download unavailable"))?;
            match response.status().as_u16() {
                200 => return Ok(response),
                301 | 302 | 303 | 307 | 308 => {
                    let location = response
                        .headers()
                        .get(header::LOCATION)
                        .context("missing redirect")?
                        .to_str()?;
                    url = url.join(location)?;
                    original &= url.origin() == self.base.origin();
                    ensure!(
                        url.username().is_empty()
                            && url.password().is_none()
                            && url.fragment().is_none()
                            && (url.origin() == self.base.origin()
                                || (self.base.as_str() == HUB && download_origin(&url))),
                        "download origin not allowed"
                    );
                }
                _ => bail!("download rejected"),
            }
        }
        bail!("too many redirects")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downloads_keep_bearer_credentials_at_the_catalog_origin() -> Result<()> {
        let hub = Hub::new(Some("local-test".into()))?;
        let url = Url::parse("https://cdn-lfs.hf.co/fixture.gguf")?;
        assert!(download_origin(&url));
        let request = hub.get(url).build()?;
        assert!(!request.headers().contains_key(header::AUTHORIZATION));
        let own = hub.get(hub.base.clone()).build()?;
        assert!(own.headers()[header::AUTHORIZATION].is_sensitive());
        for address in [
            "https://hf.co.example/file",
            "http://huggingface.co/file",
            "https://user@cdn.hf.co/file",
            "https://cdn.hf.co:9000/file",
            "https://not-hf.co/file",
        ] {
            assert!(!download_origin(&Url::parse(address)?));
        }
        Ok(())
    }
}
