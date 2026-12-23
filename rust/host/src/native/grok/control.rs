mod identity;
mod monitor;
mod permission;

use super::{
    field, files, secret, Config, Context, Instant, Native, Peer, Result, Value, Weak, LIFETIME,
};
use anyhow::ensure;
use identity::Endpoint;
use serde_json::json;
use std::{
    collections::HashSet,
    path::PathBuf,
    sync::{Arc, Mutex},
};
use variant1_host::{peers::PeerService, sessions::SessionStore};

pub(super) type Registry = Arc<Mutex<HashSet<String>>>;

struct Claim(Registry, String);

impl Drop for Claim {
    fn drop(&mut self) {
        if let Ok(mut active) = self.0.lock() {
            active.remove(&self.1);
        }
    }
}

#[derive(Clone)]
struct Route {
    chat: String,
    session: String,
    profile: String,
    epoch: i64,
    review: String,
    registry: PeerService,
    store: SessionStore,
    home: PathBuf,
    workspace: (PathBuf, Value),
    scope: Weak<()>,
}

impl Route {
    fn verify(&self, config: &Config) -> Result<Endpoint> {
        ensure!(
            self.scope.upgrade().is_some()
                && crate::native::execution::workspace(&self.store, &self.chat, &self.home)?
                    == self.workspace,
            "view changed"
        );
        let (pid, started, cwd) = self.registry.grok_runtime(
            &self.chat,
            &self.session,
            &self.profile,
            self.epoch,
            &self.review,
        )?;
        ensure!(cwd == self.workspace.0, "working directory changed");
        identity::endpoint(config, pid, started)
    }

    fn binding(&self) -> String {
        format!("session_{}", self.session)
    }

    fn receipt(&self, connected: bool) -> Value {
        json!({"viewer_chat_id":self.chat,"profile_id":self.profile,"binding_id":self.binding(),
            "session_id":self.session,"connection_epoch":self.epoch,"connected":connected})
    }
}

struct Review {
    route: Route,
    endpoint: Endpoint,
    state: files::Snapshot,
    request: String,
    proof: String,
    ends: Instant,
}

#[derive(Default)]
pub(in crate::native) struct Panel {
    review: Option<Review>,
    active: Option<monitor::Attached>,
}

impl Panel {
    fn reap(&mut self) {
        if self.active.as_ref().is_some_and(|c| !c.live()) {
            self.active = None;
        }
    }

    pub(in crate::native) fn status(&mut self, status: &mut Value) {
        self.reap();
        status["guarded_connect"] = true.into();
        status["guarded_permission"] = true.into();
        status["pending_permissions"] = json!([]);
        let Some(rows) = status["items"].as_array_mut() else {
            return;
        };
        let mut found = false;
        for row in rows {
            row["controller_connected"] = false.into();
            if let Some(c) = self.active.as_ref().filter(|a| {
                row["status"] == "connected"
                    && row["session_id"] == a.route.session
                    && row["connection_epoch"] == a.route.epoch
                    && row["review_id"] == a.route.review
            }) {
                row["controller_connected"] = true.into();
                row["controller_id"] = c.id.clone().into();
                found = true;
            }
        }
        if !found {
            self.active = None;
        } else if let Some(controller) = &self.active {
            status["pending_permissions"] = controller.permissions();
        }
    }
}

impl Native {
    pub(in crate::native) async fn grok_connect(&self, peer: &mut Peer, msg: &Value) -> Value {
        let mut reply = json!({"type":"peers:result","operation":"grok:connect","chat_id":peer.viewed,
            "request_id":field(msg,"request_id"),"ok":false});
        let mut started = false;
        match self.adjust_controller(peer, msg, &mut started).await {
            Ok(result) => {
                reply["ok"] = true.into();
                reply["result"] = result;
            }
            Err(_) if started => {
                reply["error"] = json!({"code":"grok_connect_unconfirmed","commit_state":"unknown",
                "message":"Refresh the live session list to check the controller."})
            }
            Err(_) => {
                reply["error"] = json!({"code":"grok_connect_unavailable","commit_state":"not_committed",
                "message":"Refresh Grok connections and check the active workspace and runtime."})
            }
        }
        reply
    }

