use super::{actor, field, profiles, settings, transport::Driver, CredentialLookup};
use crate::bridge::Cancellation;
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::sync::{mpsc, oneshot, watch, OwnedSemaphorePermit, Semaphore};

#[derive(Clone)]
pub struct BrowserRuntime {
    config: Arc<Config>,
    registry: Arc<Mutex<Registry>>,
}

#[derive(Clone)]
pub(super) struct Config {
    pub app: PathBuf,
    pub profiles: PathBuf,
    pub db: PathBuf,
    pub installed: bool,
    pub local_only: bool,
    pub lookup: Option<CredentialLookup>,
}

#[derive(Default)]
struct Registry {
    closed: bool,
    slots: HashMap<String, Arc<Slot>>,
}

#[derive(Default)]
pub struct ToolReply {
    pub result: Value,
    pub downloads: Vec<super::BrowserDownload>,
    pub trace: Option<super::TraceArchive>,
}

impl From<Value> for ToolReply {
    fn from(result: Value) -> Self {
        Self {
            result,
            ..Self::default()
        }
    }
}

pub(super) struct Work {
    pub collect: bool,
    pub trace: Option<super::TraceControl>,
    pub command: Value,
    pub scope: Value,
    pub cancel: Cancellation,
    pub result: oneshot::Sender<Result<ToolReply>>,
    pub permit: OwnedSemaphorePermit,
}

struct Slot {
    send: mpsc::Sender<Work>,
    assignment: Value,
    gate: Arc<Semaphore>,
    stop: Cancellation,
    state: watch::Receiver<Value>,
    done: watch::Receiver<Option<bool>>,
}

impl Slot {
    async fn join(&self) -> Result<()> {
        let success = *self
            .done
            .clone()
            .wait_for(Option::is_some)
            .await
            .context("Browser owner exited without confirming cleanup.")?;
        ensure!(success == Some(true), "Browser cleanup is unconfirmed.");
        Ok(())
    }
}

pub(super) fn status(chat: &str, session: &str, state: &str) -> Value {
    let (message, actions) = match state {
        "login_required" => ("The page presents a login form.", json!([])),
        "connection_failed" => (
            "Browser session unavailable. Check the selected profile.",
            json!(["select_profile"]),
        ),
        _ => ("", json!([])),
    };
    let mut row = json!({"type":"browser:state","chat_id":chat,"state":state,"message":message,"actions":actions});
    if !session.is_empty() {
        row["browser_session_id"] = session.into()
    }
    row
}

fn configured(profile: &Path, variable: &str, name: &str, installed: bool) -> Result<PathBuf> {
    let result = if installed {
        None
    } else {
        std::env::var_os(variable)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    }
    .unwrap_or_else(|| profile.join("data/browser").join(name));
    ensure!(
        result.is_absolute()
            && result.file_name().is_some()
            && !result.components().any(|c| c == Component::ParentDir),
        "Invalid browser storage."
    );
    Ok(result)
}

pub(super) fn identifier(v: &str) -> bool {
    !v.is_empty() && v.trim() == v && !v.chars().any(char::is_control) && v.len() <= 512
}

impl BrowserRuntime {
    pub fn open(app_root: &Path, profile: &Path, installed: bool) -> Result<Self> {
        ensure!(
            app_root.is_absolute()
                && profile.is_absolute()
                && (!installed || !profile.starts_with(app_root)),
            "Invalid browser root."
        );
        let config = Config {
            app: app_root.to_owned(),
            installed,
            lookup: None,
            local_only: false,
            profiles: configured(
                profile,
                "VARIANT1_BROWSER_PROFILE_ROOT",
                "profiles",
                installed,
            )?,
            db: configured(
                profile,
                "VARIANT1_BROWSER_FABRIC_DB",
                "browser-fabric.sqlite3",
                installed,
            )?,
        };
        Ok(Self {
            config: Arc::new(config),
            registry: Arc::default(),
        })
    }

    pub fn loopback_only(mut self) -> Self {
        Arc::make_mut(&mut self.config).local_only = true;
        self
    }

    pub fn with_credentials(mut self, lookup: CredentialLookup) -> Self {
        Arc::make_mut(&mut self.config).lookup = Some(lookup);
        self
    }

