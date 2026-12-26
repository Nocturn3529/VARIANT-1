mod desktop;
mod desktop_session;
pub use desktop_session::DesktopSession;
mod subscriptions;

use super::builtin::{XAI, XAI_BASE};
use super::{ChatClient, ChatProfile, Discovery, ModelCatalog, ResponseError};
use crate::credentials::{subscription, CredentialError, CredentialPools, CredentialStore};
use reqwest::Url;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::{SystemTime, UNIX_EPOCH};

const INVALID: CredentialError = CredentialError::InvalidSettings;

fn now() -> Result<u64, CredentialError> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| CredentialError::Unavailable)?
        .as_secs())
}

fn snapshot(settings: &Value, provider: &str) -> Result<[u8; 32], CredentialError> {
    let cloud = &settings["cloud"];
    let mut hash = Sha256::new();
    for key in [
        "credential_pools",
        "keys",
        "credential_revisions",
        "pool_cursors",
        "pool_strategies",
        "provider_options",
        "oauth",
    ] {
        serde_json::to_writer(&mut hash, &cloud[key][provider]).map_err(|_| INVALID)?;
        hash.update([0]);
    }
    if provider == subscription::google::PROVIDER {
        serde_json::to_writer(
            &mut hash,
            &cloud["provider_options"].get("google-antigravity"),
        )
        .map_err(|_| INVALID)?;
    }
    if provider == "xai" {
        serde_json::to_writer(&mut hash, &cloud["xai_credential_policy"]).map_err(|_| INVALID)?;
    }
    if provider.starts_with("custom-") {
        let mut rows = cloud["custom_endpoints"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|row| row["id"].as_str().is_some_and(|id| id.trim() == provider));
        let row = rows.next().ok_or(INVALID)?;
        if row["id"] != provider || rows.next().is_some() {
            return Err(INVALID);
        }
        serde_json::to_writer(&mut hash, row).map_err(|_| INVALID)?;
    } else if cloud["provider_options"][provider].get("models").is_none() {
        serde_json::to_writer(
            &mut hash,
            &super::catalog::configured_model(cloud, provider),
        )
        .map_err(|_| INVALID)?;
    }
    let surface = settings
        .get("action_surface")
        .or_else(|| settings.get("astb"));
    serde_json::to_writer(&mut hash, &surface.map(|s| &s["support_matrix"]))
        .map_err(|_| INVALID)?;
    Ok(hash.finalize().into())
}

enum Authority {
    Key,
    Subscription(Arc<str>),
}

impl Authority {
    fn principal(self) -> Option<Arc<str>> {
        match self {
            Self::Key => None,
            Self::Subscription(principal) => Some(principal),
        }
    }
}

pub struct ModelAccess {
    #[cfg(test)]
    inspect_historical_records: bool,
    google: Option<subscription::google::Source>,
    retired: Arc<AtomicBool>,
    pools: Arc<CredentialPools>,
    snapshots: HashMap<String, [u8; 32]>,
    identity: Arc<()>,
    selector: PathBuf,
}

#[derive(Clone)]
pub(super) struct Grant {
    pools: Weak<CredentialPools>,
    cooldown_slot: Option<[u8; 32]>,
    retired: Arc<AtomicBool>,
    identity: Weak<()>,
    provider: Arc<str>,
    pub(super) principal: Option<Arc<str>>,
    fixed: bool,
    consumed: Option<Arc<AtomicBool>>,
    subscription: Option<subscriptions::SubscriptionLease>,
    desktop: Option<Arc<desktop::DesktopLease>>,
    pub(super) desktop_session: Option<DesktopSession>,
}

impl Grant {
    pub(super) fn legacy_subscription(&self) -> bool {
        self.principal.is_some() && subscription::legacy_only(&self.provider)
    }
    pub(super) fn cooldown_slot(&self) -> Option<[u8; 32]> {
        if self.pending() && self.principal.is_none() {
            // Listing a backup must not consume a key, nor cache the slot
            // that happened to be next when the catalog was created.
            return self
                .pools
                .upgrade()?
                .next_model_slot(&self.provider, now().ok()?);
        }
        self.cooldown_slot
    }
    pub(super) fn pending(&self) -> bool {
        self.consumed.is_none()
    }

    pub(super) fn consume_discovery(&self) -> bool {
        (self.subscription.is_some() || self.desktop.is_some())
            && self.consume(Some(&self.identity))
    }

