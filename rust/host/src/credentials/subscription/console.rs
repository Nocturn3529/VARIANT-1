use anyhow::{anyhow, ensure, Result};
use axum::body::Bytes;
use reqwest::{header, Client, Response, StatusCode};
use serde::{de::DeserializeOwned, de::IgnoredAny, Deserialize, Deserializer, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::time::{sleep, timeout, timeout_at, Instant};
use zeroize::{Zeroize, Zeroizing};

pub(super) const CLIENT_ID: &str = "opencode-console-cli";
const ISSUER: &str = "https://opencode.ai/console";
const VERIFY: &str = "https://opencode.ai/console/device";
const PLUGIN: &str = "opencode-console/0.1.16";
const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";
const LIMIT: usize = 64 * 1024;
const DEADLINE: u64 = 600;
const FAILED: &str = "OpenCode Console authorization request failed";
const INVALID: &str = "Invalid OpenCode Console authorization response";
const EXPIRED: &str = "OpenCode Console authorization expired";

pub(super) struct Grant {
    pub(super) verification_uri: String,
    pub(super) user_code: String,
    device_code: Zeroizing<String>,
    issuer: Issuer,
    deadline: Instant,
    interval: Duration,
}

impl Grant {
    pub(super) fn expires_in(&self) -> u64 {
        let left = self.deadline.saturating_duration_since(Instant::now());
        left.as_secs() + u64::from(left.subsec_nanos() != 0)
    }
}

impl Drop for Grant {
    fn drop(&mut self) {
        self.verification_uri.zeroize();
        self.user_code.zeroize();
    }
}

pub(super) struct Tokens {
    pub(super) access_token: Zeroizing<String>,
    pub(super) refresh_token: Zeroizing<String>,
    pub(super) expires_at: u64,
    pub(super) user_id: String,
    pub(super) org_id: Option<String>,
}

pub(super) fn valid_id(id: &str) -> bool {
    (1..=256).contains(&id.len())
        && id.as_bytes()[0].is_ascii_alphanumeric()
        && id.as_bytes()[id.len() - 1].is_ascii_alphanumeric()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-_:".contains(&b))
}

fn valid_secret(value: &str, max: usize) -> bool {
    (1..=max).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_graphic())
}

fn valid_label(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 1024 && !value.chars().any(char::is_control)
}

fn now() -> Result<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|time| time.as_secs())
        .map_err(|_| anyhow!(FAILED))
}

fn verification(raw: &str, code: &str, complete: bool) -> Result<String> {
    let (path, query) = raw
        .split_once('?')
        .map_or((raw, None), |(p, q)| (p, Some(q)));
    ensure!(
        matches!(path, VERIFY | "/console/device" | "device"),
        INVALID
    );
    match query {
        None => Ok(VERIFY.to_owned()),
        Some(query) if complete => {
            let (key, value) = query.split_once('=').ok_or_else(|| anyhow!(INVALID))?;
            ensure!(
                matches!(key, "code" | "user_code") && value == code,
                INVALID
            );
            Ok(format!("{VERIFY}?{key}={code}"))
        }
        _ => Err(anyhow!(INVALID)),
    }
}

struct Secret(Zeroizing<String>);

impl<'de> Deserialize<'de> for Secret {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        String::deserialize(d).map(|s| Self(Zeroizing::new(s)))
    }
}

fn supplied<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    String::deserialize(d).map(Some)
}

#[derive(Deserialize)]
struct Reply {
    #[serde(default, alias = "iss", deserialize_with = "supplied")]
    issuer: Option<String>,
    device_code: Option<Secret>,
    user_code: Option<String>,
    verification_uri: Option<String>,
    verification_uri_complete: Option<String>,
    expires_in: Option<u64>,
    interval: Option<u64>,
    access_token: Option<Secret>,
    refresh_token: Option<Secret>,
    #[serde(default, deserialize_with = "supplied")]
    token_type: Option<String>,
    org_id: Option<String>,
    #[serde(default, deserialize_with = "supplied")]
    error: Option<String>,
    error_description: Option<IgnoredAny>,
}

