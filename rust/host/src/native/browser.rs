mod capture;
mod controls;
mod downloads;
mod elements;
mod external;
mod journal;
mod managed_only;
mod manual;
mod pages;
mod preferences;
mod recovery;
mod settings;
mod trace;
pub(super) use capture::Images;

use super::{field, secret, send, ActiveRuns, Peer};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use variant1_runtime::bridge::Cancellation;
use variant1_runtime::broker::{ToolCall, ToolRegistry};

#[derive(Clone)]
pub(super) struct Browser {
    pub(in crate::native) journal: Arc<OnceLock<journal::Journal>>,
    profile: Arc<Path>,
    sessions: variant1_host::sessions::SessionStore,
    pub(super) external: external::External,
    pub(super) preferences: preferences::Preferences,
    runs: ActiveRuns,
    artifacts: Arc<variant1_runtime::artifacts::ArtifactStore>,
    inside: Arc<Mutex<Host>>,
}

#[derive(Default)]
struct Host {
    owner: String,
    managed_only: bool,
    epoch: u64,
    out: Option<mpsc::Sender<Value>>,
    pending: HashMap<String, oneshot::Sender<Value>>,
    recovery: bool,
    capture: Option<manual::Review>,
    trace: Option<trace::Grant>,
    controls: controls::Controls,
    viewed: String,
    choices: HashMap<String, recovery::Choice>,
    touched: HashMap<String, String>,
    observations: elements::Observations,
    pages: HashMap<String, Arc<tokio::sync::Mutex<pages::Cursor>>>,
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
    generation: u64,
    binding: Option<external::Binding>,
    selection: Value,
    controls: controls::Controls,
    downloads: Mutex<Vec<variant1_runtime::browser::BrowserDownload>>,
}

impl Browser {
    pub(super) fn new(
        runs: ActiveRuns,
        sessions: variant1_host::sessions::SessionStore,
        artifacts: Arc<variant1_runtime::artifacts::ArtifactStore>,
        profile: &Path,
        root: &Path,
        installed: bool,
        lookup: Option<variant1_runtime::browser::CredentialLookup>,
    ) -> Result<Self> {
        let mut runtime =
            variant1_runtime::browser::BrowserRuntime::open(root, profile, installed)?;
        if let Some(lookup) = lookup {
            runtime = runtime.with_credentials(lookup);
        }
        let journal = match journal::Journal::open(profile) {
            Ok(journal) => OnceLock::from(journal),
            Err(_) => {
                eprintln!("[op] level=warn source=browser event=journal_unavailable");
                OnceLock::new()
            }
        };
        Ok(Self {
            journal: Arc::new(journal),
            profile: profile.into(),
            sessions,
            external: external::External::new(runtime),
            preferences: preferences::Preferences::new(profile, installed)?,
            runs,
            artifacts,
            inside: Arc::default(),
        })
    }

    pub(super) async fn recover_journal(&self) {
        if self.journal.get().is_some() {
            return;
        }
        let profile = self.profile.clone();
        let opened = tokio::task::spawn_blocking(move || journal::Journal::open(&profile)).await;
        if let Ok(Ok(journal)) = opened {
            let _ = self.journal.set(journal);
        }
    }

    pub(super) async fn retire(&self, chat: &str) -> Result<()> {
        {
            let mut host = self.inside.lock().unwrap();
            host.pages.remove(chat);
            host.revoke_trace(chat, None);
            host.observations.forget_chat(chat);
        }
        self.external.release(chat).await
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
        ensure!(
            self.journal.get().is_some(),
            "Browser operation journal unavailable."
        );
        let epoch = self.inside.lock().unwrap().epoch;
        ensure!(epoch != 0, "browser host is not connected");
        self.require_selection(&call, &cancel, epoch).await?;
        let (snapshot, binding) = self.binding(&call.chat_id).await?;
        ensure!(
            (snapshot["selection"]["mode"] == "embedded" && self.managed_epoch().is_none())
                || binding
                    .as_ref()
                    .is_some_and(|grant| grant.permits(&call.owner["scope"])),
            preferences::STALE
        );
        use sha2::{Digest, Sha256};
        let stamp = Sha256::digest(serde_json::to_vec(&(
            epoch,
            &call.chat_id,
            &snapshot,
            binding.as_ref().map(|b| &b.nonce),
        ))?);
        let generation = (u64::from_le_bytes(stamp[..8].try_into()?) >> 12) + 1;
        let controls = if binding.is_some() {
            controls::Controls::external()
        } else {
            let host = self.inside.lock().unwrap();
            ensure!(host.epoch == epoch, "browser connection changed");
            host.controls.clone()
        };
        Request {
            selection: snapshot,
            downloads: Mutex::default(),
            controls,
            browser: self,
            call: &call,
            cancel: &cancel,
            epoch,
            generation,
            binding,
        }
        .execute()
        .await
    }

