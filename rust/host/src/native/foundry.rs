use super::{field, send, Native, Peer};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::sync::Arc;
use variant1_host::models::foundry::{self, ID, MODEL};

const INVALID: &str = "Review the Foundry destination and model in the main window.";
const STALE: &str = "Foundry settings changed. Refresh the provider list and review again.";
const BOUND: &str =
    "Clear saved keys and switch chats, defaults and recovery routes before changing the deployment.";

struct Proposal {
    base: String,
    model: String,
    revision: u64,
}

impl Proposal {
    fn parse(msg: &Value) -> Result<Self> {
        let base = msg["base_url"].as_str().context(INVALID)?;
        let model = msg["model"].as_str().context(INVALID)?;
        ensure!(
            msg.as_object().is_some_and(|map| map.len() == 7)
                && msg["type"] == "cloud:foundry:save"
                && msg["provider"] == ID
                && msg["approved"] == true
                && foundry::valid_base(base)
                && foundry::valid_model(model),
            INVALID
        );
        Ok(Self {
            base: base.into(),
            model: model.into(),
            revision: msg["expected_revision"].as_u64().context(INVALID)?,
        })
    }

    fn save(&self, host: &Native) -> Result<u64> {
        host.catalog.update_cloud(|settings| {
            ensure!(!super::recovery::Policy::reserves_foundry(settings)?, BOUND);
            let cloud = &mut settings["cloud"];
            ensure!(foundry::compatible(cloud), INVALID);
            let revision = cloud["credential_revisions"]
                .get(ID)
                .map(|v| v.as_u64().context(INVALID))
                .transpose()?
                .unwrap_or(0);
            ensure!(self.revision == revision, STALE);
            let next = revision.checked_add(1).context(STALE)?;
            let changed = cloud["provider_options"][ID]["base_url"] != self.base;
            ensure!(changed || cloud[MODEL] != self.model, STALE);
            if changed {
                ensure!(
                    cloud["keys"].get(ID).is_none_or(|key| key == "")
                        && cloud["credential_pools"]
                            .get(ID)
                            .is_none_or(|pool| pool.as_array().is_some_and(Vec::is_empty)),
                    BOUND
                );
            }
            ensure!(
                foundry::bound(cloud, &self.base)
                    && !foundry::named(field(cloud, "provider"))
                    && !cloud["fallback_chain"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|name| name.as_str().is_some_and(foundry::named))
                    && !host.store.foundry_in_use()?,
                BOUND
            );
            cloud["provider_options"][ID]["base_url"] = json!(self.base);
            cloud[MODEL] = json!(self.model);
            cloud["credential_revisions"][ID] = next.into();
            Ok(next)
        })
    }
}

impl Native {
    pub(super) async fn foundry(self: &Arc<Self>, peer: &Peer, msg: &Value) -> Result<()> {
        let request = field(msg, "request_id");
        let request = if request.len() <= 160
            && msg["request_id"] == request
            && request
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))
        {
            request
        } else {
            ""
        };
        let mut reply = json!({"type":"cloud:foundry:saved","provider":ID,"request_id":request,"ok":false,"error":INVALID});
        if peer.pinned.is_some() || request.is_empty() {
            return send(&peer.out, reply).await;
        }
        let Ok(edit) = Proposal::parse(msg) else {
            return send(&peer.out, reply).await;
        };
        let host = self.clone();
        let result = tokio::task::spawn_blocking(move || edit.save(&host)).await?;
        match result {
            Err(error) => {
                reply["error"] = match error.to_string().as_str() {
                    BOUND => BOUND,
                    INVALID => INVALID,
                    _ => STALE,
                }
                .into();
                send(&peer.out, reply).await
            }
            Ok(revision) => {
                let sent = send(
                    &peer.out,
                    json!({"type":"cloud:foundry:saved","provider":ID,
                    "request_id":request,"ok":true,"revision":revision,
                    "base_url":msg["base_url"],"model":msg["model"]}),
                )
                .await;
                let status = self.model_configuration().await?;
                self.notify("", status.clone(), Some(&peer.id));
                sent?;
                send(&peer.out, status).await
            }
        }
    }
}