#[derive(Deserialize)]
struct User {
    id: String,
    email: String,
    error: Option<IgnoredAny>,
}

#[derive(Deserialize)]
struct Org {
    id: String,
    name: String,
}

async fn read<T: DeserializeOwned>(mut response: Response) -> Result<T> {
    ensure!(
        response.content_length().is_none_or(|n| n <= LIMIT as u64),
        INVALID
    );
    let mut body = Zeroizing::new(Vec::with_capacity(LIMIT));
    while let Some(chunk) = response.chunk().await.map_err(|_| anyhow!(FAILED))? {
        ensure!(chunk.len() <= LIMIT - body.len(), INVALID);
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| anyhow!(INVALID))
}

struct Issuer {
    client: Client,
    #[cfg(test)]
    local: Option<std::net::SocketAddr>,
}

impl Issuer {
    fn new() -> Result<Self> {
        let client = Client::builder()
            .https_only(!cfg!(test))
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .user_agent(format!("VARIANT-1 {PLUGIN}"))
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|_| anyhow!(FAILED))?;
        Ok(Self {
            client,
            #[cfg(test)]
            local: None,
        })
    }

    #[cfg(test)]
    fn fixture(address: std::net::SocketAddr) -> Result<Self> {
        ensure!(
            address.ip() == std::net::Ipv4Addr::LOCALHOST && address.port() != 0,
            INVALID
        );
        let mut issuer = Self::new()?;
        issuer.local = Some(address);
        Ok(issuer)
    }

    fn url(&self, path: &'static str) -> String {
        #[cfg(test)]
        if let Some(address) = self.local {
            return format!("http://{address}/console{path}");
        }
        format!("{ISSUER}{path}")
    }

    async fn post(&self, path: &'static str, payload: impl Serialize) -> Result<Response> {
        let mut data = Zeroizing::new(Vec::with_capacity(LIMIT));
        serde_json::to_writer(&mut *data, &payload).map_err(|_| anyhow!(INVALID))?;
        self.client
            .post(self.url(path))
            .header(header::ACCEPT, "application/json")
            .header(header::CONTENT_TYPE, "application/json")
            .header("x-opencode-plugin", PLUGIN)
            .body(Bytes::from_owner(data))
            .send()
            .await
            .map_err(|_| anyhow!(FAILED))
    }

    async fn get<T: DeserializeOwned>(&self, path: &'static str, access: &str) -> Result<T> {
        let bearer = Zeroizing::new(format!("Bearer {access}").into_bytes());
        let mut auth = header::HeaderValue::from_maybe_shared(Bytes::from_owner(bearer))
            .map_err(|_| anyhow!(INVALID))?;
        auth.set_sensitive(true);
        let response = self
            .client
            .get(self.url(path))
            .header(header::ACCEPT, "application/json")
            .header("x-opencode-plugin", PLUGIN)
            .header(header::AUTHORIZATION, auth)
            .send()
            .await
            .map_err(|_| anyhow!(FAILED))?;
        ensure!(response.status() == StatusCode::OK, FAILED);
        read(response).await
    }

    async fn request(self) -> Result<Grant> {
        let start = Instant::now();
        let response = self
            .post(
                "/auth/device/code",
                serde_json::json!({
                    "client_id": CLIENT_ID, "supports_org_scope": true
                }),
            )
            .await?;
        ensure!(response.status() == StatusCode::OK, FAILED);
        let raw: Reply = read(response).await?;
        ensure!(
            raw.issuer.as_deref().is_none_or(|v| v == ISSUER)
                && raw.error.is_none()
                && raw.error_description.is_none()
                && raw.access_token.is_none()
                && raw.refresh_token.is_none()
                && raw.org_id.is_none(),
            INVALID
        );
        let device_code = raw.device_code.ok_or_else(|| anyhow!(INVALID))?.0;
        let user_code = raw.user_code.ok_or_else(|| anyhow!(INVALID))?;
        ensure!(
            valid_secret(&device_code, 4096)
                && !user_code.contains(device_code.as_str())
                && (1..=64).contains(&user_code.len())
                && user_code
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                && user_code.bytes().any(|b| b.is_ascii_alphanumeric()),
            INVALID
        );
        verification(
            raw.verification_uri.as_deref().unwrap_or_default(),
            &user_code,
            false,
        )?;
        let verification_uri = verification(
            raw.verification_uri_complete.as_deref().unwrap_or_default(),
            &user_code,
            true,
        )?;
        let interval = raw.interval.unwrap_or_default();
        ensure!((1..=DEADLINE).contains(&interval), INVALID);
        let seconds = raw.expires_in.ok_or_else(|| anyhow!(INVALID))?;
        ensure!((1..=86_400).contains(&seconds), INVALID);
        let deadline = start + Duration::from_secs(seconds.min(DEADLINE));
        ensure!(Instant::now() < deadline, EXPIRED);
        Ok(Grant {
            issuer: self,
            verification_uri,
            user_code,
            device_code,
            interval: Duration::from_secs(interval),
            deadline,
        })
    }

    async fn exchange(&self, grant: &str, key: &str, value: &str) -> Result<Reply> {
        let fields = BTreeMap::from([
            ("client_id", CLIENT_ID),
            ("grant_type", grant),
            (key, value),
        ]);
        let response = self.post("/auth/device/token", fields).await?;
        let status = response.status();
        ensure!(
            matches!(status, StatusCode::OK | StatusCode::BAD_REQUEST),
            FAILED
        );
        let reply: Reply = read(response).await?;
        ensure!(
            reply.issuer.as_deref().is_none_or(|v| v == ISSUER)
                && reply.device_code.is_none()
                && reply.user_code.is_none()
                && reply.verification_uri.is_none()
                && reply.verification_uri_complete.is_none()
                && reply.interval.is_none(),
            INVALID
        );
        if reply.error.is_some() {
            ensure!(
                reply.access_token.is_none()
                    && reply.refresh_token.is_none()
                    && reply.org_id.is_none()
                    && reply.expires_in.is_none(),
                INVALID
            );
        } else {
            ensure!(
                status == StatusCode::OK && reply.error_description.is_none(),
                FAILED
            );
        }
        Ok(reply)
    }

    async fn verified(&self, reply: Reply, submitted: &str) -> Result<Tokens> {
        ensure!(
            reply.error.is_none() && reply.token_type.as_deref().is_none_or(|v| v == "Bearer"),
            FAILED
        );
        let access_token = reply.access_token.ok_or_else(|| anyhow!(INVALID))?.0;
        let refresh_token = reply.refresh_token.ok_or_else(|| anyhow!(INVALID))?.0;
        ensure!(
            valid_secret(&access_token, 32 * 1024)
                && valid_secret(&refresh_token, 16 * 1024)
                && access_token != refresh_token
                && access_token.as_str() != submitted,
            INVALID
        );
        let identity = |id: &str| {
            valid_id(id)
                && !id.contains(submitted)
                && !id.contains(access_token.as_str())
                && !id.contains(refresh_token.as_str())
        };
        ensure!(reply.org_id.as_deref().is_none_or(identity), INVALID);
        let lifetime = reply.expires_in.ok_or_else(|| anyhow!(INVALID))?;
        let expires_at = now()?
            .checked_add(lifetime)
            .ok_or_else(|| anyhow!(INVALID))?;
        ensure!(lifetime > 0 && expires_at <= 253_402_300_799, INVALID);
        let user: User = self.get("/api/user", &access_token).await?;
        ensure!(
            user.error.is_none() && identity(&user.id) && valid_label(&user.email),
            INVALID
        );
        let orgs: Vec<Org> = self.get("/api/orgs", &access_token).await?;
        let mut ids = BTreeSet::new();
        for org in orgs {
            ensure!(
                valid_id(&org.id) && valid_label(&org.name) && ids.insert(org.id),
                INVALID
            );
        }
        ensure!(
            reply.org_id.as_ref().is_none_or(|id| ids.contains(id)),
            INVALID
        );
        ensure!(expires_at > now()?, EXPIRED);
        Ok(Tokens {
            access_token,
            refresh_token,
            expires_at,
            user_id: user.id,
            org_id: reply.org_id,
        })
    }

    async fn refresh(&self, refresh_token: &str, expected_org: Option<&str>) -> Result<Tokens> {
        ensure!(
            valid_secret(refresh_token, 16 * 1024) && expected_org.is_none_or(valid_id),
            INVALID
        );
        timeout(Duration::from_secs(45), async {
            let mut reply = self
                .exchange("refresh_token", "refresh_token", refresh_token)
                .await?;
            ensure!(
                reply.error.is_none(),
                "Reconnect your OpenCode Console account"
            );
            if reply.org_id.is_none() {
                reply.org_id = expected_org.map(str::to_owned);
            }
            ensure!(reply.org_id.as_deref() == expected_org, INVALID);
            self.verified(reply, refresh_token).await
        })
        .await
        .map_err(|_| anyhow!(FAILED))?
    }

    async fn revoke(&self, refresh_token: &str) -> Result<()> {
        ensure!(valid_secret(refresh_token, 16 * 1024), INVALID);
        let fields = BTreeMap::from([
            ("client_id", CLIENT_ID),
            ("token", refresh_token),
            ("token_type_hint", "refresh_token"),
        ]);
        let response = timeout(
            Duration::from_secs(5),
            self.post("/auth/oauth/revoke", fields),
        )
        .await
        .map_err(|_| anyhow!(FAILED))??;
        ensure!(response.status().is_success(), FAILED);
        Ok(())
    }
}

