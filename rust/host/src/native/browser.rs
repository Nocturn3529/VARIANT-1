mod pages;

use super::{field, secret, send, ActiveRuns, Peer};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use variant1_runtime::bridge::Cancellation;
use variant1_runtime::broker::{ToolCall, ToolRegistry};

#[derive(Clone)]
pub(super) struct Browser {
    runs: ActiveRuns,
    inside: Arc<Mutex<Host>>,
}

#[derive(Default)]
struct Host {
    owner: String,
    epoch: u64,
    out: Option<mpsc::Sender<Value>>,
    pending: HashMap<String, oneshot::Sender<Value>>,
    touched: HashMap<String, String>,
}

struct Pending {
    browser: Browser,
    id: String,
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.browser.inside.lock().unwrap().pending.remove(&self.id);
    }
}

struct Request<'a> {
    browser: &'a Browser,
    call: &'a ToolCall,
    cancel: &'a Cancellation,
    epoch: u64,
}

impl Browser {
    pub(super) fn new(runs: ActiveRuns) -> Self {
        Self {
            runs,
            inside: Arc::default(),
        }
    }

    pub(super) fn register(&self, registry: &mut ToolRegistry) -> Result<()> {
        let browser = self.clone();
        registry.register(pages::descriptor(), move |call, cancel| {
            let browser = browser.clone();
            Box::pin(async move { browser.invoke(call, cancel).await })
        })?;
        let browser = self.clone();
        registry.register_handles(
            "browser",
            move |call, cancel| {
                let browser = browser.clone();
                Box::pin(async move { browser.invoke(call, cancel).await })
            },
            |_| false,
        )
    }

    async fn invoke(&self, call: ToolCall, cancel: Cancellation) -> Result<Value> {
        let epoch = self.inside.lock().unwrap().epoch;
        ensure!(epoch != 0, "browser host is not connected");
        Request {
            browser: self,
            call: &call,
            cancel: &cancel,
            epoch,
        }
        .execute()
        .await
    }

    pub(super) async fn receive(&self, peer: &Peer, msg: &Value) -> Result<()> {
        ensure!(peer.pinned.is_none(), "browser requires main window");
        if msg["type"] == "browser:host:result" {
            let mut host = self.inside.lock().unwrap();
            if host.owner == peer.id {
                if let Some(send) = host.pending.remove(field(msg, "id")) {
                    let _ = send.send(msg["result"].clone());
                }
            }
            return Ok(());
        }
        let active = self
            .runs
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, r)| !r.ticket.is_empty() && !r.finalizing)
            .map(|(chat, run)| json!({"owner_chat_id":chat,"run_id":run.id}))
            .collect::<Vec<_>>();
        {
            let mut host = self.inside.lock().unwrap();
            if host.owner != peer.id {
                let mut nonce = [0u8; 8];
                getrandom::fill(&mut nonce)
                    .map_err(|_| anyhow::anyhow!("browser identity unavailable"))?;
                *host = Host {
                    owner: peer.id.clone(),
                    epoch: ((u64::from_le_bytes(nonce) >> 12) + 1),
                    out: Some(peer.out.clone()),
                    ..Host::default()
                };
            }
        }
        send(
            &peer.out,
            json!({"type":"browser:host:registered","request_id":msg["request_id"],
            "available":true,"active_runs":active}),
        )
        .await
    }

    pub(super) fn connected(&self) -> bool {
        self.inside
            .lock()
            .unwrap()
            .out
            .as_ref()
            .is_some_and(|out| !out.is_closed())
    }

    pub(super) fn disconnect(&self, peer: &str) {
        let mut host = self.inside.lock().unwrap();
        if host.owner == peer {
            *host = Host::default();
        }
    }

    pub(super) fn finish(&self, chat: &str, run: &str) {
        let mut host = self.inside.lock().unwrap();
        if host.touched.remove(run).as_deref() == Some(chat) {
            if let (Some(out), Ok(id)) = (&host.out, secret()) {
                if out
                    .try_send(json!({"type":"browser:host:command","id":id,"command":{
                    "action":"cleanup_run","owner_chat_id":chat,"run_id":run}}))
                    .is_err()
                {
                    eprintln!("[op] level=warn source=browser event=cleanup_unconfirmed");
                }
            }
        }
    }
}

impl Request<'_> {
    async fn command(&self, mut command: Value) -> Result<Value> {
        let id = secret()?;
        let modifying = !matches!(field(&command, "action"), "tabs" | "read" | "state");
        let chat = &self.call.chat_id;
        let run = &self.call.run_id;
        command["owner_chat_id"] = json!(chat);
        command["run_id"] = json!(run);
        let (tx, rx) = oneshot::channel();
        {
            let active = self.browser.runs.lock().unwrap();
            let turn = active
                .get(chat)
                .filter(|r| r.id == *run && !r.finalizing && !r.ticket.is_empty())
                .context("browser request requires an active chat turn")?;
            let mut host = self.browser.inside.lock().unwrap();
            ensure!(host.epoch == self.epoch, "browser connection changed");
            ensure!(
                !self.cancel.is_cancelled() && !*turn.cancel.borrow(),
                "browser request cancelled"
            );
            ensure!(host.pending.len() < 64, "browser host is busy");
            host.out
                .as_ref()
                .context("browser host unavailable")?
                .try_send(json!({"type":"browser:host:command","id":id,"command":command}))
                .map_err(|_| anyhow::anyhow!("browser command could not be sent"))?;
            host.touched.insert(run.clone(), chat.clone());
            host.pending.insert(id.clone(), tx);
        }
        let _pending = Pending {
            browser: self.browser.clone(),
            id,
        };
        let result = tokio::select! {
            value=rx=>value.ok(),
            _=self.cancel.cancelled()=>None,
            _=tokio::time::sleep(Duration::from_secs(35))=>None,
        }
        .filter(|result| {
            result["ok"] == true && self.browser.inside.lock().unwrap().epoch == self.epoch
        });
        result.ok_or_else(|| {
            if modifying {
                variant1_runtime::broker::unknown_effect(
                    "Browser command outcome unknown. Inspect the tab before retrying.",
                )
            } else {
                anyhow::anyhow!("Browser did not confirm the read. Check the connection and tab.")
            }
        })
    }
}
