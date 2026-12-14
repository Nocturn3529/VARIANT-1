use super::{send, Native, Peer};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::time::{Duration, Instant};
use tokio::task::spawn_blocking;
use variant1_runtime::web_search::managed::{Control, ManagedSearxng};

const STATUS: &str = "searxng:status";
const START: &str = "searxng:start";
const STOP: &str = "searxng:stop";
const INVALID: &str = "invalid SearXNG request";
const LIFETIME: Duration = Duration::from_secs(120);

pub(super) struct Review {
    control: Control,
    request: String,
    action: String,
    base: String,
    id: String,
    expires: Instant,
}

fn request_id(msg: &Value) -> Option<&str> {
    msg["request_id"].as_str().filter(|s| {
        !s.is_empty() && s.len() <= 256 && s.trim() == *s && !s.chars().any(char::is_control)
    })
}

fn fields(msg: &Value, keys: &[&str]) -> bool {
    msg.as_object()
        .is_some_and(|o| o.len() == keys.len() && keys.iter().all(|k| o.contains_key(*k)))
}

fn operation(msg: &Value) -> &'static str {
    if msg.get("review_id").is_some() || msg.get("approved").is_some() {
        "decision"
    } else if msg.get("review").is_some() {
        "review"
    } else if msg.get("passive").is_some() {
        "snapshot"
    } else {
        "legacy"
    }
}

async fn review(manager: ManagedSearxng, peer: &mut Peer, msg: &Value) -> Result<Value> {
    ensure!(
        msg["type"] == STATUS
            && fields(msg, &["type", "request_id", "expected_base_url", "review"]),
        INVALID
    );
    let action = msg["review"].as_str().context(INVALID)?.to_owned();
    let base = msg["expected_base_url"]
        .as_str()
        .context(INVALID)?
        .to_owned();
    let request = request_id(msg).context(INVALID)?.to_owned();
    let (pending, mut status) = spawn_blocking(move || {
        let (control, status) = manager.review(&action, &base)?;
        let mut bytes = [0_u8; 32];
        getrandom::fill(&mut bytes).map_err(|_| anyhow::anyhow!(INVALID))?;
        let id = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
        Ok::<_, anyhow::Error>((
            Review {
                control,
                request,
                action,
                base,
                id,
                expires: Instant::now() + LIFETIME,
            },
            status,
        ))
    })
    .await??;
    status["action"] = pending.action.clone().into();
    status["review_id"] = pending.id.clone().into();
    status["expires_in_ms"] = LIFETIME.as_millis().into();
    peer.searxng_review = Some(pending);
    Ok(status)
}

async fn decide(manager: &ManagedSearxng, pending: Review, msg: &Value) -> Result<Value> {
    let action = match msg["type"].as_str() {
        Some(START) => "start",
        Some(STOP) => "stop",
        Some(STATUS) => "check",
        _ => anyhow::bail!(INVALID),
    };
    ensure!(
        fields(
            msg,
            &[
                "type",
                "request_id",
                "review_id",
                "expected_base_url",
                "approved"
            ]
        ) && request_id(msg).context(INVALID)? != pending.request
            && msg["review_id"] == pending.id
            && msg["expected_base_url"] == pending.base
            && action == pending.action
            && Instant::now() < pending.expires,
        INVALID
    );
    let approved = msg["approved"].as_bool().context(INVALID)?;
    let mut status = if approved {
        manager.apply(pending.control).await?
    } else {
        manager.controls()
    };
    status["action"] = action.into();
    status["approved"] = approved.into();
    status["review_id"] = pending.id.into();
    Ok(status)
}

impl Native {
    async fn manage_searxng(&self, peer: &mut Peer, msg: &Value) -> Result<Value> {
        let pending = peer.searxng_review.take();
        let kind = msg["type"].as_str().context(INVALID)?;
        let op = operation(msg);
        let passive = kind == STATUS && fields(msg, &["type"]);
        ensure!(
            peer.pinned.is_none()
                && (!self.trial || (kind == STATUS && op == "legacy"))
                && (passive || request_id(msg).is_some()),
            INVALID
        );
        let search = self.integrations.search.clone();
        let legacy_stop = op == "legacy" && kind == STOP;
        let manager = spawn_blocking(move || {
            if legacy_stop {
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
        let status = match op {
            "snapshot" => {
                ensure!(
                    kind == STATUS
                        && msg["passive"] == true
                        && fields(msg, &["type", "request_id", "passive"]),
                    INVALID
                );
                manager.controls()
            }
            "review" => return review(manager, peer, msg).await,
            "decision" => decide(&manager, pending.context(INVALID)?, msg).await?,
            _ => {
                ensure!(
                    matches!(kind, STATUS | STOP)
                        && (passive || fields(msg, &["type", "request_id"])),
                    INVALID
                );
                if legacy_stop {
                    manager.stop().await?
                } else if passive || self.trial {
                    manager.public_status()
                } else {
                    manager.probe().await?
                }
            }
        };
        if legacy_stop || (kind != STATUS && status["approved"] == true) {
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

    pub(super) async fn searxng(&self, peer: &mut Peer, msg: &Value) -> Result<()> {
        let result = self.manage_searxng(peer, msg).await;
        let ok = result.is_ok();
        let mut reply=result.unwrap_or_else(|_| json!({
            "managed":false,"owned":false,"ready":false,"running":false,
            "error":"SearXNG did not confirm the request. Check the saved settings and refresh status."
        }));
        reply["type"] = STATUS.into();
        if operation(msg) != "legacy" {
            reply["operation"] = operation(msg).into();
            reply["ok"] = ok.into();
        }
        if let Some(id) = request_id(msg) {
            reply["request_id"] = id.into();
        }
        send(&peer.out, reply).await
    }
}
