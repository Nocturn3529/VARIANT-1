use super::{preview, Native, Peer};
use crate::native::review::{Channel, Grant, Policy};
use anyhow::{ensure, Result};
use serde_json::{json, Value};
use std::sync::Arc;
use variant1_desktop_control::DesktopControl;
use variant1_runtime::{
    artifacts::ArtifactStore, bridge::Cancellation, broker::ToolCall, computer::Computer,
};

struct Waiting<'a>(&'a Cancellation);

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.set_waiting_for_user(false);
    }
}

async fn authorize(
    policy: &Policy,
    call: &ToolCall,
    request: &Value,
    cancel: &Cancellation,
) -> Result<Option<Arc<Grant>>> {
    let run = policy.current(call, cancel)?;
    let binding = &request["binding"];
    ensure!(
        binding["chat_id"] == call.chat_id
            && binding["run_id"] == call.run_id
            && binding["generation"] == call.generation
            && request["action"] == call.args["operation"],
        "Desktop operation is no longer current."
    );
    let preview = preview::make(
        request,
        preview::Owner {
            chat: &call.chat_id,
            run: &run.id,
            admission: &run.admission,
            generation: call.generation,
            workspace_revision: call.workspace_revision,
        },
    )?;
    cancel.set_waiting_for_user(true);
    let _waiting = Waiting(cancel);
    policy.review(Channel::Desktop, call, preview, cancel).await
}

fn failure(request: &Value, phase: &str) -> Value {
    json!({"ok":false,"phase":phase,"operation_id":request["operation_id"]})
}

fn execute(
    request: &Value,
    cancelled: impl Fn() -> bool,
    driver: impl FnOnce(&Value, &dyn Fn() -> bool) -> Result<Value>,
) -> Value {
    if cancelled() {
        return failure(request, "stale");
    }
    if let Ok(reply) = driver(request, &cancelled) {
        if !cancelled() && reply["operation_id"] == request["operation_id"] {
            if reply["ok"] == true && reply.get("phase").is_none() && reply.get("error").is_none() {
                return reply;
            }
            if reply["ok"] == false
                && reply.get("input_sent").is_none_or(|v| *v == false)
                && ["view", "windows", "data_b64"]
                    .iter()
                    .all(|k| reply.get(k).is_none())
            {
                if let Some(phase @ ("stale" | "denied")) = reply["phase"].as_str() {
                    return failure(request, phase);
                }
            }
        }
    }
    failure(request, "unknown_effect")
}

pub(in crate::native) fn computer(
    store: Arc<ArtifactStore>,
    policy: Policy,
    control: Arc<DesktopControl>,
) -> Computer {
    let images = policy.clone();
    Computer::new(store, move |call, request, cancel| {
        let policy = policy.clone();
        let control = control.clone();
        Box::pin(async move {
            let Ok(Some(grant)) = authorize(&policy, &call, &request, &cancel).await else {
                return Ok(failure(&request, "denied"));
            };
            let check = Arc::downgrade(&grant);
            let lost = failure(&request, "unknown_effect");
            let result = tokio::task::spawn_blocking(move || {
                execute(
                    &request,
                    || !check.upgrade().is_some_and(|g| g.valid()),
                    |request, cancelled| control.execute(request, cancelled),
                )
            })
            .await;
            Ok(match result {
                Ok(value) if grant.valid() => value,
                _ => lost,
            })
        })
    })
    .with_image_delivery(move |call, image| images.deliver(call, image))
}

impl Native {
    pub(in crate::native) fn finish_desktop(&self, chat: &str, run: &str) {
        if !self.computer.finish(chat, run) {
            return;
        }
        let desktop = self.desktop.clone();
        let chat = chat.to_owned();
        let run = run.to_owned();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn_blocking(move || desktop.finish(&chat, &run));
        } else {
            desktop.finish(&chat, &run);
        }
    }

    pub(in crate::native) async fn revoke_desktop(&self, chat: &str) -> Result<()> {
        if !self.computer.revoke(chat) {
            return Ok(());
        }
        let desktop = self.desktop.clone();
        let chat = chat.to_owned();
        tokio::task::spawn_blocking(move || desktop.finish(&chat, "")).await?;
        Ok(())
    }

    pub(in crate::native) fn owns_desktop(&self, peer: &Peer) -> bool {
        if peer.viewed.is_empty() || !self.reviews.enabled(peer, Channel::Desktop) {
            return false;
        }
        self.active
            .lock()
            .unwrap()
            .get(&peer.viewed)
            .is_some_and(|run| run.owner == peer.id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn revoked_grant_never_reaches_driver() {
        let operation = json!({"operation_id":"one"});
        let result = execute(
            &operation,
            || true,
            |_, _| panic!("unexpected driver entry"),
        );
        assert_eq!(result, failure(&operation, "stale"));
    }

    #[test]
    fn one_driver_receipt_or_unknown_effect_without_replay() {
        let operation = json!({"operation_id":"one"});
        for case in ["valid", "stale", "wrong", "lost", "cancel", "contradictory"] {
            let attempts = Cell::new(0);
            let cancelled = Cell::new(false);
            let reply = execute(
                &operation,
                || cancelled.get(),
                |request, check| {
                    attempts.set(attempts.get() + 1);
                    assert!(!check());
                    assert_eq!(*request, operation);
                    match case {
                        "contradictory" => {
                            return Ok(json!({"operation_id":"one","ok":false,
                        "phase":"denied","input_sent":true}))
                        }
                        "lost" => anyhow::bail!("private detail"),
                        "stale" => {
                            return Ok(
                                json!({"operation_id":"one","ok":false,"phase":"stale","error":"private detail"}),
                            )
                        }
                        "wrong" => return Ok(json!({"operation_id":"two","ok":true})),
                        "cancel" => cancelled.set(true),
                        _ => {}
                    }
                    Ok(json!({"operation_id":"one","ok":true,"windows":[]}))
                },
            );
            assert_eq!(attempts.get(), 1);
            let expected = match case {
                "valid" => json!({"operation_id":"one","ok":true,"windows":[]}),
                "stale" => failure(&operation, "stale"),
                _ => failure(&operation, "unknown_effect"),
            };
            assert_eq!(reply, expected);
        }
    }
}