    pub(super) fn current_desktop(&self) -> bool {
        self.provider.as_ref() == super::lmstudio::PROVIDER
            && self.fixed
            && self
                .desktop_session
                .as_ref()
                .is_none_or(DesktopSession::live)
            && !self.retired.load(Ordering::Acquire)
            && self.identity.upgrade().is_some()
            && self
                .desktop
                .as_deref()
                .is_some_and(desktop::DesktopLease::valid)
    }

    pub(super) fn current(&self) -> bool {
        !self.retired.load(Ordering::Acquire)
            && self.identity.upgrade().is_some()
            && self.subscription.as_ref().is_none_or(|lease| lease.valid())
    }

    pub(super) fn consume(&self, client: Option<&Weak<()>>) -> bool {
        client.is_some_and(|value| value.ptr_eq(&self.identity))
            && self.current()
            && (self.desktop.is_none() || self.current_desktop())
            && self
                .consumed
                .as_ref()
                .is_some_and(|used| !used.swap(true, Ordering::AcqRel))
    }
}

impl ModelAccess {
    // Explicitly opt in only in the offline compatibility tests. Inspection
    // never authorizes transport, even in those tests.
    #[cfg(test)]
    pub(in crate::models) fn inspect_fixture(mut self) -> Self {
        self.inspect_historical_records = true;
        self
    }

    pub fn permits_shared_key(cloud: &Value, provider: &str) -> bool {
        let options = &cloud["provider_options"][provider];
        !provider.starts_with("service-")
            && !super::foundry::named(provider)
            && !provider.is_empty()
            && !super::DesktopProvider::all().any(|p| p.id().eq_ignore_ascii_case(provider.trim()))
            && !ChatProfile::subscription_providers()
                .any(|id| id.eq_ignore_ascii_case(&provider.trim().replace('_', "-")))
            && (cloud["provider_options"].is_null() || cloud["provider_options"].is_object())
            && (options.is_null() || options.is_object())
            && options.get("enabled").is_none_or(|flag| flag == true)
            && options
                .get("synthetic_auth")
                .is_none_or(|flag| flag == false)
            && subscription::permits_key(cloud, provider)
    }

    pub fn open(settings: &Value, key: &Path) -> Result<Self, CredentialError> {
        Self::with_google(settings, key, None)
    }

    pub fn with_google(
        settings: &Value,
        key: &Path,
        google: Option<&subscription::google::Source>,
    ) -> Result<Self, CredentialError> {
        if !key.is_absolute()
            || key.components().any(|part| part == Component::ParentDir)
            || !key.symlink_metadata().is_ok_and(|entry| entry.is_file())
        {
            return Err(CredentialError::Unavailable);
        }
        let store = CredentialStore::open(key)?;
        let pools = CredentialPools::from_settings(settings, store)?;
        let mut snapshots = HashMap::new();
        for name in ["credential_pools", "keys"] {
            for id in settings["cloud"][name]
                .as_object()
                .into_iter()
                .flat_map(|rows| rows.keys())
            {
                if !snapshots.contains_key(id)
                    && (id.starts_with("custom-")
                        || id == super::lmstudio::PROVIDER
                        || id == super::foundry::ID
                        || ChatProfile::builtin_providers().any(|p| p == id))
                {
                    if let Ok(hash) = snapshot(settings, id) {
                        snapshots.insert(id.to_owned(), hash);
                    }
                }
            }
        }
        for provider in ChatProfile::subscription_providers().chain([XAI]) {
            if settings["cloud"]["oauth"].get(provider).is_some()
                && subscriptions::enabled(&settings["cloud"], provider, now()?)
            {
                snapshots.insert(provider.to_owned(), snapshot(settings, provider)?);
            }
        }
        Ok(Self {
            #[cfg(test)]
            inspect_historical_records: false,
            google: google.cloned(),
            retired: Arc::new(AtomicBool::new(false)),
            pools: Arc::new(pools),
            snapshots,
            identity: Arc::new(()),
            selector: key.to_owned(),
        })
    }

    pub fn client(&self) -> Result<ChatClient, ResponseError> {
        ChatClient::authorized(Arc::downgrade(&self.identity))
    }

