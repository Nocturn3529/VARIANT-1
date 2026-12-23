use anyhow::{anyhow, ensure, Result};
use axum::body::Bytes;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use reqwest::{header, Client, Url};
use serde::{de::IgnoredAny, Deserialize, Deserializer};
use sha2::{Digest, Sha256};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use subtle::ConstantTimeEq;
use tokio::time::{sleep, timeout_at, Instant};
use zeroize::{Zeroize, Zeroizing};

pub(super) const CLIENT_ID: &str = "78257093-7e40-4613-99e0-527b14b39113";
pub(super) const SCOPE: &str = "group_id profile model.completion";
const USER_CODE_GRANT: &str = "urn:ietf:params:oauth:grant-type:user_code";
const LIMIT: usize = 64 * 1024;
const INVALID: &str = "Invalid MiniMax authorization response";
const FAILED: &str = "MiniMax authorization request failed";
const EXPIRED: &str = "MiniMax authorization expired";

struct Issuer {
    portal: &'static str,
    client: Client,
    #[cfg(test)]
    local: Option<String>,
}

pub(super) struct Grant {
    pub(super) verification_uri: String,
    pub(super) user_code: String,
    pub(super) expires_at: u64,
    issuer: Issuer,
    state: Zeroizing<String>,
    verifier: Zeroizing<String>,
    interval: Duration,
    deadline: Instant,
}

impl Grant {
    pub(super) fn expires_in(&self) -> u64 {
        now().map_or(0, |at| self.expires_at.saturating_sub(at))
    }
}

impl Drop for Grant {
    fn drop(&mut self) {
        self.user_code.zeroize();
        self.verification_uri.zeroize();
    }
}

pub(super) struct Tokens {
    pub(super) access_token: Zeroizing<String>,
    pub(super) refresh_token: Zeroizing<String>,
    pub(super) expires_at: u64,
}

fn now() -> Result<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|time| time.as_secs())
        .map_err(|_| anyhow!(FAILED))
}

fn nonce<const N: usize>() -> Result<Zeroizing<String>> {
    let mut bytes = Zeroizing::new([0u8; N]);
    getrandom::fill(bytes.as_mut_slice()).map_err(|_| anyhow!(FAILED))?;
    Ok(Zeroizing::new(URL_SAFE_NO_PAD.encode(bytes.as_slice())))
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Number {
    Integer(u64),
    Text(String),
}

impl Number {
    fn value(&self) -> Result<u64> {
        match self {
            Self::Integer(n) => Ok(*n),
            Self::Text(text) => text.parse().map_err(|_| anyhow!(INVALID)),
        }
    }

    fn expiry(&self, at: u64) -> Result<u64> {
        let raw = self.value()?;
        let expires_at = if raw > at.saturating_mul(500) {
            raw / 1000
        } else {
            at.checked_add(raw).ok_or_else(|| anyhow!(INVALID))?
        };
        ensure!(expires_at > at, EXPIRED);
        Ok(expires_at)
    }
}

fn secret<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Zeroizing<String>>, D::Error> {
    Option::<String>::deserialize(d).map(|value| value.map(Zeroizing::new))
}

#[derive(Deserialize)]
struct ProviderStatus {
    status_code: Number,
}

#[derive(Deserialize)]
struct Reply {
    #[serde(default, deserialize_with = "secret")]
    state: Option<Zeroizing<String>>,
    user_code: Option<String>,
    verification_uri: Option<String>,
    interval: Option<Number>,
    expired_in: Option<Number>,
    status: Option<String>,
    base_resp: Option<ProviderStatus>,
    error: Option<IgnoredAny>,
    #[serde(default, deserialize_with = "secret")]
    access_token: Option<Zeroizing<String>>,
    #[serde(default, deserialize_with = "secret")]
    refresh_token: Option<Zeroizing<String>>,
    #[serde(default = "bearer")]
    token_type: String,
}

fn bearer() -> String {
    "Bearer".to_owned()
}

fn valid_token(token: &str) -> bool {
    !token.is_empty() && token.len() <= 16 * 1024 && token.bytes().all(|b| b.is_ascii_graphic())
}

impl Reply {
    fn tokens(self, previous: Option<&str>) -> Result<Tokens> {
        ensure!(
            self.status.as_deref() == Some("success")
                && self.error.is_none()
                && self.token_type == "Bearer",
            INVALID
        );
        let access_token = self.access_token.ok_or_else(|| anyhow!(INVALID))?;
        let refresh_token = self
            .refresh_token
            .filter(|token| !token.is_empty())
            .or_else(|| previous.map(|s| Zeroizing::new(s.to_owned())))
            .ok_or_else(|| anyhow!(INVALID))?;
        ensure!(
            valid_token(&access_token) && valid_token(&refresh_token),
            INVALID
        );
        let expires_at = self
            .expired_in
            .ok_or_else(|| anyhow!(INVALID))?
            .expiry(now()?)?;
        Ok(Tokens {
            access_token,
            refresh_token,
            expires_at,
        })
    }
}

fn form(fields: &[(&str, &str)]) -> Bytes {
    const HEX: &[u8] = b"0123456789ABCDEF";
    let capacity = fields.iter().map(|(k, v)| k.len() + 2 + 3 * v.len()).sum();
    let mut data = Zeroizing::new(Vec::with_capacity(capacity));
    for (key, value) in fields {
        if !data.is_empty() {
            data.push(b'&');
        }
        data.extend_from_slice(key.as_bytes());
        data.push(b'=');
        for byte in value.bytes() {
            match byte {
                b' ' => data.push(b'+'),
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'*' => {
                    data.push(byte)
                }
                _ => data.extend_from_slice(&[
                    b'%',
                    HEX[(byte >> 4) as usize],
                    HEX[(byte & 15) as usize],
                ]),
            }
        }
    }
    Bytes::from_owner(data)
}

fn verify_uri(portal: &str, uri: &str, code: &str) -> Result<()> {
    ensure!(
        uri.len() <= 2048
            && uri
                .strip_prefix(portal)
                .is_some_and(|path| path.starts_with('/')),
        INVALID
    );
    let parsed = Url::parse(uri).map_err(|_| anyhow!(INVALID))?;
    ensure!(
        parsed.as_str() == uri
            && parsed.origin().ascii_serialization() == portal
            && parsed.fragment().is_none()
            && !parsed.path().contains("//")
            && parsed
                .path()
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b))
            && parsed
                .query()
                .is_none_or(|query| query.strip_prefix("user_code=") == Some(code)),
        INVALID
    );
    Ok(())
}

