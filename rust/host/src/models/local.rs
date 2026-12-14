mod count;
mod hub;
mod installation;
mod library;
mod options;
mod prewarm;
pub use prewarm::LocalPrewarm;
mod server;

use super::ChatProfile;
use anyhow::{ensure, Context, Result};
use library::{key, Library, Selection};
use options::Options;
use serde_json::{json, Value};
use server::Server;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::sync::{watch, Mutex as AsyncMutex, OwnedSemaphorePermit, Semaphore};
use variant1_runtime::bridge::Cancellation;

#[derive(Default)]
struct State {
    selected: Selection,
    live: Option<Arc<Server>>,
    owner: Option<u64>,
    sequence: u64,
    switching: Option<String>,
}

struct Inner {
    options: Mutex<Option<Arc<Options>>>,
    library: Library,
    downloads: Arc<hub::Downloads>,
    state: Mutex<State>,
    slot: Arc<Semaphore>,
    lifecycle: AsyncMutex<()>,
    probe: Arc<AsyncMutex<()>>,
    shutdown: watch::Sender<bool>,
    warming: watch::Sender<(u64, bool)>,
}

#[derive(Clone)]
pub struct LocalEngine(Arc<Inner>);

pub struct LocalLease {
    pub profile: ChatProfile,
    _permit: OwnedSemaphorePermit,
    engine: LocalEngine,
    server: Arc<Server>,
}

impl LocalLease {
    pub fn borrowed_transport(&self) -> Option<&reqwest::Client> {
        self.server.borrowed.as_ref().map(|_| &self.server.client)
    }

    pub fn borrowed_client(&self) -> Option<super::ChatClient> {
        self.borrowed_transport()
            .cloned()
            .map(super::ChatClient::borrowed)
    }
}

#[derive(Clone)]
pub struct LocalInstance {
    engine: std::sync::Weak<Inner>,
    owner: u64,
}

pub struct LocalEviction {
    engine: LocalEngine,
    server: Option<std::sync::Weak<Server>>,
    sequence: u64,
}

impl LocalEviction {
    pub async fn eject(
        self,
        recipe: Option<&LocalInstance>,
        expected: Option<&str>,
    ) -> Result<Value> {
        self.validate(recipe, expected)?;
        let engine = &self.engine;
        engine.invalidate_prewarm();
        let _permit = engine.0.slot.clone().acquire_owned().await?;
        let _transition = engine.0.lifecycle.lock().await;
        self.validate(recipe, expected)?;
        engine.stop().await?;
        Ok(json!({"status":"ejected","model":engine.current()}))
    }

    fn validate(&self, recipe: Option<&LocalInstance>, expected: Option<&str>) -> Result<()> {
        let engine = &self.engine;
        let state = engine.state();
        let same = match (&self.server, &state.live) {
            (None, None) => true,
            (Some(original), Some(live)) => original.ptr_eq(&Arc::downgrade(live)),
            _ => false,
        };
        ensure!(
            same && state.sequence == self.sequence && state.switching.is_none(),
            "local model changed"
        );
        if let Some(instance) = recipe {
            ensure!(
                instance.engine.ptr_eq(&Arc::downgrade(&engine.0))
                    && state.owner == Some(instance.owner)
                    && state.live.as_ref().is_some_and(|server| server.alive()),
                "recipe changed"
            );
        }
        if let Some(expected) = expected {
            ensure!(
                state
                    .live
                    .as_ref()
                    .filter(|s| s.alive())
                    .and_then(|s| s.instance_id())
                    .as_deref()
                    == Some(expected),
                "process changed"
            );
        }
        Ok(())
    }
}

impl LocalInstance {
    pub fn unexpected_exit(&self) -> Option<std::time::Instant> {
        let inner = self.engine.upgrade()?;
        let state = inner.state.lock().ok()?;
        state
            .live
            .as_ref()
            .filter(|_| state.owner == Some(self.owner))?
            .exited_at()
    }

    pub fn status(&self) -> Option<Value> {
        let inner = self.engine.upgrade()?;
        let state = inner.state.lock().ok()?;
        state
            .live
            .as_ref()
            .filter(|_| state.owner == Some(self.owner))
            .filter(|server| server.alive())
            .map(|server| {
                let mut status = server.status.clone();
                if state.selected.stamps().is_err() {
                    status["ready"] = false.into();
                }
                status["base_url"] = server.base.clone().into();
                status["instance_id"] = server.instance_id().into();
                status["started_at"] = server.started_at.into();
                status
            })
    }
}

struct Pending(LocalEngine, u64);

