use super::receipt::{valid_id, State};
use super::{CloudLease, CredentialLookup};
use crate::bridge::Cancellation;
use anyhow::{bail, ensure, Context, Result};
use hmac::{Hmac, Mac};
use reqwest::{header::HeaderValue, Method, StatusCode, Url};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::Sha256;

const CREDENTIAL: &str = "Connect the cloud browser credential in Tools & Keys.";
const TRANSPORT: &str = "Cloud browser API did not return a complete response.";
const MAX_RESPONSE: usize = 1_048_576;
const BAD_ENDPOINT: &str =
    "Cloud browser returned an unconfirmed CDP destination. This connection is unavailable.";
pub(super) const UNCONFIRMED: &str = "Cloud browser session ownership or status is unconfirmed. Check the provider's sessions and original credentials.";

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub(super) enum Provider {
    Browserbase,
    BrowserUse,
    Firecrawl,
}

impl Provider {
    pub(super) fn parse(provider: &str) -> Result<Self> {
        match provider {
            "browserbase" => Ok(Self::Browserbase),
            "browser-use" => Ok(Self::BrowserUse),
            "firecrawl" => Ok(Self::Firecrawl),
            _ => bail!("Choose Browserbase, Browser Use or Firecrawl."),
        }
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Browserbase => "browserbase",
            Self::BrowserUse => "browser-use",
            Self::Firecrawl => "firecrawl",
        }
    }

    fn origin(self) -> &'static str {
        match self {
            Self::Browserbase => "https://api.browserbase.com",
            Self::BrowserUse => "https://api.browser-use.com",
            Self::Firecrawl => "https://api.firecrawl.dev",
        }
    }

    fn path(self) -> &'static str {
        match self {
            Self::Browserbase => "/v1/sessions",
            Self::BrowserUse => "/api/v3/browsers",
            Self::Firecrawl => "/v2/interact",
        }
    }

    fn header(self) -> &'static str {
        match self {
            Self::Browserbase => "X-BB-API-Key",
            Self::BrowserUse => "X-Browser-Use-API-Key",
            Self::Firecrawl => "Authorization",
        }
    }
}

pub(super) struct Auth {
    header: HeaderValue,
    mac: Hmac<Sha256>,
}

impl Auth {
    pub(super) fn resolve(
        lookup: &CredentialLookup,
        provider: Provider,
        project: &str,
        scope: &str,
    ) -> Result<Self> {
        let key = lookup(provider.name(), provider.origin())
            .ok()
            .flatten()
            .filter(|key| {
                (1..=8192).contains(&key.len()) && key.bytes().all(|c| c.is_ascii_graphic())
            })
            .context(CREDENTIAL)?;
        let mut mac = Hmac::<Sha256>::new_from_slice(key.as_bytes())
            .ok()
            .context(CREDENTIAL)?;
        for field in [
            "variant1.browser.lease.v1",
            provider.origin(),
            scope,
            project,
        ] {
            mac.update(field.as_bytes());
            mac.update(b"\0");
        }
        let mut header = if provider == Provider::Firecrawl {
            HeaderValue::from_str(&format!("Bearer {key}"))
        } else {
            HeaderValue::from_str(&key)
        }
        .ok()
        .context(CREDENTIAL)?;
        header.set_sensitive(true);
        Ok(Self { header, mac })
    }

    pub(super) fn receipt_mac(&self, state: State, id: &str) -> Hmac<Sha256> {
        let mut mac = self.mac.clone();
        mac.update(if state == State::Active {
            b"active\0"
        } else {
            b"release\0"
        });
        mac.update(id.as_bytes());
        mac
    }