impl Issuer {
    fn new(provider: &str) -> Result<Self> {
        let portal = match provider {
            "minimax-oauth" => "https://api.minimax.io",
            "minimax-oauth-cn" => "https://api.minimaxi.com",
            _ => return Err(anyhow!("Unsupported MiniMax region")),
        };
        let client = Client::builder()
            .https_only(!cfg!(test))
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|_| anyhow!(FAILED))?;
        Ok(Self {
            portal,
            client,
            #[cfg(test)]
            local: None,
        })
    }

    #[cfg(test)]
    fn fixture(provider: &str, address: std::net::SocketAddr) -> Result<Self> {
        ensure!(address.ip().is_loopback() && address.port() != 0, INVALID);
        let mut issuer = Self::new(provider)?;
        issuer.local = Some(format!("http://{address}"));
        Ok(issuer)
    }

    async fn post(&self, endpoint: &str, fields: &[(&str, &str)]) -> Result<Reply> {
        let origin = self.portal;
        #[cfg(test)]
        let origin = self.local.as_deref().unwrap_or(origin);
        let mut response = self
            .client
            .post(format!("{origin}/oauth/{endpoint}"))
            .header(header::ACCEPT, "application/json")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(form(fields))
            .send()
            .await
            .map_err(|_| anyhow!(FAILED))?;
        ensure!(response.status() == reqwest::StatusCode::OK, FAILED);
        ensure!(
            response
                .content_length()
                .is_none_or(|size| size <= LIMIT as u64),
            INVALID
        );
        let mut data = Zeroizing::new(Vec::with_capacity(LIMIT));
        while let Some(bytes) = response.chunk().await.map_err(|_| anyhow!(FAILED))? {
            ensure!(bytes.len() <= LIMIT - data.len(), INVALID);
            data.extend_from_slice(&bytes);
        }
        let reply: Reply = serde_json::from_slice(&data).map_err(|_| anyhow!(INVALID))?;
        if let Some(status) = &reply.base_resp {
            ensure!(status.status_code.value()? == 0, FAILED);
        }
        Ok(reply)
    }

    async fn request(self) -> Result<Grant> {
        let verifier = nonce::<64>()?;
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let state = nonce::<16>()?;
        let reply = self
            .post(
                "code",
                &[
                    ("response_type", "code"),
                    ("client_id", CLIENT_ID),
                    ("scope", SCOPE),
                    ("code_challenge", &challenge),
                    ("code_challenge_method", "S256"),
                    ("state", &state),
                ],
            )
            .await?;
        ensure!(
            reply
                .state
                .is_some_and(|raw| bool::from(raw.as_bytes().ct_eq(state.as_bytes())))
                && reply.error.is_none()
                && reply.access_token.is_none()
                && reply.refresh_token.is_none()
                && reply.token_type == "Bearer"
                && matches!(reply.status.as_deref(), None | Some("success" | "pending")),
            INVALID
        );
        let user_code = reply.user_code.ok_or_else(|| anyhow!(INVALID))?;
        ensure!(
            (1..=64).contains(&user_code.len())
                && user_code
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)),
            INVALID
        );
        let verification_uri = reply.verification_uri.ok_or_else(|| anyhow!(INVALID))?;
        ensure!(
            !user_code.contains(state.as_str()) && !verification_uri.contains(state.as_str()),
            INVALID
        );
        verify_uri(self.portal, &verification_uri, &user_code)?;
        let at = now()?;
        let expires_at = reply
            .expired_in
            .ok_or_else(|| anyhow!(INVALID))?
            .expiry(at)?;
        ensure!(expires_at - at <= 86_400, INVALID);
        let interval = reply
            .interval
            .as_ref()
            .map(Number::value)
            .transpose()?
            .unwrap_or(2000);
        Ok(Grant {
            issuer: self,
            state,
            user_code,
            verification_uri,
            verifier,
            expires_at,
            deadline: Instant::now() + Duration::from_secs(expires_at - at),
            interval: Duration::from_millis(interval.clamp(2000, 30000)),
        })
    }

    async fn refresh(&self, refresh_token: &str) -> Result<Tokens> {
        ensure!(valid_token(refresh_token), INVALID);
        self.post(
            "token",
            &[
                ("grant_type", "refresh_token"),
                ("client_id", CLIENT_ID),
                ("refresh_token", refresh_token),
            ],
        )
        .await?
        .tokens(Some(refresh_token))
    }
}