enum SelectionGuard {
    Any,
    Restart(String),
    Activate { model: String, instance: String },
}

impl SelectionGuard {
    fn validate(&self, state: &State, options: &Options, requested: &Selection) -> Result<()> {
        let live = state.live.as_ref().filter(|server| server.alive());
        match self {
            Self::Any => {}
            Self::Activate { model, instance } => {
                ensure!(
                    options.managed
                        && state.selected.visible().path == *model
                        && live
                            .and_then(|server| server.instance_id())
                            .unwrap_or_default()
                            == *instance,
                    "local selection changed"
                );
            }
            Self::Restart(id) => {
                let server = live.context("recipe no longer active")?;
                ensure!(
                    server.instance_id().as_ref() == Some(id)
                        && &state.selected == requested
                        && requested.stamps()? == server.stamps,
                    "recipe changed before restart"
                );
            }
        }
        Ok(())
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        let mut state = self.0.state();
        if state.sequence == self.1 {
            state.switching = None;
        }
    }
}

impl LocalEngine {
    pub fn new(settings: &Value, app_root: &Path, data_dir: &Path) -> Result<Self> {
        let options = Options::parse(settings, &app_root.canonicalize()?)?;
        Self::build(settings, data_dir, Some(options))
    }

    pub fn unavailable(data_dir: &Path) -> Result<Self> {
        Self::build(&Value::Null, data_dir, None)
    }

    fn build(settings: &Value, data_dir: &Path, options: Option<Options>) -> Result<Self> {
        let library = Library::new(settings, data_dir)?;
        let downloads = Arc::new(hub::Downloads::new(
            library.root.parent().unwrap().to_owned(),
        ));
        let local = &settings["local"];
        let model = local["model"].as_str().unwrap_or_default().trim();
        let projector = local["mmproj"].as_str().unwrap_or_default().trim();
        let selected = library.configured(model, projector).unwrap_or_default();
        Ok(Self(Arc::new(Inner {
            options: Mutex::new(options.map(Arc::new)),
            downloads,
            library,
            state: Mutex::new(State {
                selected,
                ..State::default()
            }),
            slot: Arc::new(Semaphore::new(1)),
            lifecycle: AsyncMutex::new(()),
            probe: Arc::default(),
            shutdown: watch::channel(false).0,
            warming: watch::channel((0, local["prewarm"] == true)).0,
        })))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap()
    }

    fn options(&self) -> Result<Arc<Options>> {
        ensure!(!self.0.slot.is_closed(), "local engine closed");
        self.0
            .options
            .lock()
            .unwrap()
            .clone()
            .context("local llama.cpp unavailable")
    }

    pub fn current(&self) -> String {
        self.state().selected.visible().path
    }

    fn available(&self) -> bool {
        self.options().is_ok_and(|options| {
            !options.managed
                || options.executable().is_ok()
                || self.state().live.as_ref().is_some_and(|s| s.alive())
        })
    }

    pub fn default_model(&self) -> String {
        if self.available() {
            self.current()
        } else {
            String::new()
        }
    }

    fn checked(&self, model: &str) -> Option<Selection> {
        let selected = self.state().selected.clone();
        (self.available() && self.0.library.matches(&selected, model)).then_some(selected)
    }

    pub fn profile_for(&self, model: &str) -> Option<ChatProfile> {
        let selected = self.checked(model)?;
        let options = self.options().ok()?;
        let state = self.state();
        if selected != state.selected {
            return None;
        }
        let base = state
            .live
            .as_ref()
            .filter(|s| s.alive())
            .map(|s| s.base.clone())
            .unwrap_or_else(|| format!("http://{}", options.address));
        ChatProfile::local(&base, "", Some(options.budget)).ok()
    }

    fn projection(
        profile: &ChatProfile,
        selection: &Selection,
        options: &Options,
    ) -> Option<Value> {
        let mut route = profile.projection_route("local", "");
        if options.managed {
            let identity = format!(
                "managed-llama/{}/{}",
                options.address,
                selection.fingerprint().ok()?
            );
            route["wire_identity"] = crate::sessions::SessionStore::wire_identity(
                profile.api_style(),
                profile.adapter(),
                &identity,
                "",
                profile.wire_transport(),
            )
            .into();
        }
        route["model"] = selection.path.as_str().into();
        Some(route)
    }

    pub fn projection_route(&self, model: &str) -> Option<Value> {
        let selection = self.checked(model)?;
        let options = self.options().ok()?;
        let profile = self.profile_for(&selection.path)?;
        let route = Self::projection(&profile, &selection, &options)?;
        (self.state().selected == selection).then_some(route)
    }

