use super::compaction::{threshold, Summary};
use super::{field, send, Admission, Native};
use crate::native::catalog::SwitchTarget;
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;
use variant1_host::{models::InputSize, sessions::ModelSwitch};
use variant1_runtime::bridge::Cancellation;

#[derive(Debug)]
struct TooLarge;

impl std::fmt::Display for TooLarge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("This conversation could not be safely shortened for the selected model. Keep the current model or choose one with a larger context window.")
    }
}

struct Plan {
    switch: Arc<ModelSwitch>,
    target: SwitchTarget,
    messages: Vec<Value>,
    cursor: Value,
}

impl Plan {
    fn fits(&self, messages: &[Value]) -> bool {
        let local = self.target.route["mode"] == "local";
        InputSize::projected(messages) <= threshold(local, self.target.limit)
            && self.target.admits(messages)
    }

    async fn shorten(
        &mut self,
        host: &Arc<Native>,
        guard: &Admission,
        request: &str,
    ) -> Result<()> {
        let plan = Summary::plan(&self.messages)?;
        ensure!(self.fits(plan.retained()), "retained messages too large");
        let before = self.switch.clone();
        let source = before.previous().context("no current model")?.clone();
        let sid = &self.switch.head().session_id;
        let native = host.clone();
        let pin = host
            .db(move |store| {
                let route = before.previous().context("no current model")?;
                let pin = native
                    .catalog
                    .pin(Some((&store, &before.head().session_id)), route)?;
                ensure!(store.model_switch_current(&before)?, "session changed");
                Ok(pin)
            })
            .await?;
        ensure!(!cancelled(host, guard), "model change cancelled");
        let response = {
            let call = host.summarize_for_switch(
                guard,
                &self.switch,
                request,
                &source,
                &pin,
                plan.prompt(),
            );
            tokio::pin!(call);
            tokio::select! {
                result = &mut call => result?,
                _ = tokio::time::sleep(Duration::from_secs(120)) => {
                    guard.run.cancel.send_replace(true);
                    let _ = call.await;
                    anyhow::bail!("model change expired");
                }
            }
        };
        ensure!(!cancelled(host, guard), "model change cancelled");
        host.catalog.pinned(&pin, &source, sid)?;
        let messages = plan.finish(&response)?;
        ensure!(
            self.fits(&messages)
                && InputSize::projected(&messages) < InputSize::projected(&self.messages),
            "summary too large"
        );
        self.messages = messages;
        Ok(())
    }

    async fn activate(
        mut self,
        host: &Arc<Native>,
        guard: &Admission,
        shortened: bool,
    ) -> Result<()> {
        let check = self.switch.clone();
        ensure!(
            host.db(move |s| s.model_switch_current(&check)).await? && !cancelled(host, guard),
            "model change cancelled"
        );
        let approved = self.target.activation.clone().context("no local review")?;
        let path = field(&self.target.route, "model").to_owned();
        let cancel = Cancellation::default();
        let mut stop = guard.run.cancel.subscribe();
        let revoke = guard.run.cancel.clone();
        let out = guard.out.clone();
        let native = host.clone();
        let activation = host.catalog.local.activate_checked(
            &path,
            field(&approved, "mmproj"),
            &approved,
            cancel.clone(),
            move |model, projector, status| {
                let review = self.target.activation.as_ref().context("no local review")?;
                ensure!(
                    self.target.route["model"] == model
                        && review["mmproj"] == projector
                        && status["ready"] == true,
                    "local selection changed"
                );
                let actual = status["effective_context"]
                    .as_u64()
                    .filter(|n| *n > 0)
                    .context("no loaded context")?;
                self.target.limit = Some(actual);
                ensure!(self.fits(&self.messages), TooLarge);
                native.catalog.commit_activation(
                    &native.store,
                    &self.switch,
                    &self.target,
                    shortened.then_some((&self.messages, &self.cursor, actual)),
                    || *revoke.borrow() || out.is_closed() || *native.stopping.borrow(),
                )
            },
        );
        tokio::pin!(activation);
        tokio::select! {
            result = &mut activation => return result,
            _ = stop.wait_for(|value| *value) => cancel.cancel(),
        }
        activation.await
    }
}

fn cancelled(host: &Native, guard: &Admission) -> bool {
    *host.stopping.borrow() || *guard.run.cancel.borrow() || guard.out.is_closed()
}

impl Native {
    async fn switch_session(
        self: &Arc<Self>,
        guard: Admission,
        main: bool,
        msg: Value,
    ) -> Result<(Value, bool)> {
        let native = self.clone();
        let request = field(&msg, "request_id").to_owned();
        let mut plan = self
            .db(move |store| {
                let switch = Arc::new(store.begin_model_switch(field(&msg, "id"))?);
                let target = native.catalog.switch_target(&store, &switch, &msg, main)?;
                let mut view = store
                    .inspect_projection(switch.head(), &target.projection)
                    .context(TooLarge)?;
                let messages = view["messages"]
                    .as_array_mut()
                    .map(std::mem::take)
                    .context(TooLarge)?;
                Ok(Plan {
                    switch,
                    target,
                    messages,
                    cursor: view["cursor"].take(),
                })
            })
            .await?;
        let shorten = !plan.fits(&plan.messages);
        if shorten {
            plan.shorten(self, &guard, &request)
                .await
                .context(TooLarge)?;
        }
        ensure!(!cancelled(self, &guard), "model change cancelled");
        if plan.target.activation.is_some() {
            let route = plan.target.route.clone();
            let id = plan.switch.head().session_id.clone();
            plan.activate(self, &guard, shorten).await?;
            self.detach_server_chat(&id);
            self.usage.lock().unwrap().remove(&id);
            return Ok((route, shorten));
        }
        let native = self.clone();
        self.db(move |store| {
            native.catalog.commit_switch(
                &store,
                &plan.switch,
                &plan.target,
                &plan.messages,
                shorten.then_some(&plan.cursor),
                || cancelled(&native, &guard),
            )?;
            native.detach_server_chat(&plan.switch.head().session_id);
            native
                .usage
                .lock()
                .unwrap()
                .remove(&plan.switch.head().session_id);
            Ok((plan.target.route, shorten))
        })
        .await
    }

    pub(super) async fn finish_switch(
        self: &Arc<Self>,
        guard: Admission,
        main: bool,
        msg: Value,
        mut ack: Value,
    ) -> Result<()> {
        let out = guard.out.clone();
        let id = field(&msg, "id").to_owned();
        let mut meter = None;
        match self.switch_session(guard, main, msg).await {
            Ok((route, shortened)) => {
                ack["status"] = "applied".into();
                ack["route"] = route;
                ack.as_object_mut().unwrap().remove("error");
                if shortened {
                    ack["context_compacted"] = true.into();
                    meter = Some(ack["route"].clone());
                }
            }
            Err(error) if error.is::<TooLarge>() => {
                ack["code"] = "context_compaction_failed".into();
                ack["error"] = TooLarge.to_string().into();
            }
            Err(_) => {}
        }
        send(&out, ack).await?;
        if let Some(route) = meter {
            let catalog = self.catalog.for_session(&self.store, &id, &route)?;
            let frame = self.input_meter(&id, "", &route, &catalog).await?;
            send(&out, frame).await?;
        }
        Ok(())
    }
}
