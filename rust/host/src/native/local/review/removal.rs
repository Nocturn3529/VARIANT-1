use super::{ensure, visible, Arc, Context, HubReviews, Native, Pending, Result, Value, INVALID};
use std::collections::BTreeMap;
use std::time::Instant;

#[derive(Default)]
pub(super) struct Removals(BTreeMap<String, Value>);

fn settings(host: &Native) -> Result<Value> {
    host.catalog
        .inspect_runtime(|state| Ok(state["local"].clone()))
}

impl Removals {
    pub(super) fn inventory(host: &Native, snapshot: &mut Value) -> Self {
        let mut rows = BTreeMap::new();
        let Ok(config) = settings(host) else {
            return Self::default();
        };
        snapshot["removal_review"] = "variant1.model-removal.v1".into();
        for item in snapshot["installed"].as_array_mut().into_iter().flatten() {
            item["removal_available"] = false.into();
            let Some(id) = item["id"].as_str() else {
                continue;
            };
            let Ok(proof) = host.catalog.local.removal_preview(item, &config) else {
                continue;
            };
            if proof["manifest"]["files"].as_array().is_some_and(|files| {
                files
                    .iter()
                    .all(|f| f["path"].as_str().is_some_and(visible))
            }) {
                rows.insert(id.to_owned(), proof);
                item["removal_available"] = true.into();
            }
        }
        Self(rows)
    }

    pub(super) fn get(&self, action: &Value) -> Result<&Value> {
        let id = action["model_id"].as_str().context(INVALID)?;
        let proof = self.0.get(id).context(INVALID)?;
        ensure!(proof["action"] == *action, INVALID);
        Ok(proof)
    }

    pub(super) fn verify(host: &Native, proof: &Value) -> Result<()> {
        host.catalog.local.verify_removal(proof, &settings(host)?)?;
        Ok(())
    }
}

impl HubReviews {
    pub(super) async fn remove(&mut self, host: &Arc<Native>, pending: &Pending) -> Result<Value> {
        let state = std::mem::take(self);
        let inventory = state.inventory.context(INVALID)?;
        let proof = state.removals.get(&pending.action)?.clone();
        ensure!(proof["manifest"] == pending.manifest, INVALID);
        let expires = pending.expires;
        let owner = host.clone();
        host.catalog
            .local
            .remove_reviewed(proof, move || {
                ensure!(
                    owner.catalog.install_binding()? == inventory.binding,
                    INVALID
                );
                inventory.check(&owner.catalog.local)?;
                let config = settings(&owner)?;
                ensure!(Instant::now() < expires, INVALID);
                Ok(config)
            })
            .await
    }
}