    async fn adjust_controller(
        &self,
        peer: &mut Peer,
        msg: &Value,
        started: &mut bool,
    ) -> Result<Value> {
        let panel = &mut peer.grok_control;
        let pending = panel.review.take();
        panel.reap();
        let request = field(msg, "request_id");
        let count = msg.as_object().context("invalid request")?.len();
        let chat = &peer.viewed;
        ensure!(
            cfg!(unix)
                && super::sessions::id(request)
                && msg["request_id"] == request
                && msg["chat_id"] == *chat,
            "invalid request"
        );
        let config = self.grok.clone().context("not configured")?;
        if msg["disconnect"] == true {
            let live = panel.active.as_ref().context("not connected")?;
            let r = &live.route;
            ensure!(
                count == 8
                    && msg["binding_id"] == r.binding()
                    && msg["expected_controller_id"] == live.id
                    && msg["expected_connection_epoch"] == r.epoch
                    && msg["expected_profile_id"] == r.profile,
                "wrong controller"
            );
            let result = r.receipt(false);
            *started = true;
            panel
                .active
                .take()
                .context("missing controller")?
                .close()
                .await?;
            return Ok(result);
        }
        ensure!(panel.active.is_none(), "disconnect current session first");
        if msg["review"] == true {
            let session = field(msg, "binding_id")
                .strip_prefix("session_")
                .context("missing binding")?;
            ensure!(
                count == 8
                    && super::sessions::id(session)
                    && !session.starts_with('-')
                    && msg["binding_id"] == format!("session_{session}"),
                "invalid binding"
            );
            let r = Route {
                chat: chat.clone(),
                session: session.into(),
                profile: field(msg, "expected_profile_id").into(),
                epoch: msg["expected_connection_epoch"]
                    .as_i64()
                    .context("missing epoch")?,
                review: field(msg, "expected_review_id").into(),
                scope: self.review_scope(chat, &peer.id).context("owner changed")?,
                registry: self.peers.clone(),
                store: self.store.clone(),
                home: self.home.clone(),
                workspace: self.workspace(chat).await?,
            };
            ensure!(
                msg["expected_review_id"] == r.review && msg["expected_profile_id"] == r.profile,
                "invalid identity"
            );
            let inspect = r.clone();
            let reader = config.clone();
            let (endpoint, state) = tokio::task::spawn_blocking(move || -> Result<_> {
                Ok((inspect.verify(&reader)?, reader.snapshot()?))
            })
            .await??;
            let proof = secret()?;
            let result = json!({"review":{"schema":"variant1.grok-connect.v1","review_id":proof,"expires_in_ms":LIFETIME.as_millis(),
                "profile_id":r.profile,"executable":config.executable,"executable_sha256":state.digest,"home":config.home,
                "cwd":files::text(&r.workspace.0)?,"binding_id":r.binding(),"session_id":r.session,"connection_epoch":r.epoch,
                "leader_pid":endpoint.pid}});
            panel.review = Some(Review {
                route: r,
                state,
                endpoint,
                proof,
                request: request.into(),
                ends: Instant::now() + LIFETIME,
            });
            return Ok(result);
        }
        let grant = pending.context("no review")?;
        ensure!(
            count == 6
                && msg["confirmed"] == true
                && request != grant.request
                && msg["review_id"] == grant.proof
                && msg["expected_profile_id"] == grant.route.profile
                && Instant::now() < grant.ends,
            "stale review"
        );
        let route = grant.route;
        let control = Claim::reserve(&config, &route)?;
        let result = route.receipt(true);
        let out = peer.out.clone();
        let stop = self.stopping.clone();
        let inspect = route.clone();
        let reader = config.clone();
        let until = grant.ends;
        let target = grant.endpoint.clone();
        let checked = tokio::task::spawn_blocking(move || -> Result<_> {
            ensure!(
                reader.snapshot()? == grant.state
                    && inspect.verify(&reader)? == target
                    && Instant::now() < until,
                "changed before attach"
            );
            Ok((control, grant.state.digest))
        })
        .await??;
        *started = true;
        let monitor = tokio::task::spawn_blocking(move || {
            let (claim, digest) = checked;
            let online = || !out.is_closed() && !*stop.borrow() && route.scope.upgrade().is_some();
            let valid = || online() && route.verify(&config).is_ok_and(|e| e == grant.endpoint);
            let agent = config.attach(
                &grant.endpoint.socket,
                &route.workspace.0,
                &route.session,
                &digest,
                &valid,
            )?;
            ensure!(valid(), "stale connection");
            monitor::Attached::start(route, grant.endpoint, config, agent, claim, stop)
        })
        .await??;
        panel.active = Some(monitor);
        Ok(result)
    }
}

impl Claim {
    fn reserve(c: &Config, r: &Route) -> Result<Self> {
        ensure!(
            c.controls
                .lock()
                .ok()
                .context("registry unavailable")?
                .insert(r.session.clone()),
            "already controlled"
        );
        Ok(Self(c.controls.clone(), r.session.clone()))
    }
}
