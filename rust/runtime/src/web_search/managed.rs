use crate::bridge::Cancellation;
use anyhow::{bail, ensure, Context, Result};
use reqwest::Url;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

mod cleanup;
mod config;
mod control;
mod lifecycle;
mod profile;
mod runtime;
#[cfg(all(test, unix))]
mod tests;

pub use cleanup::cleanup_after_exit;
use config::Config;
pub use control::Control;
use profile::{Key, Lease, Profile};
use runtime::Runtime;

const CANCELLED: &str = "SearXNG operation cancelled.";
const CLOSED: &str = "The SearXNG manager is shutting down.";
const BUSY: &str = "Stop the managed SearXNG server before changing its configuration.";

impl Config {
    fn can_autostart(&self) -> bool {
        self.selected && self.managed && self.autostart && self.local.is_some()
    }
}

pub fn startup_options(web_search: &Value) -> Result<(bool, bool)> {
    let cfg = Config::parse(web_search)?;
    Ok((cfg.managed, cfg.can_autostart()))
}

pub fn normalized_config(web_search: &Value) -> Result<Value> {
    let cfg = Config::parse(web_search)?;
    let mut normalized = web_search.clone();
    if cfg.local.is_some() && (cfg.selected || web_search["searxng"].is_object()) {
        normalized["searxng"]["base_url"] = cfg.base().into();
    }
    Ok(normalized)
}

#[derive(Clone)]
pub struct ManagedSearxng(Arc<Inner>);

struct Inner {
    profile: Profile,
    runtimes: Vec<Runtime>,
    state: Mutex<State>,
    gate: Arc<tokio::sync::Mutex<()>>,
    ready_timeout: Duration,
}

struct State {
    cfg: Config,
    live: Live,
    error: String,
    active: Option<Cancellation>,
    closed: bool,
    epoch: u64,
    revision: u64,
}

#[derive(Default, Clone)]
struct Live {
    ready: bool,
    running: Option<Key>,
    launched: Option<(Key, Arc<Lease>)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Probe,
    Start(bool),
    Stop,
    Shutdown,
}

struct CancelOnDrop(Option<Cancellation>);
impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if let Some(signal) = &self.0 {
            signal.cancel();
        }
    }
}

impl Inner {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn status(&self, state: &State) -> Value {
        let cfg = &state.cfg;
        let running = state.live.running.is_some();
        let kind = state
            .live
            .running
            .as_ref()
            .map(|k| k.kind)
            .or_else(|| self.runtimes.first().map(|r| r.kind))
            .unwrap_or_default();
        json!({
            "autostart":cfg.autostart,"managed":cfg.managed,"ready":state.live.ready,
            "owned":running,"running":running,"base_url":cfg.base(),"host":cfg.host,"port":cfg.port,
            "container_name":cfg.name,"docker_image":cfg.image,"docker_available":!self.runtimes.is_empty(),
            "runtime":kind,"error":state.error,
        })
    }
}

impl ManagedSearxng {
    pub fn new(profile: &Path, web_search: &Value) -> Result<Self> {
        Self::open(
            profile,
            web_search,
            runtime::discover(),
            Duration::from_secs(90),
        )
    }

    fn open(
        profile: &Path,
        web_search: &Value,
        runtimes: Vec<Runtime>,
        ready_timeout: Duration,
    ) -> Result<Self> {
        let state = State {
            cfg: Config::parse(web_search)?,
            live: Live::default(),
            error: String::new(),
            active: None,
            closed: false,
            epoch: 0,
            revision: 0,
        };
        Ok(Self(Arc::new(Inner {
            profile: Profile::new(profile)?,
            runtimes,
            state: Mutex::new(state),
            gate: Arc::new(tokio::sync::Mutex::new(())),
            ready_timeout,
        })))
    }

    pub fn validate(web_search: &Value) -> Result<()> {
        Config::parse(web_search).map(drop)
    }

    pub fn public_status(&self) -> Value {
        self.0.status(&self.0.state())
    }

    pub fn configure(&self, web_search: &Value) -> Result<()> {
        self.configure_with(web_search, || Ok(()))
    }