    pub(super) async fn receive(&self, peer: &Peer, msg: &Value) -> Result<()> {
        ensure!(peer.pinned.is_none(), "browser requires main window");
        if msg["type"] == "browser:host:result" {
            let mut host = self.inside.lock().unwrap();
            if host.owner == peer.id && !host.managed_only {
                if let Some(send) = host.pending.remove(field(msg, "id")) {
                    let _ = send.send(msg["result"].clone());
                }
            }
            return Ok(());
        }
        let managed = msg["type"] != "browser:host:register";
        if managed && !managed_only::registration(msg) {
            return send(&peer.out,json!({"type":"error","request_id":msg["request_id"],"error":"invalid_browser_capabilities"})).await;
        }
        let Some(controls) = controls::Controls::parse(msg.get("page_actions")) else {
            return send(&peer.out,json!({"type":"error","request_id":msg["request_id"],"error":"invalid_browser_capabilities"})).await;
        };
        let active = if managed {
            Vec::new()
        } else {
            self.runs
                .lock()
                .unwrap()
                .iter()
                .filter(|(_, r)| !r.ticket.is_empty() && !r.finalizing)
                .map(|(chat, run)| json!({"owner_chat_id":chat,"run_id":run.id}))
                .collect::<Vec<_>>()
        };
        let mut reply = json!({"type":"browser:host:registered","request_id":msg["request_id"],
            "available":true,"active_runs":active});
        if managed {
            reply["schema"] = managed_only::SCHEMA.into();
            reply["embedded"] = false.into();
        }
        if msg.get("page_actions").is_some() {
            reply["page_actions"] = controls.names();
        }
        {
            let mut host = self.inside.lock().unwrap();
            if host.epoch != 0
                && (host.managed_only || managed)
                && (host.owner != peer.id || host.managed_only != managed)
            {
                reply = json!({"type":"error","request_id":msg["request_id"],"error":"browser_capabilities_changed"});
            } else if host.owner != peer.id {
                let mut nonce = [0u8; 8];
                getrandom::fill(&mut nonce)
                    .map_err(|_| anyhow::anyhow!("browser identity unavailable"))?;
                *host = Host {
                    owner: peer.id.clone(),
                    managed_only: managed,
                    controls,
                    recovery: msg["selection_recovery"] == true,
                    viewed: peer.viewed.clone(),
                    epoch: ((u64::from_le_bytes(nonce) >> 12) + 1),
                    out: Some(peer.out.clone()),
                    ..Host::default()
                };
            } else if host.controls != controls {
                reply = json!({"type":"error","request_id":msg["request_id"],"error":"browser_capabilities_changed"});
            }
        }
        send(&peer.out, reply).await
    }

    pub(super) fn available(&self) -> bool {
        let managed_only = {
            let host = self.inside.lock().unwrap();
            if host.out.as_ref().is_none_or(|out| out.is_closed()) {
                return false;
            }
            host.managed_only
        };
        !managed_only || self.external.runtime.headless_available()
    }

    pub(super) fn disconnect(&self, peer: &str) -> Option<u64> {
        let mut host = self.inside.lock().unwrap();
        if host.owner == peer {
            let epoch = host.managed_only.then_some(host.epoch);
            *host = Host::default();
            return epoch;
        }
        None
    }

