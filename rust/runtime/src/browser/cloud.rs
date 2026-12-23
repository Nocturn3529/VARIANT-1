mod provider;
mod receipt;
#[cfg(test)]
mod tests;

use crate::bridge::Cancellation;
use anyhow::{bail, ensure, Context, Result};
use provider::{Action, Auth, Provider, UNCONFIRMED};
pub(super) use receipt::outstanding_provider;
use receipt::{Journal, State};
use reqwest::{Client, StatusCode};
use serde_json::Value;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

pub type CredentialLookup = Arc<dyn Fn(&str, &str) -> Result<Option<String>> + Send + Sync>;

const CREATE_UNKNOWN: &str = "Cloud browser creation was interrupted without a confirmed receipt. Check the provider's sessions before reconnecting.";
const RELEASE_UNKNOWN: &str =
    "Cloud browser release is unconfirmed. Check the provider's sessions before reconnecting.";

pub(super) fn pending(root: &Path, provider: &str) -> Result<bool> {
    Ok(Journal::open(root, Provider::parse(provider)?)?.state() != State::Closed)
}

pub(super) struct CloudLease {
    journal: Journal,
    provider: Provider,
    project: String,
    lookup: CredentialLookup,
    client: Client,
    #[cfg(test)]
    fixture: Option<std::net::SocketAddr>,
}

impl CloudLease {
    pub(super) fn open(root: &Path, selection: &Value, lookup: CredentialLookup) -> Result<Self> {
        ensure!(
            selection.get("mode").is_none_or(|mode| mode == "cloud"),
            "Expected a cloud browser profile."
        );
        let provider = Provider::parse(selection["cloud_provider"].as_str().unwrap_or_default())?;
        let project = if provider == Provider::Browserbase {
            let project = selection["project_id"].as_str().unwrap_or_default();
            ensure!(
                (1..=200).contains(&project.len())
                    && project
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')),
                "Browserbase requires a valid project ID."
            );
            project.to_owned()
        } else {
            String::new()
        };
        let journal = Journal::open(root, provider)?;
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .http1_only()
            .pool_max_idle_per_host(0)
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .build()
            .ok()
            .context("Cloud browser transport is unavailable.")?;
        Ok(Self {
            journal,
            provider,
            project,
            lookup,
            client,
            #[cfg(test)]
            fixture: None,
        })
    }

    fn authenticate(&self) -> Result<Auth> {
        self.journal.check()?;
        if matches!(self.journal.state(), State::Creating | State::Unknown)
            && self.journal.id().is_none()
        {
            bail!(CREATE_UNKNOWN);
        }
        Auth::resolve(
            &self.lookup,
            self.provider,
            &self.project,
            self.journal.scope()?,
        )
    }

    pub(super) async fn connect(&mut self, cancel: &Cancellation) -> Result<String> {
        ensure!(!cancel.is_cancelled(), "Cloud browser operation cancelled.");
        let auth = self.authenticate()?;
        if self.journal.state() == State::Unknown {
            self.confirm_release(&auth, cancel).await?;
        }
        if self.journal.state() == State::Active {
            let id = self.journal.id().context(UNCONFIRMED)?.to_owned();
            let proved = self.journal.verified(&auth)?;
            if let Some(session) = self.probe(&auth, &id, proved, cancel).await? {
                self.journal.check()?;
                if !proved {
                    self.journal.save(State::Active, Some((&auth, &id)))?;
                }
                ensure!(!cancel.is_cancelled(), "Cloud browser operation cancelled.");
                return session.endpoint(self.provider);
            }
            self.journal.save(State::Closed, None)?;
        }
        ensure!(!cancel.is_cancelled(), "Cloud browser operation cancelled.");
        self.journal.save(State::Creating, None)?;
        let reply = self.request(&auth, Action::Create, cancel).await;
        if let Ok(response) = &reply {
            if matches!(
                response.status,
                StatusCode::BAD_REQUEST
                    | StatusCode::UNAUTHORIZED
                    | StatusCode::FORBIDDEN
                    | StatusCode::NOT_FOUND
                    | StatusCode::METHOD_NOT_ALLOWED
                    | StatusCode::UNPROCESSABLE_ENTITY
            ) {
                self.journal.save(State::Closed, None)?;
                response.check()?;
            }
        }
        let session = reply.and_then(|reply| reply.session()).and_then(|session| {
            session.validate(&self.project)?;
            auth.check_id(session.id.as_deref().context(UNCONFIRMED)?)?;
            Ok(session)
        });
        let session = match session {
            Ok(session) => session,
            Err(error) => {
                self.journal.save(State::Unknown, None)?;
                return Err(error.context(CREATE_UNKNOWN));
            }
        };
        let id = session.id.as_deref().context(UNCONFIRMED)?;
        self.journal.save(State::Active, Some((&auth, id)))?;
        ensure!(
            session.active()?,
            "Cloud browser session has already ended."
        );
        ensure!(!cancel.is_cancelled(), "Cloud browser operation cancelled.");
        session.endpoint(self.provider)
    }

    async fn confirm_release(&mut self, auth: &Auth, cancel: &Cancellation) -> Result<()> {
        ensure!(self.journal.verified(auth)?, UNCONFIRMED);
        let id = self.journal.id().context(UNCONFIRMED)?;
        ensure!(
            self.probe(auth, id, true, cancel)
                .await
                .context(RELEASE_UNKNOWN)?
                .is_none(),
            RELEASE_UNKNOWN
        );
        self.journal.save(State::Closed, None)
    }

    pub(super) async fn close(&mut self) -> Result<()> {
        if self.journal.state() == State::Closed {
            return self.journal.check();
        }
        let auth = self.authenticate()?;
        let cancel = Cancellation::default();
        if self.journal.state() == State::Unknown {
            return self.confirm_release(&auth, &cancel).await;
        }
        let id = self.journal.id().context(UNCONFIRMED)?.to_owned();
        if !self.journal.verified(&auth)? && self.probe(&auth, &id, false, &cancel).await?.is_none()
        {
            return self.journal.save(State::Closed, None);
        }
        self.journal.save(State::Unknown, Some((&auth, &id)))?;
        let reply = self
            .request(&auth, Action::Release(&id), &cancel)
            .await
            .context(RELEASE_UNKNOWN)?;
        if reply
            .released(self.provider, &id, &self.project)
            .context(RELEASE_UNKNOWN)?
        {
            self.journal.save(State::Closed, None)
        } else {
            self.confirm_release(&auth, &cancel).await
        }
    }
}
