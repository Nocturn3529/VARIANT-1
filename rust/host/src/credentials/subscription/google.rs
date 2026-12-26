#[cfg(test)]
mod enrollment;
#[cfg(test)]
pub use enrollment::Enrollment;
mod oauth;
mod project;
mod source;
#[cfg(all(unix, test))]
pub(crate) mod tests;

#[cfg(test)]
use super::{now, Account, Change, Grant, Pending};
use super::{secret, valid_login, INVALID};
use crate::credentials::CredentialStore;
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::path::Path;
use zeroize::Zeroizing;

pub use source::Source;
pub const PROVIDER: &str = "google-antigravity-native";
pub const BASE: &str = "https://daily-cloudcode-pa.googleapis.com";
pub const FLOW: &str = "authorization_code_pkce";
pub(crate) const STREAM: &str =
    "https://daily-cloudcode-pa.googleapis.com/v1internal:streamGenerateContent?alt=sse";
pub(crate) const LIST: &str =
    "https://daily-cloudcode-pa.googleapis.com/v1internal:fetchAvailableModels";
pub(crate) const AGENT: &str = "VARIANT-1/0.1 (Antigravity-compatible Google AI client)";

pub(crate) fn listing(data: &[u8]) -> Option<Vec<Value>> {
    project::parse(data).ok()
}

pub(crate) fn model(id: &str) -> bool {
    project::supported(id)
}

fn visible_models(value: &Value) -> bool {
    let Some(rows) = value
        .as_array()
        .filter(|list| (1..=500).contains(&list.len()))
    else {
        return false;
    };
    let mut previous = "";
    for row in rows {
        let Some(id) = row["id"].as_str() else {
            return false;
        };
        if !model(id) || id <= previous || !row.as_object().is_some_and(|obj| obj.len() == 1) {
            return false;
        }
        previous = id;
    }
    true
}

pub(super) fn owned(row: &Value) -> bool {
    row["provider"] == PROVIDER
        && row["auth_flow"] == FLOW
        && row["client_id"].as_str().is_some_and(oauth::valid_id)
        && row["scope"].as_str().is_some_and(oauth::valid_scope)
        && row["subject"].as_str().is_some_and(valid_login)
        && super::sealed(&row["google_project"])
        && visible_models(&row["workspace_models"])
        && row.get("listing_unavailable").is_none_or(Value::is_boolean)
}

fn hash(parts: &[&str]) -> String {
    let mut hash = Sha256::new();
    hash.update(b"variant1.google.subscription.v1");
    for part in parts {
        hash.update([0]);
        hash.update(part.as_bytes());
    }
    format!("{:x}", hash.finalize())
}

pub(super) fn principal(login: &str, row: &Value) -> Option<String> {
    Some(hash(&[
        login,
        row["client_id"].as_str()?,
        row["subject"].as_str()?,
        row["google_project"].as_str()?,
    ]))
}

fn signature(source: &Source, row: &Value) -> Result<String> {
    let mut bound = row.clone();
    bound
        .as_object_mut()
        .context(INVALID)?
        .remove("google_receipt");
    Ok(hash(&[
        "receipt",
        &source.binding,
        &serde_json::to_string(&bound)?,
    ]))
}

fn sign(source: &Source, store: &CredentialStore, row: &mut Value) -> Result<()> {
    ensure!(source.current() && super::owned(PROVIDER, row), INVALID);
    row["google_receipt"] = store.seal(&signature(source, row)?)?.encoded().into();
    Ok(())
}

impl Source {
    pub(crate) fn checked_project(
        &self,
        store: &CredentialStore,
        row: &Value,
    ) -> Result<Zeroizing<String>> {
        ensure!(
            self.current() && row["client_id"] == self.id() && super::owned(PROVIDER, row),
            INVALID
        );
        let stamp = signature(self, row)?;
        ensure!(
            secret(store, &row["google_receipt"], |v| v == stamp)?,
            INVALID
        );
        let id = secret(store, &row["google_project"], |v| {
            Zeroizing::new(v.to_owned())
        })?;
        ensure!(project::valid_project(&id), INVALID);
        Ok(id)
    }

    pub fn verifies(&self, key: &Path, row: &Value) -> bool {
        CredentialStore::open(key).is_ok_and(|store| self.checked_project(&store, row).is_ok())
    }

    pub fn update_listing(&self, key: &Path, row: &mut Value, details: &[Value]) -> Result<()> {
        let store = CredentialStore::open(key)?;
        self.checked_project(&store, row)?;
        let mut next = row.clone();
        if details.is_empty() {
            next["listing_unavailable"] = true.into();
        } else {
            next["workspace_models"] = details.to_vec().into();
            next.as_object_mut()
                .context(INVALID)?
                .remove("listing_unavailable");
            ensure!(
                visible_models(&next["workspace_models"])
                    && no_reflection(&next, self.guard_secret()),
                INVALID
            );
            for field in ["access_token", "refresh_token", "google_project"] {
                ensure!(
                    secret(&store, &row[field], |v| no_reflection(&next, v))?,
                    INVALID
                );
            }
        }
        sign(self, &store, &mut next)?;
        *row = next;
        Ok(())
    }
}