    pub fn builtin_discovery(
        settings: &Value,
        selector: Option<&Path>,
        provider: &str,
    ) -> Result<Discovery, CredentialError> {
        let cloud = &settings["cloud"];
        let fixed = ChatProfile::builtin_base(provider).ok_or(INVALID)?;
        let options = &cloud["provider_options"][provider];
        if cloud
            .get("provider_options")
            .is_some_and(|values| !values.is_object() && !values.is_null())
            || (!options.is_null() && !options.is_object())
            || options.get("enabled").is_some_and(|v| v != true)
            || options.get("discover_models").is_some_and(|v| v != true)
            || options
                .get("synthetic_auth")
                .is_some_and(|v| !v.is_boolean())
            || options
                .get("profile")
                .is_some_and(|v| !v.as_object().is_some_and(|o| o.is_empty()))
            || !subscription::permits_key(cloud, provider)
        {
            return Err(INVALID);
        }
        let base = match options.get("base_url") {
            Some(value) => value.as_str().ok_or(INVALID)?.trim_end_matches('/'),
            None => fixed,
        };
        let profile = if base == fixed {
            ChatProfile::builtin(provider, "models")
        } else {
            ChatProfile::builtin_loopback(provider, "models", base)
        }
        .map_err(|_| INVALID)?;
        if base != profile.base_url()
            || Url::parse(base)
                .map_err(|_| INVALID)?
                .as_str()
                .trim_end_matches('/')
                != base
        {
            return Err(CredentialError::InvalidDestination);
        }
        if options["synthetic_auth"] == true {
            if !profile.is_loopback()
                || ["keys", "credential_pools", "oauth"]
                    .iter()
                    .any(|k| cloud[k].get(provider).is_some())
            {
                return Err(INVALID);
            }
            return Discovery::new(profile, Some("variant1-loopback-fixture")).map_err(|_| INVALID);
        }
        let access = Self::open(settings, selector.ok_or(INVALID)?)?;
        let at = now()?;
        if !matches!(
            access.validate(settings, provider, base, base == fixed, at),
            Some(Authority::Key)
        ) {
            return Err(INVALID);
        }
        let key = access
            .pools
            .resolve_model(provider, base, at)?
            .ok_or(INVALID)?;
        let target = Discovery::target(&profile);
        key.with_secret_for(&target, |secret| {
            Discovery::new(profile, Some(secret)).map_err(|_| INVALID)
        })?
    }

    pub fn custom_discovery(
        settings: &Value,
        selector: &Path,
        provider: &str,
        destination: &str,
    ) -> Result<Discovery, CredentialError> {
        Self::with_custom_key(
            settings,
            selector,
            provider,
            destination,
            |profile, secret| {
                Discovery::new(profile, Some(secret)).map_err(|_| CredentialError::InvalidToken)
            },
        )
    }

    pub fn verify_custom_key(
        settings: &Value,
        selector: &Path,
        provider: &str,
        destination: &str,
    ) -> Result<(), CredentialError> {
        Self::with_custom_key(
            settings,
            selector,
            provider,
            destination,
            |profile, secret| {
                profile
                    .with_api_key(secret)
                    .map(drop)
                    .map_err(|_| CredentialError::InvalidToken)
            },
        )
    }

    fn with_custom_key<T>(
        settings: &Value,
        selector: &Path,
        provider: &str,
        destination: &str,
        apply: impl FnOnce(ChatProfile, &str) -> Result<T, CredentialError>,
    ) -> Result<T, CredentialError> {
        let cloud = &settings["cloud"];
        let row = cloud["custom_endpoints"]
            .as_array()
            .ok_or(INVALID)?
            .iter()
            .find(|row| row["id"] == provider)
            .ok_or(INVALID)?;
        if cloud["retired_custom_endpoint_ids"]
            .get(ModelCatalog::endpoint_fingerprint(provider))
            .is_some()
            || [row, &cloud["provider_options"][provider]].iter().any(|v| {
                v.get("enabled").is_some_and(|flag| flag != true)
                    || v.get("synthetic_auth").is_some_and(|flag| flag != false)
            })
        {
            return Err(INVALID);
        }
        let profile =
            ChatProfile::custom(settings, provider, row["model"].as_str().ok_or(INVALID)?)
                .map_err(|_| INVALID)?;
        if profile.base_url() != destination {
            return Err(CredentialError::InvalidDestination);
        }
        let isolated = Self::open(settings, selector)?;
        let at = now()?;
        isolated
            .validate(settings, provider, destination, false, at)
            .ok_or(INVALID)?;
        let key = isolated
            .pools
            .resolve_model(provider, destination, at)?
            .ok_or(INVALID)?;
        key.with_secret_for(destination, |secret| apply(profile, secret))?
    }

