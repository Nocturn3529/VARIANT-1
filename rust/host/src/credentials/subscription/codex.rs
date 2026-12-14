use anyhow::{anyhow, ensure, Result};
use axum::body::Bytes;
use base64::{
    engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD},
    Engine,
};
use reqwest::{header, Client, StatusCode};
use serde::{de::IgnoredAny, Deserialize, Deserializer};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::time::{sleep, timeout_at, Instant};
use zeroize::{Zeroize, Zeroizing};

pub(super) const CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
const AUTH: &str = "https://auth.openai.com";
const VERIFY: &str = "https://auth.openai.com/codex/device";
const REDIRECT: &str = "https://auth.openai.com/deviceauth/callback";
const CODE: &str = "/api/accounts/deviceauth/usercode";
const POLL: &str = "/api/accounts/deviceauth/token";
const TOKEN: &str = "/oauth/token";
const LIMIT: usize = 64 * 1024;
const FAILED: &str = "Codex device authorization request failed";
const INVALID: &str = "Invalid Codex device authorization response";
const EXPIRED: &str = "Codex device authorization expired";

struct Issuer {
    client: Client,
    #[cfg(test)]
    local: Option<std::net::SocketAddr>,
}

pub(super) struct Grant {
    pub(super) verification_uri: &'static str,
    pub(super) user_code: String,
    pub(super) expires_at: u64,
    device_auth_id: Zeroizing<String>,
    issuer: Issuer,
    deadline: Instant,
    interval: Duration,
}

impl Grant {
    pub(super) fn expires_in(&self) -> u64 {
        now().map_or(0, |at| self.expires_at.saturating_sub(at))
    }

    fn active(&self) -> Result<()> {
        ensure!(
            self.expires_in() > 0 && Instant::now() < self.deadline,
            EXPIRED
        );
        Ok(())
    }
}

impl Drop for Grant {
    fn drop(&mut self) {
        self.user_code.zeroize();
    }
}

pub(super) struct Tokens {
    pub(super) access_token: Zeroizing<String>,
    pub(super) refresh_token: Zeroizing<String>,
    pub(super) account_id: Zeroizing<String>,
    pub(super) scope: Zeroizing<String>,
    pub(super) expires_at: u64,
}

fn now() -> Result<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|time| time.as_secs())
        .map_err(|_| anyhow!(FAILED))
}

fn valid(value: &str, max: usize) -> bool {
    !value.is_empty() && value.len() <= max && value.bytes().all(|b| b.is_ascii_graphic())
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Number {
    Integer(u64),
    Text(String),
}

impl Number {
    fn value(self) -> Result<u64> {
        match self {
            Self::Integer(n) => Ok(n),
            Self::Text(text) => text.parse().map_err(|_| anyhow!(INVALID)),
        }
    }
}

struct Secret(Zeroizing<String>);

impl<'de> Deserialize<'de> for Secret {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        String::deserialize(d).map(|s| Self(Zeroizing::new(s)))
    }
}

#[derive(Deserialize)]
struct Reply {
    device_auth_id: Option<Secret>,
    user_code: Option<String>,
    interval: Option<Number>,
    expires_in: Option<Number>,
    authorization_code: Option<Secret>,
    code_verifier: Option<Secret>,
    code_challenge: Option<Secret>,
    access_token: Option<Secret>,
    refresh_token: Option<Secret>,
    account_id: Option<Secret>,
    scope: Option<Secret>,
    #[serde(default = "bearer")]
    token_type: String,
    error: Option<IgnoredAny>,
    error_description: Option<IgnoredAny>,
}

fn bearer() -> String {
    "Bearer".to_owned()
}

#[derive(Deserialize, Default)]
struct Claims {
    exp: Option<Number>,
    #[serde(rename = "https://api.openai.com/auth")]
    auth: Option<Account>,
}

#[derive(Deserialize)]
struct Account {
    chatgpt_account_id: Option<Secret>,
}

fn claims(access: &str) -> Result<Claims> {
    let mut parts = access.split('.');
    let (Some(_), Some(payload), Some(_), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Ok(Claims::default());
    };
    let mut decoded = Zeroizing::new(vec![0; payload.len()]);
    let engine = if payload.ends_with('=') {
        URL_SAFE
    } else {
        URL_SAFE_NO_PAD
    };
    let len = engine
        .decode_slice(payload, decoded.as_mut_slice())
        .map_err(|_| anyhow!(INVALID))?;
    serde_json::from_slice(&decoded[..len]).map_err(|_| anyhow!(INVALID))
}

