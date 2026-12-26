use super::{ensure, json, send, spawn_blocking, Arc, Context, Native, Peer, Result, Value};
use std::{
    sync::Weak,
    time::{Duration, Instant},
};
use variant1_runtime::extensions::{PluginInventory, PluginSources};
mod change;
pub(super) use change::workspace_digest;

enum Inventory {
    Installed(PluginInventory),
    Sources(PluginSources),
    Queue(Value),
    Change(change::Change),
}

const SOURCES: &str = "variant1.plugin-sources.v1";

const QUEUE: &str = "variant1.plugin-queue.v1";
const SCHEMA: &str = "variant1.plugin-review.v1";
const TTL: Duration = Duration::from_secs(120);
const INVALID: &str = "Review plugins again in the main window before changing them.";

pub(in crate::native) struct PluginReview {
    request: String,
    id: String,
    scope: Weak<()>,
    workspace: Value,
    expires: Instant,
    inventory: Inventory,
}

fn request_id(msg: &Value) -> &str {
    msg["request_id"]
        .as_str()
        .filter(|s| {
            (1..=128).contains(&s.len())
                && s.bytes().all(|b| b.is_ascii_graphic())
                && variant1_runtime::display::text(&msg["request_id"], 128, false) == *s
        })
        .unwrap_or_default()
}