fn no_reflection(row: &Value, value: &str) -> bool {
    !value.is_empty()
        && row["workspace_models"].as_array().is_some_and(|list| {
            list.iter()
                .all(|r| r["id"].as_str().is_some_and(|name| !name.contains(value)))
        })
}

#[cfg(test)]
pub(super) struct Authorization {
    source: Source,
    grant: oauth::Grant,
    enroll: Enrollment,
}

#[cfg(test)]
impl Authorization {
    pub(super) fn verification(&self) -> (&str, &str, u64) {
        (self.grant.url(), "", self.grant.expires())
    }

    pub(super) async fn complete(
        self,
        account: Account,
        mut row: Value,
        current: impl Fn() -> bool + Send + Sync,
    ) -> Result<Change> {
        let live = || current() && self.source.current() && account.verify().is_ok();
        ensure!(live(), INVALID);
        let tokens = self.grant.authorize(live).await?;
        ensure!(live(), INVALID);
        let identity = self
            .source
            .identify(&tokens.access_token, None, self.enroll, live)
            .await?;
        ensure!(live(), INVALID);
        let models = self.source.models(&tokens.access_token, live).await?;
        ensure!(live(), INVALID);
        row["auth_flow"] = FLOW.into();
        row["client_id"] = self.source.id().into();
        ensure!(identity.tier.len() <= 256, INVALID);
        row["subject"] = hash(&["subject", &identity.account_id, &identity.project_id]).into();
        row["workspace_models"] = models.into();
        ensure!(no_reflection(&row, &identity.project_id), INVALID);
        row["google_project"] = account.store.seal(&identity.project_id)?.encoded().into();
        account.google_change(&self.source, tokens, row)
    }
}

#[cfg(test)]
impl Account {
    pub async fn start_google(self, source: &Source, enroll: Enrollment) -> Result<Pending> {
        ensure!(!super::legacy_only(PROVIDER), INVALID);
        self.google_handshake(source, enroll).await
    }

    async fn google_handshake(self, source: &Source, enroll: Enrollment) -> Result<Pending> {
        ensure!(self.provider == PROVIDER && source.current(), INVALID);
        self.verify()?;
        let grant = source.client.clone().start().await?;
        ensure!(source.current(), INVALID);
        Ok(Pending {
            account: self,
            grant: Grant::Google(Box::new(Authorization {
                source: source.clone(),
                grant,
                enroll,
            })),
        })
    }

    pub async fn refresh_google(
        self,
        source: &Source,
        row: Value,
        current: impl Fn() -> bool + Send + Sync,
    ) -> Result<Change> {
        ensure!(!super::legacy_only(PROVIDER), INVALID);
        self.google_renew(source, row, current).await
    }

    async fn google_renew(
        self,
        source: &Source,
        row: Value,
        current: impl Fn() -> bool + Send + Sync,
    ) -> Result<Change> {
        ensure!(
            self.provider == PROVIDER && Self::due(PROVIDER, &row, now()?),
            INVALID
        );
        self.verify()?;
        let original = source.checked_project(&self.store, &row)?;
        let token = secret(&self.store, &row["refresh_token"], |v| {
            Zeroizing::new(v.to_owned())
        })?;
        let live = || current() && source.current() && self.verify().is_ok();
        ensure!(live(), INVALID);
        let previous = row["scope"].as_str().context(INVALID)?;
        let tokens = source.client.refresh(&token, previous).await?;
        ensure!(live(), INVALID);
        let identity = source
            .identify(
                &tokens.access_token,
                Some(&original),
                Enrollment::default(),
                live,
            )
            .await?;
        ensure!(
            live()
                && identity.project_id == original.as_str()
                && row["subject"] == hash(&["subject", &identity.account_id, &identity.project_id]),
            INVALID
        );
        self.google_change(source, tokens, row)
    }

    fn google_change(
        self,
        source: &Source,
        tokens: oauth::Tokens,
        mut row: Value,
    ) -> Result<Change> {
        ensure!(
            self.provider == PROVIDER
                && row["client_id"] == source.id()
                && no_reflection(&row, source.guard_secret())
                && no_reflection(&row, &tokens.access_token)
                && no_reflection(&row, &tokens.refresh_token),
            INVALID
        );
        row["scope"] = tokens.scope.into();
        let mut change = self.seal_tokens(
            &tokens.access_token,
            &tokens.refresh_token,
            tokens.expires_at,
            row,
        )?;
        sign(source, &change.account.store, &mut change.row)?;
        source.checked_project(&change.account.store, &change.row)?;
        Ok(change)
    }
}
