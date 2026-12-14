use super::{field, send, Native, Peer};
use anyhow::Result;
use serde_json::{json, Value};
use std::sync::Arc;

mod review;
pub(in crate::native) use review::PrewarmReview;

impl Native {
    fn prewarm_status(&self) -> Value {
        let local = self.catalog.local.status();
        let route = self.catalog.default_route();
        let enabled = self.catalog.local.prewarm();
        let ready = local["ready"] == true;
        json!({"type":"engine","engine":"llama.cpp","ready":ready,"local":local,
            "model":local["model"],"mode":route["mode"],"provider":route["provider"],
            "cloud_model":route["model"],"model_ready":crate::native::model_ready(&route,&local),"engine_ready":ready,
            "local_prewarm":enabled,"local_engine_wanted":enabled || route["mode"]=="local"})
    }

    pub(in crate::native) fn start_local_prewarm(self: &Arc<Self>) {
        if self.catalog.local.prewarm() {
            self.apply_local_prewarm(0);
        }
    }

    fn apply_local_prewarm(self: &Arc<Self>, revision: u64) {
        let host = self.clone();
        tokio::spawn(async move {
            let policy = host.clone();
            let result = host
                .catalog
                .local
                .reconcile_prewarm(revision, move || {
                    anyhow::ensure!(!*policy.stopping.borrow(), "shutdown");
                    policy.catalog.prewarm_policy()
                })
                .await;
            if !*host.stopping.borrow() {
                let mut status = host.prewarm_status();
                if result.is_err() {
                    status["prewarm_error"] = "local_engine_unavailable".into();
                }
                host.notify("", status, None);
            }
        });
    }

    pub(super) async fn set_local_prewarm(
        self: &Arc<Self>,
        peer: &Peer,
        msg: &Value,
    ) -> Result<()> {
        let request = field(msg, "request_id");
        let reject = |error| json!({"type":"error","request_id":request.chars().take(512).collect::<String>(),"error":error});
        if self.trial {
            return send(&peer.out, reject("trial_profile")).await;
        }
        let valid = msg.as_object().is_some_and(|fields| {
            fields
                .keys()
                .all(|s| matches!(s.as_str(), "type" | "request_id" | "value"))
        }) && msg.get("request_id").is_none_or(|v| {
            v == request && request.len() <= 512 && !request.chars().any(char::is_control)
        });
        let Some(value) = msg["value"].as_bool().filter(|_| valid) else {
            return send(&peer.out, reject("invalid_prewarm_request")).await;
        };
        let host = self.clone();
        let saved = tokio::task::spawn_blocking(move || {
            anyhow::ensure!(!*host.stopping.borrow(), "shutdown");
            host.catalog.save_prewarm(value)
        })
        .await;
        let Ok(Ok(revision)) = saved else {
            return send(&peer.out, reject("local_prewarm_save_failed")).await;
        };
        let engine = self.prewarm_status();
        self.notify("", engine.clone(), Some(&peer.id));
        if let Some(revision) = revision {
            self.apply_local_prewarm(revision);
        }
        send(&peer.out, engine).await?;
        self.read_settings(peer, &json!({"type":"config:get","request_id":request}))
            .await
    }
}
