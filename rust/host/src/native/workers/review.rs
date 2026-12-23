use super::super::catalog::RoutePin;
use super::{field, secret, send, worker_runtime_id, Native, Peer};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const TTL: Duration = Duration::from_secs(30);
const REVIEW: &str = "automation:worker:review";
const CONFIRM: &str = "automation:worker:confirm";
const FAILED: &str = "worker_review_unavailable";

struct Review {
    nonce: String,
    request: String,
    definition: [u8; 32],
    started: Instant,
    account: RoutePin,
    assignment: Value,
}

#[derive(Default)]
pub(super) struct Pending(Mutex<HashMap<String, Review>>);

fn token(s: &str, n: usize) -> bool {
    s.len() == n
        && s.bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

impl Native {
    pub(super) async fn review_worker(self: &Arc<Self>, peer: &Peer, msg: &Value) -> Result<()> {
        let id = field(msg, "id");
        let request = field(msg, "request_id");
        let fallback =
            || json!({"type":"automation:error","id":id,"request_id":request,"error":FAILED});
        let result = self
            .worker_reply(peer, msg)
            .await
            .unwrap_or_else(|_| fallback());
        if result["type"] == "automation:worker:reviewed" {
            let weak = Arc::downgrade(self);
            let owner = peer.id.clone();
            let nonce = result["review_id"].clone();
            tokio::spawn(async move {
                tokio::time::sleep(TTL).await;
                if let Some(host) = weak.upgrade() {
                    if let Ok(mut map) = host.workers.reviews.0.lock() {
                        if map.get(&owner).is_some_and(|review| nonce == review.nonce) {
                            map.remove(&owner);
                        }
                    }
                }
            });
        }
        send(&peer.out, result).await
    }

    async fn worker_reply(self: &Arc<Self>, peer: &Peer, msg: &Value) -> Result<Value> {
        let id = field(msg, "id").to_owned();
        let request = field(msg, "request_id").to_owned();
        let kind = field(msg, "type");
        let confirm = kind == CONFIRM;
        let nonce = field(msg, "review_id").to_owned();
        let previous = self
            .workers
            .reviews
            .0
            .lock()
            .ok()
            .context(FAILED)?
            .remove(&peer.id);
        ensure!(
            peer.pinned.is_none()
                && (kind == REVIEW || confirm)
                && msg["type"] == kind
                && token(&id, 12)
                && msg["id"] == id
                && msg["request_id"] == request
                && !request.is_empty()
                && request.len() <= 256
                && !request.chars().any(char::is_control)
                && msg.as_object().is_some_and(|v| v.keys().all(|k| matches!(
                    k.as_str(),
                    "id" | "type" | "request_id"
                ) || confirm
                    && matches!(k.as_str(), "confirmed" | "review_id")))
                && (!confirm
                    || msg["confirmed"] == true && msg["review_id"] == nonce && token(&nonce, 48)),
            FAILED
        );
        let host = self.clone();
        let owner = peer.id.clone();
        let client = peer.out.clone();
        tokio::task::spawn_blocking(move ||{
            let sid=worker_runtime_id("automation",&id)?;
            let _worker = host.workers.enter(&sid)?;
            host.automations.with_disabled_worker(&id,|task|{
                let connected=|| !client.is_closed() && !*host.stopping.borrow() &&
                    host.listeners.lock().is_ok_and(|v|v.get(&owner).is_some_and(|listener|
                      listener.pinned.is_none() && listener.out.same_channel(&client)));
                ensure!(connected(),FAILED);
                let definition:[u8;32]=Sha256::digest(serde_json::to_vec(task)?).into();
                let route=&task["model_route"];
                if confirm{
                    let pending=previous.context(FAILED)?;
                    ensure!(pending.nonce==nonce && pending.request!=request &&
                        pending.assignment["review"]["runtime_id"]==sid && pending.definition==definition,FAILED);
                    let _valid=host.catalog.pinned(&pending.account,route,&sid)?;
                    host.tools.confirm_automation_while(&id, &pending.assignment, ||{
                        connected() && pending.started.elapsed() < TTL
                    })?;
                    return Ok(json!({"type":"automation:worker:confirmed","request_id":request,
                        "id":id,"review_id":nonce}));
                }
                let assignment=host.tools.automation_review(&id)?;
                let account=host.catalog.pin(None,route)?;
                let nonce=secret()?;
                let response=json!({"type":"automation:worker:reviewed","id":id,"request_id":request,
                    "review_id":nonce,"expires_in_ms":TTL.as_millis(),"review":assignment["review"]});
                ensure!(connected(),FAILED);
                let mut map=host.workers.reviews.0.lock().ok().context(FAILED)?;
                map.retain(|_,r|r.started.elapsed()<TTL);
                ensure!(map.len()<16,FAILED);
                map.insert(owner,Review{nonce,request,definition,started:Instant::now(),account,assignment});
                Ok(response)
            })
        }).await?
    }
}
