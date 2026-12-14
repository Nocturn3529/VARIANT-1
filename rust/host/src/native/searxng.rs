use super::{send, Native, Peer};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use tokio::task::spawn_blocking;

const STATUS: &str = "searxng:status";
const START: &str = "searxng:start";
const STOP: &str = "searxng:stop";

fn request_id(msg: &Value) -> Option<&str> {
    msg["request_id"].as_str().filter(|s| {
        !s.is_empty() && s.len() <= 256 && s.trim() == *s && !s.chars().any(char::is_control)
    })
}

impl Native {
    async fn manage_searxng(&self, peer: &Peer, msg: &Value) -> Result<Value> {
        let kind = msg["type"].as_str().context("missing action")?;
        ensure!(
            peer.pinned.is_none()
                && matches!(kind, STATUS | START | STOP)
                && msg.as_object().is_some_and(|map| map
                    .keys()
                    .all(|key| matches!(key.as_str(), "type" | "request_id")))
                && (request_id(msg).is_some()
                    || (kind == STATUS && msg.get("request_id").is_none())),
            "invalid SearXNG request"
        );
        let search = self.integrations.search.clone();
        let stop = kind == STOP;
        let manager = spawn_blocking(move || {
            if stop {
                search.searxng_handle()
            } else {
                search.managed_searxng()
            }
        })
        .await??;
        ensure!(
            !peer.out.is_closed() && !*self.stopping.borrow(),
            "owner unavailable"
        );
        let result = match kind {
            START => manager.start(true).await,
            STOP => manager.stop().await,
            _ => manager.probe().await,
        };
        let mut status = result.unwrap_or_else(|_| {
            let mut state = manager.public_status();
            if state["error"].as_str().is_none_or(str::is_empty) {
                state["error"] =
                    "SearXNG did not confirm the request. Refresh its status before trying again."
                        .into();
            }
            state
        });
        status["type"] = STATUS.into();
        if kind != STATUS {
            let search = self.integrations.search.clone();
            let current = spawn_blocking(move || search.public_status()).await?;
            self.notify(
                "",
                json!({"type":"tools","web_search":current}),
                Some(&peer.id),
            );
        }
        Ok(status)
    }

    pub(super) async fn searxng(&self, peer: &Peer, msg: &Value) -> Result<()> {
        let mut reply=self.manage_searxng(peer,msg).await.unwrap_or_else(|_| json!({
            "type":STATUS,"managed":false,"owned":false,"ready":false,"running":false,
            "error":"SearXNG controls are unavailable. Check the main window and saved search settings."
        }));
        if let Some(id) = request_id(msg) {
            reply["request_id"] = id.into();
        }
        send(&peer.out, reply).await
    }
}
