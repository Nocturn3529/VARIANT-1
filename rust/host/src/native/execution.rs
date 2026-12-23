use super::{field, send, Native, Peer};
use anyhow::{ensure, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use variant1_host::sessions::SessionStore;
use variant1_runtime::execution_ws;

pub(super) fn workspace(store: &SessionStore, chat: &str, home: &Path) -> Result<(PathBuf, Value)> {
    let head = store.head(chat)?;
    let (binding, project) = store.project_workspace(chat)?;
    let root = match project {
        Some(root) => root,
        None => {
            ensure!(
                home.is_absolute() && home.is_dir(),
                "chat project unavailable"
            );
            home.canonicalize()?
        }
    };
    let namespace = json!({
        "work_scope":{"chat_id":chat, "conversation_id":head.conversation_id, "branch_id":head.branch_id,
            "workspace_revision":binding["project_revision"]},
        "workspace_root_ids":[root],
    });
    Ok((root, namespace))
}

impl Native {
    pub(super) async fn workspace(&self, chat: &str) -> Result<(PathBuf, Value)> {
        let chat = chat.to_owned();
        let home = self.home.clone();
        self.db(move |store| workspace(&store, &chat, &home)).await
    }

    pub(super) async fn execution(self: &Arc<Self>, peer: &Peer, msg: &Value) -> Result<()> {
        let chat = field(msg, "chat_id");
        let reply = |reason: &str, error: &str| execution_ws::rejected(msg, reason, error);
        if chat.is_empty() {
            return send(
                &peer.out,
                reply("execution_chat_id_required", "chat_id is required")?,
            )
            .await;
        }
        if !self.has_session(chat).await {
            return send(
                &peer.out,
                reply("execution_chat_unknown", "execution chat does not exist")?,
            )
            .await;
        }
        let cwd = if execution_ws::needs_project(msg) {
            match self.workspace(chat).await {
                Ok((cwd, _)) => cwd,
                Err(_) => {
                    return send(
                        &peer.out,
                        reply("execution_project_unavailable", "chat project unavailable")?,
                    )
                    .await
                }
            }
        } else {
            self.home.clone()
        };
        let viewer = || {
            let sockets = self.listeners.lock().ok()?;
            let socket = sockets.get(&peer.id)?;
            super::windows::inline(&sockets, chat, &peer.id)
                .then(|| Arc::downgrade(&socket.review_scope))
        };
        let resizing = execution_ws::guarded_resize(msg);
        let typing = execution_ws::guarded_input(msg);
        let (reservation, scope) = if resizing || typing {
            let Some((claim, scope)) = self.claim_window(chat, &peer.id).zip(viewer()) else {
                return send(
                    &peer.out,
                    reply(
                        "window_not_owner",
                        if typing {
                            "terminal input requires the current chat owner"
                        } else {
                            "terminal resize requires the current chat owner"
                        },
                    )?,
                )
                .await;
            };
            (Some(claim), Some(scope))
        } else {
            (None, None)
        };
        let service = self.tools.execution();
        let waiting = msg["type"] == "process:wait";
        let slot = if waiting {
            let Ok(slot) = self.waiters.clone().try_acquire_owned() else {
                return send(
                    &peer.out,
                    reply("execution_busy", "too many pending process waits")?,
                )
                .await;
            };
            Some(slot)
        } else {
            None
        };
        let message = msg.clone();
        let chat = chat.to_owned();
        let out = peer.out.clone();
        let stop = self.stopping.subscribe();
        let task = tokio::task::spawn_blocking(move || {
            let _slot = slot;
            execution_ws::dispatch(&service, &message, &chat, &cwd, &|| {
                *stop.borrow()
                    || out.is_closed()
                    || scope
                        .as_ref()
                        .is_some_and(|scope| scope.strong_count() == 0)
            })
        });
        if waiting {
            let out = peer.out.clone();
            let failure = reply("execution_wait_failed", "process wait did not complete")?;
            tokio::spawn(async move {
                let response = match task.await {
                    Ok(Ok(response)) => response,
                    _ => failure,
                };
                let _ = send(&out, response).await;
            });
            Ok(())
        } else {
            let mut response = match task.await {
                Ok(Ok(response)) => response,
                _ if typing => reply(
                    "ExecutionOutcomeUnconfirmed",
                    "terminal input outcome unconfirmed",
                )?,
                _ if resizing => reply(
                    "ExecutionOutcomeUnconfirmed",
                    "terminal resize outcome unconfirmed",
                )?,
                Ok(Err(error)) => return Err(error),
                Err(error) => return Err(error.into()),
            };
            drop(reservation);
            if response["type"] == "execution:snapshot" {
                let owner = viewer().is_some();
                response["guarded_resize"] = owner.into();
                response["guarded_input"] = owner.into();
            }
            send(&peer.out, response).await
        }
    }
}