pub(super) fn validate(access: &str, account: Option<&str>, at: u64) -> Result<()> {
    ensure!(valid(access, 32 * 1024), INVALID);
    let claims = claims(access)?;
    if let Some(exp) = claims.exp {
        ensure!(exp.value()? > at, EXPIRED);
    }
    if let Some(id) = claims
        .auth
        .and_then(|v| v.chatgpt_account_id)
        .filter(|id| !id.0.is_empty())
    {
        ensure!(Some(id.0.as_str()) == account, INVALID);
    }
    Ok(())
}

impl Reply {
    fn tokens(self, previous: Option<&str>) -> Result<Tokens> {
        ensure!(
            self.token_type == "Bearer" && self.error.is_none() && self.error_description.is_none(),
            INVALID
        );
        ensure!(
            self.device_auth_id.is_none()
                && self.authorization_code.is_none()
                && self.code_verifier.is_none()
                && self.user_code.is_none(),
            INVALID
        );
        let access_token = self.access_token.ok_or_else(|| anyhow!(INVALID))?.0;
        ensure!(valid(&access_token, 32 * 1024), INVALID);
        let refresh_token = self
            .refresh_token
            .map(|s| s.0)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| Zeroizing::new(previous.unwrap_or_default().to_owned()));
        ensure!(
            refresh_token.is_empty() || valid(&refresh_token, 16 * 1024),
            INVALID
        );
        let scope = self.scope.map(|s| s.0).unwrap_or_default();
        ensure!(
            scope.len() <= 1024 && scope.bytes().all(|b| b.is_ascii_graphic() || b == b' '),
            INVALID
        );

        let claims = claims(&access_token)?;
        let stated = self.account_id.map(|s| s.0).filter(|s| !s.is_empty());
        let embedded = claims
            .auth
            .and_then(|auth| auth.chatgpt_account_id)
            .map(|s| s.0)
            .filter(|s| !s.is_empty());
        if let (Some(left), Some(right)) = (&stated, &embedded) {
            ensure!(left == right, INVALID);
        }
        let account_id = stated.or(embedded).unwrap_or_default();
        ensure!(
            account_id.len() <= 256
                && account_id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-.:@".contains(&b)),
            INVALID
        );

        let at = now()?;
        let expires_at = match claims.exp {
            Some(exp) => exp.value()?,
            None => at
                .checked_add(self.expires_in.ok_or_else(|| anyhow!(INVALID))?.value()?)
                .ok_or_else(|| anyhow!(INVALID))?,
        };
        ensure!(expires_at > at && expires_at <= 253_402_300_799, INVALID);
        Ok(Tokens {
            access_token,
            refresh_token,
            account_id,
            scope,
            expires_at,
        })
    }

    fn authorization(self, grant: &Grant) -> Result<(Secret, Secret)> {
        ensure!(
            self.device_auth_id
                .is_none_or(|id| id.0 == grant.device_auth_id)
                && self.user_code.is_none_or(|code| code == grant.user_code)
                && self.access_token.is_none()
                && self.refresh_token.is_none(),
            INVALID
        );
        let code = self.authorization_code.ok_or_else(|| anyhow!(INVALID))?;
        let verifier = self.code_verifier.ok_or_else(|| anyhow!(INVALID))?;
        ensure!(
            valid(&code.0, 4096)
                && (43..=128).contains(&verifier.0.len())
                && verifier
                    .0
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b)),
            INVALID
        );
        if let Some(challenge) = self.code_challenge {
            ensure!(
                challenge.0.as_str()
                    == URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.0.as_bytes())),
                INVALID
            );
        }
        Ok((code, verifier))
    }
}

fn encode(endpoint: &str, fields: &[(&str, &str)]) -> Result<(&'static str, Bytes)> {
    let mut data = Zeroizing::new(Vec::with_capacity(LIMIT));
    let mime = if endpoint == TOKEN {
        const HEX: &[u8] = b"0123456789ABCDEF";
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
        "application/x-www-form-urlencoded"
    } else {
        let obj: BTreeMap<_, _> = fields.iter().copied().collect();
        serde_json::to_writer(&mut *data, &obj).map_err(|_| anyhow!(INVALID))?;
        "application/json"
    };
    Ok((mime, Bytes::from_owner(data)))
}

