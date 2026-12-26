mod catalog;
#[cfg(test)]
mod identity;
#[cfg(test)]
mod tests;

#[cfg(test)]
use super::AGENT;
#[cfg(test)]
use super::BASE;
use anyhow::{anyhow, ensure, Result};
pub(crate) use catalog::{parse, supported};
#[cfg(test)]
use reqwest::{header, Client, StatusCode};
use serde::de::DeserializeOwned;
#[cfg(test)]
use serde_json::{json, Value};
#[cfg(test)]
use std::{fmt, time::Duration};
#[cfg(test)]
use zeroize::Zeroizing;

#[cfg(test)]
const USER: &str = "https://www.googleapis.com";
const INVALID: &str = "Invalid Google AI subscription response.";
#[cfg(test)]
const FAILED: &str = "Could not verify Google AI subscription access.";
#[cfg(test)]
const STALE: &str = "Google AI subscription verification is no longer current.";
const MODEL_LIMIT: usize = 2 * 1024 * 1024;

#[cfg(test)]
pub(crate) struct Identity {
    pub(crate) project_id: String,
    pub(crate) tier: String,
    pub(crate) account_id: String,
}

#[cfg(test)]
#[derive(Debug)]
pub struct EnrollmentUnconfirmed;

#[cfg(test)]
impl fmt::Display for EnrollmentUnconfirmed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Google AI free-tier enrollment could not be confirmed. Check your account before trying again.")
    }
}

#[cfg(test)]
impl std::error::Error for EnrollmentUnconfirmed {}

pub(crate) fn valid_project(id: &str) -> bool {
    (6..=30).contains(&id.len())
        && id.as_bytes()[0].is_ascii_lowercase()
        && id.as_bytes()[id.len() - 1].is_ascii_alphanumeric()
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

#[cfg(test)]
fn operation_name(name: &str) -> bool {
    name.strip_prefix("operations/").is_some_and(|id| {
        (1..=256).contains(&id.len())
            && id.as_bytes()[0].is_ascii_alphanumeric()
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._~-".contains(&b))
    })
}

fn decode<T: DeserializeOwned>(data: &[u8]) -> Result<T> {
    ensure!(data.trim_ascii_start().starts_with(b"{"), INVALID);
    serde_json::from_slice(data).map_err(|_| anyhow!(INVALID))
}

#[cfg(test)]
#[derive(Clone, Copy)]
enum Route<'a> {
    Load(Option<&'a str>),
    Enroll,
    Poll(&'a str),
    User,
    Models,
}

#[cfg(test)]
struct Check<'a, F> {
    client: Client,
    access: &'a str,
    still_current: F,
    stale: bool,
    enrolling: bool,
    approval: super::Enrollment,
    #[cfg(test)]
    local: Option<std::net::SocketAddr>,
}

#[cfg(test)]
impl<'a, F: Fn() -> bool + Send> Check<'a, F> {
    fn new(access: &'a str, still_current: F) -> Result<Self> {
        ensure!(
            (1..=32 * 1024).contains(&access.len()) && access.bytes().all(|b| b.is_ascii_graphic()),
            FAILED
        );
        let bearer = Zeroizing::new(format!("Bearer {access}"));
        let mut auth = header::HeaderValue::from_str(&bearer).map_err(|_| anyhow!(FAILED))?;
        auth.set_sensitive(true);
        let mut headers = header::HeaderMap::new();
        headers.insert(header::AUTHORIZATION, auth);
        headers.insert(
            header::CONTENT_TYPE,
            header::HeaderValue::from_static("application/json"),
        );
        let client = Client::builder()
            .https_only(!cfg!(test))
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .user_agent(AGENT)
            .default_headers(headers)
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|_| anyhow!(FAILED))?;
        Ok(Self {
            client,
            access,
            still_current,
            stale: false,
            enrolling: false,
            approval: super::Enrollment::default(),
            #[cfg(test)]
            local: None,
        })
    }

    fn current(&mut self) -> Result<()> {
        self.stale |= !(self.still_current)();
        ensure!(!self.stale, STALE);
        Ok(())
    }

    async fn request(&mut self, route: Route<'_>) -> Result<Zeroizing<Vec<u8>>> {
        #[cfg(not(test))]
        let origin = if matches!(route, Route::User) {
            USER
        } else {
            BASE
        };
        #[cfg(test)]
        let origin = match self.local {
            Some(addr) => {
                ensure!(
                    addr.ip() == std::net::Ipv4Addr::LOCALHOST && addr.port() != 0,
                    FAILED
                );
                format!("http://{addr}")
            }
            None => return Err(anyhow!(FAILED)),
        };
        let request = match route {
            Route::Load(project) => {
                let mut body = json!({"metadata":{"ideType":"ANTIGRAVITY"}});
                if let Some(id) = project {
                    ensure!(valid_project(id), INVALID);
                    body["cloudaicompanionProject"] = id.into();
                }
                self.client
                    .post(format!("{origin}/v1internal:loadCodeAssist"))
                    .json(&body)
            }
            Route::Enroll => {
                ensure!(!self.enrolling, INVALID);
                self.client
                    .post(format!("{origin}/v1internal:onboardUser"))
                    .json(&json!({"tierId":"free-tier","metadata":{"ideType":"ANTIGRAVITY"}}))
            }
            Route::Poll(name) => {
                ensure!(self.enrolling && operation_name(name), INVALID);
                self.client.get(format!("{origin}/v1internal/{name}"))
            }
            Route::User => self
                .client
                .get(format!("{origin}/oauth2/v1/userinfo?alt=json")),
            Route::Models => self
                .client
                .post(format!("{origin}/v1internal:fetchAvailableModels"))
                .json(&json!({})),
        }
        .build()
        .map_err(|_| anyhow!(FAILED))?;
        self.current()?;
        if matches!(route, Route::Enroll) {
            ensure!(self.approval.begin(), STALE);
            self.enrolling = true;
        }
        let mut response = self
            .client
            .execute(request)
            .await
            .map_err(|_| anyhow!(FAILED))?;
        ensure!(response.status() == StatusCode::OK, FAILED);
        let limit = if matches!(route, Route::Models) {
            MODEL_LIMIT
        } else {
            256 * 1024
        };
        ensure!(
            response
                .content_length()
                .is_none_or(|bytes| bytes <= limit as u64),
            INVALID
        );
        let mut data = Zeroizing::new(Vec::new());
        while let Some(chunk) = response.chunk().await.map_err(|_| anyhow!(FAILED))? {
            ensure!(chunk.len() <= limit - data.len(), INVALID);
            data.extend_from_slice(&chunk);
        }
        Ok(data)
    }
}

#[cfg(test)]
impl super::Source {
    fn checked_client<'a, F: Fn() -> bool + Send>(
        &self,
        access: &'a str,
        current: F,
    ) -> Result<Check<'a, F>> {
        let check = Check::new(access, current)?;
        #[cfg(test)]
        let check = Check {
            local: self.client.local,
            ..check
        };
        Ok(check)
    }

    pub(super) async fn identify(
        &self,
        access: &str,
        expected: Option<&str>,
        allow_free_enrollment: super::Enrollment,
        current: impl Fn() -> bool + Send,
    ) -> Result<Identity> {
        self.checked_client(access, current)?
            .identify(expected, allow_free_enrollment)
            .await
    }

    pub(super) async fn models(
        &self,
        access: &str,
        current: impl Fn() -> bool + Send,
    ) -> Result<Vec<Value>> {
        self.checked_client(access, current)?.list().await
    }
}
