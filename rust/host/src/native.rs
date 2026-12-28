mod browser;
mod capabilities;
mod catalog;
mod changes;
mod child_inspection;
mod children;
mod clarification;
mod coding;
mod context;
mod continuity;
mod controls;
mod credentials;
mod deletion;
mod desktop;
mod driver;
mod execution;
mod exit;
mod extensions;
mod foundry;
mod grok;
mod history;
mod inference;
mod input_meter;
mod integrations;
mod jobs;
mod kernel_cell;
mod kernel_recent;
mod kernel_release;
mod local;
mod mcp;
mod messaging;
mod model_endpoints;
mod mutation;
mod oauth;
mod onboarding;
mod patch;
mod peer_updates;
mod policy;
mod prompt;
mod receipts;
mod recovery;
mod releases;
mod review;
mod searxng;
mod service_settings;
mod settings;
mod speech;
mod tool_catalog;
mod turn;
mod usage;
mod web;
mod windows;
mod workers;

use super::{secret, Host};
use anyhow::{ensure, Context, Result};
use axum::extract::ws::{Message, WebSocket};
use browser::Browser;
use catalog::Catalog;
use clarification::Questions;
use futures_util::{SinkExt, StreamExt};
use integrations::Integrations;
#[cfg(unix)]
pub(crate) use onboarding::ProfilePermissions;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{mpsc, watch};
use tokio::time::timeout;
use turn::{Admission, Run};
use variant1_host::peers::PeerService;
use variant1_host::sessions::{interactive::Ledger, SessionStore};
use variant1_host::workspace::{AutomationService, WorkService};
use variant1_runtime::broker::{ToolRegistry, ToolRuntime};
use variant1_runtime::kernel::{KernelConfig, KernelManager};

type ActiveRuns = Arc<Mutex<HashMap<String, Run>>>;

fn busy_chats(runs: &ActiveRuns) -> Vec<String> {
    runs.lock()
        .unwrap()
        .iter()
        .filter(|(_, run)| !run.ticket.is_empty())
        .map(|(id, _)| id.clone())
        .collect()
}

fn registry(
    peers: PeerService,
    active: ActiveRuns,
    work: WorkService,
    questions: &Questions,
    browser: &Browser,
    integrations: &Integrations,
) -> Result<ToolRegistry> {
    let mut tools = ToolRegistry::default();
    turn::goals::register(&mut tools, work.clone(), active.clone())?;
    children::register(&mut tools, work.clone(), active.clone())?;
    jobs::register(&mut tools, work)?;
    integrations.register(&mut tools)?;
    questions.register(&mut tools)?;
    browser.register(&mut tools)?;
    peers.register(&mut tools, move || busy_chats(&active))?;
    Ok(tools)
}

pub struct Native {
    trial: bool,
    grok: Option<grok::Config>,
    access: onboarding::Access,
    desktop: Arc<variant1_desktop_control::DesktopControl>,
    computer: variant1_runtime::computer::Computer,
    inference: inference::Inference,
    telemetry: usage::Telemetry,
    oauth: oauth::OAuth,
    speech: speech::SpeechRuntime,
    messaging: messaging::Messaging,
    coding: coding::Health,
    store: SessionStore,
    ledger: Ledger,
    context: variant1_runtime::context::SessionContext,
    work: WorkService,
    policy: policy::Policy,
    recovery: recovery::Recovery,
    pub(super) automations: AutomationService,
    workers: workers::Assignments,
    peers: PeerService,
    questions: Questions,
    reviews: review::Reviews,
    browser: Browser,
    integrations: Integrations,
    kernels: KernelManager,
    tools: ToolRuntime,
    waiters: Arc<tokio::sync::Semaphore>,
    home: PathBuf,
    catalog: Catalog,
    active: ActiveRuns,
    listeners: Mutex<HashMap<String, Listener>>,
    usage: Mutex<HashMap<String, input_meter::Sample>>,
    stopping: watch::Sender<bool>,
    drained: tokio::sync::Notify,
    deletions: deletion::Deletions,
}

struct Listener {
    history: Option<history::Cursor>,
    review_scope: Arc<()>,
    window: windows::Window,
    submitting: Option<String>,
    local_telemetry: bool,
    messaging_updates: bool,
    pinned: Option<String>,
    viewed: String,
    out: mpsc::Sender<Value>,
}

struct Peer {
    child_updates: child_inspection::Updates,
    grok_review: Option<grok::Review>,
    grok_control: grok::control::Panel,
    grok_sessions: grok::sessions::Inventory,
    pairing_review: Option<variant1_host::gateway::PairingReview>,
    restore_review: Option<continuity::RestoreReview>,
    hub_reviews: local::HubReviews,
    search_review: Option<web::ChoiceReview>,
    prewarm_review: Option<inference::PrewarmReview>,
    queued_recipe_review: Option<inference::QueuedRecipeReview>,
    plugin_review: Option<extensions::PluginReview>,
    mcp_reviews: mcp::Reviews,
    recovery_edit: Option<recovery::Edit>,
    live_review: Option<variant1_host::gateway::ConnectionReview>,
    searxng_review: Option<searxng::Review>,
    kernel_release_review: Option<kernel_release::Review>,
    parked_catalog_review: Option<tool_catalog::Review>,
    kernel_cell_review: Option<kernel_cell::Review>,
    deletion_review: Option<deletion::Review>,
    key_review: Option<service_settings::KeyReview>,
    installs: Arc<std::sync::Mutex<std::collections::HashSet<String>>>,
    speech: speech::SpeechPeer,
    origin: Arc<turn::input::Origin>,
    id: String,
    pinned: Option<String>,
    viewed: String,
    out: mpsc::Sender<Value>,
}

fn field<'a>(msg: &'a Value, key: &str) -> &'a str {
    msg[key].as_str().unwrap_or_default().trim()
}

fn request_uuid_v4(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(pos, c)| match pos {
            8 | 13 | 18 | 23 => c == b'-',
            14 => c == b'4',
            19 => matches!(c, b'8' | b'9' | b'a' | b'b'),
            _ => c.is_ascii_hexdigit() && !c.is_ascii_uppercase(),
        })
}

