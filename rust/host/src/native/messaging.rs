mod live;

use super::receipts::Totals;
use super::{Admission, Native};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::ffi::OsStr;
use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::Instant;
use tokio::sync::mpsc;
use variant1_host::credentials::CredentialStore;
use variant1_host::gateway::{Gateway, Links, MessagingCredentials, Router, Turn};

pub(super) struct Messaging {
    pub(super) gateway: Gateway,
    credentials: Option<MessagingCredentials>,
    links: OnceLock<Links>,
    plugin_links: OnceLock<Links>,
    live: tokio::sync::Mutex<variant1_host::gateway::Connections>,
    watching: OnceLock<()>,
}

fn plugin_grants(raw: &OsStr) -> Result<Value> {
    let raw = raw
        .to_str()
        .filter(|s| s.len() <= 65536)
        .context("invalid messaging plugin selection")?;
    let grants: Value = serde_json::from_str(raw)
        .ok()
        .context("invalid messaging plugin selection")?;
    ensure!(grants.as_array().is_some_and(|rows| (1..=16).contains(&rows.len()) && rows.iter().all(Value::is_object)), "invalid messaging plugin grants");
    Ok(grants)
}

async fn stop_links(group: &OnceLock<Links>) -> Result<()> {
    if let Some(links) = group.get() {
        links.shutdown().await?;
    }
    Ok(())
}

impl Messaging {
    pub(super) fn open(profile: &Path, key: Option<&Path>) -> Result<Self> {
        let mut gateway = Gateway::open(profile)?;
        let credentials = if let Some(path) = key {
            ensure!(path.is_absolute(), "service key path must be absolute");
            let store =
                MessagingCredentials::open(profile, Arc::new(CredentialStore::open(path)?))?;
            gateway = gateway.with_credentials(store.operator())?;
            Some(store)
        } else {
            None
        };
        Ok(Self {
            gateway,
            credentials,
            links: OnceLock::new(),
            plugin_links: OnceLock::new(),
            live: Default::default(),
            watching: OnceLock::new(),
        })
    }

    pub(super) fn protect_services(
        &self,
        catalog: &mut super::catalog::Catalog,
        key: Option<&Path>,
    ) {
        if let (Some(store), Some(key)) = (&self.credentials, key) {
            catalog.protect_services(key, store.resolver());
        }
    }

    pub(super) async fn start(&self, native: &Arc<Native>) -> Result<()> {
        let plugins = std::env::var_os("VARIANT1_RUST_MESSAGING_PLUGINS");
        match std::env::var_os("VARIANT1_RUST_MESSAGING")
            .as_deref()
            .map(|s| s.to_str())
        {
            None | Some(Some("0")) => {
                ensure!(
                    plugins.is_none(),
                    "messaging plugins require explicit messaging activation"
                );
                return Ok(());
            }
            Some(Some("1")) => (),
            _ => anyhow::bail!("invalid messaging selector"),
        }
        let credentials = self
            .credentials
            .as_ref()
            .context("messaging requires a service key")?;
        native.watch_pairing(self.gateway.pairing_updates()?);
        if let Some(value) = plugins {
            let grants = plugin_grants(&value)?;
            let links = self
                .gateway
                .start_plugin_links(
                    native.messaging_router(),
                    credentials,
                    &native.integrations.extensions,
                    &native.integrations.plugins,
                    &grants,
                )
                .await?;
            ensure!(
                self.plugin_links.set(links).is_ok(),
                "messaging plugins already active"
            );
        }
        let links = self
            .gateway
            .start_links(native.messaging_router(), credentials.resolver())
            .await?;
        ensure!(self.links.set(links).is_ok(), "messaging already active");
        Ok(())
    }

    pub(super) async fn shutdown(&self) -> Result<()> {
        let live = self.live.lock().await.shutdown().await;
        let (direct, plugins) =
            tokio::join!(stop_links(&self.links), stop_links(&self.plugin_links));
        live.and(direct).and(plugins)
    }
}

impl Native {
    fn publish_messaging(&self, snapshot: &Value, except: Option<&str>) {
        let mut snapshot = snapshot.clone();
        if let Some(row) = snapshot.as_object_mut() {
            row.remove("client_request_id");
            row.remove("pairing_guard");
            row.remove("policy_review");
            row.remove("policy_saved");
            row.remove("setup_review");
            row.remove("setup_saved");
        }
        let subscribers = self.listeners.lock().unwrap();
        for (id, listener) in subscribers.iter() {
            if listener.messaging_updates
                && listener.pinned.is_none()
                && Some(id.as_str()) != except
                && listener.out.try_send(snapshot.clone()).is_err()
            {
                eprintln!("[op] level=warn source=gateway event=operator_not_available");
            }
        }
    }

