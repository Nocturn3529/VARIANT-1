mod grant;
mod history;
mod launch;
#[cfg(test)]
mod tests;

use super::{Gateway, Links, Router};
use crate::gateway::{text, Binding};
use anyhow::{ensure, Context, Result};
use grant::Grant;
pub(in crate::gateway) use grant::Permit;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{Arc, Weak},
    time::{Duration, Instant},
};

const REVIEW: &str = "messaging:live:review";
const DECIDE: &str = "messaging:live:decide";
const STALE: &str = "Review the messaging connection again.";
const TTL: Duration = Duration::from_secs(120);

pub struct ConnectionReview {
    frame: Value,
    expires: Instant,
    generation: Weak<()>,
    grant: Option<Grant>,
}

struct Current {
    id: String,
    bot: String,
    binding: Weak<Binding>,
    links: Links,
}

impl Current {
    fn phase(&self) -> &'static str {
        let Some(binding) = self.binding.upgrade() else {
            return "ended";
        };
        match binding
            .health
            .phase
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            super::STARTING => "starting",
            super::RETRY => "reconnecting",
            super::ONLINE => "connected",
            _ => "ended",
        }
    }
}

#[derive(Default)]
pub struct Connections {
    active: HashMap<String, Current>,
    generation: Arc<()>,
    closed: bool,
}

fn uuid(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(n, c)| {
            if matches!(n, 8 | 13 | 18 | 23) {
                c == b'-'
            } else {
                c.is_ascii_hexdigit() && !c.is_ascii_uppercase()
            }
        })
}

fn nonce() -> Result<String> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).map_err(|_| anyhow::anyhow!(STALE))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn exact(value: &Value, fields: &[&str]) -> bool {
    value
        .as_object()
        .is_some_and(|obj| obj.len() == fields.len() && fields.iter().all(|k| obj.contains_key(*k)))
}

fn hex(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

fn platform(s: &str) -> bool {
    matches!(s, "telegram" | "discord")
}

fn reply(msg: &Value, status: &str) -> Value {
    let deciding = msg["type"] == DECIDE;
    let adapter = text(msg, "adapter");
    let safe = |name, ok: bool| if ok { text(msg, name) } else { "" };
    json!({"type":"messaging:live:result","operation":if deciding {"decide"} else {"review"},
        "client_request_id":safe("client_request_id",uuid(text(msg,"client_request_id"))),
        "status":status,"adapter":safe("adapter",platform(adapter)),
        "bot_id":safe("bot_id",deciding && grant::bot_id(adapter,text(msg,"bot_id"))),
        "action":safe("action",deciding && matches!(text(msg,"action"),"start"|"stop")),
        "connection_id":safe("connection_id",deciding && hex(text(msg,"connection_id"))),
        "review_id":safe("review_id",deciding && hex(text(msg,"review_id")))})
}

impl Connections {
    pub fn refused(msg: &Value) -> Value {
        reply(
            msg,
            if msg["type"] == REVIEW {
                "unavailable"
            } else {
                "refused"
            },
        )
    }

    pub async fn shutdown(&mut self) -> Result<()> {
        self.closed = true;
        self.generation = Arc::new(());
        let mut failed = false;
        for record in self.active.values() {
            failed |= record.links.shutdown().await.is_err();
        }
        self.active.clear();
        ensure!(!failed, "Messaging shutdown was not confirmed.");
        Ok(())
    }

    async fn review(
        &self,
        gateway: &Gateway,
        msg: &Value,
        slot: &mut Option<ConnectionReview>,
    ) -> Result<Value> {
        ensure!(
            exact(msg, &["type", "client_request_id", "adapter", "bot_id"]),
            STALE
        );
        let adapter = text(msg, "adapter").to_owned();
        let input = msg["bot_id"].as_str().context(STALE)?;
        let mut frame = reply(msg, "review");
        let grant = if let Some(current) = self.active.get(&adapter) {
            ensure!(input.is_empty(), STALE);
            frame["action"] = "stop".into();
            frame["connection_id"] = json!(current.id);
            frame["bot_id"] = json!(current.bot);
            frame["phase"] = current.phase().into();
            None
        } else {
            let bot = input.to_owned();
            let Some(grant) = gateway.run(move |s| Grant::read(s, &adapter, &bot)).await? else {
                return Ok(reply(msg, "bot_id_required"));
            };
            frame["action"] = "start".into();
            frame["connection_id"] = nonce()?.into();
            frame["phase"] = "offline".into();
            grant.describe(&mut frame);
            Some(grant)
        };
        frame["review_id"] = nonce()?.into();
        frame["remaining_ms"] = json!(TTL.as_millis() as u64);
        *slot = Some(ConnectionReview {
            frame: frame.clone(),
            expires: Instant::now() + TTL,
            generation: Arc::downgrade(&self.generation),
            grant,
        });
        Ok(frame)
    }

    pub async fn handle(
        &mut self,
        gateway: &Gateway,
        msg: &Value,
        slot: &mut Option<ConnectionReview>,
        router: Router,
        current: impl Fn() -> bool,
    ) -> Value {
        let prior = slot.take();
        if self.closed
            || !current()
            || !uuid(text(msg, "client_request_id"))
            || !platform(text(msg, "adapter"))
        {
            return Self::refused(msg);
        }
        let result = match text(msg, "type") {
            REVIEW => self.review(gateway, msg, slot).await,
            DECIDE => {
                self.decide(gateway, msg, prior, router, current, launch::start)
                    .await
            }
            _ => return Self::refused(msg),
        };
        result.unwrap_or_else(|_| Self::refused(msg))
    }

    async fn decide(
        &mut self,
        gateway: &Gateway,
        msg: &Value,
        prior: Option<ConnectionReview>,
        router: Router,
        current: impl Fn() -> bool,
        start: fn(super::Link, String, String) -> Current,
    ) -> Result<Value> {
        let prior = prior.context(STALE)?;
        let fields = ["adapter", "bot_id", "review_id", "connection_id", "action"];
        ensure!(
            exact(
                msg,
                &[
                    "type",
                    "client_request_id",
                    "approved",
                    "adapter",
                    "bot_id",
                    "review_id",
                    "connection_id",
                    "action"
                ]
            ) && fields.iter().all(|key| msg[*key] == prior.frame[*key])
                && msg["client_request_id"] != prior.frame["client_request_id"]
                && prior
                    .generation
                    .upgrade()
                    .is_some_and(|g| Arc::ptr_eq(&g, &self.generation))
                && Instant::now() < prior.expires,
            STALE
        );
        if !msg["approved"].as_bool().context(STALE)? {
            return Ok(reply(msg, "declined"));
        }
        let adapter = text(msg, "adapter");
        let id = text(msg, "connection_id");
        if let Some(grant) = prior.grant {
            ensure!(!self.active.contains_key(adapter), STALE);
            let link = launch::prepare(gateway, grant, router, prior.expires).await?;
            ensure!(current() && Instant::now() < prior.expires, STALE);
            self.generation = Arc::new(());
            let instance = start(link, id.to_owned(), text(msg, "bot_id").to_owned());
            self.active.insert(adapter.to_owned(), instance);
            return Ok(reply(msg, "starting"));
        }
        let running = self
            .active
            .get(adapter)
            .filter(|v| v.id == id)
            .context(STALE)?;
        self.generation = Arc::new(());
        let result = running.links.shutdown().await;
        self.active.remove(adapter);
        Ok(reply(
            msg,
            if result.is_ok() {
                "stopped"
            } else {
                "unconfirmed"
            },
        ))
    }
}
