use super::{
    failure, headless, unknown_effect, Cancellation, Files, Grant, Host, InvokeFuture,
    PatchAuthorization, ToolCall, ToolRegistry,
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::sync::{atomic::Ordering, Arc};
use tokio::task::spawn_blocking;

pub(super) type Review = Arc<dyn Fn(ToolCall, Value, Cancellation) -> InvokeFuture + Send + Sync>;

impl ToolRegistry {
    pub fn review_patch(
        &mut self,
        review: impl Fn(ToolCall, Value, Cancellation) -> InvokeFuture + Send + Sync + 'static,
    ) -> Result<()> {
        ensure!(
            self.review.is_none() && self.approve.is_none(),
            "patch policy already registered"
        );
        self.review = Some(Arc::new(review));
        Ok(())
    }
}

struct Waiting<'a>(&'a Cancellation);

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.set_waiting_for_user(false);
    }
}

impl Host {
    fn current(&self, call: &ToolCall, signal: &Cancellation) -> bool {
        !signal.is_cancelled()
            && !self.closing.load(Ordering::Acquire)
            && self
                .manager
                .generation(&call.chat_id)
                .is_ok_and(|generation| generation == call.generation)
    }

    fn patch_identity(&self, call: &ToolCall) -> Result<PatchAuthorization> {
        PatchAuthorization::approved(
            &self.journal,
            &call.chat_id,
            &call.run_id,
            call.origin["outer_tool_call_id"]
                .as_str()
                .context("missing call identity")?,
            call.origin["nested_call_id"]
                .as_str()
                .context("missing nested identity")?,
            call.args["idempotency_key"].as_str().unwrap_or_default(),
            &call.args,
        )
    }
}

fn response(mut patch: Value) -> (Value, Value) {
    let metadata = patch["receipt_metadata"].take();
    (json!({"ok":true,"result":patch["result"].take()}), metadata)
}

impl Grant {
    pub(super) async fn patch(
        &self,
        call: ToolCall,
        cancel: Cancellation,
    ) -> Result<(Value, Value)> {
        headless::interactive(&call.chat_id)?;
        let host = self.host.clone();
        let Some(review) = host.registry.review.clone() else {
            return spawn_blocking(move || {
                let cancelled = || !host.current(&call, &cancel);
                if cancelled()
                    || !host
                        .registry
                        .approve
                        .as_ref()
                        .is_some_and(|approve| approve(&call))
                {
                    return Ok((
                        failure(
                            "approval_required",
                            "File patch requires host approval.",
                            false,
                        ),
                        json!({}),
                    ));
                }
                let files = Files::new(&call.cwd, host.artifacts.clone(), &call.chat_id)?
                    .with_journal_root(&host.journal)?;
                let auth = host.patch_identity(&call)?;
                host.apply_patch(&call, &cancelled, || {
                    files.apply_patch(&call.args, &auth, &cancelled)
                })
                .map(response)
            })
            .await?;
        };
        let signal = cancel.clone();
        let host_call = call.clone();
        let (prepared, preview) = spawn_blocking(move || {
            let call = host_call;
            let cancelled = || !host.current(&call, &signal);
            ensure!(
                !cancelled() && !host.manager.is_tombstoned(&call.chat_id)?,
                "patch owner is no longer active"
            );
            let files = Files::new(&call.cwd, host.artifacts.clone(), &call.chat_id)?
                .with_journal_root(&host.journal)?;
            let identity = json!({
                "chat_id":call.chat_id,"run_id":call.run_id,"kernel_generation":call.generation,
                "workspace_revision":call.workspace_revision,"workspace_root_ids":call.workspace_root_ids,
                "origin":call.origin,"scope":call.owner["scope"]
            });
            files.propose_patch(&call.args, host.patch_identity(&call)?, identity, &cancelled)
        }).await??;
        let Some(prepared) = prepared else {
            return Ok(response(preview));
        };
        let consent = {
            cancel.set_waiting_for_user(true);
            let _waiting = Waiting(&cancel);
            tokio::select! {
                biased;
                _=cancel.cancelled()=>return Ok((failure("cancelled","File patch review cancelled.",false),json!({}))),
                decision=review(call.clone(),preview,cancel.clone())=>match decision {
                    Ok(value)=>value,
                    Err(e) if e.is::<super::UnknownEffect>()=>return Err(unknown_effect("Patch approval outcome could not be verified.")),
                    Err(_)=>return Ok((failure("approval_unavailable","Patch approval could not be confirmed.",false),json!({})))
                }
            }
        };
        if !prepared.approved(&consent) {
            return Ok((
                failure("approval_denied", "File patch approval denied.", false),
                json!({}),
            ));
        }
        let host = self.host.clone();
        spawn_blocking(move || {
            let cancelled = || !host.current(&call, &cancel);
            ensure!(
                !cancelled() && !host.manager.is_tombstoned(&call.chat_id)?,
                "patch owner changed during review"
            );
            host.apply_patch(&call, &cancelled, || prepared.commit(&consent, &cancelled))
                .map(response)
        })
        .await
        .map_err(|_| unknown_effect("Patch commit outcome could not be verified."))?
    }
}
