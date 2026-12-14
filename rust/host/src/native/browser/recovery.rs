use super::{secret, Browser, Cancellation, Peer, ToolCall};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::time::Duration;
use tokio::sync::oneshot;

const CHOOSE: &str = "Choose or confirm a browser for this chat before continuing.";

pub(super) struct Choice {
    admission: String,
    operation: String,
    run: String,
    answer: oneshot::Sender<bool>,
}

struct Wait<'a> {
    browser: &'a Browser,
    chat: &'a str,
    id: String,
    cancel: &'a Cancellation,
}

impl Drop for Wait<'_> {
    fn drop(&mut self) {
        self.cancel.set_waiting_for_user(false);
        let mut host = self.browser.inside.lock().unwrap();
        if host
            .choices
            .get(self.chat)
            .is_some_and(|choice| choice.operation == self.id)
        {
            host.choices.remove(self.chat);
        }
    }
}

fn pending(value: &mut Value, id: &str) {
    value["state"] = json!("selection_required");
    value["pending_operation_id"] = json!(id);
    let chosen = value["selection"]["mode"] == "embedded" || value["approved_for_process"] == true;
    value["message"] = json!(if chosen {
        "The browser is selected. Retry to continue the waiting command."
    } else {
        "Choose a browser to continue this command or cancel it."
    });
    value["actions"] = if chosen {
        json!(["retry", "cancel"])
    } else {
        json!(["select_profile", "cancel"])
    };
}

impl Browser {
    pub(in crate::native) fn navigate(&self, peer: &str, chat: &str) {
        let mut host = self.inside.lock().unwrap();
        if host.owner == peer {
            host.capture = None;
            if host.viewed != chat {
                host.trace = None;
            }
            host.viewed = chat.into();
            host.choices.retain(|k, _| k == chat);
        }
    }

    pub(super) fn waiting(&self, chat: &str, info: &mut Value) -> bool {
        let host = self.inside.lock().unwrap();
        let Some(choice) = host.choices.get(chat) else {
            return false;
        };
        pending(info, &choice.operation);
        info["run_id"] = json!(choice.run);
        info["admission_id"] = json!(choice.admission);
        true
    }

    fn owned_choice(
        &self,
        peer: &Peer,
        chat: &str,
        operation: Option<&str>,
        answer: Option<bool>,
    ) -> bool {
        let runs = self.runs.lock().unwrap();
        let mut host = self.inside.lock().unwrap();
        let Some(choice) = host.choices.get(chat) else {
            return false;
        };
        if host.owner != peer.id
            || peer.viewed != chat
            || operation.is_some_and(|s| s != choice.operation)
            || !runs.get(chat).is_some_and(|run| {
                run.id == choice.run
                    && run.owner == peer.id
                    && !run.finalizing
                    && !*run.cancel.borrow()
            })
        {
            return false;
        }
        match answer {
            Some(value) => host
                .choices
                .remove(chat)
                .is_some_and(|choice| choice.answer.send(value).is_ok()),
            None => true,
        }
    }

    pub(super) fn choosing(&self, peer: &Peer, chat: &str) -> bool {
        self.owned_choice(peer, chat, None, None)
    }

    pub(super) fn current(&self, peer: &Peer, chat: &str, operation: &str) -> bool {
        self.owned_choice(peer, chat, Some(operation), None)
    }

    pub(super) fn resolve(&self, peer: &Peer, chat: &str, operation: &str, retry: bool) -> bool {
        self.owned_choice(peer, chat, Some(operation), Some(retry))
    }

    pub(super) async fn require_selection(
        &self,
        call: &ToolCall,
        cancel: &Cancellation,
        epoch: u64,
    ) -> Result<()> {
        let chat = &call.chat_id;
        let mut info = self.effective(chat).await?;
        if info["approved_for_process"] == true {
            return Ok(());
        }
        ensure!(self.managed_epoch().is_none(), CHOOSE);
        if info["selection"]["mode"] == "embedded" {
            return Ok(());
        }
        let id = secret()?;
        let (tx, rx) = oneshot::channel();
        let mut stopped = {
            let runs = self.runs.lock().unwrap();
            let mut host = self.inside.lock().unwrap();
            let run = runs
                .get(chat)
                .filter(|r| {
                    r.id == call.run_id
                        && !r.finalizing
                        && !r.ticket.is_empty()
                        && r.owner == host.owner
                        && !*r.cancel.borrow()
                })
                .context(CHOOSE)?;
            ensure!(
                host.recovery
                    && host.epoch == epoch
                    && host.viewed == *chat
                    && !host.choices.contains_key(chat)
                    && !cancel.is_cancelled(),
                CHOOSE
            );
            pending(&mut info, &id);
            info["type"] = json!("browser:state");
            info["chat_id"] = json!(chat);
            info["run_id"] = json!(run.id);
            info["admission_id"] = json!(run.admission);
            run.out
                .try_send(info)
                .map_err(|_| anyhow::anyhow!(CHOOSE))?;
            host.choices.insert(
                chat.clone(),
                Choice {
                    operation: id.clone(),
                    run: run.id.clone(),
                    admission: run.admission.clone(),
                    answer: tx,
                },
            );
            run.cancel.subscribe()
        };
        let _wait = Wait {
            browser: self,
            chat,
            id,
            cancel,
        };
        cancel.set_waiting_for_user(true);
        let retry = tokio::select! {
            biased;
            _=stopped.wait_for(|v|*v)=>false,
            _=cancel.cancelled()=>false,
            _=tokio::time::sleep(Duration::from_secs(120))=>false,
            result=rx=>result.unwrap_or(false)
        };
        ensure!(
            retry && !cancel.is_cancelled() && self.selected(chat).await?,
            "The browser command was cancelled before dispatch."
        );
        Ok(())
    }
}