    pub(super) fn messaging_changed(&self, peer: &super::Peer, msg: &Value, replies: &[Value]) {
        if peer.pinned.is_some() {
            return;
        }
        let Some(snapshot) = replies
            .iter()
            .find(|row| row["type"] == "messaging:gateway")
        else {
            return;
        };
        if msg["type"] == "messaging:get" {
            if let Some(listener) = self.listeners.lock().unwrap().get_mut(&peer.id) {
                listener.messaging_updates = true;
            }
        } else if !replies
            .iter()
            .any(|row| row["accepted"] == false || row["type"] == "messaging:error")
            && snapshot.get("lifecycle_error").is_none()
            && snapshot["config_error"] == ""
        {
            self.publish_messaging(snapshot, Some(&peer.id));
        }
    }

    fn watch_pairing(self: &Arc<Self>, mut pending: tokio::sync::watch::Receiver<bool>) {
        let owner = Arc::downgrade(self);
        let mut stop = self.stopping.subscribe();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _=stop.wait_for(|v|*v)=>return,
                    changed=pending.changed()=>if changed.is_err(){return},
                }
                if !*pending.borrow_and_update() {
                    continue;
                }
                let Some(native) = owner.upgrade() else {
                    return;
                };
                if !native
                    .listeners
                    .lock()
                    .unwrap()
                    .values()
                    .any(|p| p.messaging_updates && p.pinned.is_none())
                {
                    continue;
                }
                let replies = native
                    .messaging
                    .gateway
                    .handle(&json!({"type":"messaging:get"}), false)
                    .await;
                let Ok(false) = pending.has_changed() else {
                    continue;
                };
                if let Some(snapshot) = replies
                    .as_ref()
                    .and_then(|v| v.first())
                    .filter(|row| row["type"] == "messaging:gateway" && row["config_error"] == "")
                {
                    native.publish_messaging(snapshot, None);
                }
            }
        });
    }

    pub(super) async fn interactive_chat(&self, sid: &str) -> bool {
        if self.deletions.blocked(sid) {
            return false;
        }
        let chat = sid.to_owned();
        matches!(self.db(move |s| s.is_gateway(&chat)).await, Ok(false))
    }

    fn messaging_router(self: &Arc<Self>) -> Router {
        let creator = Arc::downgrade(self);
        let dispatcher = creator.clone();
        let reader = creator.clone();
        Router {
            create: Arc::new(move |route| {
                let host = creator.upgrade();
                Box::pin(async move {
                    let host = host.context("host stopped")?;
                    ensure!(!*host.stopping.borrow(), "host stopping");
                    let model = host.catalog.default_route();
                    host.db(move |s| Ok(s.create_gateway(&route, &model)?.session_id))
                        .await
                })
            }),
            dispatch: Arc::new(move |turn| {
                let host = dispatcher.upgrade();
                Box::pin(async move { host.context("host stopped")?.message_turn(turn).await })
            }),
            lookup: Arc::new(move |ticket| {
                let host = reader.upgrade();
                Box::pin(async move {
                    host.context("host stopped")?
                        .db(move |s| s.gateway_reply(&ticket))
                        .await
                })
            }),
        }
    }

    async fn message_turn(self: &Arc<Self>, turn: Turn) -> Result<String> {
        let started = Instant::now();
        let sid = turn.ticket.session_id.clone();
        let (out, _rx) = mpsc::channel(1);
        let admission =
            Admission::reserve_for(self, &sid, "gateway", &out, &turn.ticket.ticket_id)?;
        let run = admission.run.id.clone();
        let ticket = turn.ticket.clone();
        let (pending, route, history) = self
            .db(move |store| {
                let head = store.gateway_head(&turn.ticket)?;
                let route = store
                    .model_route(&head.session_id)?
                    .context("no messaging model")?;
                let mut history = store.provider_history(&head)?;
                let mut user = json!({"role":"user"});
                user["content"] = store.gateway_content(&turn)?;
                history.push(user);
                let pending = store.begin_gateway(&head, &turn, &run)?;
                Ok((pending, route, history))
            })
            .await?;
        let mut totals = Totals::default();
        let answer = self
            .gateway_completion(
                &sid,
                &admission.run.id,
                &admission.run.cancel,
                &route,
                &history,
                &mut totals,
            )
            .await;
        let status = {
            let mut active = self.active.lock().unwrap();
            let run = active.get_mut(&sid).context("missing admission")?;
            run.finalizing = true;
            if *run.cancel.borrow() {
                "cancelled"
            } else if answer.is_ok() {
                "ok"
            } else {
                "error"
            }
        };
        let receipt = totals.receipt(&admission.run.id, status, &route, started, &[]);
        let reply = json!({"role":"assistant","text":answer.as_deref().unwrap_or_default(),"run_id":admission.run.id});
        self.db(move |store| {
            store.complete_gateway(&pending, &ticket, &reply, &receipt)?;
            store
                .gateway_reply(&ticket)?
                .context("messaging reply unavailable")
        })
        .await
    }
}

#[cfg(test)]
#[path = "messaging_tests.rs"]
mod tests;
