use super::{
    now, Authority, CredentialError, CredentialPools, CredentialStore, Discovery, Grant,
    ModelAccess, INVALID,
};
use crate::models::{lmstudio, DesktopProvider};
use reqwest::header::HeaderValue;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::{atomic::AtomicBool, Arc};
use zeroize::Zeroizing;

pub(super) struct DesktopLease {
    selector: PathBuf,
    sealed: Zeroizing<String>,
    expiry: Option<u64>,
    revision: u64,
}

impl DesktopLease {
    pub(super) fn matches(&self, other: &Self) -> bool {
        self.selector == other.selector
            && self.revision == other.revision
            && self.expiry == other.expiry
            && self.sealed.as_str() == other.sealed.as_str()
    }

    pub(super) fn valid(&self) -> bool {
        self.expiry.is_none_or(|end| now().is_ok_and(|at| at < end))
            && self
                .selector
                .symlink_metadata()
                .is_ok_and(|entry| entry.is_file())
            && CredentialStore::open(&self.selector)
                .and_then(|store| store.unseal(&self.sealed))
                .is_ok()
    }
}

impl ModelAccess {
    pub fn desktop_key_ready(&self, settings: &Value) -> bool {
        now().is_ok_and(|at| {
            matches!(
                self.validate(settings, lmstudio::PROVIDER, lmstudio::BASE, true, at),
                Some(Authority::Key)
            )
        })
    }

    pub fn desktop_discovery(
        &self,
        settings: &Value,
        revision: u64,
    ) -> Result<Discovery, CredentialError> {
        let helper = DesktopProvider::LmStudio;
        let mut grant = self
            .grant(settings, helper.id(), helper.base(), true)
            .ok_or(INVALID)?;
        let summary = self.pools.summary(helper.id(), now()?)?;
        if summary.revision != revision {
            return Err(CredentialError::StaleLease);
        }
        let header =
            self.desktop_authorization(settings, &mut grant, &format!("{}/models", helper.base()))?;
        grant.consumed = Some(Arc::new(AtomicBool::new(false)));
        Ok(Discovery::keyed_desktop(grant, header))
    }

    pub(super) fn desktop_authorization(
        &self,
        settings: &Value,
        grant: &mut Grant,
        target: &str,
    ) -> Result<HeaderValue, CredentialError> {
        let provider = lmstudio::PROVIDER;
        let base = lmstudio::BASE;
        let at = now()?;
        if grant.provider.as_ref() != provider
            || !grant.fixed
            || !grant.pending()
            || !grant.identity.ptr_eq(&Arc::downgrade(&self.identity))
            || !matches!(
                self.validate(settings, provider, base, true, at),
                Some(Authority::Key)
            )
            || (target != format!("{base}/models") && target != format!("{base}/chat/completions"))
        {
            return Err(CredentialError::InvalidDestination);
        }
        let selected = self
            .pools
            .resolve_model(provider, base, at)?
            .ok_or(INVALID)?;
        grant.cooldown_slot = Some(selected.cooldown_slot);
        let cloud = &settings["cloud"];
        let row = cloud["credential_pools"][provider]
            .as_array()
            .into_iter()
            .flatten()
            .find(|row| row["id"] == selected.credential_id());
        let (sealed, expiry) = match row {
            Some(row) => (&row["secret"], CredentialPools::validity(row)?.0),
            None if selected.credential_id() == "legacy-primary" => {
                (&cloud["keys"][provider], None)
            }
            None => return Err(INVALID),
        };
        let lease = DesktopLease {
            selector: self.selector.clone(),
            sealed: Zeroizing::new(sealed.as_str().ok_or(INVALID)?.to_owned()),
            expiry,
            revision: self.pools.summary(provider, at)?.revision,
        };
        if !lease.valid() {
            return Err(CredentialError::StaleLease);
        }
        let header = selected.with_secret_for(target, |secret| {
            if !(1..=16 * 1024).contains(&secret.len())
                || !secret.bytes().all(|b| b.is_ascii_graphic() && b != b',')
            {
                return Err(CredentialError::InvalidToken);
            }
            let token = Zeroizing::new(format!("Bearer {secret}"));
            let mut value =
                HeaderValue::from_str(&token).map_err(|_| CredentialError::InvalidToken)?;
            value.set_sensitive(true);
            Ok(value)
        })??;
        grant.desktop = Some(Arc::new(lease));
        Ok(header)
    }
}