    pub fn normalize(selection: &Value) -> Result<Value> {
        settings::normalize(selection)
    }
    pub fn catalog() -> Value {
        settings::catalog()
    }

    pub fn available_catalog(&self) -> Value {
        self.available_catalog_for("", &Value::Null)
    }

    pub fn headless_available(&self) -> bool {
        Driver::availability(&self.config.app, self.config.installed)
            .is_some_and(|(_, headless, _)| headless)
    }

    pub fn personal_copies(&self, chat: &str, scope: &Value) -> Result<Vec<Value>> {
        let cfg = &self.config;
        ensure!(identifier(chat), "Missing browser owner.");
        let Some((headed, headless, recorder)) = Driver::availability(&cfg.app, cfg.installed)
        else {
            return Ok(Vec::new());
        };
        let mut copies = super::legacy::copies(&cfg.db, &cfg.profiles, chat, scope)?;
        copies.retain(|copy| {
            (if copy["headed"] == false {
                headless
            } else {
                headed
            }) && (copy["record_sessions"] != true || recorder)
        });
        Ok(copies)
    }

    pub fn available_catalog_for(&self, chat: &str, selection: &Value) -> Value {
        let mut catalog = Self::catalog();
        let cfg = &self.config;
        let binaries = Driver::availability(&cfg.app, cfg.installed);
        let driver = binaries.is_some();
        let (headed, headless, ffmpeg) = binaries.unwrap_or_default();
        catalog["headed_available"] = headed.into();
        catalog["headless_available"] = headless.into();
        catalog["local_only"] = cfg.local_only.into();
        catalog["agent_evaluation"] = false.into();
        let local = headed || headless;
        let personal = local
            && identifier(chat)
            && selection["mode"] == "personal"
            && settings::normalize(selection).is_ok()
            && super::legacy::profile(&cfg.db, &cfg.profiles, chat, selection)
                .is_ok_and(|v| v.is_some());
        let allowed = |value: &Value| match value.as_str() {
            Some("embedded") => true,
            Some("cloud") => driver && !cfg.local_only && cfg.lookup.is_some(),
            Some("personal") => personal,
            Some("managed") => local,
            Some("cdp") => driver,
            _ => false,
        };
        catalog["modes"].as_array_mut().unwrap().retain(allowed);
        if !allowed(&json!("cloud")) {
            catalog["cloud_providers"] = json!([]);
        }
        catalog["fields"].as_array_mut().unwrap().retain_mut(|row| {
            if !ffmpeg && row["key"] == "record_sessions" {
                return false;
            }
            let modes = row["modes"].as_array_mut().unwrap();
            modes.retain(allowed);
            !modes.is_empty()
        });
        catalog
    }

    pub fn recordings(&self, chat: &str) -> Result<Vec<Value>> {
        ensure!(identifier(chat), "Missing browser owner.");
        profiles::recordings(&self.config, chat)
    }

