use super::{Catalog, Context, Request, Result, Value, FAILED};
use anyhow::ensure;
use std::sync::Weak;
use std::time::{SystemTime, UNIX_EPOCH};
use variant1_host::credentials::subscription::{self, Account, Change};
use variant1_host::models::ModelCatalog;

pub(super) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(u64::MAX, |time| time.as_secs())
}

use variant1_host::credentials::subscription::{editable, revision};

pub(super) struct Original {
    pub(super) provider: String,
    generation: Weak<ModelCatalog>,
    previous: Value,
    revision: u64,
    xai_policy: Option<&'static str>,
}

impl Original {
    fn read(
        catalog: &Catalog,
        cloud: &Value,
        id: &str,
        xai_policy: Option<&'static str>,
    ) -> Result<Self> {
        ensure!(xai_policy.is_some() || editable(cloud, id), FAILED);
        Ok(Self {
            provider: id.into(),
            xai_policy,
            generation: catalog.model_generation(),
            previous: cloud["oauth"][id].clone(),
            revision: revision(cloud, id).context(FAILED)?,
        })
    }

    pub(super) fn request(catalog: &Catalog, request: &Request, disconnect: bool) -> Result<Self> {
        catalog.inspect_cloud(|settings| {
            let cloud = &settings["cloud"];
            let xai_policy = if request.provider == "xai" {
                ensure!(disconnect && request.expected.is_some(), FAILED);
                Some(subscription::xai_disconnect_policy(cloud).context(FAILED)?)
            } else {
                None
            };
            let original = Self::read(catalog, cloud, &request.provider, xai_policy)?;
            let stored = subscription::removable(&original.provider, &original.previous);
            ensure!(
                request.expected == Some(original.revision)
                    && stored == disconnect
                    && (disconnect || request.provider == subscription::CHATGPT),
                FAILED
            );
            Ok(original)
        })
    }

    pub(super) fn for_refresh(catalog: &Catalog, id: &str) -> Result<Option<Self>> {
        catalog.inspect_cloud(|settings| {
            let cloud = &settings["cloud"];
            if subscription::legacy_only(id)
                || !subscription::permitted(cloud, id)
                || !Account::due(id, &cloud["oauth"][id], now())
            {
                return Ok(None);
            }
            Self::read(catalog, cloud, id, None).map(Some)
        })
    }

    pub(super) fn principal(&self) -> Result<String> {
        subscription::principal(&self.provider, &self.previous).context(FAILED)
    }

    pub(super) fn current(&self, catalog: &Catalog) -> bool {
        self.generation.ptr_eq(&catalog.model_generation())
    }

    fn matches(&self, cloud: &Value) -> bool {
        let valid = match self.xai_policy {
            Some(approved) => {
                self.provider == "xai"
                    && subscription::xai_disconnect_policy(cloud) == Some(approved)
            }
            None => editable(cloud, &self.provider),
        };
        valid
            && cloud["oauth"][&self.provider] == self.previous
            && revision(cloud, &self.provider) == Some(self.revision)
    }

    pub(super) fn permitted(&self, catalog: &Catalog) -> bool {
        catalog
            .inspect_cloud(|settings| Ok(self.current(catalog) && self.matches(&settings["cloud"])))
            .unwrap_or(false)
    }

    pub(super) fn open(&self, catalog: &Catalog) -> Result<Account> {
        ensure!(self.current(catalog), FAILED);
        Account::open(&self.provider, catalog.credential_path().context(FAILED)?)
    }

    pub(super) async fn refresh(
        &self,
        account: Account,
        catalog: &Catalog,
        idle: impl Fn() -> bool + Send + Sync,
    ) -> Result<Change> {
        ensure!(
            self.provider == subscription::CHATGPT && idle() && self.permitted(catalog),
            FAILED
        );
        account.refresh(self.previous.clone()).await
    }

    pub(super) fn previous(&self) -> &Value {
        &self.previous
    }

    pub(super) fn revocation(
        &self,
        catalog: &Catalog,
        local_only: bool,
    ) -> Result<Option<subscription::Revocation>> {
        if self.provider == subscription::CHATGPT {
            ensure!(self.permitted(catalog), FAILED);
            return self
                .open(catalog)?
                .chatgpt_revocation(&self.previous, local_only);
        }
        // A previous registration does not authorize us to impersonate that
        // client to revoke. Disconnect only removes local credentials.
        Ok(None)
    }

    pub(super) fn unexpired(&self) -> bool {
        self.previous["expires_at"]
            .as_u64()
            .is_some_and(|expiry| expiry > now())
            && self.previous["access_token"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
    }

    pub(super) fn publish(
        self,
        catalog: &Catalog,
        change: Option<Change>,
        renew: bool,
    ) -> Result<Value> {
        let provider = &self.provider;
        catalog.update_cloud(|settings| {
            let cloud = &mut settings["cloud"];
            ensure!(self.current(catalog) && self.matches(cloud), FAILED);
            if let Some(change) = change {
                let row = change.finish(provider)?;
                if renew {
                    ensure!(
                        subscription::principal(provider, &row)
                            == subscription::principal(provider, &self.previous),
                        FAILED
                    );
                }
                cloud["oauth"][provider] = row;
            } else {
                ensure!(
                    !renew && subscription::removable(provider, &self.previous),
                    FAILED
                );
                let retained = if provider == subscription::CHATGPT {
                    self.open(catalog)?.chatgpt_signed_out(&self.previous)?
                } else {
                    None
                };
                if let Some(registrations) = retained {
                    cloud["oauth"][provider] = registrations;
                } else {
                    cloud["oauth"]
                        .as_object_mut()
                        .context(FAILED)?
                        .remove(provider)
                        .context(FAILED)?;
                    if provider == "xai" && cloud["xai_credential_policy"] != "api_key_only" {
                        cloud["xai_credential_policy"] = "subscription_only".into();
                    }
                }
            }
            if !renew {
                cloud["credential_revisions"][provider] = (self.revision + 1).into();
            }
            Ok(subscription::status(
                provider,
                &cloud["oauth"][provider],
                now(),
            ))
        })
    }
}
