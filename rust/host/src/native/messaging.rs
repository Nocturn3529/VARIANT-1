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
        let (direct, plugins) =
            tokio::join!(stop_links(&self.links), stop_links(&self.plugin_links));
        direct.and(plugins)
    }
}

impl Native {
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