    pub fn prospective_projection(&self, model: &str) -> Option<(Value, u64)> {
        if model.is_empty() || !self.available() {
            return None;
        }
        let options = self.options().ok()?;
        let configured = u64::try_from(options.context)
            .ok()
            .filter(|n| *n > 0)
            .unwrap_or(8192);
        if let Some(route) = self.projection_route(model) {
            let status = self.status();
            if status["model"] != route["model"] || status["switching"] == true {
                return None;
            }
            let limit = status["effective_context"]
                .as_u64()
                .filter(|n| *n > 0 && status["ready"] == true)
                .unwrap_or(configured);
            return Some((route, limit));
        }
        if !options.managed || self.state().switching.is_some() {
            return None;
        }
        let selection = self.0.library.find(model).ok()?.selection;
        let profile = ChatProfile::local(
            &format!("http://{}", options.address),
            "",
            Some(options.budget),
        )
        .ok()?;
        Some((
            Self::projection(&profile, &selection, &options)?,
            configured,
        ))
    }

    pub fn status(&self) -> Value {
        let state = self.state();
        let mut status = state
            .live
            .as_ref()
            .filter(|server| server.alive())
            .map(|server| {
                let mut status = server.status.clone();
                status["instance_id"] = server.instance_id().into();
                status
            })
            .or_else(|| self.options().ok().map(|o| o.status()))
            .unwrap_or_else(|| json!({"ready":false,"pid":null,"managed":false}));
        let selected = state.selected.visible();
        if selected.path.is_empty() {
            status["ready"] = false.into();
        }
        status["model"] = selected.path.into();
        status["mmproj"] = selected.projector.into();
        status["switching"] = state.switching.is_some().into();
        status
    }

    pub fn models(&self) -> Result<Value> {
        let rows: Vec<_> = self
            .0
            .library
            .scan()?
            .iter()
            .map(|entry| entry.row())
            .collect();
        let state = self.state();
        let selected = state.selected.visible();
        let current = state.switching.as_ref().unwrap_or(&selected.path);
        let path = rows
            .iter()
            .find(|row| row["path"] == *current)
            .and_then(|row| row["path"].as_str())
            .unwrap_or_default();
        Ok(
            json!({"type":"models","items":rows,"folder":self.0.library.root,"current":path,
             "current_name":Path::new(path).file_name().and_then(|v|v.to_str()).unwrap_or_default(),
             "switching":state.switching.is_some()}),
        )
    }

    pub fn installed(&self) -> Result<Vec<Value>> {
        self.inventory(false)
    }

    fn inventory(&self, reviewed: bool) -> Result<Vec<Value>> {
        let status = self.status();
        let active = if status["ready"] == true {
            status["model"].as_str().unwrap_or_default()
        } else {
            ""
        };
        Ok(self
            .0
            .library
            .scan()?
            .iter()
            .map(|entry| {
                let mut row = entry.installed(active);
                if reviewed {
                    row["file_identity"] = entry.selection.fingerprint().ok().into();
                }
                row
            })
            .collect())
    }

    pub fn target(&self, path: &str) -> Option<Value> {
        if !self.available() {
            return None;
        }
        let row = self.0.library.find(path).ok()?;
        if !self.options().ok()?.managed && row.selection != self.state().selected {
            return None;
        }
        let status = self.status();
        let active = if status["ready"] == true {
            status["model"].as_str().unwrap_or_default()
        } else {
            ""
        };
        Some(row.installed(active))
    }

    pub fn file_identity(&self, path: &str) -> Result<String> {
        self.0.library.find(path)?.selection.fingerprint()
    }

    pub fn provider(&self, current: &str) -> Option<Value> {
        let options = self.options().ok()?;
        let loaded = self.current();
        let available = self.available();
        let mut rows = Vec::new();
        let mut vision = false;
        for item in self.0.library.scan().ok()? {
            if !self.0.library.allowed(&item.selection)
                || (!options.managed && item.selection.path != loaded)
            {
                continue;
            }
            let camera = !item.selection.projector.is_empty();
            vision |= camera;
            let row = item.row();
            let mut amount = item.size as f64;
            let mut unit = "B";
            for next in ["KB", "MB", "GB", "TB"] {
                if amount < 1024.0 {
                    break;
                }
                amount /= 1024.0;
                unit = next;
            }
            let digits = usize::from(unit != "B" && unit != "KB");
            let detail = if item.size == 0 {
                String::new()
            } else {
                format!("{amount:.digits$} {unit}")
            };
            rows.push(
                json!({"id":row["path"],"label":row["name"],"detail":detail,"vision":camera,
                "selectable":available,"reasoning_efforts":[]}),
            );
        }
        if rows.is_empty() {
            return None;
        }
        if let Some(pos) = rows.iter().position(|r| r["id"] == current) {
            rows[..=pos].rotate_right(1)
        }
        Some(
            json!({"id":"local","mode":"local","name":"Local","configured":available,
            "description":"Models supplied in the VARIANT-1 local model folder.",
            "models":rows,"supports_reasoning":false,"supports_vision":vision,"discovery":"inventory","warning":""}),
        )
    }

