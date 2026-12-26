use super::{now, ChatProfile, CredentialError, CredentialStore, Discovery, ModelAccess, INVALID};
use crate::credentials::subscription;
use crate::models::builtin::{CODEX, CODEX_MODELS, XAI, XAI_BASE};
use crate::models::Endpoint;
use reqwest::header::HeaderValue;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

#[cfg(test)]
mod tests;

#[derive(Clone)]
pub(super) struct SubscriptionLease {
    google: Option<subscription::google::Source>,
    expires_at: u64,
    selector: PathBuf,
    sealed_access: Arc<zeroize::Zeroizing<String>>,
}

impl SubscriptionLease {
    pub(super) fn valid(&self) -> bool {
        self.google
            .as_ref()
            .is_none_or(subscription::google::Source::current)
            && now().is_ok_and(|at| at < self.expires_at)
            && self
                .selector
                .symlink_metadata()
                .is_ok_and(|entry| entry.is_file())
            && CredentialStore::open(&self.selector)
                .and_then(|store| store.unseal(&self.sealed_access))
                .is_ok()
    }
}

pub(super) fn enabled(cloud: &Value, provider: &str, at: u64) -> bool {
    subscription::permitted(cloud, provider)
        && subscription::active(provider, &cloud["oauth"][provider], at)
}

impl ModelAccess {
    pub(super) fn subscription_access(
        &self,
        settings: &Value,
        provider: &str,
        at: u64,
        mut profile: ChatProfile,
    ) -> Result<(ChatProfile, SubscriptionLease), CredentialError> {
        let record = &settings["cloud"]["oauth"][provider];
        let google = if provider == subscription::google::PROVIDER {
            let google = self.google.as_ref().ok_or(INVALID)?;
            let project = google
                .checked_project(&CredentialStore::open(&self.selector)?, record)
                .map_err(|_| INVALID)?;
            profile.google_project = Some(Arc::new(project));
            Some(google.clone())
        } else {
            None
        };
        let lease = SubscriptionLease {
            google,
            expires_at: record["expires_at"]
                .as_u64()
                .filter(|expiry| *expiry > at)
                .ok_or(CredentialError::StaleLease)?,
            selector: self.selector.clone(),
            sealed_access: Arc::new(zeroize::Zeroizing::new(
                record["access_token"]
                    .as_str()
                    .filter(|v| v.len() <= 524_288)
                    .ok_or(INVALID)?
                    .to_owned(),
            )),
        };
        if !lease
            .selector
            .symlink_metadata()
            .is_ok_and(|entry| entry.is_file())
        {
            return Err(CredentialError::StaleLease);
        }
        if let Some(account) = subscription::account_id(provider, record)? {
            let mut value = HeaderValue::from_str(account).map_err(|_| INVALID)?;
            value.set_sensitive(true);
            profile.headers.insert("chatgpt-account-id", value);
        }
        let store = CredentialStore::open(&self.selector)?;
        let attach = |key: &str| {
            if provider == subscription::CHATGPT {
                profile.with_bearer(key)
            } else {
                profile.with_api_key(key)
            }
        };
        #[cfg(test)]
        if self.inspect_historical_records && subscription::legacy_only(provider) {
            let fixture = subscription::inspect_token(&store, provider, record, at, attach)?
                .map_err(|_| CredentialError::InvalidToken)?;
            return Ok((fixture, lease));
        }
        let value = subscription::with_access(&store, provider, record, at, attach)?
            .map_err(|_| CredentialError::InvalidToken)?;
        Ok((value, lease))
    }

    pub fn subscription_discovery(
        &self,
        settings: &Value,
        provider: &str,
    ) -> Result<Discovery, CredentialError> {
        if !subscription::available(&settings["cloud"], provider) {
            return Err(INVALID);
        }
        let base = if provider == XAI {
            XAI_BASE
        } else {
            ChatProfile::subscription_base(provider).ok_or(INVALID)?
        };
        if settings["cloud"]["provider_options"][provider]
            .get("discover_models")
            .is_some_and(|value| value != true)
        {
            return Err(INVALID);
        }
        let mut grant = self.grant(settings, provider, base, true).ok_or(INVALID)?;
        let model = if provider == subscription::CHATGPT {
            // Discovery is independent of whether the previous list was empty.
            // This placeholder is only for constructing a GET request.
            "listing"
        } else if provider == XAI {
            crate::models::catalog::configured_model(&settings["cloud"], provider)
                .unwrap_or("grok-4.6")
        } else if matches!(
            provider,
            subscription::WORKSPACE | subscription::google::PROVIDER
        ) {
            settings["cloud"]["oauth"][provider]["workspace_models"][0]["id"]
                .as_str()
                .ok_or(INVALID)?
        } else {
            ChatProfile::subscription_default(provider).ok_or(INVALID)?
        };
        let profile = ChatProfile::subscription(provider, model).map_err(|_| INVALID)?;
        let valid = if provider == subscription::CHATGPT {
            profile.endpoint() == Endpoint::Responses
                && Discovery::target(&profile) == crate::models::chatgpt::MODELS
        } else if provider == XAI {
            profile.is_xai_subscription()
                && Discovery::target(&profile) == "https://api.x.ai/v1/models"
        } else if provider == subscription::google::PROVIDER {
            profile.endpoint() == Endpoint::Gemini
                && Discovery::target(&profile) == subscription::google::LIST
        } else if provider == subscription::WORKSPACE {
            Discovery::target(&profile) == subscription::WORKSPACE_LIST
        } else if provider == CODEX {
            profile.endpoint() == Endpoint::Responses && Discovery::target(&profile) == CODEX_MODELS
        } else {
            profile.endpoint() == Endpoint::Anthropic
                && Discovery::target(&profile) == format!("{base}/v1/models")
        };
        if !valid || grant.principal.is_none() {
            return Err(CredentialError::InvalidDestination);
        }
        let (profile, lease) = self.subscription_access(settings, provider, now()?, profile)?;
        let mut request = Discovery::new(profile, None).map_err(|_| INVALID)?;
        grant.subscription = Some(lease);
        grant.consumed = Some(Arc::new(AtomicBool::new(false)));
        request.grant = Some(grant);
        Ok(request)
    }
}
