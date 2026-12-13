use super::{execution, field, secret, send, ActiveRuns, Peer, Run};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;
use variant1_host::sessions::SessionStore;
use variant1_runtime::{
    artifacts::files::Directory,
    bridge::Cancellation,
    broker::{ToolCall, ToolRegistry},
    kernel::KernelManager,
};

const LIMIT: Duration = Duration::from_secs(120);

struct Proposal {
    request: String,
    run: String,
    admission: String,
    approval: String,
    digest: String,
    deadline: Instant,
    answer: Option<oneshot::Sender<bool>>,
}

struct Window {
    chat: String,
    pending: Option<Proposal>,
}

#[derive(Default, Clone)]
pub(super) struct Reviews(Arc<Mutex<HashMap<String, Window>>>);

struct Outstanding {
    windows: Reviews,
    owner: String,
    request: String,
    chat: String,
    out: mpsc::Sender<Value>,
}

impl Drop for Outstanding {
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
            let _ = self.out.try_send(json!({"type":"patch:review:closed",
                "request_id":self.request,"chat_id":self.chat}));
        }
    }
}

struct Policy {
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
            "patch workspace changed"
        );
        Ok(())
    }

    fn current(&self, call: &ToolCall, cancel: &Cancellation) -> Result<Run> {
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
            .context("patch review requires an active interactive turn")
    }

    async fn review(&self, call: ToolCall, preview: Value, cancel: Cancellation) -> Result<Value> {
        ensure!(
            preview["schema"] == "variant1.patch-review.v1"
                && preview["complete"] == true
                && preview["chat_id"] == call.chat_id
                && preview["run_id"] == call.run_id
                && preview["kernel_generation"] == call.generation
                && preview["workspace_revision"] == call.workspace_revision
                && preview["workspace_root_ids"] == call.workspace_root_ids
                && preview["origin"] == call.origin
                && preview["scope"] == call.owner["scope"]
                && preview["cwd"].as_str().map(std::path::Path::new) == Some(call.cwd.as_path())
                && preview["files"]
                    .as_array()
                    .is_some_and(|files| (1..=50).contains(&files.len())),
            "incomplete patch review"
        );
        self.validate(&call).await?;
        let run = self.current(&call, &cancel)?;
        let mut stop = run.cancel.subscribe();
        let request = secret()?;
        let deadline = Instant::now() + LIMIT;
        let (answer, decision) = oneshot::channel();
        let approval = field(&preview, "approval_id").to_owned();
        let digest = field(&preview, "preview_digest").to_owned();
        ensure!(
            !approval.is_empty() && digest.len() == 64,
            "patch identity missing"
        );
        {
            let mut windows = self.windows.0.lock().unwrap();
            let window = windows
                .get_mut(&run.owner)
                .filter(|w| w.chat == call.chat_id && w.pending.is_none())
                .context("patch reviewer unavailable")?;
            ensure!(!*stop.borrow() && !cancel.is_cancelled(), "patch cancelled");
            let frame = json!({"type":"patch:review:request","request_id":request,
                "chat_id":call.chat_id,"run_id":run.id,"admission_id":run.admission,
                "remaining_ms":LIMIT.as_millis(),"preview":preview});
            run.out
                .try_send(frame)
                .map_err(|_| anyhow::anyhow!("patch reviewer busy"))?;
            window.pending = Some(Proposal {
                request: request.clone(),
                run: run.id.clone(),
                admission: run.admission.clone(),
                approval: approval.clone(),
                digest: digest.clone(),
                deadline,
                answer: Some(answer),
            });
        }
        let _guard = Outstanding {
            windows: self.windows.clone(),
            owner: run.owner.clone(),
            request: request.clone(),
            chat: call.chat_id.clone(),
            out: run.out.clone(),
        };
        let approved = tokio::select! {
            biased;
            _ = cancel.cancelled() => false,
            _ = stop.wait_for(|v|*v) => false,
            _ = tokio::time::sleep_until(deadline) => false,
            value = decision => value.unwrap_or(false),
        };
        if !approved {
            return Ok(json!({"approved":false}));
        }
        self.validate(&call).await?;
        let current = self.current(&call, &cancel)?;
        ensure!(
            current.owner == run.owner
                && current.admission == run.admission
                && Instant::now() < deadline
                && self
                    .windows
                    .0
                    .lock()
                    .unwrap()
                    .get(&current.owner)
                    .is_some_and(|window| window.chat == call.chat_id
                        && window
                            .pending
                            .as_ref()
                            .is_some_and(|p| p.request == request)),
            "patch review expired"
        );
        Ok(json!({"approved":true,"approval_id":approval,"preview_digest":digest}))
    }
}

impl Reviews {
    pub(super) fn register(
        &self,
        registry: &mut ToolRegistry,
        active: ActiveRuns,
        store: SessionStore,
        kernels: KernelManager,
        home: PathBuf,
    ) -> Result<()> {
        let policy = Arc::new(Policy {
            windows: self.clone(),
            active,
            store,
            kernels,
            home,
        });
        registry.review_patch(move |call, preview, cancel| {
            let policy = policy.clone();
            Box::pin(async move { policy.review(call, preview, cancel).await })
        })
    }

    pub(super) fn enabled(&self, peer: &Peer) -> bool {
        self.0
            .lock()
            .unwrap()
            .get(&peer.id)
            .is_some_and(|w| w.chat == peer.viewed)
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

    fn answer(&self, peer: &Peer, msg: &Value) -> bool {
        let mut windows = self.0.lock().unwrap();
        let Some(p) = windows
            .get_mut(&peer.id)
            .filter(|window| window.chat == peer.viewed)
            .and_then(|window| window.pending.as_mut())
            .filter(|p| msg["request_id"] == p.request)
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

    pub(super) async fn handle(&self, peer: &Peer, msg: &Value) -> Result<()> {
        let request = field(msg, "request_id");
        let main = peer.pinned.is_none() && !request.is_empty() && request.len() <= 512;
        let frame = if msg["type"] == "patch:review:register" {
            if main {
                self.0
                    .lock()
                    .unwrap()
                    .entry(peer.id.clone())
                    .or_insert_with(|| Window {
                        chat: peer.viewed.clone(),
                        pending: None,
                    });
            }
            json!({"type":"patch:review:registered","request_id":request,"ok":main})
        } else {
            let accepted = main && msg["type"] == "patch:review:response" && self.answer(peer, msg);
            json!({"type":"patch:review:ack","request_id":request,"accepted":accepted,
                "approved":accepted && msg["approved"] == true})
        };
        send(&peer.out, frame).await
    }
}
