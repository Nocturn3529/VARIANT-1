#[cfg(test)]
mod callback;

#[cfg(test)]
use anyhow::{anyhow, ensure, Result};
#[cfg(test)]
use axum::body::Bytes;
#[cfg(test)]
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
#[cfg(test)]
use callback::Callback;
#[cfg(test)]
use reqwest::{header, StatusCode, Url};
#[cfg(test)]
use serde::{de::IgnoredAny, Deserialize, Deserializer};
#[cfg(test)]
use sha2::{Digest, Sha256};
use std::sync::Arc;
#[cfg(test)]
use std::time::{Duration, SystemTime, UNIX_EPOCH};
#[cfg(test)]
use tokio::time::{sleep, timeout_at, Instant};
use zeroize::Zeroizing;

#[cfg(test)]
const AUTHORIZE: &str = "https://accounts.google.com/o/oauth2/v2/auth";
#[cfg(test)]
const ISSUER: &str = "https://accounts.google.com";
#[cfg(test)]
const TOKEN: &str = "https://oauth2.googleapis.com/token";
pub(in crate::credentials::subscription) const SCOPES: &str = concat!(
    "https://www.googleapis.com/auth/cloud-platform ",
    "https://www.googleapis.com/auth/userinfo.email ",
    "https://www.googleapis.com/auth/userinfo.profile ",
    "https://www.googleapis.com/auth/cclog ",
    "https://www.googleapis.com/auth/experimentsandconfigs"
);
#[cfg(test)]
const LIMIT: usize = 64 * 1024;
#[cfg(test)]
const LIFETIME: Duration = Duration::from_secs(600);
#[cfg(test)]
const FAILED: &str = "Google AI authorization failed";
#[cfg(test)]
const EXPIRED: &str = "Google AI authorization expired";
#[cfg(test)]
const INVALID: &str = "Invalid Google AI authorization response";

#[derive(Clone)]
pub(crate) struct Client {
    id: String,
    secret: Arc<Zeroizing<String>>,
    #[cfg(test)]
    pub(super) local: Option<std::net::SocketAddr>,
}

#[cfg(test)]
pub(in crate::credentials::subscription) struct Grant {
    client: Client,
    callback: Callback,
    redirect: String,
    url: Zeroizing<String>,
    state: Zeroizing<String>,
    verifier: Zeroizing<String>,
    deadline: Instant,
}

#[cfg(test)]
pub(in crate::credentials::subscription) struct Tokens {
    pub(in crate::credentials::subscription) access_token: Zeroizing<String>,
    pub(in crate::credentials::subscription) refresh_token: Zeroizing<String>,
    pub(in crate::credentials::subscription) expires_at: u64,
    pub(in crate::credentials::subscription) scope: String,
}

