use super::*;
use reqwest::{header, RequestBuilder, Response};

const MAX_BYTES: usize = 2_000_000;
const MAX_REDIRECTS: usize = 5;

pub(super) fn valid_url(raw: &str) -> Option<Url> {
    if raw.len() > 16_384
        || raw
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '\\')
    {
        return None;
    }
    let (_, authority) = raw.split_once("://")?;
    let authority = authority.split(['/', '?', '#']).next()?;
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let url = Url::parse(raw).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    if url.query_pairs().any(|(key, _)| {
        let key = key.to_ascii_lowercase().replace('-', "_");
        matches!(
            key.as_str(),
            "authorization"
                | "auth"
                | "key"
                | "api_key"
                | "apikey"
                | "token"
                | "access_token"
                | "refresh_token"
                | "secret"
                | "secret_key"
                | "password"
                | "passwd"
                | "credential"
                | "signature"
                | "sig"
                | "x_amz_signature"
                | "x_amz_credential"
                | "x_goog_signature"
                | "session_token"
                | "session_id"
        )
    }) {
        return None;
    }
    Some(url)
}

pub(super) struct Failure {
    pub kind: &'static str,
    pub message: String,
    pub retryable: bool,
}

impl Failure {
    pub fn new(kind: &'static str, message: impl Into<String>, retryable: bool) -> Self {
        Self {
            kind,
            message: message.into(),
            retryable,
        }
    }
    fn transport(err: reqwest::Error) -> Self {
        if err.is_timeout() {
            Self::new("timeout", "request timed out", true)
        } else {
            Self::new(
                "transport_error",
                "request failed",
                err.is_connect() || err.is_body() || err.is_request(),
            )
        }
    }
    fn status(status: u16) -> Self {
        let kind = if status == 429 {
            "rate_limited"
        } else {
            "http_error"
        };
        Self::new(
            kind,
            format!("HTTP {status}"),
            matches!(status, 429 | 500 | 502 | 503 | 504),
        )
    }
}

fn media(response: &Response) -> String {
    response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_ascii_lowercase()
}

async fn read(mut response: Response, truncate: bool) -> Result<String, Failure> {
    let content_type = media(&response);
    let encoding = content_type
        .split(';')
        .skip(1)
        .find_map(|field| {
            let (key, value) = field.trim().split_once('=')?;
            if key != "charset" {
                return None;
            }
            encoding_rs::Encoding::for_label(value.trim().trim_matches('"').as_bytes())
        })
        .unwrap_or(encoding_rs::UTF_8);
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(Failure::transport)? {
        let left = MAX_BYTES - bytes.len();
        if chunk.len() > left && !truncate {
            return Err(Failure::new(
                "invalid_response",
                "response exceeds web search size limit",
                false,
            ));
        }
        bytes.extend_from_slice(&chunk[..chunk.len().min(left)]);
        if truncate && bytes.len() == MAX_BYTES {
            break;
        }
    }
    Ok(encoding.decode(&bytes).0.into_owned())
}

pub(super) async fn body(request: RequestBuilder) -> Result<String, Failure> {
    let response = request
        .header(header::ACCEPT_LANGUAGE, "en-US,en;q=0.9")
        .header(header::ACCEPT_ENCODING, "identity")
        .send()
        .await
        .map_err(Failure::transport)?;
    let status = response.status().as_u16();
    if status != 200 {
        return Err(Failure::status(status));
    }
    read(response, false).await
}

impl WebSearch {
    pub(super) async fn fetch_page(&self, url: Url) -> Result<String> {
        for attempt in 0..3u32 {
            match self.fetch_once(url.clone()).await {
                Ok(page) => return Ok(page),
                Err(failure) if failure.retryable && attempt < 2 => {
                    tokio::time::sleep(Duration::from_millis(350 << attempt)).await;
                }
                Err(failure) => bail!("fetch failed ({})", failure.message),
            }
        }
        bail!("fetch failed")
    }

    async fn fetch_once(&self, mut url: Url) -> Result<String, Failure> {
        let mut redirects = vec![url.to_string()];
        for _ in 0..=MAX_REDIRECTS {
            let response = self
                .client
                .get(url.clone())
                .header(
                    header::ACCEPT,
                    "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
                )
                .header(header::ACCEPT_LANGUAGE, "en-US,en;q=0.9")
                .header(header::ACCEPT_ENCODING, "identity")
                .send()
                .await
                .map_err(Failure::transport)?;
            let status = response.status();
            if status.is_redirection() {
                let target = response
                    .headers()
                    .get(header::LOCATION)
                    .and_then(|s| s.to_str().ok())
                    .and_then(|s| url.join(s).ok())
                    .and_then(|u| valid_url(u.as_str()))
                    .filter(|u| u.origin() == url.origin())
                    .ok_or_else(|| {
                        Failure::new("redirect", "missing or disallowed redirect target", false)
                    })?;
                if redirects.iter().any(|previous| previous == target.as_str()) {
                    return Err(Failure::new("redirect", "redirect loop", false));
                }
                redirects.push(target.to_string());
                url = target;
                continue;
            }
            if status.as_u16() != 200 {
                return Err(Failure::status(status.as_u16()));
            }
            let media = media(&response);
            let mime = media.split(';').next().unwrap_or_default().trim();
            let html = mime.is_empty() || mime.contains("html") || mime.contains("xml");
            let mut text = if html || mime.starts_with("text/") || mime.contains("json") {
                let text = read(response, true).await?;
                if html {
                    tokio::task::spawn_blocking(move || parse::readable(&text))
                        .await
                        .map_err(|_| Failure::new("invalid_response", "unreadable HTML", false))?
                } else {
                    text
                }
            } else {
                format!("(skipped non-text content: {})", clip(mime, 120))
            };
            if let Some((end, _)) = text.char_indices().nth(8000) {
                text.truncate(end);
                text.push_str("\n…(truncated)");
            }
            if text.trim().is_empty() {
                text="(empty body from static fetch; use browser.navigate for a JS-rendered or authenticated page)".into();
            }
            let chain = if redirects.len() > 1 {
                format!("\nRedirect chain: {}", redirects.join(" -> "))
            } else {
                String::new()
            };
            return Ok(format!("Content of {url}:{chain}\n{text}"));
        }
        Err(Failure::new("redirect", "too many redirects", false))
    }
}
