use super::{execution, field, secret, send, ActiveRuns, Peer, Run};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::time::Instant;
use variant1_host::sessions::SessionStore;
use variant1_runtime::{
    artifacts::files::Directory, bridge::Cancellation, broker::ToolCall, kernel::KernelManager,
};

const LIMIT: Duration = Duration::from_secs(120);

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum Channel {
    Patch,
    Desktop,
}

impl Channel {
    fn event(self, event: &str) -> String {
        let service = match self {
            Self::Patch => "patch",
            Self::Desktop => "desktop",
        };
        format!("{service}:review:{event}")
    }
}

struct Proposal {
    channel: Channel,
    request: String,
    run: String,
    admission: String,
    approval: String,
    digest: String,
    deadline: Instant,
    answer: Option<oneshot::Sender<bool>>,
}

struct Window {
    registered: Vec<Channel>,
    chat: String,
    pending: Option<Proposal>,
}

#[derive(Default, Clone)]
pub(super) struct Reviews(Arc<Mutex<HashMap<String, Window>>>);

pub(super) struct Grant {
    channel: Channel,
    run: Run,
    active: ActiveRuns,
    cancel: Cancellation,
    deadline: Instant,
    windows: Reviews,
    owner: String,
    request: String,
    chat: String,
}

impl Grant {
    pub(super) fn valid(&self) -> bool {
        if self.cancel.is_cancelled()
            || self.run.out.is_closed()
            || *self.run.cancel.borrow()
            || Instant::now() >= self.deadline
        {
            return false;
        }
        let runs = self.active.lock().unwrap();
        runs.get(&self.chat).is_some_and(|r| {
            r.owner == self.owner
                && r.id == self.run.id
                && r.admission == self.run.admission
                && !r.finalizing
        }) && self
            .windows
            .0
            .lock()
            .unwrap()
            .get(&self.owner)
            .is_some_and(|w| {
                w.chat == self.chat
                    && w.pending.as_ref().is_some_and(|p| {
                        p.channel == self.channel && p.request == self.request && p.answer.is_none()
                    })
            })
    }
}

impl Drop for Grant {
    fn drop(&mut self) {
        let mut windows = self.windows.0.lock().unwrap();
        if let Some(window) = windows.get_mut(&self.owner) {
            if window
                .pending
                .as_ref()
                .is_some_and(|p| p.request == self.request)
            {
                window.pending.take();
            }
            let _ = self
                .run
                .out
                .try_send(json!({"type":self.channel.event("closed"),
                "request_id":self.request,"chat_id":self.chat}));
        }
    }
}

#[derive(Clone)]
pub(super) struct Policy {
    windows: Reviews,
    active: ActiveRuns,
    store: SessionStore,
    kernels: KernelManager,
    home: PathBuf,
}

impl Policy {
    async fn validate(&self, call: &ToolCall) -> Result<()> {
        let store = self.store.clone();
        let kernels = self.kernels.clone();
        let home = self.home.clone();
        let chat = call.chat_id.clone();
        let (root, namespace, generation) = tokio::task::spawn_blocking(move || {
            let (root, namespace) = execution::workspace(&store, &chat, &home)?;
            ensure!(!store.is_gateway(&chat)?, "interactive chat required");
            let root = Directory::open(&root, false)?.path;
            Ok::<_, anyhow::Error>((root, namespace, kernels.generation(&chat)?))
        })
        .await??;
        let scope = &call.owner["scope"];
        let work = &namespace["work_scope"];
        ensure!(
            root == call.cwd
                && call.origin["run_id"] == call.run_id
                && scope["chat_id"] == call.chat_id
                && scope["conversation_id"] == work["conversation_id"]
                && scope["branch_id"] == work["branch_id"]
                && scope["workspace_revision"] == call.workspace_revision
                && work["workspace_revision"].as_u64().unwrap_or_default()
                    == call.workspace_revision
                && namespace["workspace_root_ids"] == call.workspace_root_ids
                && scope["kernel_generation"] == generation
                && call.generation == generation,
            "review workspace changed"
        );
        Ok(())
    }

    pub(super) fn current(&self, call: &ToolCall, cancel: &Cancellation) -> Result<Run> {
        self.active
            .lock()
            .unwrap()
            .get(&call.chat_id)
            .filter(|run| {
                run.id == call.run_id
                    && !run.ticket.is_empty()
                    && !run.finalizing
                    && !*run.cancel.borrow()
                    && !cancel.is_cancelled()
                    && !run.out.is_closed()
            })
            .cloned()
            .context("review requires an active interactive turn")
    }

    pub(super) fn deliver(&self, call: &ToolCall, image: Value) -> Result<()> {
        let active = self.active.lock().unwrap();
        let run = active
            .get(&call.chat_id)
            .filter(|run| {
                run.id == call.run_id
                    && !run.finalizing
                    && !run.out.is_closed()
                    && !*run.cancel.borrow()
                    && !run.ticket.is_empty()
            })
            .context("inactive desktop capture")?;
        let windows = self.windows.0.lock().unwrap();
        ensure!(windows.get(&run.owner).is_some_and(|w|
            w.chat == call.chat_id && w.registered.contains(&Channel::Desktop)
        ), "desktop capture owner changed");
        run.images.deliver(&call.origin, image)
    }