pub(super) async fn request() -> Result<Grant> {
    Issuer::new()?.request().await
}

pub(super) async fn poll(grant: Grant) -> Result<Tokens> {
    timeout_at(grant.deadline, async {
        let mut interval = grant.interval;
        loop {
            sleep(interval).await;
            ensure!(Instant::now() < grant.deadline, EXPIRED);
            let reply = grant
                .issuer
                .exchange(DEVICE_GRANT, "device_code", &grant.device_code)
                .await?;
            match reply.error.as_deref() {
                Some("authorization_pending") => continue,
                Some("slow_down") => interval += Duration::from_secs(5),
                Some("expired_token") => return Err(anyhow!(EXPIRED)),
                Some(_) => return Err(anyhow!(FAILED)),
                None => {
                    let tokens = grant.issuer.verified(reply, &grant.device_code).await?;
                    ensure!(Instant::now() < grant.deadline, EXPIRED);
                    return Ok(tokens);
                }
            }
        }
    })
    .await
    .map_err(|_| anyhow!(EXPIRED))?
}

pub(super) async fn refresh(refresh_token: &str, expected_org: Option<&str>) -> Result<Tokens> {
    Issuer::new()?.refresh(refresh_token, expected_org).await
}

pub(super) async fn revoke(refresh_token: &str) -> Result<()> {
    Issuer::new()?.revoke(refresh_token).await
}

#[cfg(test)]
pub(super) async fn request_at(address: std::net::SocketAddr) -> Result<Grant> {
    Issuer::fixture(address)?.request().await
}

#[cfg(test)]
pub(super) async fn refresh_at(
    refresh_token: &str,
    expected_org: Option<&str>,
    address: std::net::SocketAddr,
) -> Result<Tokens> {
    Issuer::fixture(address)?
        .refresh(refresh_token, expected_org)
        .await
}

#[cfg(test)]
pub(super) async fn revoke_at(refresh_token: &str, address: std::net::SocketAddr) -> Result<()> {
    Issuer::fixture(address)?.revoke(refresh_token).await
}

#[cfg(test)]
mod tests;