impl Native {
    pub(super) async fn plugin_operation(
        self: &Arc<Self>,
        peer: &mut Peer,
        msg: &Value,
        request: &str,
        op: &str,
    ) -> Result<Value> {
        let pending = peer.plugin_review.take();
        ensure!(
            !self.trial
                && peer.pinned.is_none()
                && !peer.viewed.is_empty()
                && msg["chat_id"] == peer.viewed
                && !request.is_empty()
                && request == request_id(msg)
                && !*self.stopping.borrow()
                && !self.deletions.blocked(&peer.viewed),
            INVALID
        );
        let scope = self.review_scope(&peer.viewed, &peer.id).context(INVALID)?;
        let fields = msg.as_object().context(INVALID)?;
        let (_, workspace) = self.workspace(&peer.viewed).await?;
        let host = self.clone();
        ensure!(msg["type"] == format!("extension-v2:{op}"), INVALID);
        let change = matches!(
            op,
            "package" | "pin" | "dev-mount" | "set-enabled" | "rescan"
        );
        if matches!(op, "review" | "sources" | "review-queued")
            || (change && msg["preview"] == true)
        {
            ensure!(change || fields.len() == 3, INVALID);
            let input = change.then(|| (op.to_owned(), msg.clone(), request.to_owned()));
            let scan = op == "sources";
            let queued = op == "review-queued";
            let chat = peer.viewed.clone();
            let socket = peer.out.clone();
            let viewer = scope.clone();
            let inventory = spawn_blocking(move || {
                let ext = &host.integrations.extensions;
                let until = Instant::now() + Duration::from_secs(30);
                let cancelled = || {
                    *host.stopping.borrow()
                        || socket.is_closed()
                        || viewer.strong_count() == 0
                        || Instant::now() >= until
                };
                if let Some((op, input, request)) = input {
                    change::Change::preview(&host, &chat, &op, &input, &request, &cancelled)
                        .map(Inventory::Change)
                } else if queued {
                    host.work.queued_extensions(&chat).map(Inventory::Queue)
                } else if scan {
                    ext.review_sources(&cancelled).map(Inventory::Sources)
                } else {
                    ext.review_installed().map(Inventory::Installed)
                }
            })
            .await??;
            ensure!(
                scope.strong_count() > 0 && !*self.stopping.borrow(),
                INVALID
            );
            let mut nonce = [0u8; 16];
            getrandom::fill(&mut nonce).map_err(|_| anyhow::anyhow!(INVALID))?;
            let id = format!("{:032x}", u128::from_be_bytes(nonce));
            let mut result = match &inventory {
                Inventory::Change(data) => {
                    if data.item.get("receipt").is_some() {
                        return Ok(data.item.clone());
                    }
                    json!({"schema":"variant1.extension-change.v1", "item":data.item})
                }
                Inventory::Installed(data) => {
                    json!({"schema":SCHEMA,"items":data.items(),"source_review":true})
                }
                Inventory::Queue(data) => {
                    json!({"schema":QUEUE,"items":data["items"],"more":data["more"]})
                }
                Inventory::Sources(data) => {
                    let mut value = data.result();
                    value["schema"] = SOURCES.into();
                    value
                }
            };
            result["review_id"] = json!(id);
            result["remaining_ms"] = json!(TTL.as_millis());
            peer.plugin_review = Some(PluginReview {
                request: request.into(),
                id,
                scope,
                workspace,
                expires: Instant::now() + TTL,
                inventory,
            });
            return Ok(result);
        }
        let review = pending.context(INVALID)?;
        ensure!(
            request != review.request
                && msg["review_id"] == review.id
                && review.scope.ptr_eq(&scope)
                && review.workspace == workspace
                && Instant::now() < review.expires,
            INVALID
        );
        let item = msg["item"].clone();
        let approved = msg["approved"].as_bool().context(INVALID)?;
        let enable = msg["action"] == "enable";
        let receipt = match &review.inventory {
            Inventory::Change(data) => {
                ensure!(
                    change
                        && fields.len() == 6
                        && data.item["operation"] == op
                        && data.item == item,
                    INVALID
                );
                json!({"schema":"variant1.extension-change.v1","changed":false})
            }
            Inventory::Installed(data) => {
                ensure!(
                    op == "confirm"
                        && fields.len() == 7
                        && (enable || msg["action"] == "disable")
                        && data.allows(&item, enable),
                    INVALID
                );
                json!({"schema":SCHEMA,"review_id":review.id,"action":msg["action"],"item":item,"changed":approved})
            }
            Inventory::Queue(data) => {
                ensure!(
                    op == "cancel-queued"
                        && fields.len() == 6
                        && data["items"]
                            .as_array()
                            .is_some_and(|items| items.contains(&item)),
                    INVALID
                );
                json!({"schema":QUEUE,"review_id":review.id,"item":item,"cancelled":approved})
            }
            Inventory::Sources(data) => {
                ensure!(
                    op == "install-reviewed" && fields.len() == 6 && data.includes(&item),
                    INVALID
                );
                json!({"schema":SOURCES,"review_id":review.id,"item":item,"changed":approved,"activated":false})
            }
        };
        if approved {
            let _admission = crate::native::Admission::reserve(self, &peer.viewed, peer, "")?;
            ensure!(self.workspace(&peer.viewed).await?.1 == workspace, INVALID);
            let chat = peer.viewed.clone();
            let owner = peer.id.clone();
            let socket = peer.out.clone();
            return spawn_blocking(move || {
                let _claim = host.claim_window(&chat, &owner).context(INVALID)?;
                let cancelled = || {
                    socket.is_closed()
                        || *host.stopping.borrow()
                        || Instant::now() >= review.expires
                        || review.scope.strong_count() == 0
                        || host.deletions.blocked(&chat)
                };
                let ext = &host.integrations.extensions;
                match &review.inventory {
                    Inventory::Change(data) => {
                        return data.apply(&host, &chat, &workspace, &cancelled)
                    }
                    Inventory::Installed(data) => {
                        ext.decide_installed(data, &item, enable, &cancelled)
                    }
                    Inventory::Queue(_) => {
                        host.work.cancel_queued_extension(&chat, &item, &cancelled)
                    }
                    Inventory::Sources(data) => ext.install_reviewed(data, &item, &cancelled),
                }?;
                Ok(receipt)
            })
            .await?;
        }
        Ok(receipt)
    }

    pub(super) async fn plugin_review(
        self: &Arc<Self>,
        peer: &mut Peer,
        msg: &Value,
        op: &str,
    ) -> Result<()> {
        let id = request_id(msg);
        let mut reply = json!({"schema":"variant1.extension-command.v2","operation":op,
            "request_id":id,"chat_id":peer.viewed});
        match self.plugin_operation(peer, msg, id, op).await {
            Ok(value) => {
                reply["type"] = "extension-v2:accepted".into();
                reply["result"] = value;
            }
            Err(_) => {
                reply["type"] = "extension-v2:rejected".into();
                reply["reason_code"] = "ReviewRequired".into();
                reply["error"] = INVALID.into();
            }
        }
        send(&peer.out, reply).await
    }
}
