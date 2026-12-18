use super::{ensure, json, send, spawn_blocking, Arc, Context, Native, Peer, Result, Value};
use std::{
    sync::Weak,
    time::{Duration, Instant},
};
use variant1_runtime::extensions::{Extensions, PluginInventory, PluginSources};

enum Inventory {
    Installed(PluginInventory),
    Sources(PluginSources),
    Queue(Value),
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
    async fn plugin_operation(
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
                && !*self.stopping.borrow()
                && !self.deletions.blocked(&peer.viewed),
            INVALID
        );
        let scope = self.review_scope(&peer.viewed, &peer.id).context(INVALID)?;
        let fields = msg.as_object().context(INVALID)?;
        let host = self.clone();
        ensure!(msg["type"] == format!("extension-v2:{op}"), INVALID);
        if matches!(op, "review" | "sources" | "review-queued") {
            ensure!(fields.len() == 3, INVALID);
            let scan = op == "sources";
            let queued = op == "review-queued";
            let chat = peer.viewed.clone();
            let socket = peer.out.clone();
            let viewer = scope.clone();
            let inventory = spawn_blocking(move || {
                let ext = &host.integrations.extensions;
                if queued {
                    host.work.queued_extensions(&chat).map(Inventory::Queue)
                } else if scan {
                    let until = Instant::now() + Duration::from_secs(30);
                    ext.review_sources(&|| {
                        *host.stopping.borrow()
                            || socket.is_closed()
                            || viewer.strong_count() == 0
                            || Instant::now() >= until
                    })
                    .map(Inventory::Sources)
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
                && Instant::now() < review.expires,
            INVALID
        );
        let item = msg["item"].clone();
        let approved = msg["approved"].as_bool().context(INVALID)?;
        let enable = msg["action"] == "enable";
        let receipt = match &review.inventory {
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
            let chat = peer.viewed.clone();
            let owner = peer.id.clone();
            let socket = peer.out.clone();
            spawn_blocking(move || {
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
                    Inventory::Installed(data) => {
                        ext.decide_installed(data, &item, enable, &cancelled)
                    }
                    Inventory::Queue(_) => {
                        host.work.cancel_queued_extension(&chat, &item, &cancelled)
                    }
                    Inventory::Sources(data) => ext.install_reviewed(data, &item, &cancelled),
                }
            })
            .await??;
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

fn activation(inventory: &PluginInventory, item: &Value) -> Value {
    let mut result = item.clone();
    result["schema"] = "variant1.plugin-activation.v1".into();
    result["revision"] = inventory.activation_revision().into();
    result
}

pub(super) fn attach(ext: &Extensions, rows: &mut [Value]) -> Result<()> {
    let inventory = ext.review_installed()?;
    for row in rows.iter_mut().filter(|row| row["status"] == "ready") {
        let item = inventory
            .items()
            .iter()
            .find(|item| item["package_id"] == row["package_id"])
            .context(INVALID)?;
        ensure!(
            ["version", "package_digest", "active_digest"]
                .iter()
                .all(|field| item[*field] == row[*field])
                && item["kinds"] == row["contribution_kinds"],
            INVALID
        );
        row["activation_review"] = activation(&inventory, item);
    }
    Ok(())
}

pub(super) fn set_enabled(
    ext: &Extensions,
    msg: &Value,
    id: &str,
    cancelled: &dyn Fn() -> bool,
) -> Result<Value> {
    ensure!(
        msg["guarded_activation"] == true && msg["package_id"] == id,
        INVALID
    );
    let enable = msg["enabled"].as_bool().context(INVALID)?;
    let inventory = ext.review_installed()?;
    let item = inventory
        .items()
        .iter()
        .find(|item| item["package_id"] == id)
        .context(INVALID)?;
    let expected = activation(&inventory, item);
    ensure!(msg["activation_review"] == expected, INVALID);
    ext.decide_installed(&inventory, item, enable, cancelled)?;
    Ok(json!({"package_id":id,"active":enable,"activation_review":expected}))
}
