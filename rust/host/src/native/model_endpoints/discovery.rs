use super::{edit, field, send, Draft, Native, Peer, Problem, Request, BAD_FORM, NO_CREDENTIALS};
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

// Older clients can still validate a form. The reviewed desktop route is
// bound to one saved endpoint or an explicitly anonymous unsaved draft.
struct Approval {
    owner: String,
    revision: String,
}

impl Approval {
    fn parse(owner: &str, msg: &Value) -> Result<Option<Self>> {
        if msg.get("approved").is_none()
            && msg.get("expected_revision").is_none()
            && msg.get("draft").is_none()
        {
            return Ok(None);
        }
        let revision = field(msg, "expected_revision");
        let endpoint = &msg["endpoint"];
        let draft = msg.get("draft").is_some();
        let keys: &[&str] = if draft {
            &["base_url", "name"]
        } else {
            &["id", "base_url", "name", "model"]
        };
        ensure!(
            msg["approved"] == true
                && msg
                    .as_object()
                    .is_some_and(|fields| fields.len() == 5 + usize::from(draft))
                && (!draft || msg["draft"] == true)
                && !field(msg, "request_id").is_empty()
                && revision.len() == 64
                && revision.bytes().all(|c| c.is_ascii_hexdigit())
                && msg["expected_revision"] == revision
                && endpoint
                    .as_object()
                    .is_some_and(|fields| fields.len() == keys.len() + 1)
                && endpoint["discover_models"] == true
                && !field(endpoint, "base_url").ends_with('/')
                && keys.iter().all(|name| {
                    endpoint[*name]
                        .as_str()
                        .is_some_and(|s| !s.is_empty() && s.trim() == s)
                }),
            Problem(BAD_FORM)
        );
        Ok(Some(Self {
            owner: owner.into(),
            revision: revision.into(),
        }))
    }
}

impl Native {
    fn prepare_probe(&self, mut draft: Draft, approval: Option<Approval>) -> Result<Probe> {
        let catalog = &self.catalog;
        catalog.inspect_cloud(|settings| {
            if let Some(consent) = &approval {
                edit::review::check_discovery(
                    self,
                    settings,
                    &consent.owner,
                    &consent.revision,
                    &draft,
                )?;
            }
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
            } else if approval.is_some() && !draft.explicit && draft.key.is_none() {
                Discovery::anonymous_preview(profile)?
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

    async fn model_probe(
        self: &Arc<Self>,
        draft: Draft,
        approval: Option<Approval>,
    ) -> Result<Value> {
        let host = self.clone();
        let probe =
            tokio::task::spawn_blocking(move || host.prepare_probe(draft, approval)).await??;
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
        msg: &Value,
    ) -> Result<()> {
        let approval = match Approval::parse(&peer.id, msg) {
            Ok(approval) => approval,
            Err(error) => return send(&peer.out, request.reject(&error)).await,
        };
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
                result = host.model_probe(draft, approval) =>result,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reviewed_discovery_requires_explicit_consent_and_never_accepts_inline_keys() {
        let revision = "a".repeat(64);
        let request = json!({"type":"cloud:custom-endpoint:validate","request_id":"request",
            "approved":true,"expected_revision":revision,
            "endpoint":{"id":"custom-demo","base_url":"https://models.example.invalid/v1",
                "name":"Test","model":"test","discover_models":true}});
        let approval = Approval::parse("view-a", &request).unwrap().unwrap();
        assert_eq!(approval.owner, "view-a");
        assert_eq!(approval.revision, revision);
        for key in ["approved", "expected_revision", "request_id", "endpoint"] {
            let mut bad = request.clone();
            bad[key] = false.into();
            assert!(Approval::parse("view-a", &bad).is_err());
        }
        for key in ["api_key", "key", "headers", "make_default", "models"] {
            let mut bad = request.clone();
            bad["endpoint"][key] = "extra".into();
            assert!(Approval::parse("view-a", &bad).is_err());
        }
        let mut legacy = request;
        let fields = legacy.as_object_mut().unwrap();
        fields.remove("approved");
        assert!(Approval::parse("view-a", &legacy).is_err());
        legacy.as_object_mut().unwrap().remove("expected_revision");
        assert!(Approval::parse("view-a", &legacy).unwrap().is_none());
    }
}
