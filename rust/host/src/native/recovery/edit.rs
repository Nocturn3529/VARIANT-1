mod options;
#[cfg(test)]
mod tests;

use super::{
    document, ensure, json, policy, Arc, Catalog, Conflict, Context, Invalid, Native, Peer, Policy,
    Recovery, Result, Value,
};
use sha2::{Digest, Sha256};
use std::{
    sync::Weak,
    time::{Duration, Instant},
};
use variant1_host::models::ModelCatalog;

const TTL: Duration = Duration::from_secs(300);
const INVALID: Invalid = Invalid("Review recovery settings in the current main window.");

pub(in crate::native) struct Edit {
    request: String,
    id: String,
    revision: String,
    stamp: [u8; 32],
    models: Weak<ModelCatalog>,
    policy: Weak<Policy>,
    scope: Weak<()>,
    expires: Instant,
}

fn stamp(settings: &Value) -> Result<[u8; 32]> {
    let mut digest = Sha256::new();
    for (section, key) in [
        (settings, "provider_recovery"),
        (settings, "provider_recovery_authority"),
        (&settings["cloud"], "fallback_chain_authority"),
    ] {
        if let Some(value) = section.get(key) {
            serde_json::to_writer(&mut digest, &(key, value))?;
        }
    }
    Ok(digest.finalize().into())
}

impl Edit {
    fn open(
        recovery: &Recovery,
        catalog: &Catalog,
        scope: Weak<()>,
        request: String,
    ) -> Result<(Self, Value)> {
        let _writer = recovery.writer.lock().ok().context("settings busy")?;
        let settings = document::load(&recovery.dir)?;
        catalog.verify_cloud(&settings).map_err(|_| Conflict)?;
        let policy = options::read(&settings)?;
        let models = catalog.recovery_models();
        let (choices, truncated) = options::choices(&settings, &models);
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes)
            .ok()
            .context("edit unavailable")?;
        let id = format!("{:032x}", u128::from_be_bytes(bytes));
        let mut result = policy.public();
        result["edit_id"] = json!(id);
        result["valid_ms"] = json!(TTL.as_millis());
        result["choices"] = Value::Array(choices);
        result["choices_truncated"] = json!(truncated);
        result["explicit_providers"] = json!(options::providers(&settings));
        result["python_reapproval_required"] = Value::Bool(true);
        let edit = Self {
            request,
            id,
            revision: policy.revision,
            stamp: stamp(&settings)?,
            models: Arc::downgrade(&models),
            policy: Arc::downgrade(&recovery.policy()),
            scope,
            expires: Instant::now() + TTL,
        };
        Ok((edit, result))
    }

    fn confirm(
        self,
        recovery: &Recovery,
        catalog: &Catalog,
        msg: &Value,
        connected: impl Fn() -> bool,
    ) -> Result<Value> {
        let approved = msg["approved"].as_bool().ok_or(INVALID)?;
        let explicit = approved && msg["allow_explicit"] == true;
        ensure!(
            msg["edit_id"] == self.id
                && msg["request_id"] != self.request
                && msg["expected_revision"] == self.revision
                && msg.as_object().is_some_and(|o| o.len()
                    == if approved {
                        6 + usize::from(explicit)
                    } else {
                        5
                    })
                && approved == msg.get("config").is_some(),
            INVALID
        );
        let current =
            || self.scope.strong_count() > 0 && Instant::now() < self.expires && connected();
        ensure!(current(), Conflict);
        if !approved {
            return Ok(
                json!({"status":"declined","edit_id":self.id,"previous_revision":self.revision}),
            );
        }
        let _writer = recovery.writer.lock().ok().context("settings busy")?;
        let next = document::update(&recovery.dir, |settings| {
            let models = catalog.recovery_models();
            ensure!(
                self.models.ptr_eq(&Arc::downgrade(&models))
                    && self.policy.ptr_eq(&Arc::downgrade(&recovery.policy()))
                    && self.stamp == stamp(settings)?
                    && current(),
                Conflict
            );
            catalog.verify_cloud(settings).map_err(|_| Conflict)?;
            let next = options::review(catalog, settings, &models, &msg["config"], explicit)?;
            ensure!(current(), Conflict);
            next.apply(settings);
            Ok(next)
        })?;
        let mut result = recovery.publish(next);
        result["previous_revision"] = json!(self.revision);
        result["edit_id"] = json!(self.id);
        result["status"] = json!("saved");
        result["python_reapproval_required"] = Value::Bool(true);
        Ok(result)
    }
}

impl Native {
    pub(super) async fn edit_recovery(
        self: &Arc<Self>,
        peer: &mut Peer,
        prior: Option<Edit>,
        msg: &Value,
        operation: &str,
        request: &str,
    ) -> Result<Value> {
        ensure!(
            msg["request_id"] == request
                && request.len() <= 128
                && request.bytes().all(|b| b.is_ascii_graphic())
                && msg["type"] == format!("provider-recovery:{operation}")
                && !peer.viewed.is_empty()
                && !*self.stopping.borrow()
                && !self.deletions.blocked(&peer.viewed),
            INVALID
        );
        let scope = self.review_scope(&peer.viewed, &peer.id).ok_or(Conflict)?;
        let host = self.clone();
        if operation == "edit" {
            ensure!(msg.as_object().is_some_and(|o| o.len() == 2), INVALID);
            let request = request.to_owned();
            let (edit, result) = tokio::task::spawn_blocking(move || {
                Edit::open(&host.recovery, &host.catalog, scope, request)
            })
            .await??;
            ensure!(
                edit.scope.strong_count() > 0 && !peer.out.is_closed(),
                Conflict
            );
            peer.recovery_edit = Some(edit);
            return Ok(result);
        }
        let edit = prior.ok_or(Conflict)?;
        ensure!(edit.scope.ptr_eq(&scope), Conflict);
        let chat = peer.viewed.clone();
        let out = peer.out.clone();
        let owner = peer.id.clone();
        let msg = msg.clone();
        tokio::task::spawn_blocking(move || {
            let _claim = host.claim_window(&chat, &owner).ok_or(Conflict)?;
            edit.confirm(&host.recovery, &host.catalog, &msg, || {
                !out.is_closed() && !*host.stopping.borrow() && !host.deletions.blocked(&chat)
            })
        })
        .await?
    }
}