    pub fn with_idle_cloud_providers<T>(
        &self,
        read: impl FnOnce(&[&'static str]) -> Result<T>,
    ) -> Result<T> {
        let mut idle = profiles::keys::idle(&self.config.profiles)?;
        let table = self
            .registry
            .lock()
            .ok()
            .context("Browser owner unavailable.")?;
        ensure!(!table.closed, "Browser owner unavailable.");
        for slot in table.slots.values() {
            if slot.assignment["mode"] == "cloud" {
                idle.retain(|name| slot.assignment["cloud_provider"] != *name);
            }
        }
        read(&idle)
    }

    fn lock(&self) -> MutexGuard<'_, Registry> {
        self.registry.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub async fn state(&self, chat: &str, selection: &Value) -> Result<Value> {
        ensure!(identifier(chat), "Missing browser owner.");
        let selection = Self::normalize(selection)?;
        let table = self.lock();
        Ok(match table.slots.get(chat) {
            Some(slot) if slot.assignment == selection => slot.state.borrow().clone(),
            Some(_) => status(chat, "", "connection_failed"),
            None => status(chat, "", "idle"),
        })
    }

    fn spawn(&self, chat: &str, selection: Value) -> Result<Arc<Slot>> {
        let (send, recv) = mpsc::channel(1);
        let stop = Cancellation::default();
        let session = profiles::session_id()?;
        let (publish, state) = watch::channel(status(chat, &session, "connecting"));
        let (complete, done) = watch::channel(None);
        let worker = actor::Owner {
            config: self.config.clone(),
            chat: chat.to_owned(),
            session,
            selection: selection.clone(),
            stop: stop.clone(),
            publish,
            recv,
        };
        tokio::spawn(async move {
            let good = worker.run().await;
            complete.send_replace(Some(good));
        });
        Ok(Arc::new(Slot {
            send,
            assignment: selection,
            stop,
            gate: Arc::new(Semaphore::new(1)),
            state,
            done,
        }))
    }

    pub async fn execute(
        &self,
        command: Value,
        selection: Value,
        cancel: Cancellation,
    ) -> Result<Value> {
        let scope = json!({"chat_id":command["owner_chat_id"]});
        self.execute_scoped(command, selection, scope, cancel).await
    }

    pub async fn execute_scoped(
        &self,
        command: Value,
        selection: Value,
        scope: Value,
        cancel: Cancellation,
    ) -> Result<Value> {
        Ok(self
            .dispatch(command, selection, scope, cancel, false, None)
            .await?
            .result)
    }

    pub async fn execute_tool(
        &self,
        command: Value,
        selection: Value,
        scope: Value,
        cancel: Cancellation,
    ) -> Result<ToolReply> {
        self.dispatch(command, selection, scope, cancel, true, None)
            .await
    }

    pub async fn trace(
        &self,
        run: &str,
        control: super::TraceControl,
        selection: Value,
        scope: Value,
        cancel: Cancellation,
    ) -> Result<Option<super::TraceArchive>> {
        control.validate()?;
        let command =
            json!({"action":control.action(),"run_id":run,"owner_chat_id":scope["chat_id"]});
        let reply = self
            .dispatch(command, selection, scope, cancel, true, Some(control))
            .await?;
        ensure!(
            reply.result["ok"] == true,
            "Managed trace did not complete."
        );
        Ok(reply.trace)
    }

    async fn dispatch(
        &self,
        command: Value,
        selection: Value,
        scope: Value,
        cancel: Cancellation,
        collect: bool,
        trace: Option<super::TraceControl>,
    ) -> Result<ToolReply> {
        let chat = field(&command, "owner_chat_id");
        let scope = crate::execution_store::normalize_scope(&scope)?;
        ensure!(
            scope["chat_id"] == chat && chat != "@default",
            "Invalid browser scope."
        );
        let action = field(&command, "action");
        ensure!(
            identifier(chat) && identifier(field(&command, "run_id")),
            "Missing browser owner."
        );
        let selection = Self::normalize(&selection)?;
        if let Some(control) = &trace {
            ensure!(
                collect && action == control.action() && selection["mode"] == "managed",
                "Tracing requires a managed browser."
            );
        } else {
            actor::validate(&command)?;
        }
        ensure!(
            !matches!(action, "inspect_tabs" | "inspect_tab" | "preview_tab")
                || selection["mode"] == "managed",
            "Preview requires a managed browser."
        );
        ensure!(
            action != "set_viewport" || selection["mode"] == "managed",
            "Resizing requires a managed page."
        );
        ensure!(
            action != "hover" || selection["mode"] == "managed",
            "Hover requires a managed page."
        );
        ensure!(
            command.get("include_html").is_none() || selection["mode"] == "managed",
            "Sanitized HTML requires a managed browser."
        );
        if self.config.local_only {
            ensure!(selection["mode"] != "cloud", "Cloud browsers are disabled.");
            if let Some(url) = command["url"].as_str() {
                ensure!(super::loopback(url), "Only local pages are allowed.");
            }
        }
        if let Some(url) = command["url"].as_str() {
            ensure!(
                settings::permitted(url, selection["allow_private_urls"] != false).await,
                "URL unavailable under browser policy."
            );
        }
        ensure!(!cancel.is_cancelled(), "Browser command cancelled.");
        let (send, permit) = {
            let mut table = self.lock();
            ensure!(!table.closed, "Browser runtime has shut down.");
            if !table.slots.contains_key(chat) {
                if matches!(action, "cleanup_run" | "tabs" | "inspect_tabs") {
                    return Ok(json!({"ok":true,"tabs":[]}).into());
                }
                ensure!(action == "new_page", "Stale browser reference.");
                ensure!(table.slots.len() < 64, "Browser session limit reached.");
                table
                    .slots
                    .insert(chat.into(), self.spawn(chat, selection.clone())?);
            }
            let slot = table.slots.get(chat).unwrap();
            ensure!(
                slot.assignment == selection && !slot.stop.is_cancelled(),
                "Release the current browser before changing its selection."
            );
            ensure!(
                slot.done.borrow().is_none(),
                "Browser owner exited. Release it before reconnecting."
            );
            let permit = slot
                .gate
                .clone()
                .try_acquire_owned()
                .context("Browser command already pending.")?;
            (slot.send.clone(), permit)
        };
        let (result, rx) = oneshot::channel();
        ensure!(
            send.try_send(Work {
                trace,
                collect,
                scope,
                command,
                cancel,
                result,
                permit
            })
            .is_ok(),
            "Browser owner unavailable."
        );
        rx.await.context("Browser delivery unconfirmed.")?
    }

    pub async fn release(&self, chat: &str) -> Result<()> {
        let slot = self.lock().slots.get(chat).cloned();
        if let Some(slot) = slot {
            slot.stop.cancel();
            let closed = slot.join().await;
            self.lock()
                .slots
                .retain(|_, other| !Arc::ptr_eq(other, &slot));
            closed?;
        }
        Ok(())
    }

    pub async fn shutdown(&self) -> Result<()> {
        let slots = {
            let mut table = self.lock();
            table.closed = true;
            table.slots.values().cloned().collect::<Vec<_>>()
        };
        for slot in &slots {
            slot.stop.cancel();
        }
        let mut ok = true;
        for slot in slots {
            ok &= slot.join().await.is_ok();
        }
        ensure!(ok, "One or more browser sessions did not confirm cleanup.");
        self.lock().slots.clear();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn failed_release_retires_only_the_finished_owner() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let runtime =
            BrowserRuntime::open(&tmp.path().join("app"), &tmp.path().join("profile"), true)?;
        let slot = || {
            let (complete, done) = watch::channel(None);
            let slot = Arc::new(Slot {
                send: mpsc::channel(1).0,
                assignment: json!({"mode":"managed"}),
                gate: Arc::new(Semaphore::new(1)),
                stop: Cancellation::default(),
                state: watch::channel(Value::Null).1,
                done,
            });
            (slot, complete)
        };
        let (old, finish) = slot();
        runtime.lock().slots.insert("chat".into(), old.clone());
        let release = runtime.release("chat");
        tokio::pin!(release);
        tokio::select! {
            _ = old.stop.cancelled() => (),
            _ = &mut release => panic!("Release completed before cleanup."),
        }
        let (new, fail) = slot();
        runtime.lock().slots.insert("chat".into(), new.clone());
        finish.send_replace(Some(false));
        assert!(release.await.is_err());
        assert!(Arc::ptr_eq(&runtime.lock().slots["chat"], &new));
        assert!(!new.stop.is_cancelled());
        fail.send_replace(Some(false));
        assert!(runtime.release("chat").await.is_err());
        assert!(runtime.lock().slots.is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn html_rejected_before_unsupported_session_or_profile_work() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let profile = tmp.path().join("profile");
        let runtime =
            BrowserRuntime::open(&tmp.path().join("app"), &profile, true)?.loopback_only();
        for selection in [
            json!({"mode":"personal","browser_id":"browser","profile_id":"profile"}),
            json!({"mode":"cdp","cdp_url":"http://127.0.0.1:8623"}),
            json!({"mode":"cloud","cloud_provider":"browser-use"}),
        ] {
            let cmd = json!({"action":"read","tab_id":"tab","owner_chat_id":"chat","run_id":"run","include_html":true});
            let err = runtime
                .execute(cmd, selection, Cancellation::default())
                .await
                .unwrap_err();
            assert_eq!(
                err.to_string(),
                "Sanitized HTML requires a managed browser."
            );
        }
        assert!(runtime.lock().slots.is_empty());
        assert!(!profile.exists());
        Ok(())
    }
}
