//! OpenAI's public-client endpoints. No redirects, shared browser cookies,
//! bearer forwarding, API key fallback or automatic retries of token grants.
use super::{identity, now, INVALID};
use anyhow::{ensure, Context, Result};
use axum::body::Bytes;
use reqwest::{header, Client, RequestBuilder, Response, StatusCode};
use serde::{de::IgnoredAny, Deserialize, Deserializer};
use std::time::Duration;
use zeroize::Zeroizing;

pub(super) const AUTHORIZE: &str = "https://auth.openai.com/api/accounts/authorize";
pub(super) const RESOURCE: &str = "https://api.openai.com/v1";
const TOKEN: &str = "https://auth.openai.com/api/accounts/oauth/token";
const KEYS: &str = "https://auth.openai.com/.well-known/jwks.json";
const REVOKE: &str = "https://auth.openai.com/api/accounts/oauth/revoke";
const LIMIT: usize = 128 * 1024;

fn secret<'de, D: Deserializer<'de>>(de: D) -> Result<Option<Zeroizing<String>>, D::Error> {
    String::deserialize(de).map(|value| Some(Zeroizing::new(value)))
}

fn scope<'de, D: Deserializer<'de>>(de: D) -> Result<Option<String>, D::Error> {
    String::deserialize(de).map(Some)
}

#[derive(Deserialize)]
struct ResponseBody {
    #[serde(default, deserialize_with = "secret")]
    access_token: Option<Zeroizing<String>>,
    #[serde(default, deserialize_with = "secret")]
    refresh_token: Option<Zeroizing<String>>,
    #[serde(default, deserialize_with = "secret")]
    id_token: Option<Zeroizing<String>>,
    expires_in: u64,
    token_type: String,
    #[serde(default, deserialize_with = "scope")]
    scope: Option<String>,
    error: Option<IgnoredAny>,
    error_description: Option<IgnoredAny>,
}

pub(super) struct Tokens {
    pub access: Zeroizing<String>,
    pub refresh: Zeroizing<String>,
    pub id_token: Option<Zeroizing<String>>,
    pub expires_at: u64,
    pub scope: String,
}

fn valid_token(value: &str) -> bool {
    (1..=32 * 1024).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_graphic())
}

impl ResponseBody {
    fn tokens(self, prior: Option<(&str, &str)>) -> Result<Tokens> {
        ensure!(
            self.error.is_none()
                && self.error_description.is_none()
                && self.token_type.eq_ignore_ascii_case("bearer")
                && self.expires_in > 0,
            INVALID
        );
        let access = self.access_token.context(INVALID)?;
        let refresh = self
            .refresh_token
            .or_else(|| prior.map(|(token, _)| Zeroizing::new(token.to_owned())));
        ensure!(
            valid_token(&access)
                && refresh
                    .as_ref()
                    .is_none_or(|v| valid_token(v) && v != &access)
                && self
                    .id_token
                    .as_ref()
                    .is_none_or(|v| valid_token(v) && v != &access),
            INVALID
        );
        let expires_at = now()?
            .checked_add(self.expires_in)
            .filter(|v| *v <= 253_402_300_799)
            .context(INVALID)?;
        // RFC 6749 permits omission of an unchanged scope on refresh. A new
        // login must prove the plan permission in the token response itself.
        let scope = self
            .scope
            .or_else(|| prior.map(|(_, value)| value.to_owned()))
            .unwrap_or_default();
        ensure!(super::plan_scope(&scope), super::PlanRequired);
        Ok(Tokens {
            access,
            refresh: refresh.unwrap_or_default(),
            id_token: self.id_token,
            expires_at,
            scope,
        })
    }
}

pub(super) struct Issuer {
    http: Client,
    #[cfg(test)]
    local: Option<std::net::SocketAddr>,
}

async fn body(mut response: Response, max: usize) -> Result<Zeroizing<Vec<u8>>> {
    ensure!(
        response.status() == StatusCode::OK
            && response
                .content_length()
                .is_none_or(|len| len <= max as u64),
        INVALID
    );
    let mut data = Zeroizing::new(Vec::new());
    while let Some(bytes) = response.chunk().await.ok().context(INVALID)? {
        ensure!(bytes.len() <= max - data.len(), INVALID);
        data.extend_from_slice(&bytes);
    }
    Ok(data)
}