    pub fn retire(&self) {
        self.retired.store(true, Ordering::Release);
    }

    pub fn catalog(&self, settings: &Value) -> anyhow::Result<ModelCatalog> {
        ModelCatalog::build(settings, Some(self))
    }

    pub(super) fn configured(&self, provider: &str) -> bool {
        self.snapshots.contains_key(provider)
    }

    pub(super) fn grant(
        &self,
        settings: &Value,
        provider: &str,
        base: &str,
        fixed: bool,
    ) -> Option<Grant> {
        let principal = self
            .validate(settings, provider, base, fixed, now().ok()?)?
            .principal();
        Some(Grant {
            pools: Arc::downgrade(&self.pools),
            cooldown_slot: None,
            retired: self.retired.clone(),
            identity: Arc::downgrade(&self.identity),
            provider: provider.into(),
            principal,
            fixed,
            consumed: None,
            subscription: None,
            desktop: None,
            desktop_session: None,
        })
    }

    fn validate(
        &self,
        settings: &Value,
        provider: &str,
        base: &str,
        fixed: bool,
        at: u64,
    ) -> Option<Authority> {
        let expected = self.snapshots.get(provider)?;
        if self.retired.load(Ordering::Acquire) || snapshot(settings, provider).ok()? != *expected {
            return None;
        }
        let cloud = &settings["cloud"];
        if provider == super::foundry::ID
            && (fixed
                || super::foundry::configured(cloud).is_none_or(|(target, _)| target != base)
                || !super::foundry::bound(cloud, base))
        {
            return None;
        }
        if provider == super::lmstudio::PROVIDER {
            let helper = super::DesktopProvider::LmStudio;
            let pool = self.pools.summary(provider, at).ok()?;
            let rows = &cloud["credential_pools"][provider];
            if !fixed
                || cloud["credential_revisions"]
                    .get(provider)
                    .is_some_and(|r| !r.is_u64())
                || rows.as_array().into_iter().flatten().any(|row| {
                    row.get("enabled").is_none_or(|v| v == true)
                        && (row
                            .get("status")
                            .is_some_and(|v| v != "ready" && v != "active" && v != "")
                            || !row
                                .get("secret")
                                .is_some_and(|v| v.as_str().is_some_and(|s| !s.is_empty())))
                })
                || base != helper.base()
                || !helper.enabled(cloud)
                || !helper.uses_key(cloud)
                || pool.enabled != 1
                || pool.eligible != 1
                || !self
                    .selector
                    .symlink_metadata()
                    .is_ok_and(|entry| entry.is_file())
            {
                return None;
            }
        }
        if subscription::available(cloud, provider) {
            let destination = if provider == XAI {
                XAI_BASE
            } else {
                ChatProfile::subscription_base(provider)?
            };
            if !fixed
                || base != destination
                || !subscriptions::enabled(cloud, provider, at)
                || !self
                    .selector
                    .symlink_metadata()
                    .is_ok_and(|entry| entry.is_file())
            {
                return None;
            }
            if provider == subscription::google::PROVIDER
                && !self
                    .google
                    .as_ref()?
                    .verifies(&self.selector, &cloud["oauth"][provider])
            {
                return None;
            }
            if provider == subscription::CHATGPT {
                let store = CredentialStore::open(&self.selector).ok()?;
                subscription::chatgpt::verify(&store, &cloud["oauth"][provider]).ok()?;
            }
            let principal = subscription::principal(provider, &cloud["oauth"][provider])?;
            return Some(Authority::Subscription(principal.into()));
        }
        if !subscription::permits_key(&settings["cloud"], provider)
            || Url::parse(base).ok()?.as_str().trim_end_matches('/') != base.trim_end_matches('/')
            // Historical Go credentials predate the new inference origin
            // path. Only a credential reviewed for this exact base may leave.
            || !self.pools.admits_model(provider, base, fixed && provider != "opencode-go", at).ok()?
        {
            return None;
        }
        Some(Authority::Key)
    }

