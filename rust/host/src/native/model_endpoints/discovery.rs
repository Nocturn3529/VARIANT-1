use super::{edit, field, send, Draft, Native, Peer, Problem, Request, NO_CREDENTIALS};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    sync::{Arc, Weak},
    time::Instant,
};
use variant1_host::models::{Discovery, ModelAccess, ModelCatalog};

struct Probe {
    request: Discovery,
    base: String,
    generation: Weak<ModelCatalog>,
}

impl Native {
    fn prepare_probe(&self, mut draft: Draft) -> Result<Probe> {
        let catalog = &self.catalog;
        catalog.inspect_cloud(|settings| {
            let profile = edit::validate(settings, &mut draft)?;
            let base = profile.base_url().to_owned();
            let id = field(&draft.row, "id");
            let protected = draft.explicit
                && ["keys", "credential_pools", "oauth"]
                    .iter()
                    .any(|key| settings["cloud"][key].get(id).is_some());
            let request = if protected && draft.key.is_none() {
                ModelAccess::custom_discovery(
                    settings,
                    catalog.credential_path().context(Problem(NO_CREDENTIALS))?,
                    id,
                    &base,
                )?
            } else {
                ensure!(
                    profile.is_loopback(),
                    Problem("Save the HTTPS endpoint with a bound API key before testing it.")
                );
                Discovery::loopback(profile, draft.key.as_ref().map(|token| token.as_str()))?
            };
            Ok(Probe {
                request,
                base,
                generation: catalog.model_generation(),
            })
        })
    }

    async fn model_probe(self: &Arc<Self>, draft: Draft) -> Result<Value> {
        let host = self.clone();
        let probe = tokio::task::spawn_blocking(move || host.prepare_probe(draft)).await??;
        ensure!(
            probe.generation.ptr_eq(&self.catalog.model_generation()),
            "endpoint changed"
        );
        let started = Instant::now();
        let outcome = probe.request.fetch().await;
        let elapsed = started.elapsed().as_millis() as u64;
        let host = self.clone();
        tokio::task::spawn_blocking(move || {
            host.catalog.inspect_cloud(|_| {
                ensure!(
                    probe.generation.ptr_eq(&host.catalog.model_generation()),
                    "endpoint changed"
                );
                Ok(())
            })
        })
        .await??;
        if let Some(models) = outcome.models {
            Ok(json!({"ok":true,"reachable":true,"base_url":probe.base,
                "latency_ms":elapsed,"message":format!("Endpoint reachable. Found {} models.",models.len()),"models":models}))
        } else {
            let message = match outcome.status {
                0 => "Could not reach the endpoint.",
                300..=399 => "The endpoint redirected the request. Enter its final URL.",
                401 | 403 => "The endpoint refused access. Check the API key.",
                _ => "Could not read a model list from the endpoint.",
            };
            Ok(
                json!({"ok":false,"reachable":outcome.status!=0,"base_url":probe.base,
                "latency_ms":elapsed,"status_code":outcome.status,"message":message,"models":[]}),
            )
        }
    }

    pub(super) async fn discover_models(
        self: &Arc<Self>,
        peer: &Peer,
        request: Request,
        draft: Draft,
    ) -> Result<()> {
        let Ok(permit) = self.waiters.clone().try_acquire_owned() else {
            let busy = Problem("Model discovery is busy. Try again shortly.");
            return send(&peer.out, request.reject(&busy.into())).await;
        };
        let host = self.clone();
        let out = peer.out.clone();
        let mut stop = self.stopping.subscribe();
        tokio::spawn(async move {
            let _permit = permit;
            let result = tokio::select! {
                biased;
                _ = stop.wait_for(|v|*v) =>return,
                _ = out.closed() =>return,
                result = host.model_probe(draft) =>result,
            };
            let response = match result {
                Ok(value) => request.reply("validated", value),
                Err(error) => request.reject(&error),
            };
            let _ = send(&out, response).await;
        });
        Ok(())
    }
}