    pub(super) fn check_id(&self, id: &str) -> Result<()> {
        let key = self.header.to_str().ok().context(CREDENTIAL)?;
        let key = key.strip_prefix("Bearer ").unwrap_or(key);
        ensure!(valid_id(id) && !id.contains(key), UNCONFIRMED);
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Session {
    pub(super) id: Option<String>,
    project_id: Option<String>,
    status: Option<String>,
    success: Option<bool>,
    error: Option<Value>,
    cdp_url: Option<String>,
    connect_url: Option<String>,
}

#[derive(Deserialize)]
struct Listing {
    sessions: Vec<Session>,
    success: Option<bool>,
    error: Option<Value>,
}

impl Session {
    pub(super) fn validate(&self, project: &str) -> Result<()> {
        ensure!(
            self.success != Some(false) && self.error.is_none(),
            UNCONFIRMED
        );
        if !project.is_empty() {
            ensure!(
                self.project_id.as_deref().is_none_or(|id| id == project),
                UNCONFIRMED
            );
        }
        Ok(())
    }

    pub(super) fn active(&self) -> Result<bool> {
        let status = self
            .status
            .as_deref()
            .unwrap_or("active")
            .to_ascii_lowercase();
        match status.as_str() {
            "stopped" | "destroyed" | "completed" | "timed_out" | "error" => Ok(false),
            "active" | "running" | "ready" | "connected" | "live" => Ok(true),
            _ => bail!(UNCONFIRMED),
        }
    }

    pub(super) fn endpoint(self, provider: Provider) -> Result<String> {
        let raw = match provider {
            Provider::Browserbase => self.connect_url,
            _ => self.cdp_url,
        }
        .context(BAD_ENDPOINT)?;
        ensure!(
            raw.len() <= 16384 && raw.bytes().all(|b| b.is_ascii_graphic() && b != b'\\'),
            BAD_ENDPOINT
        );
        let authority = raw
            .strip_prefix("wss://")
            .and_then(|s| s.split(['/', '?', '#']).next())
            .context(BAD_ENDPOINT)?;
        ensure!(
            !authority.is_empty() && !authority.contains(['@', '%']),
            BAD_ENDPOINT
        );
        let url = Url::parse(&raw).ok().context(BAD_ENDPOINT)?;
        let domain = provider
            .origin()
            .strip_prefix("https://api.")
            .context(BAD_ENDPOINT)?;
        let name = url.domain().context(BAD_ENDPOINT)?;
        ensure!(
            url.scheme() == "wss"
                && url.port_or_known_default() == Some(443)
                && url.username().is_empty()
                && url.password().is_none()
                && url.fragment().is_none()
                && (name == domain || name.strip_suffix(domain).is_some_and(|s| s.ends_with('.')))
                && name.split('.').all(|s| !s.is_empty()
                    && s.len() <= 63
                    && !s.starts_with('-')
                    && !s.ends_with('-')
                    && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')),
            BAD_ENDPOINT
        );
        Ok(raw)
    }
}

pub(super) enum Action<'a> {
    Create,
    Probe(&'a str),
    Release(&'a str),
}

pub(super) struct Reply {
    pub(super) status: StatusCode,
    body: Vec<u8>,
}

impl Reply {
    pub(super) fn check(&self) -> Result<()> {
        ensure!(
            self.status.is_success(),
            "Cloud browser API returned HTTP {}.",
            self.status.as_u16()
        );
        Ok(())
    }

    pub(super) fn session(&self) -> Result<Session> {
        self.check()?;
        serde_json::from_slice(&self.body).ok().context(UNCONFIRMED)
    }

    pub(super) fn released(&self, provider: Provider, id: &str, project: &str) -> Result<bool> {
        if matches!(self.status, StatusCode::NOT_FOUND | StatusCode::NO_CONTENT) {
            return Ok(true);
        }
        self.check()?;
        if self.status == StatusCode::ACCEPTED || self.body.is_empty() {
            return Ok(false);
        }
        let session = self.session()?;
        session.validate(project)?;
        ensure!(
            session.id.as_deref().is_none_or(|returned| returned == id),
            UNCONFIRMED
        );
        if session.status.is_none() {
            return Ok(provider == Provider::Firecrawl && session.success == Some(true));
        }
        Ok(!session.active()?
            && session.id.as_deref() == Some(id)
            && !session
                .status
                .as_deref()
                .is_some_and(|s| s.eq_ignore_ascii_case("error")))
    }
}

impl CloudLease {
    pub(super) async fn probe(
        &self,
        auth: &Auth,
        id: &str,
        proved: bool,
        cancel: &Cancellation,
    ) -> Result<Option<Session>> {
        let reply = self.request(auth, Action::Probe(id), cancel).await?;
        let session = if self.provider == Provider::Firecrawl {
            reply.check()?;
            let listing: Listing = serde_json::from_slice(&reply.body)
                .ok()
                .context(UNCONFIRMED)?;
            ensure!(
                listing.success != Some(false) && listing.error.is_none(),
                UNCONFIRMED
            );
            let mut matches = listing
                .sessions
                .into_iter()
                .filter(|row| row.id.as_deref() == Some(id));
            let row = matches.next().context(UNCONFIRMED)?;
            ensure!(matches.next().is_none(), UNCONFIRMED);
            row
        } else if proved && reply.status == StatusCode::NOT_FOUND {
            return Ok(None);
        } else {
            reply.session()?
        };
        session.validate(&self.project)?;
        ensure!(session.id.as_deref() == Some(id), UNCONFIRMED);
        if !proved && self.provider == Provider::Browserbase {
            ensure!(
                session.project_id.as_deref() == Some(&self.project),
                UNCONFIRMED
            );
        }
        Ok(session.active()?.then_some(session))
    }

    pub(super) async fn request(
        &self,
        auth: &Auth,
        action: Action<'_>,
        cancel: &Cancellation,
    ) -> Result<Reply> {
        #[cfg(not(test))]
        let mut url = self.provider.origin().to_owned();
        #[cfg(test)]
        let mut url = format!(
            "http://{}",
            self.fixture
                .filter(|address| address.ip().is_loopback())
                .context("Missing local test provider.")?
        );
        url.push_str(self.provider.path());
        let (method, body) = match action {
            Action::Create => (
                Method::POST,
                Some(match self.provider {
                    Provider::Browserbase => json!({"projectId": self.project, "keepAlive": false}),
                    Provider::BrowserUse => json!({}),
                    Provider::Firecrawl => json!({"ttl": 3600}),
                }),
            ),
            Action::Probe(id) => {
                auth.check_id(id)?;
                if self.provider != Provider::Firecrawl {
                    url.push('/');
                    url.push_str(id);
                }
                (Method::GET, None)
            }
            Action::Release(id) => {
                auth.check_id(id)?;
                url.push('/');
                url.push_str(id);
                match self.provider {
                    Provider::Browserbase => (
                        Method::POST,
                        Some(json!({"projectId":self.project,"status":"REQUEST_RELEASE"})),
                    ),
                    Provider::BrowserUse => (Method::PATCH, Some(json!({"action":"stop"}))),
                    Provider::Firecrawl => (Method::DELETE, None),
                }
            }
        };
        let mut request = self
            .client
            .request(method, url)
            .header(self.provider.header(), auth.header.clone());
        if let Some(body) = body {
            request = request
                .header("Content-Type", "application/json")
                .body(body.to_string());
        }
        tokio::select! {
            biased;
            _ = cancel.cancelled() => bail!("Cloud browser operation cancelled."),
            result = async {
                let mut response = request.send().await.ok().context(TRANSPORT)?;
                let status = response.status();
                let mut body = Vec::new();
                if status.is_success() {
                    ensure!(response.content_length().is_none_or(|n| n <= MAX_RESPONSE as u64), TRANSPORT);
                    while let Some(bytes) = response.chunk().await.ok().context(TRANSPORT)? {
                        ensure!(bytes.len() <= MAX_RESPONSE - body.len(), TRANSPORT);
                        body.extend_from_slice(&bytes);
                    }
                }
                Ok(Reply { status, body })
            } => result,
        }
    }
}