fn model_ready(route: &Value, local: &Value) -> bool {
    match field(route, "mode") {
        "local" => {
            local["ready"] == true
                && local["switching"] != true
                && !field(route, "model").is_empty()
                && route["model"] == local["model"]
        }
        "cloud" => true,
        _ => false,
    }
}

async fn send(out: &mpsc::Sender<Value>, value: Value) -> Result<()> {
    timeout(Duration::from_secs(5), out.send(value)).await??;
    Ok(())
}

impl Native {
    pub async fn open(
        root: &Path,
        data: &Path,
        instance: &str,
        version: &str,
        installed_worker: Option<PathBuf>,
        trial: bool,
    ) -> Result<Arc<Self>> {
        let packaged = installed_worker.is_some();
        let desktop = Arc::new(
            variant1_desktop_control::DesktopControl::new(root, data, installed_worker.is_some())
                .with_birth(variant1_runtime::identity::birth),
        );
        let controller = desktop.clone();
        let version = version.to_owned();
        let profile = data.to_owned();
        let mut kernel = match &installed_worker {
            Some(worker) => KernelConfig::packaged(worker, data, instance)?,
            None => KernelConfig::source(root, data, instance)?,
        };
        let app_root = root.to_owned();
        let home = (!trial)
            .then(|| std::env::var_os("VARIANT1_PROJECT_ROOT"))
            .flatten()
            .map(PathBuf::from)
            .filter(|path| path.is_absolute() && path.is_dir())
            .unwrap_or_else(|| data.to_owned())
            .canonicalize()?;
        let owner = instance.to_owned();
        let active = ActiveRuns::default();
        let runs = active.clone();
        let reviews = review::Reviews::default();
        let reviewer = reviews.clone();
        let review_home = home.clone();
        let (
            access,
            store,
            ledger,
            context,
            catalog,
            kernels,
            work,
            tools,
            peers,
            questions,
            integrations,
            policy,
            recovery,
            browser,
            computer,
            messaging,
            coding,
            speech,
            telemetry,
        ) = tokio::task::spawn_blocking(move || {
            let mut credentials = onboarding::prepare(&profile, trial)?;
            let access = onboarding::Access::open(&profile, &mut credentials)?;
            let mut catalog = Catalog::open_native(
                &profile,
                &app_root,
                credentials.models.as_deref(),
                packaged || trial,
            )?;
            let recovery = recovery::Recovery::open(&profile, catalog.settings_writer())?;
            let interpreter = kernel
                .command
                .first()
                .context("missing worker executable")?
                .clone();
            let policy = policy::Policy::load(
                &mut kernel,
                catalog.action_surface(),
                installed_worker.is_some(),
            )?;
            let speech = speech::SpeechRuntime::open(
                &app_root,
                &profile,
                &catalog,
                &interpreter,
                installed_worker.is_some(),
                credentials.services.as_deref(),
            )?;
            let store = SessionStore::open(&profile)?;
            let ledger = Ledger::open(&profile)?;
            ledger.tombstone(&store.pending_tombstones()?)?;
            ledger.startup()?;
            if ledger.reconcile_inputs(&store).is_err() {
                eprintln!("[op] level=warn source=run event=ticket_reconciliation_pending");
            }
            let work = WorkService::open(&profile, &owner, 4)?;
            work.goal(&json!({"action":"startup"}))?;
            let integrations = Integrations::open(
                &profile,
                &version,
                &interpreter,
                installed_worker.is_some(),
                &catalog,
                credentials.services.as_deref(),
                trial,
            )?;
            let kernels = KernelManager::open(kernel)?;
            let context = variant1_runtime::context::SessionContext::open(
                &profile.join("data"),
                &kernels,
                context::reader(store.clone(), work.clone(), runs.clone(), kernels.clone()),
            )?;
            let browser = Browser::new(
                runs.clone(),
                store.clone(),
                kernels.artifacts()?,
                &profile,
                &app_root,
                installed_worker.is_some(),
                service_settings::browser_lookup(&integrations.search),
            )?;
            jobs::start(&work, &kernels)?;
            let peers = PeerService::open(&profile, &store)?;
            let messaging = messaging::Messaging::open(&profile, credentials.services.as_deref())?;
            messaging.protect_services(&mut catalog, credentials.services.as_deref());
            let questions = Questions::new(work.clone(), runs.clone())?;
            let mut registry = registry(
                peers.clone(),
                runs.clone(),
                work.clone(),
                &questions,
                &browser,
                &integrations,
            )?;
            context.register(&mut registry)?;
            registry.execution_limits(policy.execution);
            let review_policy = reviewer.policy(runs, store.clone(), kernels.clone(), review_home);
            let computer =
                desktop::computer(kernels.artifacts()?, review_policy.clone(), controller);
            computer.register(&mut registry)?;
            patch::register(&mut registry, review_policy)?;
            use variant1_runtime::mutation_worker::MutationWorkerClient;
            let mutation = profile.join("data/astb/mutation-workers");
            registry.mutation_worker(match &installed_worker {
                Some(worker) => MutationWorkerClient::packaged(worker, &mutation)?,
                None => MutationWorkerClient::source(&app_root, &mutation)?,
            });
            let coding_config =
                registry.execution_paths(&profile.join("data"), installed_worker.is_some())?;
            let tools = ToolRuntime::with_registry(&profile, &owner, &kernels, registry)?;
            let coding = variant1_runtime::coding::CodingRuntime::configured(
                coding_config,
                kernels.artifacts()?,
                tools.execution(),
            )?;
            let startup = if trial { None } else { Some(coding.startup()?) };
            tools.set_coding(coding.clone())?;
            coding::start(&work, &coding)?;
            let coding = match startup {
                Some(startup) => coding::Health::capture(coding, &startup),
                None => coding::Health::deferred(coding),
            };
            tools.set_mutation_allowed(policy.mutation_allowed())?;
            store.active_with_default(&catalog.new_chat_route())?;
            let telemetry = usage::Telemetry::open(&profile, catalog.local.clone());
            Ok::<_, anyhow::Error>((
                access,
                store,
                ledger,
                context,
                catalog,
                kernels,
                work,
                tools,
                peers,
                questions,
                integrations,
                policy,
                recovery,
                browser,
                computer,
                messaging,
                coding,
                speech,
                telemetry,
            ))
        })
        .await??;
        let automations = AutomationService::open(&work)?;
        let native = Arc::new(Self {
            trial,
            grok: if packaged || trial {
                None
            } else {
                grok::Config::selected(data)
            },
            access,
            desktop,
            oauth: oauth::OAuth::new(packaged),
            computer,
            inference: inference::Inference::new(&data.canonicalize()?),
            telemetry,
            policy,
            recovery,
            automations,
            workers: workers::Assignments::default(),
            store,
            ledger,
            context,
            work,
            peers,
            messaging,
            coding,
            speech,
            questions,
            reviews,
            browser,
            integrations,
            kernels,
            tools,
            waiters: Arc::new(tokio::sync::Semaphore::new(16)),
            home,
            catalog,
            active,
            listeners: Default::default(),
            usage: Mutex::default(),
            stopping: watch::channel(false).0,
            drained: tokio::sync::Notify::new(),
            deletions: Default::default(),
        });
        native.bind_peer_updates()?;
        native.register_workers()?;
        native.register_recipe_launches()?;
        native.register_installs()?;
        native.register_children()?;
        native.register_extension_jobs()?;
        if trial {
            native.work.disable_dispatch().await?;
        } else {
            native.start_background().await?;
        }
        native.start_policy();
        native.start_local_telemetry();
        Ok(native)
    }