    async fn start(&self, selected: &Selection) -> Result<Arc<Server>> {
        let options = self.options()?;
        self.start_with(&options, selected).await
    }

    async fn start_with(&self, options: &Options, selected: &Selection) -> Result<Arc<Server>> {
        let probe = self.0.probe.clone().lock_owned().await;
        let mut closed = self.0.shutdown.subscribe();
        ensure!(!*closed.borrow(), "local engine closed");
        tokio::select! {
            biased;
            _=closed.changed()=>anyhow::bail!("local engine closed"),
            result=Server::start(options,selected,probe)=>result.map(Arc::new),
        }
    }

    async fn stop(&self) -> Result<()> {
        let current = {
            let mut state = self.state();
            state.owner = None;
            state.live.take()
        };
        if let Some(server) = current {
            server.stop().await?;
        }
        Ok(())
    }

    pub async fn acquire(&self, model: &str) -> Result<LocalLease> {
        let permit = self.0.slot.clone().acquire_owned().await?;
        let _transition = self.0.lifecycle.lock().await;
        let changed = {
            let state = self.state();
            state.live.is_some() && state.selected.stamps().is_err()
        };
        if changed {
            self.stop().await?;
            anyhow::bail!("loaded model files changed");
        }
        let selected = self
            .checked(model)
            .context("requested local model is not selected")?;
        let existing = self.state().live.clone();
        let running = match existing {
            Some(server) if server.borrowed.is_some() || server.alive() => {
                if let Err(error) = server.verify(&selected).await {
                    if let Some(pin) = &server.borrowed {
                        pin.revoke();
                    } else {
                        self.stop().await?;
                    }
                    return Err(error);
                }
                server
            }
            _ => {
                self.stop().await?;
                let launched = self.start(&selected).await?;
                self.state().live = Some(launched.clone());
                launched
            }
        };
        let profile = ChatProfile::local(&running.base, "", Some(self.options()?.budget))
            .map_err(|_| anyhow::anyhow!("local endpoint unavailable"))?;
        Ok(LocalLease {
            profile,
            _permit: permit,
            engine: self.clone(),
            server: running,
        })
    }

    pub async fn select(
        &self,
        path: &str,
        mmproj: &str,
        commit: impl FnOnce(&str, &str) -> Result<()> + Send + 'static,
    ) -> Result<()> {
        self.select_cancellable(path, mmproj, None, None, Cancellation::default(), commit)
            .await
            .map(drop)
    }

    pub async fn select_cancellable(
        &self,
        path: &str,
        mmproj: &str,
        expected_instance: Option<String>,
        expected_files: Option<&str>,
        cancel: Cancellation,
        commit: impl FnOnce(&str, &str) -> Result<()> + Send + 'static,
    ) -> Result<LocalInstance> {
        let guard = expected_instance.map_or(SelectionGuard::Any, SelectionGuard::Restart);
        self.select_checked(
            path,
            mmproj,
            guard,
            expected_files,
            cancel,
            move |model, projector, _| commit(model, projector),
        )
        .await
    }

    pub async fn activate(
        &self,
        path: &str,
        mmproj: &str,
        review: &Value,
        commit: impl FnOnce(&str, &str) -> Result<()> + Send + 'static,
    ) -> Result<()> {
        self.activate_checked(
            path,
            mmproj,
            review,
            Cancellation::default(),
            move |model, projector, _| commit(model, projector),
        )
        .await
    }

    pub async fn activate_checked(
        &self,
        path: &str,
        mmproj: &str,
        review: &Value,
        cancel: Cancellation,
        commit: impl FnOnce(&str, &str, &Value) -> Result<()> + Send + 'static,
    ) -> Result<()> {
        let field = |key: &str| review[key].as_str().context("incomplete model review");
        let guard = SelectionGuard::Activate {
            model: field("expected_current_model")?.to_owned(),
            instance: field("expected_instance")?.to_owned(),
        };
        self.select_checked(
            path,
            mmproj,
            guard,
            Some(field("expected_file_identity")?),
            cancel,
            commit,
        )
        .await
        .map(drop)
    }