    pub(super) async fn review(
        &self,
        channel: Channel,
        call: &ToolCall,
        preview: Value,
        cancel: &Cancellation,
    ) -> Result<Option<Arc<Grant>>> {
        self.validate(call).await?;
        let run = self.current(call, cancel)?;
        if channel == Channel::Desktop {
            ensure!(
                preview["admission_id"] == run.admission,
                "review admission changed"
            );
        }
        let mut stop = run.cancel.subscribe();
        let request = secret()?;
        let deadline = Instant::now() + LIMIT;
        let (answer, decision) = oneshot::channel();
        let approval = field(&preview, "approval_id").to_owned();
        let digest = field(&preview, "preview_digest").to_owned();
        ensure!(
            !approval.is_empty() && digest.len() == 64,
            "review identity missing"
        );
        {
            let mut windows = self.windows.0.lock().unwrap();
            let window = windows
                .get_mut(&run.owner)
                .filter(|w| {
                    w.chat == call.chat_id && w.pending.is_none() && w.registered.contains(&channel)
                })
                .context("review reviewer unavailable")?;
            ensure!(
                !*stop.borrow() && !cancel.is_cancelled(),
                "review cancelled"
            );
            let frame = json!({"type":channel.event("request"),"request_id":request,
                "chat_id":call.chat_id,"run_id":run.id,"admission_id":run.admission,
                "remaining_ms":LIMIT.as_millis(),"preview":preview});
            run.out
                .try_send(frame)
                .map_err(|_| anyhow::anyhow!("review reviewer busy"))?;
            window.pending = Some(Proposal {
                channel,
                request: request.clone(),
                run: run.id.clone(),
                admission: run.admission.clone(),
                approval,
                digest,
                deadline,
                answer: Some(answer),
            });
        }
        let grant = Grant {
            channel,
            active: self.active.clone(),
            run: run.clone(),
            deadline,
            cancel: cancel.clone(),
            windows: self.windows.clone(),
            owner: run.owner.clone(),
            request,
            chat: call.chat_id.clone(),
        };
        let approved = tokio::select! {
            biased;
            _ = cancel.cancelled() => false,
            _ = stop.wait_for(|v|*v) => false,
            _ = tokio::time::sleep_until(deadline) => false,
            value = decision => value.unwrap_or(false),
        };
        if !approved {
            return Ok(None);
        }
        self.validate(call).await?;
        ensure!(grant.valid(), "review expired");
        Ok(Some(Arc::new(grant)))
    }
}

impl Reviews {
    pub(super) fn policy(
        &self,
        active: ActiveRuns,
        store: SessionStore,
        kernels: KernelManager,
        home: PathBuf,
    ) -> Policy {
        Policy {
            windows: self.clone(),
            active,
            store,
            kernels,
            home,
        }
    }

    pub(super) fn enabled(&self, peer: &Peer, channel: Channel) -> bool {
        self.0
            .lock()
            .unwrap()
            .get(&peer.id)
            .is_some_and(|w| w.chat == peer.viewed && w.registered.contains(&channel))
    }

    pub(super) fn navigate(&self, owner: &str, chat: &str) {
        if let Some(window) = self.0.lock().unwrap().get_mut(owner) {
            window.pending.take();
            window.chat = chat.to_owned();
        }
    }

    pub(super) fn disconnect(&self, owner: &str) {
        self.0.lock().unwrap().remove(owner);
    }

    fn answer(&self, channel: Channel, peer: &Peer, msg: &Value) -> bool {
        let mut windows = self.0.lock().unwrap();
        let Some(p) = windows
            .get_mut(&peer.id)
            .filter(|window| window.chat == peer.viewed && window.registered.contains(&channel))
            .and_then(|window| window.pending.as_mut())
            .filter(|p| p.channel == channel && msg["request_id"] == p.request)
        else {
            return false;
        };
        let Some(answer) = p.answer.take() else {
            return false;
        };
        if Instant::now() >= p.deadline
            || msg["chat_id"] != peer.viewed
            || msg["run_id"] != p.run
            || msg["admission_id"] != p.admission
            || msg["approval_id"] != p.approval
            || msg["preview_digest"] != p.digest
        {
            return false;
        }
        msg["approved"]
            .as_bool()
            .is_some_and(|v| answer.send(v).is_ok())
    }

    pub(super) async fn handle(&self, channel: Channel, peer: &Peer, msg: &Value) -> Result<()> {
        let request = field(msg, "request_id");
        let main = peer.pinned.is_none() && !request.is_empty() && request.len() <= 512;
        let frame = if msg["type"] == channel.event("register") {
            if main {
                let mut windows = self.0.lock().unwrap();
                let window = windows.entry(peer.id.clone()).or_insert_with(|| Window {
                    chat: peer.viewed.clone(),
                    registered: Vec::new(),
                    pending: None,
                });
                if !window.registered.contains(&channel) {
                    window.registered.push(channel);
                }
            }
            json!({"type":channel.event("registered"),"request_id":request,"ok":main})
        } else {
            let accepted =
                main && msg["type"] == channel.event("response") && self.answer(channel, peer, msg);
            json!({"type":channel.event("ack"),"request_id":request,"accepted":accepted,
                "approved":accepted && msg["approved"] == true})
        };
        send(&peer.out, frame).await
    }
}