pub(crate) fn valid_id(id: &str) -> bool {
    id.strip_suffix(".apps.googleusercontent.com")
        .is_some_and(|name| {
            (1..=128).contains(&name.len())
                && !name.starts_with('-')
                && !name.ends_with('-')
                && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

#[cfg(test)]
fn visible(value: &str, limit: usize) -> bool {
    (4..=limit).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_graphic())
}

pub(in crate::credentials::subscription) fn valid_scope(scope: &str) -> bool {
    if scope.is_empty() || scope.len() > SCOPES.len() {
        return false;
    }
    let claimed: Vec<_> = scope.split(' ').collect();
    SCOPES.split(' ').filter(|s| claimed.contains(s)).count() == claimed.len()
}

#[cfg(test)]
fn random<const N: usize>() -> Result<Zeroizing<String>> {
    let mut raw = Zeroizing::new([0u8; N]);
    getrandom::fill(raw.as_mut_slice()).map_err(|_| anyhow!(FAILED))?;
    Ok(Zeroizing::new(URL_SAFE_NO_PAD.encode(raw.as_slice())))
}

#[cfg(test)]
fn form(fields: &[(&str, &str)]) -> Bytes {
    const HEX: &[u8] = b"0123456789ABCDEF";
    let size = fields.iter().map(|(k, v)| k.len() + 2 + 3 * v.len()).sum();
    let mut data = Zeroizing::new(Vec::with_capacity(size));
    for (key, value) in fields {
        if !data.is_empty() {
            data.push(b'&');
        }
        data.extend_from_slice(key.as_bytes());
        data.push(b'=');
        for b in value.bytes() {
            if b.is_ascii_alphanumeric() || b"-_*.".contains(&b) {
                data.push(b);
            } else {
                data.extend_from_slice(&[b'%', HEX[usize::from(b >> 4)], HEX[usize::from(b & 15)]]);
            }
        }
    }
    Bytes::from_owner(data)
}

impl Client {
    #[cfg(test)]
    pub(crate) fn new(id: &str, secret: &str) -> Result<Self> {
        ensure!(
            valid_id(id) && visible(secret, 4096) && !id.contains(secret),
            "Google AI OAuth client is not configured"
        );
        Ok(Self {
            id: id.to_owned(),
            secret: Arc::new(Zeroizing::new(secret.to_owned())),
            #[cfg(test)]
            local: None,
        })
    }

    pub(in crate::credentials::subscription::google) fn secret(&self) -> &str {
        &self.secret
    }

    pub(crate) fn id(&self) -> &str {
        &self.id
    }

    #[cfg(test)]
    pub(in crate::credentials::subscription) fn fixture(
        id: &str,
        secret: &str,
        address: std::net::SocketAddr,
    ) -> Result<Self> {
        ensure!(
            address.ip() == std::net::Ipv4Addr::LOCALHOST && address.port() >= 1024,
            FAILED
        );
        let mut client = Self::new(id, secret)?;
        client.local = Some(address);
        Ok(client)
    }

    #[cfg(test)]
    pub(in crate::credentials::subscription) async fn start(self) -> Result<Grant> {
        let callback = Callback::bind(if cfg!(test) { 0 } else { 51121 }).await?;
        let redirect = callback.redirect();
        let verifier = random::<64>()?;
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let state = random::<32>()?;
        ensure!(state.as_str() != challenge, FAILED);
        let mut url = Url::parse(AUTHORIZE).map_err(|_| anyhow!(FAILED))?;
        url.query_pairs_mut().extend_pairs([
            ("client_id", self.id()),
            ("redirect_uri", redirect.as_str()),
            ("response_type", "code"),
            ("scope", SCOPES),
            ("state", state.as_str()),
            ("access_type", "offline"),
            ("prompt", "consent select_account"),
            ("code_challenge", challenge.as_str()),
            ("code_challenge_method", "S256"),
        ]);
        Ok(Grant {
            client: self,
            callback,
            redirect,
            url: Zeroizing::new(String::from(url)),
            state,
            verifier,
            deadline: Instant::now() + LIFETIME,
        })
    }

    #[cfg(test)]
    async fn token(&self, body: Bytes, previous: Option<(&str, &str)>) -> Result<Tokens> {
        #[cfg(test)]
        let endpoint = format!(
            "http://{}/token",
            self.local.ok_or_else(|| anyhow!(FAILED))?
        );
        #[cfg(not(test))]
        let endpoint = TOKEN;
        let mut response = reqwest::Client::builder()
            .https_only(!cfg!(test))
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|_| anyhow!(FAILED))?
            .post(endpoint)
            .header(header::ACCEPT, "application/json")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(body)
            .send()
            .await
            .map_err(|_| anyhow!(FAILED))?;
        ensure!(response.status() == StatusCode::OK, FAILED);
        ensure!(
            response
                .content_length()
                .is_none_or(|size| size <= LIMIT as u64),
            INVALID
        );
        let mut data = Zeroizing::new(Vec::with_capacity(LIMIT));
        while let Some(chunk) = response.chunk().await.map_err(|_| anyhow!(FAILED))? {
            ensure!(chunk.len() <= LIMIT - data.len(), INVALID);
            data.extend_from_slice(&chunk);
        }
        ensure!(data.trim_ascii_start().starts_with(b"{"), INVALID);
        let reply: Reply = serde_json::from_slice(&data).map_err(|_| anyhow!(INVALID))?;
        reply.tokens(self, previous)
    }

    #[cfg(test)]
    pub(in crate::credentials::subscription) async fn refresh(
        &self,
        previous: &str,
        allowed: &str,
    ) -> Result<Tokens> {
        ensure!(
            valid_scope(allowed)
                && visible(previous, 16 * 1024)
                && previous != self.secret.as_str(),
            INVALID
        );
        let body = form(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", previous),
            ("client_id", self.id()),
            ("client_secret", self.secret.as_str()),
        ]);
        self.token(body, Some((previous, allowed))).await
    }
}

#[cfg(test)]
impl Grant {
    pub(in crate::credentials::subscription) fn url(&self) -> &str {
        &self.url
    }

    pub(in crate::credentials::subscription) fn expires(&self) -> u64 {
        let left = self.deadline.saturating_duration_since(Instant::now());
        left.as_secs() + u64::from(left.subsec_nanos() != 0)
    }

