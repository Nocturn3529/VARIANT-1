use super::{now, ChatProfile, CredentialError, CredentialStore, Discovery, ModelAccess, INVALID};
use crate::credentials::subscription;
use crate::models::{Endpoint, ResponseError};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

#[cfg(test)]
mod tests;

#[derive(Clone)]
pub(super) struct SubscriptionLease {
    expires_at: u64,
    selector: PathBuf,
}

impl SubscriptionLease {
    pub(super) fn valid(&self) -> bool {
        now().is_ok_and(|at| at < self.expires_at)
            && self
                .selector
                .symlink_metadata()
                .is_ok_and(|entry| entry.is_file())
    }
}

pub(super) fn enabled(cloud: &Value, provider: &str, at: u64) -> bool {
    subscription::permitted(cloud, provider)
        && subscription::active(provider, &cloud["oauth"][provider], at)
}

impl ModelAccess {
    pub(super) fn subscription_access<T>(
        &self,
        settings: &Value,
        provider: &str,
        at: u64,
        apply: impl FnOnce(&str) -> Result<T, ResponseError>,
    ) -> Result<(T, SubscriptionLease), CredentialError> {
        let record = &settings["cloud"]["oauth"][provider];
        let lease = SubscriptionLease {
            expires_at: record["expires_at"]
                .as_u64()
                .filter(|expiry| *expiry > at)
                .ok_or(CredentialError::StaleLease)?,
            selector: self.selector.clone(),
        };
        if !lease.valid() {
            return Err(CredentialError::StaleLease);
        }
        let store = CredentialStore::open(&self.selector)?;
        let value = subscription::with_access(&store, provider, record, at, apply)?
            .map_err(|_| CredentialError::InvalidToken)?;
        Ok((value, lease))
    }

    pub fn subscription_discovery(
        &self,
        settings: &Value,
        provider: &str,
    ) -> Result<Discovery, CredentialError> {
        let base = ChatProfile::subscription_base(provider).ok_or(INVALID)?;
        if settings["cloud"]["provider_options"][provider]
            .get("discover_models")
            .is_some_and(|value| value != true)
        {
            return Err(INVALID);
        }
        let mut grant = self.grant(settings, provider, base, true).ok_or(INVALID)?;
        let profile = ChatProfile::subscription(provider, "models").map_err(|_| INVALID)?;
        if profile.endpoint() != Endpoint::Anthropic
            || Discovery::target(&profile) != format!("{base}/v1/models")
        {
            return Err(CredentialError::InvalidDestination);
        }
        let (mut request, lease) = self.subscription_access(settings, provider, now()?, |key| {
            Discovery::new(profile, Some(key))
        })?;
        grant.subscription = Some(lease);
        grant.consumed = Some(Arc::new(AtomicBool::new(false)));
        request.grant = Some(grant);
        Ok(request)
    }
}