    async fn start_background(self: &Arc<Self>) -> Result<()> {
        self.recover_deletions().await?;
        self.work.start().await?;
        if let Err(error) = self.automations.start().await {
            let _ = self.stop().await;
            return Err(error);
        }
        if let Err(error) = self.messaging.start(self).await {
            let _ = self.stop().await;
            return Err(error);
        }
        self.start_local_prewarm();
        let search = self.integrations.search.clone();
        tokio::spawn(async move {
            if let Ok(Ok(managed)) =
                tokio::task::spawn_blocking(move || search.managed_searxng()).await
            {
                let _ = managed.start(false).await;
            }
        });
        Ok(())
    }

    async fn db<T: Send + 'static>(
        &self,
        callback: impl FnOnce(SessionStore) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || callback(store)).await?
    }

    pub async fn has_session(&self, id: &str) -> bool {
        if self.deletions.blocked(id) {
            return false;
        }
        let sid = id.to_string();
        self.db(move |s| s.head(&sid)).await.is_ok()
    }

    pub async fn wait_for_stop(&self) {
        let mut stop = self.stopping.subscribe();
        let _ = stop.wait_for(|value| *value).await;
    }

    pub fn begin_shutdown(&self) {
        self.work.begin_shutdown();
        self.automations.begin_shutdown();
        self.stopping.send_replace(true);
    }

    pub async fn stop(&self) -> Result<()> {
        self.begin_shutdown();
        self.detach_servers();
        self.oauth.shutdown();
        self.cancel_owned(None);
        let _deletions = self.deletions.serial.lock().await;
        let desktop = self.desktop.clone();
        let desktop = tokio::task::spawn_blocking(move || desktop.shutdown());
        let (speech, messaging, search) =
            tokio::join!(self.speech.shutdown(), self.messaging.shutdown(), async {
                self.integrations.search.searxng_handle()?.shutdown().await
            });
        let policy = self.policy.stop().await;
        let automation = self.automations.shutdown().await;
        let drain = timeout(Duration::from_secs(8), async {
            loop {
                let changed = self.drained.notified();
                if self.active.lock().unwrap().is_empty() {
                    break;
                }
                changed.await;
            }
        })
        .await
        .context("turn shutdown exceeded the deadline");
        let work = self.work.shutdown().await;
        let local = self.catalog.local.shutdown().await;
        let browser = self.browser.external.runtime.shutdown().await;
        self.inference.stop().await;
        self.telemetry.local.stop().await;
        let kernels = self.kernels.shutdown().await;
        let integrations = self.integrations.shutdown().await;
        let tools = self.tools.clone();
        let cleanup = tokio::task::spawn_blocking(move || tools.shutdown()).await;
        desktop.await??;
        speech?;
        messaging?;
        search?;
        policy?;
        automation?;
        work?;
        local?;
        browser?;
        cleanup??;
        integrations?;
        kernels?;
        drain
    }

    pub fn execution_status(&self) -> Value {
        self.tools.execution().capability_report()
    }

    pub async fn peer_bridge(
        &self,
        profile: &Path,
        port: u16,
        packaged: bool,
    ) -> Result<Option<variant1_host::peers::bridge::PeerBridge>> {
        if self.trial {
            return Ok(None);
        }
        let Some(directory) =
            std::env::var_os("VARIANT1_RUST_PEER_DISCOVERY").filter(|d| !packaged && !d.is_empty())
        else {
            return Ok(None);
        };
        let directory = PathBuf::from(directory);
        ensure!(
            directory.is_absolute(),
            "peer discovery requires an absolute directory"
        );
        let profile = profile.to_owned();
        let peers = self.peers.clone();
        tokio::task::spawn_blocking(move || {
            variant1_host::peers::bridge::PeerBridge::publish(
                &profile,
                port,
                peers,
                Some(&directory),
            )
            .map(Some)
        })
        .await?
    }

    pub fn busy_chats(&self) -> Vec<String> {
        busy_chats(&self.active)
    }

    pub fn engine_ready(&self) -> bool {
        self.catalog.local.status()["ready"] == true
    }

    pub fn work_status(&self) -> Value {
        let state = self.work.state();
        let mut status =
            json!({"ready":state["started"],"scheduler_running":state["scheduler"]["running"]});
        if self.trial {
            status["trial_profile"] = true.into();
        }
        status
    }

    fn cancel_owned(&self, owner: Option<&str>) {
        for run in self.active.lock().unwrap().values() {
            if owner.is_none_or(|id| run.owner == id) {
                run.cancel.send_replace(true);
            }
        }
    }

    fn notify(&self, chat: &str, message: Value, except: Option<&str>) {
        let listeners = self.listeners.lock().unwrap();
        for (id, listener) in listeners.iter() {
            if except != Some(id.as_str())
                && listener.pinned.as_deref().is_none_or(|owner| owner == chat)
            {
                let _ = listener.out.try_send(message.clone());
            }
        }
    }

    pub async fn connect(
        self: Arc<Self>,
        client: WebSocket,
        host: Arc<Host>,
        pinned: Option<String>,
        handoff: bool,
    ) {
        let Ok(origin) = turn::input::Origin::open(&self.ledger) else {
            return;
        };
        let id = origin.id.clone();
        let (mut sink, mut source) = client.split();
        let (out, mut output) = mpsc::channel::<Value>(64);
        let viewed = match &pinned {
            Some(chat) => chat.clone(),
            None => match self.db(|s| s.active()).await {
                Ok(head) => head.session_id,
                Err(_) => return,
            },
        };
        self.listeners.lock().unwrap().insert(
            id.clone(),
            Listener {
                history: None,
                review_scope: Arc::default(),
                window: windows::Window::new(handoff),
                submitting: None,
                local_telemetry: false,
                messaging_updates: false,
                pinned: pinned.clone(),
                viewed: if handoff {
                    String::new()
                } else {
                    pinned.clone().unwrap_or_default()
                },
                out: out.clone(),
            },
        );
        let mut peer = Peer {
            child_updates: Default::default(),
            restore_review: None,
            hub_reviews: Default::default(),
            search_review: None,
            prewarm_review: None,
            queued_recipe_review: None,
            plugin_review: None,
            mcp_reviews: Default::default(),
            recovery_edit: None,
            live_review: None,
            searxng_review: None,
            kernel_release_review: None,
            parked_catalog_review: None,
            kernel_cell_review: None,
            deletion_review: None,
            key_review: None,
            pairing_review: None,
            grok_review: None,
            grok_control: Default::default(),
            grok_sessions: Default::default(),
            installs: Default::default(),
            speech: self.speech.session(out.clone()),
            origin,
            id,
            viewed,
            pinned,
            out,
        };
        let mut stop = host.shutdown.subscribe();
        let writer = async {
            while let Some(value) = output.recv().await {
                if sink.send(Message::text(value.to_string())).await.is_err() {
                    break;
                }
            }
        };
        let reader = async {
            let default = self.catalog.default_route();
            let local = self.catalog.local.status();
            let mut hello = json!({"type":"hello","ready":true,"version":host.version,"instance_id":host.instance,
                "mode":default["mode"],"submission_origin":peer.id,
                "provider":default["provider"],"cloud_model":default["model"],"model_ready":model_ready(&default,&local),
                "engine_ready":local["ready"]==true,
                "view_role":if peer.pinned.is_some() {"detached_chat"} else {"main"},
                "chat_windows":true,"view_handoff":handoff,
                "managed_tab_capture":peer.pinned.is_none(),"trial_profile":self.trial,
                "managed_browser_only":peer.pinned.is_none(),
                "managed_browser_revoke":peer.pinned.is_none(),
                "managed_browser_preview":peer.pinned.is_none(),
                "context_export":peer.pinned.is_none(),
                "context_export_owner":peer.pinned.is_none(),
                "web_search_choices":peer.pinned.is_none(),
                "service_key_review":peer.pinned.is_none(),
                "prewarm_review":peer.pinned.is_none() && !self.trial,
                "plugin_review":peer.pinned.is_none() && !self.trial,
                "plugin_queue":peer.pinned.is_none() && !self.trial,
                "provider_recovery_edit":peer.pinned.is_none() && !self.trial,
                "automation_revision":peer.pinned.is_none() && !self.trial,
                "messaging_live":peer.pinned.is_none() && !self.trial && self.messaging.reviewable(),
                "searxng_review":peer.pinned.is_none() && !self.trial,
                "usage_summary":peer.pinned.is_none(),
                "performance_summary":peer.pinned.is_none(),
                "exit_activity":peer.pinned.is_none(),
                "kernel_recent":peer.pinned.is_none() && !self.trial,
                "kernel_cell_review":peer.pinned.is_none() && !self.trial,
                "session_delete_review":peer.pinned.is_none() && !self.trial,
                "speech_sample":peer.pinned.is_none() && !self.trial,
                "kernel_release_review":peer.pinned.is_none() && !self.trial,
                "view_chat_id":peer.viewed,"session_context":true,"host_runtime":"rust","service_runtime":"native"});
            hello["speech_reply"] = hello["speech_sample"].clone();
            if !self.trial && (peer.pinned.is_none() || handoff) {
                hello["turn_changes_version"] = 1.into();
            }
            if peer.pinned.is_none() && !self.trial {
                hello["project_search_version"] = 1.into();
                hello["project_notes_version"] = 1.into();
            }
            send(&peer.out, hello).await?;
            while let Some(Ok(message)) = source.next().await {
                let text = match message {
                    Message::Text(text) => text,
                    Message::Ping(_) | Message::Pong(_) => continue,
                    _ => break,
                };
                let msg = serde_json::from_str::<Value>(&text).unwrap_or(Value::Null);
                if self.dispatch(&mut peer, &msg).await.is_err() {
                    send(&peer.out,json!({"type":"error","error":"request_failed","request_id":msg["request_id"],
                        "session_id":msg["session_id"]})).await?;
                }
            }
            Ok::<(), anyhow::Error>(())
        };
        tokio::select! {
            _=reader=>{},
            _=writer=>{},
            _=stop.wait_for(|v|*v)=>{},
        }
        self.detach_server_owner(&peer.id);
        self.drop_window(&peer.id);
        let owned = self.owns_desktop(&peer);
        self.oauth.disconnect(&peer.id);
        self.reviews.disconnect(&peer.id);
        peer.child_updates.cancel();
        peer.speech.close();
        let managed_epoch = self.browser.disconnect(&peer.id);
        self.cancel_owned(Some(&peer.id));
        if let Some(epoch) = managed_epoch {
            self.browser.external.release_epoch(epoch).await;
        }
        if owned {
            let _ = self.revoke_desktop(&peer.viewed).await;
        }
    }

    async fn list(&self, peer: &Peer) -> Result<()> {
        let (active, mut items) = self.db(|s| Ok((s.active()?.session_id, s.list()?))).await?;
        if let Some(id) = &peer.pinned {
            items.retain(|row| row["id"] == *id)
        }
        send(
            &peer.out,
            json!({"type":"chat:sessions","items":items,
            "active_id":peer.pinned.as_ref().unwrap_or(&active)}),
        )
        .await
    }

    async fn session(
        &self,
        peer: &mut Peer,
        sid: &str,
        navigation: Option<settings::Navigation<'_>>,
    ) -> Result<()> {
        let id = sid.to_owned();
        let switching = navigation
            .as_ref()
            .is_some_and(|nav| nav.requested.is_some());
        let select = switching && peer.pinned.is_none();
        let loaded = self.db(move |s| s.session_page(&id, select, None)).await;
        let Ok(Some(page)) = loaded else {
            if let Some(nav) = navigation {
                return nav.reject(peer, "session_unavailable").await;
            }
            let error = if loaded.is_err() {
                "session_unavailable"
            } else {
                "unknown_session"
            };
            return send(
                &peer.out,
                json!({"type":"chat:session:error","session_id":sid,"error":error}),
            )
            .await;
        };
        if switching {
            self.list(peer).await?;
        }
        let (mut current, history_page, earlier) = history::project(page)?;
        let session_id = field(&current, "id").to_owned();
        let sid = session_id.as_str();
        current["session_controls"] = self.policy.snapshot();
        current["runtime"] = self.snapshot(sid).await;
        if peer.viewed != sid {
            self.detach_server_owner(&peer.id);
            peer.child_updates.cancel();
            peer.restore_review = None;
            peer.hub_reviews = Default::default();
            peer.search_review = None;
            peer.prewarm_review = None;
            peer.queued_recipe_review = None;
            peer.plugin_review = None;
            peer.mcp_reviews = Default::default();
            peer.recovery_edit = None;
            peer.live_review = None;
            peer.searxng_review = None;
            peer.kernel_release_review = None;
            peer.parked_catalog_review = None;
            peer.kernel_cell_review = None;
            peer.deletion_review = None;
            peer.key_review = None;
            peer.grok_review = None;
            peer.grok_control = Default::default();
            peer.grok_sessions = Default::default();
            let owned = self.owns_desktop(peer);
            self.reviews.navigate(&peer.id, sid);
            if owned {
                self.revoke_desktop(&peer.viewed).await?;
            }
            self.browser.navigate(&peer.id, sid);
            peer.speech.cancel_transcription(&peer.viewed).await;
        }
        let notice = self.reply_notice(peer, sid).await;
        let mut frame =
            json!({"type":"chat:session","session":current,"history_page":history_page});
        if let Some(nav) = navigation {
            frame["navigation"] = nav.outcome(sid)
        }
        let slot = timeout(Duration::from_secs(5), peer.out.reserve()).await??;
        {
            let mut listeners = self.listeners.lock().unwrap();
            let can_page = windows::can_admit(&listeners, sid, &peer.id);
            if let Some(listener) = listeners.get_mut(&peer.id) {
                listener.history = if can_page { earlier } else { None };
                listener.viewed = sid.to_owned();
            }
            frame["inline_attachments"] = windows::inline(&listeners, sid, &peer.id).into();
            frame["draft_mentions"] = (!self.trial
                && peer.pinned.is_none()
                && windows::inline(&listeners, sid, &peer.id))
            .into();
            peer.viewed = sid.to_owned();
            slot.send(frame);
        }
        if let Some(event) = notice {
            send(&peer.out, event).await?;
        }
        Ok(())
    }

    async fn dispatch(self: &Arc<Self>, peer: &mut Peer, msg: &Value) -> Result<()> {
        let kind = field(msg, "type");
        let request = field(msg, "request_id");
        let sid = field(msg, "session_id");
        let id = field(msg, "id");
        let pinned = peer.pinned.as_deref();
        let out = &peer.out;
        if kind.starts_with("chat:window:") {
            return self.window_control(peer, msg).await;
        }
        if !self.window_allows(peer, kind) {
            return send(
                out,
                json!({"type":"error","error":"window_not_owner",
                "session_id":peer.viewed,"request_id":request}),
            )
            .await;
        }
        if kind == "desktop:exit:activity" {
            return self.exit_activity(peer, msg).await;
        }
        if kind == "desktop:release:check" {
            return releases::check(peer, msg, self.trial).await;
        }
        if kind == "desktop:health:get" && pinned.is_none() && !request.is_empty() {
            let work = self.work.state();
            return send(out, json!({
                "type":"desktop:health","request_id":request,
                "default_model_ready":model_ready(&self.catalog.default_route(), &self.catalog.local.status()),
                "scheduler_running":work["scheduler"]["running"],
                "active_jobs":work["scheduler"]["active_jobs"]
            })).await;
        }
        if kind == "chat:recovery:get" {
            return self.recovery_status(peer, msg).await;
        }
        if kind == "chat:project:notes" {
            let refused = || {
                json!({"type":"error","error":"project_notes_unavailable",
                    "request_id":request,"session_id":peer.viewed})
            };
            if self.trial || pinned.is_some() || sid != peer.viewed || self.deletions.blocked(sid) {
                return send(out, refused()).await;
            }
            let Some(_owner) = self.claim_window(sid, &peer.id) else {
                return send(out, refused()).await;
            };
            let command = msg.clone();
            let reply = self
                .db(move |s| s.project_notes(command))
                .await
                .unwrap_or_else(|_| refused());
            return send(out, reply).await;
        }
        if kind == "chat:search:project" {
            let denied = || {
                json!({"type":"error", "error":"project_search_unavailable",
                "request_id":request,"session_id":peer.viewed})
            };
            if self.trial || pinned.is_some() || sid != peer.viewed {
                return send(out, denied()).await;
            }
            let Some(_owner) = self.claim_window(sid, &peer.id) else {
                return send(out, denied()).await;
            };
            let reply = self
                .store
                .reader()
                .project_search(msg, &peer.viewed)
                .await
                .unwrap_or_else(|_| denied());
            return send(out, reply).await;
        }
        if kind == "chat:changes:get" {
            return self.turn_changes(peer, msg).await;
        }
        if kind == "chat:history:before" {
            return self.earlier_messages(peer, msg).await;
        }
        if matches!(kind, "credentials:access:get" | "credentials:access:set") {
            return self.credential_access(peer, msg).await;
        }
        if kind.starts_with("cloud:foundry:") {
            return self.foundry(peer, msg).await;
        }
        if matches!(
            kind,
            "cloud:oauth:start" | "cloud:oauth:cancel" | "cloud:oauth:disconnect"
        ) {
            return self.oauth(peer, msg).await;
        }
        if matches!(kind, "local:prewarm:review" | "local:prewarm:confirm") {
            return self.prewarm_request(peer, msg).await;
        }
        if kind.starts_with("inference:")
            || matches!(
                kind,
                "hardware:telemetry" | "doctor:run" | "local:prewarm:set"
            )
        {
            return self.inference_request(peer, msg).await;
        }
        if matches!(
            kind,
            "provider-recovery:get"
                | "provider-recovery:set"
                | "provider-recovery:edit"
                | "provider-recovery:confirm"
        ) {
            return self.provider_recovery(peer, msg).await;
        }
        if matches!(kind, "children:snapshot:get" | "children:detail:get") {
            return self.child_inspection(peer, msg).await;
        }
        if matches!(kind, "web_search:choices:get" | "web_search:choices:select") {
            return self.search_choices(peer, msg).await;
        }
        if matches!(
            kind,
            "service-keys:get" | "service-keys:set" | "service-keys:clear"
        ) {
            return self.service_keys(peer, msg).await;
        }
        if matches!(kind, "searxng:start" | "searxng:stop" | "searxng:status") {
            return self.searxng(peer, msg).await;
        }
        if matches!(
            kind,
            "service-settings:get"
                | "service-settings:set"
                | "service-settings:clear"
                | "cloud:provider:check"
        ) {
            return self.service_settings(peer, msg).await;
        }
        if matches!(
            kind,
            "chat:runtime:catalog:rebase" | "chat:runtime:catalog:reset"
        ) {
            return self.tool_catalog(peer, msg).await;
        }
        if matches!(
            kind,
            "web_search:set" | "web_search:credential:set" | "web_search:credential:clear"
        ) {
            return self.web_search(peer, msg).await;
        }
        if kind.starts_with("patch:review:") {
            return self.reviews.handle(review::Channel::Patch, peer, msg).await;
        }
        if kind.starts_with("desktop:review:") {
            return self
                .reviews
                .handle(review::Channel::Desktop, peer, msg)
                .await;
        }
        if kind == "cloud:custom-endpoints:list" || kind.starts_with("cloud:custom-endpoint:") {
            return self.model_endpoints(peer, msg).await;
        }
        if matches!(
            kind,
            "browser:managed:tabs:get" | "browser:managed:capture" | "browser:managed:confirm"
        ) {
            return self.managed_capture(peer, msg).await;
        }
        if kind == "browser:trace:decision" {
            return self.browser.trace_decision(peer, msg).await;
        }
        if let Some(owner) = pinned {
            if kind.starts_with("automation:") || kind == "automations:history" {
                return send(out, json!({"type":"automation:error","request_id":request,"error":"main_deck_required"})).await;
            }
            if matches!(
                kind,
                "browser:host:register" | "browser:host:register-managed" | "browser:host:result"
            ) {
                return send(
                    out,
                    json!({"type":"error","error":"detached_chat_browser_host_forbidden"}),
                )
                .await;
            }
            if kind == "chat:session:new" {
                return send(
                    out,
                    json!({"type":"error","error":"detached_chat_is_pinned"}),
                )
                .await;
            }
            let target = if kind == "clarification:response" {
                ""
            } else {
                id
            };
            if [sid, target, field(msg, "chat_id")]
                .iter()
                .any(|s| !s.is_empty() && *s != owner)
            {
                if kind == "chat:session:switch" {
                    return settings::Navigation {
                        request,
                        requested: Some(id),
                    }
                    .reject(peer, "detached_chat_owner_mismatch")
                    .await;
                }
                return send(
                    out,
                    json!({"type":"error","error":"detached_chat_owner_mismatch"}),
                )
                .await;
            }
        }
        if matches!(
            kind,
            "browser:host:register" | "browser:host:register-managed" | "browser:host:result"
        ) {
            return self.browser.receive(peer, msg).await;
        }
        if matches!(
            kind,
            "browser:settings:get"
                | "browser:state:get"
                | "browser:recordings:get"
                | "browser:selection:set"
                | "browser:selection:revoke"
                | "browser:resolve"
        ) {
            return self.browser_settings(peer, msg).await;
        }
        if matches!(kind, "chat:delete:review" | "chat:delete:confirm") {
            return self.reviewed_deletion(peer, msg).await;
        }
        if kind == "chat:session:delete" {
            peer.deletion_review = None;
            let Some(_access) = self.claim_window(id, &peer.id) else {
                return send(
                    out,
                    json!({"type":"chat:session:error","operation":kind,
                    "error":"window_not_owner","session_id":id,"request_id":request}),
                )
                .await;
            };
            return self.delete_session(peer, msg).await;
        }
        if self.deletions.blocked(&peer.viewed)
            && !matches!(
                kind,
                "chat:sessions"
                    | "chat:session:new"
                    | "chat:session:switch"
                    | "chat:session:get"
                    | "ping"
            )
        {
            return send(
                out,
                json!({"type":"chat:session:error","error":"session_unavailable",
                "session_id":peer.viewed,"request_id":request}),
            )
            .await;
        }
        if kind == "performance:summary" {
            return self.performance_summary(peer, msg).await;
        }
        if kind == "model:usage:summary" {
            return self.usage_summary(peer, msg).await;
        }
        if matches!(
            kind,
            "model:request_manifests" | "model:usage" | "cloud:usage"
        ) {
            if kind == "model:request_manifests" {
                if let Some(target) = pinned.or_else(|| {
                    msg.get("session_id")
                        .or_else(|| msg.get("chat_id"))
                        .map(|id| id.as_str().unwrap_or_default())
                }) {
                    if target.is_empty()
                        || target.len() > 512
                        || target.trim() != target
                        || !self.has_session(target).await
                    {
                        return send(out, json!({"type":"error","error":"invalid_session_id"}))
                            .await;
                    }
                }
            }
            return send(out, self.telemetry.query(msg, pinned).await?).await;
        }
        if kind.starts_with("cloud:credential:") {
            return self.credentials(peer, msg).await;
        }
        if kind == "external-context:request" {
            return self.context_request(peer, msg).await;
        }
        if matches!(
            kind,
            "chat:execution:get"
                | "chat:queue:get"
                | "chat:queue:continue"
                | "chat:queue:remove"
                | "chat:pause"
                | "chat:resume"
        ) {
            if !matches!(kind, "chat:execution:get" | "chat:queue:get") {
                let chat = if sid.is_empty() {
                    peer.viewed.as_str()
                } else {
                    sid
                };
                let Some(_access) = self.claim_window(chat, &peer.id) else {
                    return send(
                        out,
                        json!({"type":"error","error":"window_not_owner",
                        "session_id":chat,"request_id":request}),
                    )
                    .await;
                };
                return self.input_control(peer, msg).await;
            }
            return self.input_control(peer, msg).await;
        }
        if matches!(
            kind,
            "speech:reply:review" | "speech:reply" | "speech:reply:cancel"
        ) {
            return self.reviewed_reply(peer, msg).await;
        }
        if matches!(
            kind,
            "speech:settings:get"
                | "speech:settings:set"
                | "speech:credential:save"
                | "speech:sample"
                | "speech:sample:cancel"
        ) || (kind == "voice:transcribe"
            && (msg.get("expected_revision").is_some() || msg.get("approved").is_some()))
        {
            let bound = self
                .listeners
                .lock()
                .unwrap()
                .get(&peer.id)
                .is_some_and(|listener| listener.viewed == peer.viewed);
            let mut scope = bound
                .then(|| self.review_scope(&peer.viewed, &peer.id))
                .flatten();
            let allow_sample = !self.trial && peer.pinned.is_none();
            if !allow_sample && matches!(kind, "speech:sample" | "speech:sample:cancel") {
                scope = None;
            }
            let _claim = if kind == "speech:credential:save" {
                let claim = scope
                    .as_ref()
                    .and_then(|_| self.claim_window(&peer.viewed, &peer.id));
                if claim.is_none() {
                    scope = None;
                }
                claim
            } else {
                None
            };
            return peer
                .speech
                .control(&peer.viewed, scope, msg, allow_sample)
                .await;
        }
        if peer
            .speech
            .dispatch(&peer.viewed, pinned.is_some(), msg)
            .await?
        {
            return Ok(());
        }
        if kind.starts_with("messaging:live:") {
            return self.messaging_live(peer, msg).await;
        }
        if kind.starts_with("messaging:") {
            peer.live_review = None;
        }
        if let Some(replies) = self
            .messaging
            .gateway
            .handle_operator(msg, pinned.is_some(), &mut peer.pairing_review)
            .await
        {
            self.messaging_changed(peer, msg, &replies);
            for reply in replies {
                send(out, reply).await?;
            }
            return Ok(());
        }
        if matches!(kind, "model:list" | "model:set") || kind.starts_with("local-models:") {
            return self.model_library(peer, msg).await;
        }
        if kind.starts_with("extension-v2:") || kind.starts_with("mcp-v2:") {
            return self.extensions(peer, msg).await;
        }
        if matches!(kind, "clarification:list" | "clarification:response") {
            return self.questions.handle(peer, msg).await;
        }
        if variant1_runtime::execution_ws::handles(kind) {
            return self.execution(peer, msg).await;
        }
        if kind.starts_with("peers:") {
            let _access = if let Some(operation) = kind
                .strip_prefix("peers:")
                .filter(|op| op.starts_with("grok:"))
            {
                let chat = field(msg, "chat_id");
                let current = pinned.is_none()
                    && !chat.is_empty()
                    && msg["chat_id"] == peer.viewed
                    && peer.viewed == chat
                    && windows::inline(&self.listeners.lock().unwrap(), chat, &peer.id);
                let Some(access) = current.then(|| self.claim_window(chat, &peer.id)).flatten()
                else {
                    return send(out, json!({"type":"peers:result","operation":operation,"chat_id":chat,
                        "request_id":request,"ok":false,"error":{"code":"peer_view_required",
                        "message":"Open this chat in the main window to inspect its peer connections.",
                        "commit_state":"not_committed"}})).await;
                };
                Some(access)
            } else {
                None
            };
            let busy = busy_chats(&self.active);
            if kind == "peers:grok:setup" {
                peer.grok_sessions = Default::default();
                peer.grok_control = Default::default();
                let reply = self.setup_grok(peer, msg).await;
                return send(&peer.out, reply).await;
            }
            if kind == "peers:grok:sessions" {
                peer.grok_review = None;
                let reply = self.grok_sessions(peer, msg).await;
                return send(&peer.out, reply).await;
            }
            if kind == "peers:grok:launch" {
                peer.grok_review = None;
                let reply = self.grok_launch(peer, msg).await;
                return send(&peer.out, reply).await;
            }
            if kind == "peers:grok:connect" {
                peer.grok_review = None;
                let reply = self.grok_connect(peer, msg).await;
                return send(&peer.out, reply).await;
            }
            if kind == "peers:grok:permission" {
                peer.grok_review = None;
                let reply = self.grok_permission(peer, msg).await;
                return send(&peer.out, reply).await;
            }
            if let Some(mut reply) = self.peers.handle(msg, pinned, &busy).await {
                if kind == "peers:grok:status"
                    && self.grok.is_some()
                    && reply["result"]["published"] == true
                {
                    reply["result"]["guarded_setup"] = true.into();
                    reply["result"]["guarded_sessions"] = true.into();
                    reply["result"]["guarded_launch"] = true.into();
                    if cfg!(unix) {
                        peer.grok_control.status(&mut reply["result"]);
                    }
                }
                return send(out, reply).await;
            }
        }
        if kind.starts_with("automation:") || kind == "automations:history" {
            if self.trial
                && !matches!(
                    kind,
                    "automation:list" | "automations:history" | "automation:run:get"
                )
            {
                return send(out,json!({"type":"automation:error","request_id":msg["request_id"],
                    "action":kind.strip_prefix("automation:").unwrap_or_default(),"error":"trial_profile"})).await;
            }
            return self.automation(peer, msg).await;
        }
        if let Some(reply) = self.work.handle(msg, &peer.viewed).await {
            return send(out, reply).await;
        }
        if let Some(reply) = self.store.reader().handle(msg, pinned).await {
            return send(out, reply).await;
        }
        match kind {
            "ping" => {
                let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs_f64();
                send(out, json!({"type":"pong","t":now})).await
            }
            "chat:sessions" => self.list(peer).await,
            "desktop:status" | "desktop:permissions:request" => {
                self.desktop_status(peer, msg).await
            }
            "capabilities:get" => self.capabilities(peer, msg).await,
            "tools:get" => {
                let mut reply = self
                    .integrations
                    .settings(
                        &self.tools,
                        &peer.viewed,
                        self.browser.clone(),
                        self.reviews.enabled(peer, review::Channel::Patch),
                        self.reviews.enabled(peer, review::Channel::Desktop),
                    )
                    .await?;
                reply["searxng_review"] = (peer.pinned.is_none() && !self.trial).into();
                if msg.get("parked_queue").is_some() {
                    peer.parked_catalog_review = self
                        .review_parked_catalog(peer, msg, &reply["catalog"])
                        .await
                        .ok();
                    if let Some(review) = &peer.parked_catalog_review {
                        reply["parked_review"] = review.preview();
                    }
                }
                reply["chat_id"] = peer.viewed.clone().into();
                reply["request_id"] = request.into();
                send(out, reply).await
            }
            "chat:session:rename" | "chat:session:archive" | "chat:session:pin" => {
                self.edit_session(peer, msg).await
            }
            "chat:session:annotate" => self.annotate(peer, msg).await,
            "chat:project:set" => self.project(peer, msg).await,
            "kernel:continuity:get"
            | "kernel:continuity:set"
            | "kernel:checkpoint"
            | "kernel:capsule:create"
            | "kernel:capsule:inspect"
            | "kernel:capsule:restore"
            | "kernel:capsule:fork" => self.continuity(peer, msg).await,
            "kernel:recent:get" => self.recent_cells(peer, msg).await,
            "kernel:cell:review" | "kernel:cell:confirm" => {
                self.reviewed_cell_control(peer, msg).await
            }
            "kernel:get" | "kernel:history" | "kernel:namespace" => {
                self.inspect_kernel(peer, msg).await
            }
            "kernel:restart" | "kernel:interrupt" | "kernel:notebook:export" => {
                self.kernel_command(peer, msg).await
            }
            "kernel:inventory:get" => self.inventory(peer, msg).await,
            "kernel:release:review" | "kernel:release:confirm" => {
                self.reviewed_kernel_release(peer, msg).await
            }
            "kernel:release" => self.release(peer, msg).await,
            "chat:session:get" => {
                let viewed = if id.is_empty() {
                    peer.viewed.clone()
                } else {
                    id.to_owned()
                };
                self.session(peer, &viewed, None).await
            }
            "chat:session:new" | "chat:session:switch" => self.navigate(peer, msg).await,
            "chat:runtime:mutation:set" => self.change_mutation(peer, msg).await,
            "chat:runtime:action" => self.runtime_action(peer, msg).await,
            "chat:runtime:get" => {
                let chat = [id, sid, &peer.viewed]
                    .into_iter()
                    .find(|s| !s.is_empty())
                    .unwrap_or_default();
                ensure!(self.has_session(chat).await, "missing session");
                let reply = json!({"type":"chat:runtime","session_id":chat,"id":chat,
                    "request_id":request,"runtime":self.snapshot(chat).await});
                send(out, reply).await
            }
            "model:options" | "config:get" | "chat:context" | "session:settings:get" => {
                self.read_settings(peer, msg).await
            }
            "mode:set" | "reasoning:effort:set" => self.change_model(peer, msg).await,
            "goal:submit" | "goal:current:get" | "goal:control" => {
                self.goal_command(peer, msg).await
            }
            "chat" => self.submit(peer, msg).await,
            "cancel" => {
                let Some(_access) = self.claim_window(sid, &peer.id) else {
                    return send(
                        out,
                        json!({"type":"cancelling","accepted":false,
                        "error":"window_not_owner","session_id":sid,"request_id":request}),
                    )
                    .await;
                };
                let (accepted, pending) = self.cancel(sid, msg, out);
                peer.speech.stop_reply(sid, msg);
                if accepted {
                    self.pause_after_stop(sid).await;
                }
                if let Some(reply) = pending {
                    send(out, reply).await?;
                }
                Ok(())
            }
            _ => {
                send(
                    out,
                    json!({"type":"error","error":"unsupported_operation","request_id":request}),
                )
                .await
            }
        }
    }

    fn cancel(&self, sid: &str, msg: &Value, out: &mpsc::Sender<Value>) -> (bool, Option<Value>) {
        let active = self.active.lock().unwrap();
        let current = active.get(sid).filter(|run| {
            !run.finalizing
                && !run.ticket.is_empty()
                && run.id == msg["run_id"]
                && run.admission == msg["admission_id"]
        });
        let reply = json!({"type":"cancelling","session_id":sid,"run_id":msg["run_id"],
            "admission_id":msg["admission_id"],"request_id":msg["request_id"],"accepted":current.is_some()});
        let pending = out.try_send(reply).err().map(|e| e.into_inner());
        if let Some(run) = current {
            run.cancel.send_replace(true);
        }
        (current.is_some(), pending)
    }
}