impl Issuer {
    fn new(provider: &str) -> Result<Self> {
        ensure!(provider == "openai-codex", "Unsupported Codex provider");
        let client = Client::builder()
            .https_only(!cfg!(test))
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|_| anyhow!(FAILED))?;
        Ok(Self {
            client,
            #[cfg(test)]
            local: None,
        })
    }

    #[cfg(test)]
    fn fixture(provider: &str, address: std::net::SocketAddr) -> Result<Self> {
        ensure!(address.ip().is_loopback() && address.port() != 0, INVALID);
        let mut issuer = Self::new(provider)?;
        issuer.local = Some(address);
        Ok(issuer)
    }

    async fn post(&self, endpoint: &'static str, fields: &[(&str, &str)]) -> Result<Option<Reply>> {
        let (mime, data) = encode(endpoint, fields)?;
        let url = format!("{AUTH}{endpoint}");
        #[cfg(test)]
        let url = self
            .local
            .map_or(url, |address| format!("http://{address}{endpoint}"));
        let mut response = self
            .client
            .post(url)
            .header(header::ACCEPT, "application/json")
            .header(header::CONTENT_TYPE, mime)
            .body(data)
            .send()
            .await
            .map_err(|_| anyhow!(FAILED))?;
        if endpoint == POLL
            && matches!(
                response.status(),
                StatusCode::FORBIDDEN | StatusCode::NOT_FOUND
            )
        {
            return Ok(None);
        }
        ensure!(response.status() == StatusCode::OK, FAILED);
        ensure!(
            response
                .content_length()
                .is_none_or(|size| size <= LIMIT as u64),
            INVALID
        );
        let mut body = Zeroizing::new(Vec::with_capacity(LIMIT));
        while let Some(chunk) = response.chunk().await.map_err(|_| anyhow!(FAILED))? {
            ensure!(chunk.len() <= LIMIT - body.len(), INVALID);
            body.extend_from_slice(&chunk);
        }
        let reply: Reply = serde_json::from_slice(&body).map_err(|_| anyhow!(INVALID))?;
        ensure!(
            reply.error.is_none()
                && reply.error_description.is_none()
                && reply.token_type == "Bearer",
            FAILED
        );
        Ok(Some(reply))
    }

    async fn request(self) -> Result<Grant> {
        let raw = self
            .post(CODE, &[("client_id", CLIENT_ID)])
            .await?
            .ok_or_else(|| anyhow!(FAILED))?;
        let id = raw.device_auth_id.ok_or_else(|| anyhow!(INVALID))?.0;
        let user_code = raw.user_code.ok_or_else(|| anyhow!(INVALID))?;
        ensure!(
            valid(&id, 4096)
                && (1..=64).contains(&user_code.len())
                && user_code
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
                && user_code != id.as_str()
                && raw.access_token.is_none()
                && raw.refresh_token.is_none()
                && raw.account_id.is_none()
                && raw.authorization_code.is_none()
                && raw.code_verifier.is_none(),
            INVALID
        );
        let seconds = raw
            .expires_in
            .map(Number::value)
            .transpose()?
            .unwrap_or(900);
        ensure!((1..=86_400).contains(&seconds), INVALID);
        let interval = raw
            .interval
            .map(Number::value)
            .transpose()?
            .filter(|n| *n != 0)
            .unwrap_or(5);
        Ok(Grant {
            issuer: self,
            user_code,
            device_auth_id: id,
            verification_uri: VERIFY,
            expires_at: now()?
                .checked_add(seconds)
                .ok_or_else(|| anyhow!(INVALID))?,
            deadline: Instant::now() + Duration::from_secs(seconds),
            interval: Duration::from_secs(interval.clamp(3, 86_400)),
        })
    }

    async fn token(&self, fields: &[(&str, &str)], previous: Option<&str>) -> Result<Tokens> {
        self.post(TOKEN, fields)
            .await?
            .ok_or_else(|| anyhow!(FAILED))?
            .tokens(previous)
    }

    async fn refresh(&self, refresh_token: &str) -> Result<Tokens> {
        ensure!(valid(refresh_token, 16 * 1024), INVALID);
        self.token(
            &[
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh_token),
                ("client_id", CLIENT_ID),
            ],
            Some(refresh_token),
        )
        .await
    }
}

pub(super) async fn request(provider: &str) -> Result<Grant> {
    Issuer::new(provider)?.request().await
}

pub(super) async fn poll(grant: Grant) -> Result<Tokens> {
    timeout_at(grant.deadline, async {
        loop {
            grant.active()?;
            sleep(grant.interval).await;
            grant.active()?;
            let Some(reply) = grant
                .issuer
                .post(
                    POLL,
                    &[
                        ("device_auth_id", &grant.device_auth_id),
                        ("user_code", &grant.user_code),
                    ],
                )
                .await?
            else {
                continue;
            };
            grant.active()?;
            let (code, verifier) = reply.authorization(&grant)?;
            let tokens = grant
                .issuer
                .token(
                    &[
                        ("grant_type", "authorization_code"),
                        ("code", &code.0),
                        ("redirect_uri", REDIRECT),
                        ("client_id", CLIENT_ID),
                        ("code_verifier", &verifier.0),
                    ],
                    None,
                )
                .await?;
            grant.active()?;
            return Ok(tokens);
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