impl Issuer {
    pub(super) fn new() -> Result<Self> {
        let http = Client::builder()
            .user_agent(concat!("VARIANT-1/", env!("CARGO_PKG_VERSION")))
            .https_only(!cfg!(test))
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(20))
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .no_proxy()
            .build()
            .ok()
            .context(INVALID)?;
        Ok(Self {
            http,
            #[cfg(test)]
            local: None,
        })
    }

    #[cfg(test)]
    pub(super) fn fixture(address: std::net::SocketAddr) -> Self {
        assert!(address.ip().is_loopback() && address.port() > 0);
        let mut instance = Self::new().unwrap();
        instance.local = Some(address);
        instance
    }

    fn url(&self, url: &'static str) -> String {
        #[cfg(test)]
        if let Some(local) = self.local {
            return format!("http://{local}{}", reqwest::Url::parse(url).unwrap().path());
        }
        url.to_owned()
    }

    fn form(&self, url: &'static str, fields: &[(&str, &str)]) -> RequestBuilder {
        const HEX: &[u8; 16] = b"0123456789ABCDEF";
        let mut data = Zeroizing::new(Vec::with_capacity(
            fields.iter().map(|(k, v)| k.len() + 2 + 3 * v.len()).sum(),
        ));
        for (k, v) in fields {
            if !data.is_empty() {
                data.push(b'&');
            }
            data.extend_from_slice(k.as_bytes());
            data.push(b'=');
            for byte in v.bytes() {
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
        self.http
            .post(self.url(url))
            .header(header::ACCEPT, "application/json")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Bytes::from_owner(data))
    }

    async fn token(&self, fields: &[(&str, &str)], prior: Option<(&str, &str)>) -> Result<Tokens> {
        let response = self
            .form(TOKEN, fields)
            .send()
            .await
            .ok()
            .context(INVALID)?;
        let bytes = body(response, LIMIT).await?;
        serde_json::from_slice::<ResponseBody>(&bytes)
            .ok()
            .context(INVALID)?
            .tokens(prior)
    }

    pub(super) async fn exchange(
        &self,
        client: &str,
        redirect: &str,
        code: &str,
        verifier: &str,
    ) -> Result<Tokens> {
        self.token(
            &[
                ("grant_type", "authorization_code"),
                ("client_id", client),
                ("redirect_uri", redirect),
                ("code", code),
                ("code_verifier", verifier),
                ("resource", RESOURCE),
            ],
            None,
        )
        .await
    }

    pub(super) async fn refresh(&self, client: &str, refresh: &str, scope: &str) -> Result<Tokens> {
        ensure!(valid_token(refresh), INVALID);
        self.token(
            &[
                ("grant_type", "refresh_token"),
                ("client_id", client),
                ("refresh_token", refresh),
                ("resource", RESOURCE),
            ],
            Some((refresh, scope)),
        )
        .await
    }

    pub(super) async fn verify(
        &self,
        id_token: &str,
        client: &str,
        nonce: Option<&str>,
    ) -> Result<String> {
        let response = self
            .http
            .get(self.url(KEYS))
            .header(header::ACCEPT, "application/json")
            .send()
            .await
            .ok()
            .context(INVALID)?;
        let data = body(response, LIMIT).await?;
        let keys: identity::Keys = serde_json::from_slice(&data).ok().context(INVALID)?;
        keys.verify(id_token, client, nonce, now()?)
    }

    pub(super) async fn listing(&self, tokens: &Tokens) -> Result<Vec<serde_json::Value>> {
        use crate::models::chatgpt;
        let response = self
            .http
            .get(self.url(chatgpt::MODELS))
            .header(header::ACCEPT, "application/json")
            .bearer_auth(tokens.access.as_str())
            .send()
            .await
            .ok()
            .context(INVALID)?;
        let data = body(response, 2 * 1024 * 1024).await?;
        let rows = chatgpt::listing(&data).context(INVALID)?;
        let visible = serde_json::to_string(&rows)?;
        for secret in [
            Some(&tokens.access),
            Some(&tokens.refresh),
            tokens.id_token.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            ensure!(
                secret.is_empty() || !visible.contains(secret.as_str()),
                INVALID
            );
        }
        Ok(rows)
    }

    pub(super) async fn revoke(&self, client: &str, refresh: &str) -> Result<()> {
        ensure!(valid_token(refresh), INVALID);
        for attempt in 0..2 {
            let response = self
                .form(
                    REVOKE,
                    &[
                        ("client_id", client),
                        ("token_type_hint", "refresh_token"),
                        ("token", refresh),
                    ],
                )
                .timeout(Duration::from_secs(4))
                .send()
                .await;
            match response {
                Ok(reply) if !reply.status().is_server_error() => {
                    ensure!(body(reply, 0).await?.is_empty(), INVALID);
                    return Ok(());
                }
                _ if attempt == 0 => tokio::time::sleep(Duration::from_millis(600)).await,
                _ => break,
            }
        }
        anyhow::bail!(INVALID)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_omitted_refresh_scope_and_credential_preserve_the_previous_values() {
        let prior = Some(("refresh-only", super::super::SCOPES));
        let base = serde_json::json!({"access_token":"next-access","expires_in":3600,"token_type":"Bearer"});
        let parse = |row| serde_json::from_value::<ResponseBody>(row).map_err(anyhow::Error::from);
        assert!(parse(base.clone()).unwrap().tokens(None).is_err());
        let tokens = parse(base.clone()).unwrap().tokens(prior).unwrap();
        assert_eq!(tokens.scope, super::super::SCOPES);
        assert_eq!(tokens.refresh.as_str(), "refresh-only");
        for field in ["scope", "refresh_token", "id_token"] {
            for invalid in [serde_json::Value::Null, "".into(), false.into()] {
                let mut row = base.clone();
                row[field] = invalid;
                assert!(parse(row).and_then(|body| body.tokens(prior)).is_err());
            }
        }
        let mut downgraded = base;
        downgraded["scope"] = "openid profile".into();
        assert!(parse(downgraded)
            .unwrap()
            .tokens(prior)
            .is_err_and(|e| e.is::<super::super::PlanRequired>()));
    }
}