    pub fn configure_with<T>(
        &self,
        web_search: &Value,
        publish: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        let cfg = Config::parse(web_search)?;
        let mut state = self.0.state();
        ensure!(!state.closed, CLOSED);
        let same = state.cfg.same_target(&cfg);
        ensure!(state.cfg == cfg || state.active.is_none(), BUSY);
        ensure!(
            same || (state.live.running.is_none() && state.live.launched.is_none()),
            BUSY
        );
        let published = publish()?;
        state.revision = state.revision.wrapping_add(1);
        if cfg != state.cfg {
            state.epoch = state.epoch.wrapping_add(1);
            if !same {
                state.live = Live::default();
            }
            state.cfg = cfg;
            state.error.clear();
        }
        Ok(published)
    }

    pub async fn start(&self, manual: bool) -> Result<Value> {
        self.dispatch(Action::Start(manual), None).await
    }
    pub async fn probe(&self) -> Result<Value> {
        self.dispatch(Action::Probe, None).await
    }
    pub async fn stop(&self) -> Result<Value> {
        self.dispatch(Action::Stop, None).await
    }
    pub async fn shutdown(&self) -> Result<()> {
        self.dispatch(Action::Shutdown, None).await.map(drop)
    }

    async fn dispatch(&self, action: Action, review: Option<Control>) -> Result<Value> {
        let inner = self.0.clone();
        let stopping = matches!(action, Action::Stop | Action::Shutdown);
        let epoch = {
            let mut state = inner.state();
            ensure!(!state.closed || action == Action::Shutdown, CLOSED);
            if stopping && review.is_none() {
                state.closed = action == Action::Shutdown;
                state.epoch = state.epoch.wrapping_add(1);
                if let Some(active) = &state.active {
                    active.cancel();
                }
            }
            state.epoch
        };
        let gate = if review.is_some() {
            inner.gate.clone().try_lock_owned().context(BUSY)?
        } else {
            inner.gate.clone().lock_owned().await
        };
        let signal = Cancellation::default();
        let (cfg, mut live) = {
            let mut state = inner.state();
            ensure!(
                action == Action::Shutdown || state.epoch == epoch,
                CANCELLED
            );
            ensure!(!state.closed || action == Action::Shutdown, CLOSED);
            if action == Action::Start(false) && !state.cfg.can_autostart() {
                return Ok(inner.status(&state));
            }
            if let Some(reviewed) = &review {
                ensure!(state.revision == reviewed.revision, CANCELLED);
                if stopping {
                    state.epoch = state.epoch.wrapping_add(1);
                }
            }
            state.revision = state.revision.wrapping_add(1);
            state.active = Some(signal.clone());
            (state.cfg.clone(), state.live.clone())
        };
        let mut cancel = CancelOnDrop((!stopping).then(|| signal.clone()));
        let result = tokio::task::spawn_blocking(move || {
            let _gate = gate;
            let outcome = match action {
                Action::Start(_) => inner.start(&cfg, &mut live, &signal, review.as_ref()),
                Action::Probe
                    if !cfg.selected && live.running.is_none() && live.launched.is_none() =>
                {
                    live.ready = false;
                    Ok(())
                }
                Action::Probe => inner.probe(&cfg, &mut live, &signal),
                Action::Stop => inner.stop(&cfg, &mut live),
                Action::Shutdown if live.launched.is_some() => inner.stop(&cfg, &mut live),
                Action::Shutdown => Ok(()),
            };
            let mut state = inner.state();
            state.active = None;
            state.live = live;
            state.error = outcome
                .as_ref()
                .err()
                .map(ToString::to_string)
                .unwrap_or_default();
            outcome
                .map(|_| {
                    if review.is_some() {
                        inner.controls(&state)
                    } else {
                        inner.status(&state)
                    }
                })
                .map_err(|_| anyhow::anyhow!(state.error.clone()))
        })
        .await
        .map_err(|_| anyhow::anyhow!("SearXNG operation failed."))?;
        cancel.0 = None;
        result
    }
}