    async fn select_checked(
        &self,
        path: &str,
        mmproj: &str,
        guard: SelectionGuard,
        expected_files: Option<&str>,
        cancel: Cancellation,
        commit: impl FnOnce(&str, &str, &Value) -> Result<()> + Send + 'static,
    ) -> Result<LocalInstance> {
        ensure!(!cancel.is_cancelled(), "model launch cancelled");
        let requested = self.0.library.find(path)?.selection;
        if let Some(files) = expected_files {
            ensure!(
                requested.fingerprint()? == files,
                "model changed before launch"
            );
        }
        ensure!(
            mmproj.is_empty() || key(&requested.projector) == key(mmproj),
            "invalid projector"
        );
        let pending = {
            let mut state = self.state();
            if matches!(guard, SelectionGuard::Activate { .. }) {
                ensure!(state.switching.is_none(), "model selection in progress");
            }
            guard.validate(&state, self.options()?.as_ref(), &requested)?;
            state.sequence += 1;
            state.switching = Some(requested.path.clone());
            Pending(self.clone(), state.sequence)
        };
        self.invalidate_prewarm();
        let permit = tokio::select! {
            biased;
            _=cancel.cancelled()=>anyhow::bail!("model launch cancelled"),
            slot=self.0.slot.clone().acquire_owned()=>slot?,
        };
        let engine = self.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let _transition = engine.0.lifecycle.lock().await;
            let options = engine.options()?;
            let (previous, rollback) = {
                let state = engine.state();
                ensure!(state.sequence == pending.1, "model selection superseded");
                guard.validate(&state, &options, &requested)?;
                let live = state.live.as_ref().filter(|server| server.alive());
                (
                    state.selected.clone(),
                    live.map(|server| (state.owner, server.stamps.clone())),
                )
            };
            ensure!(
                options.managed || previous == requested,
                "cannot change a borrowed model"
            );
            ensure!(
                engine.0.library.find(&requested.path)?.selection == requested,
                "model changed"
            );
            if options.managed {
                options.executable()?;
            }
            ensure!(!cancel.is_cancelled(), "model launch cancelled");
            engine.stop().await?;
            let next = async {
                let live = tokio::select! {
                    biased;
                    _=cancel.cancelled()=>anyhow::bail!("model launch cancelled"),
                    result=engine.start(&requested)=>result?,
                };
                engine.options()?;
                requested.stamps()?;
                let selected = requested.clone();
                let status = live.status.clone();
                tokio::task::spawn_blocking(move || {
                    ensure!(!cancel.is_cancelled(), "model launch cancelled");
                    selected.stamps()?;
                    commit(&selected.path, &selected.projector, &status)
                })
                .await??;
                Ok::<_, anyhow::Error>(live)
            }
            .await;
            let result = match next {
                Ok(server) => {
                    let instance = LocalInstance {
                        engine: Arc::downgrade(&engine.0),
                        owner: pending.1,
                    };
                    let mut state = engine.state();
                    state.selected = requested;
                    state.owner = Some(instance.owner);
                    state.live = Some(server);
                    Ok(instance)
                }
                Err(error) => {
                    if let Some((owner, stamps)) = rollback.filter(|_| engine.options().is_ok()) {
                        ensure!(
                            previous.stamps()? == stamps,
                            "previous model changed during switch"
                        );
                        let restored = engine
                            .start(&previous)
                            .await
                            .context("previous local model could not be restored")?;
                        ensure!(
                            restored.stamps == stamps,
                            "previous model changed during recovery"
                        );
                        let mut state = engine.state();
                        state.owner = owner;
                        state.live = Some(restored);
                    }
                    Err(error)
                }
            };
            drop(pending);
            result
        })
        .await?
    }

    pub async fn eject(&self) -> Result<Value> {
        self.eviction_target()?.eject(None, None).await
    }

    pub fn eviction_target(&self) -> Result<LocalEviction> {
        let state = self.state();
        ensure!(state.switching.is_none(), "model selection in progress");
        Ok(LocalEviction {
            engine: self.clone(),
            server: state.live.as_ref().map(Arc::downgrade),
            sequence: state.sequence,
        })
    }

    pub async fn shutdown(&self) -> Result<()> {
        self.0.slot.close();
        self.0.shutdown.send_replace(true);
        let downloads = self.0.downloads.shutdown().await;
        let _transition = self.0.lifecycle.lock().await;
        let _probe = self.0.probe.lock().await;
        self.stop().await?;
        downloads
    }
}