    pub(super) fn finish(&self, chat: &str, run: &str) {
        let mut host = self.inside.lock().unwrap();
        host.revoke_trace(chat, Some(run));
        if !host.managed_only && host.touched.remove(run).as_deref() == Some(chat) {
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

impl Browser {
    fn post(
        &self,
        chat: &str,
        run: &str,
        epoch: u64,
        mut command: Value,
        touch: bool,
        revision: Option<u64>,
    ) -> Result<(Pending, oneshot::Receiver<Value>)> {
        let id = secret()?;
        command["owner_chat_id"] = json!(chat);
        command["run_id"] = json!(run);
        let (tx, rx) = oneshot::channel();
        {
            let active = self.runs.lock().unwrap();
            let turn = active
                .get(chat)
                .filter(|r| r.id == run && !r.finalizing && !r.ticket.is_empty())
                .context("browser request requires an active chat turn")?;
            let mut host = self.inside.lock().unwrap();
            ensure!(
                host.epoch == epoch && !host.managed_only,
                "browser connection changed"
            );
            ensure!(
                host.controls.accepts(field(&command, "action")),
                "Unsupported page operation."
            );
            ensure!(!*turn.cancel.borrow(), "browser request cancelled");
            if elements::is_input(&command) {
                host.observations.authorize(chat, &command, revision)?;
            }
            ensure!(host.pending.len() < 64, "browser host is busy");
            host.out
                .as_ref()
                .context("browser host unavailable")?
                .try_send(json!({"type":"browser:host:command","id":id,"command":command}))
                .map_err(|_| anyhow::anyhow!("browser command could not be sent"))?;
            if touch {
                host.touched.insert(run.to_owned(), chat.to_owned());
            }
            host.pending.insert(id.clone(), tx);
        }
        Ok((
            Pending {
                browser: self.clone(),
                id,
            },
            rx,
        ))
    }

    pub(super) async fn tabs_for_input(&self, chat: &str, run: &str, scope: &Value) -> Value {
        if self.journal.get().is_none() {
            return Value::Null;
        }
        let Ok((preferences, grant)) = self.binding(chat).await else {
            return Value::Null;
        };
        if let Some(grant) = grant {
            if !grant.permits(scope)
                || grant
                    .managed_epoch
                    .is_some_and(|epoch| !self.input_owner(chat, run, epoch))
            {
                return Value::Null;
            }
            let command = json!({"action":"tabs","owner_chat_id":chat,"run_id":run});
            return self
                .external
                .runtime
                .execute_scoped(
                    command,
                    grant.selection,
                    scope.clone(),
                    Cancellation::default(),
                )
                .await
                .unwrap_or(Value::Null);
        }
        if preferences["selection"]["mode"] != "embedded" {
            return Value::Null;
        }
        let epoch = self.inside.lock().unwrap().epoch;
        self.embedded_input_tabs(chat, run, epoch).await
    }

    pub(super) fn mention_binding(&self, chat: &str, owner: &str) -> Result<(u64, Value)> {
        let selection = self.preferences.stored(chat)?;
        let host = self.inside.lock().unwrap();
        ensure!(
            self.journal.get().is_some()
                && selection["selection"]["mode"] == "embedded"
                && !host.managed_only
                && host.owner == owner
                && host.viewed == chat
                && host.epoch != 0
                && host.out.as_ref().is_some_and(|out| !out.is_closed()),
            "draft_mention_changed"
        );
        Ok((host.epoch, selection))
    }

    pub(super) async fn embedded_input_tabs(&self, chat: &str, run: &str, epoch: u64) -> Value {
        let Ok((_pending, rx)) = self.post(chat, run, epoch, json!({"action":"tabs"}), false, None)
        else {
            return Value::Null;
        };
        match tokio::time::timeout(Duration::from_secs(4), rx).await {
            Ok(Ok(result))
                if result["ok"] == true && self.inside.lock().unwrap().epoch == epoch =>
            {
                result
            }
            _ => Value::Null,
        }
    }
}

impl Request<'_> {
    async fn command(&self, command: Value) -> Result<Value> {
        let input = elements::is_input(&command);
        let modifying = !matches!(
            field(&command, "action"),
            "tabs" | "read" | "state" | "screenshot" | "wait"
        );
        ensure!(!self.cancel.is_cancelled(), "browser request cancelled");
        if let Some(grant) = &self.binding {
            return self.dispatch_external(command, grant, modifying).await;
        }
        let action = field(&command, "action").to_owned();
        let (_pending, rx) = self.browser.post(
            &self.call.chat_id,
            &self.call.run_id,
            self.epoch,
            command,
            true,
            self.element_handle()["revision"].as_u64(),
        )?;
        let result = tokio::select! {
            value=rx=>value.ok(),
            _=self.cancel.cancelled()=>None,
            _=tokio::time::sleep(Duration::from_secs(35))=>None,
        }
        .filter(|_| self.browser.inside.lock().unwrap().epoch == self.epoch);
        if input {
            if let Some(reason) = result
                .as_ref()
                .and_then(|value| elements::refusal(&action, value))
            {
                anyhow::bail!(reason);
            }
        }
        result.filter(|value| value["ok"] == true).ok_or_else(|| {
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