pub(super) async fn request(provider: &str) -> Result<Grant> {
    Issuer::new(provider)?.request().await
}

pub(super) async fn poll(grant: Grant) -> Result<Tokens> {
    timeout_at(grant.deadline, async {
        loop {
            ensure!(
                grant.expires_in() > 0 && Instant::now() < grant.deadline,
                EXPIRED
            );
            let reply = grant
                .issuer
                .post(
                    "token",
                    &[
                        ("grant_type", USER_CODE_GRANT),
                        ("client_id", CLIENT_ID),
                        ("user_code", &grant.user_code),
                        ("code_verifier", &grant.verifier),
                    ],
                )
                .await?;
            ensure!(
                grant.expires_in() > 0 && Instant::now() < grant.deadline,
                EXPIRED
            );
            if let Some(state) = &reply.state {
                ensure!(
                    bool::from(state.as_bytes().ct_eq(grant.state.as_bytes())),
                    INVALID
                );
            }
            match reply.status.as_deref() {
                Some("success") => return reply.tokens(None),
                Some("error") => return Err(anyhow!("MiniMax authorization denied")),
                Some("pending" | "authorization_pending" | "waiting")
                    if reply.error.is_none()
                        && reply.token_type == "Bearer"
                        && reply.access_token.is_none()
                        && reply.refresh_token.is_none() =>
                {
                    sleep(grant.interval).await
                }
                _ => return Err(anyhow!(INVALID)),
            }
        }
    })
    .await
    .map_err(|_| anyhow!(EXPIRED))?
}

pub(super) async fn refresh(provider: &str, refresh_token: &str) -> Result<Tokens> {
    Issuer::new(provider)?.refresh(refresh_token).await
}

#[cfg(test)]
pub(super) async fn request_at(provider: &str, address: std::net::SocketAddr) -> Result<Grant> {
    Issuer::fixture(provider, address)?.request().await
}

#[cfg(test)]
pub(super) async fn refresh_at(
    provider: &str,
    refresh_token: &str,
    address: std::net::SocketAddr,
) -> Result<Tokens> {
    Issuer::fixture(provider, address)?
        .refresh(refresh_token)
        .await
}

#[cfg(test)]
mod tests;