    pub(in crate::credentials::subscription) async fn authorize(
        self,
        current: impl Fn() -> bool + Send,
    ) -> Result<Tokens> {
        let deadline = self.deadline;
        ensure!(
            current() && self.redirect == self.callback.redirect(),
            FAILED
        );
        ensure!(Instant::now() < deadline, EXPIRED);
        timeout_at(deadline, async move {
            let code = {
                let receive = self.callback.receive(&self.state);
                tokio::pin!(receive);
                loop {
                    tokio::select! {
                        result = &mut receive => break result?,
                        _ = sleep(Duration::from_millis(250)) => ensure!(current(), FAILED),
                    }
                }
            };
            let body = form(&[
                ("client_id", self.client.id()),
                ("client_secret", self.client.secret.as_str()),
                ("code", &code),
                ("grant_type", "authorization_code"),
                ("redirect_uri", &self.redirect),
                ("code_verifier", &self.verifier),
            ]);
            ensure!(current() && Instant::now() < deadline, FAILED);
            let tokens = self.client.token(body, None).await?;
            ensure!(current() && Instant::now() < deadline, FAILED);
            Ok(tokens)
        })
        .await
        .map_err(|_| anyhow!(EXPIRED))?
    }
}

#[cfg(test)]
struct Secret(Zeroizing<String>);

#[cfg(test)]
impl<'de> Deserialize<'de> for Secret {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        String::deserialize(d).map(|s| Self(Zeroizing::new(s)))
    }
}

#[cfg(test)]
fn supplied<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

#[cfg(test)]
#[derive(Deserialize)]
#[serde(untagged)]
enum Lifetime {
    Number(u64),
    Text(String),
}

#[cfg(test)]
#[derive(Deserialize)]
struct Reply {
    access_token: Secret,
    #[serde(default, deserialize_with = "supplied")]
    refresh_token: Option<Secret>,
    expires_in: Lifetime,
    #[serde(default, deserialize_with = "supplied")]
    scope: Option<String>,
    #[serde(default, deserialize_with = "supplied")]
    token_type: Option<String>,
    #[serde(default, alias = "iss", deserialize_with = "supplied")]
    issuer: Option<String>,
    #[serde(default, deserialize_with = "supplied")]
    client_id: Option<String>,
    error: Option<IgnoredAny>,
    error_description: Option<IgnoredAny>,
}

#[cfg(test)]
impl Reply {
    fn tokens(self, client: &Client, grant: Option<(&str, &str)>) -> Result<Tokens> {
        let previous = grant.map(|(token, _)| token);
        let allowed = grant.map_or(SCOPES, |(_, scope)| scope);
        ensure!(
            self.error.is_none()
                && self.error_description.is_none()
                && self.token_type.as_deref().is_none_or(|v| v == "Bearer")
                && self.issuer.as_deref().is_none_or(|v| v == ISSUER)
                && self.client_id.as_deref().is_none_or(|v| v == client.id()),
            INVALID
        );
        let access_token = self.access_token.0;
        let refresh_token = match self.refresh_token {
            Some(token) => token.0,
            None => Zeroizing::new(previous.ok_or_else(|| anyhow!(INVALID))?.to_owned()),
        };
        ensure!(
            visible(&access_token, 32 * 1024)
                && visible(&refresh_token, 16 * 1024)
                && access_token != refresh_token
                && previous != Some(access_token.as_str())
                && access_token.as_str() != client.secret.as_str()
                && refresh_token.as_str() != client.secret.as_str(),
            INVALID
        );
        let scope = self.scope.as_deref().unwrap_or(allowed);
        ensure!(
            valid_scope(scope) && scope.split(' ').all(|s| allowed.split(' ').any(|a| a == s)),
            INVALID
        );
        let scope = SCOPES
            .split(' ')
            .filter(|v| scope.split(' ').any(|s| s == *v))
            .collect::<Vec<_>>()
            .join(" ");
        let seconds = match self.expires_in {
            Lifetime::Number(n) => n,
            Lifetime::Text(s) if s.bytes().all(|b| b.is_ascii_digit()) => {
                s.parse().map_err(|_| anyhow!(INVALID))?
            }
            _ => return Err(anyhow!(INVALID)),
        };
        let expires_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| anyhow!(FAILED))?
            .as_secs()
            .checked_add(seconds)
            .ok_or_else(|| anyhow!(INVALID))?;
        ensure!(seconds > 0 && expires_at <= 253_402_300_799, INVALID);
        Ok(Tokens {
            access_token,
            refresh_token,
            expires_at,
            scope,
        })
    }
}

#[cfg(test)]
mod tests;
