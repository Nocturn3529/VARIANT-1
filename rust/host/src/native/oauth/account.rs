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
    personal: Option<subscription::Personal>,
}

impl Original {
    fn read(
        catalog: &Catalog,
        cloud: &Value,
        id: &str,
        personal: Option<subscription::Personal>,
    ) -> Result<Self> {
        ensure!(personal.is_some() || editable(cloud, id), FAILED);
        Ok(Self {
            provider: id.into(),
            personal,
            generation: catalog.model_generation(),
            previous: cloud["oauth"][id].clone(),
            revision: revision(cloud, id).context(FAILED)?,
        })
    }

    pub(super) fn request(catalog: &Catalog, request: &Request, disconnect: bool) -> Result<Self> {
        catalog.inspect_cloud(|settings| {
            let cloud = &settings["cloud"];
            let personal = if request.provider == "xai" {
                let approved = subscription::personal(cloud).context(FAILED)?;
                ensure!(
                    request.policy == Some(approved.policy)
                        && request.expected.is_some()
                        && (!disconnect || request.fallback == Some(approved.key_after_disconnect)),
                    FAILED
                );
                Some(approved)
            } else {
                None
            };
            let original = Self::read(catalog, cloud, &request.provider, personal)?;
            let stored = subscription::owned(&original.provider, &original.previous);
            if request.provider == subscription::google::PROVIDER {
                let source = catalog.google().context(FAILED)?;
                ensure!(
                    !stored
                        || source.verifies(
                            catalog.credential_path().context(FAILED)?,
                            &original.previous
                        ),
                    FAILED
                );
            }
            if subscription::chat_scoped(&request.provider) {
                ensure!(request.expected.is_some() && stored == disconnect, FAILED);
            }
            ensure!(
                request.expected == Some(original.revision)
                    || (!disconnect
                        && !stored
                        && request.expected.is_none()
                        && original.revision == 0),
                FAILED
            );
            ensure!(!disconnect || stored, FAILED);
            Ok(original)
        })
    }

    pub(super) fn for_refresh(catalog: &Catalog, id: &str) -> Result<Option<Self>> {
        catalog.inspect_cloud(|settings| {
            let cloud = &settings["cloud"];
            if !subscription::permitted(cloud, id) || !Account::due(id, &cloud["oauth"][id], now())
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
        let valid = match self.personal {
            Some(approved) => {
                self.provider == "xai" && subscription::personal(cloud) == Some(approved)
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
        if self.provider == subscription::google::PROVIDER {
            return account
                .refresh_google(
                    catalog.google().context(FAILED)?,
                    self.previous.clone(),
                    || idle() && self.permitted(catalog),
                )
                .await;
        }
        account.refresh(self.previous.clone()).await
    }

    pub(super) fn revocation(&self, catalog: &Catalog) -> Result<Option<subscription::Revocation>> {
        let account = self.open(catalog)?;
        if self.provider == subscription::WORKSPACE {
            ensure!(self.permitted(catalog), FAILED);
            return Ok(Some(account.revocation(&self.previous)?));
        }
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
                    !renew && subscription::owned(provider, &self.previous),
                    FAILED
                );
                cloud["oauth"]
                    .as_object_mut()
                    .context(FAILED)?
                    .remove(provider)
                    .context(FAILED)?;
            }
            if provider == subscription::google::PROVIDER {
                let source = catalog.google().context(FAILED)?;
                let row = cloud["oauth"].get(provider).unwrap_or(&self.previous);
                ensure!(
                    source.verifies(catalog.credential_path().context(FAILED)?, row),
                    FAILED
                );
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