    pub fn authenticate(
        &self,
        settings: &Value,
        route: &Value,
        mut profile: ChatProfile,
        chat: &str,
    ) -> Result<ChatProfile, CredentialError> {
        let mut grant = profile.grant.take().filter(Grant::pending).ok_or(INVALID)?;
        let provider = grant.provider.as_ref();
        let at = now()?;
        if !grant.identity.ptr_eq(&Arc::downgrade(&self.identity))
            || !self
                .selector
                .symlink_metadata()
                .is_ok_and(|entry| entry.is_file())
            || route["mode"] != "cloud"
            || route["provider"] != provider
            || route["model"] != profile.model()
            || ["account_id", "credential_id"]
                .iter()
                .any(|key| route.get(key).is_some_and(|v| v != ""))
            || chat.trim().is_empty()
            || chat.len() > 4096
            || chat.chars().any(char::is_control)
            || self
                .validate(
                    settings,
                    provider,
                    if provider == subscription::WORKSPACE {
                        subscription::WORKSPACE_BASE
                    } else {
                        profile.base_url()
                    },
                    grant.fixed,
                    at,
                )
                .is_none_or(|selected| selected.principal() != grant.principal)
        {
            return Err(CredentialError::StaleLease);
        }
        let mut profile = if grant.principal.is_some() {
            let valid = if provider == XAI {
                profile.is_xai_subscription()
            } else if matches!(
                provider,
                subscription::CHATGPT | subscription::WORKSPACE | subscription::google::PROVIDER
            ) {
                if provider == subscription::CHATGPT {
                    let row = &settings["cloud"]["oauth"][provider];
                    if row["listing_unavailable"] == true
                        || !row["workspace_models"].as_array().is_some_and(|offers| {
                            offers.iter().any(|offer| offer["id"] == profile.model())
                        })
                    {
                        return Err(CredentialError::StaleLease);
                    }
                }
                ChatProfile::subscription(provider, profile.model()).is_ok_and(|expected| {
                    expected.url() == profile.url()
                        && expected.base_url() == profile.base_url()
                        && expected.endpoint() == profile.endpoint()
                        && expected.headers == profile.headers
                })
            } else if provider == super::builtin::CODEX {
                profile.endpoint() == super::Endpoint::Responses
                    && profile.url() == super::builtin::CODEX_RESPONSES
            } else {
                let base = ChatProfile::subscription_base(provider)
                    .ok_or(CredentialError::InvalidDestination)?;
                profile.endpoint() == super::Endpoint::Anthropic
                    && profile.url() == format!("{base}/v1/messages")
            };
            if profile.builtin != Some(provider) || !valid {
                return Err(CredentialError::InvalidDestination);
            }
            let profile = profile.with_chat_cache(chat).map_err(|_| INVALID)?;
            let (authenticated, lease) =
                self.subscription_access(settings, provider, at, profile)?;
            grant.subscription = Some(lease);
            authenticated
        } else if provider == super::lmstudio::PROVIDER {
            if profile.builtin != Some(provider)
                || profile.endpoint() != super::Endpoint::Cloud
                || profile.url() != format!("{}/chat/completions", super::lmstudio::BASE)
                || profile.headers.len() != 1
            {
                return Err(CredentialError::InvalidDestination);
            }
            let header = self.desktop_authorization(settings, &mut grant, profile.url())?;
            profile
                .headers
                .insert(reqwest::header::AUTHORIZATION, header);
            profile
        } else {
            if provider == super::foundry::ID
                && (profile.builtin != Some(provider)
                    || profile.endpoint() != super::Endpoint::Cloud
                    || profile.headers.len() != 1
                    || super::foundry::profile(&settings["cloud"]).is_none_or(|expected| {
                        expected.url() != profile.url() || expected.model() != profile.model()
                    }))
            {
                return Err(CredentialError::InvalidDestination);
            }
            if provider == XAI
                && (profile.builtin != Some(XAI) || profile.endpoint() != super::Endpoint::Cloud)
            {
                return Err(CredentialError::InvalidDestination);
            }
            let lease = self
                .pools
                .resolve_model(provider, profile.base_url(), at)?
                .ok_or(CredentialError::Unavailable)?;
            grant.cooldown_slot = Some(lease.cooldown_slot);
            let target = profile.url().to_owned();
            lease
                .with_secret_for(&target, |key| {
                    profile.with_chat_cache(chat)?.with_api_key(key)
                })?
                .map_err(|_| CredentialError::InvalidToken)?
        };
        grant.consumed = Some(Arc::new(AtomicBool::new(false)));
        profile.grant = Some(grant);
        Ok(profile)
    }
}
