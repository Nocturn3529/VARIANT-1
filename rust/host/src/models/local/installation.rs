use super::{LocalEngine, Options, Pending, Selection, Server};
use crate::installer::Installed;
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use std::{path::PathBuf, sync::Arc};
use variant1_runtime::bridge::Cancellation;

impl LocalEngine {
    pub fn configured_binary(&self) -> Option<PathBuf> {
        self.options().ok().map(|o| o.binary.clone())
    }

    pub async fn install_runtime(
        &self,
        installed: Installed,
        expected_instance: String,
        cancel: Cancellation,
        commit: impl FnOnce(&Value) -> Result<()> + Send + 'static,
    ) -> Result<()> {
        let installed = Arc::new(installed);
        let description = installed.description();
        let prior = self.options()?;
        ensure!(prior.managed, "external engine");
        let mut next = (*prior).clone();
        next.backend = description["backend"]
            .as_str()
            .context("runtime backend missing")?
            .to_owned();
        next.binary = installed.binary().to_owned();
        let next = Arc::new(next);
        self.invalidate_prewarm();
        let permit = tokio::select! {
            biased;
            _=cancel.cancelled()=>anyhow::bail!("installation cancelled"),
            permit=self.0.slot.clone().acquire_owned()=>permit?,
        };
        let engine = self.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let _lifecycle = engine.0.lifecycle.lock().await;
            ensure!(Arc::ptr_eq(&prior, &engine.options()?), "runtime changed");
            let (selected, pending, owner, restore) = {
                let mut state = engine.state();
                ensure!(state.switching.is_none(), "another switch is pending");
                let previous = state.live.as_ref().filter(|p| p.alive());
                let current = previous
                    .map(|p| p.instance_id().context("unknown local process"))
                    .transpose()?
                    .unwrap_or_default();
                ensure!(current == expected_instance, "local process changed");
                let restore = previous.map(|p| p.stamps.clone());
                state.sequence += 1;
                state.switching = Some(state.selected.path.clone());
                (
                    state.selected.clone(),
                    Pending(engine.clone(), state.sequence),
                    state.owner,
                    restore,
                )
            };
            let candidate = installed.clone();
            let revoked = cancel.clone();
            tokio::task::spawn_blocking(move || candidate.validate(&|| revoked.is_cancelled()))
                .await??;
            let stamp = next.executable()?;
            let old_stamp = if let Some(stamps) = &restore {
                ensure!(selected.stamps()? == *stamps, "model changed");
                Some(prior.executable()?)
            } else {
                None
            };
            ensure!(
                !cancel.is_cancelled() && engine.state().sequence == pending.1,
                "installation superseded"
            );
            engine.stop().await?;
            let mut started = None;
            let applied = async {
                if restore.is_some() {
                    started = Some(engine.launch_runtime(&next, &selected, &cancel).await?);
                }
                let candidate = next.clone();
                let launched = started.clone();
                let model = selected.clone();
                let check = engine.clone();
                let sequence = pending.1;
                tokio::task::spawn_blocking(move || {
                    installed.validate(&|| cancel.is_cancelled())?;
                    ensure!(candidate.executable()? == stamp, "runtime file changed");
                    if let Some(server) = launched {
                        ensure!(
                            server.alive() && server.stamps == model.stamps()?,
                            "model process changed"
                        );
                    }
                    ensure!(
                        !cancel.is_cancelled()
                            && !check.0.slot.is_closed()
                            && check.state().sequence == sequence,
                        "installation superseded"
                    );
                    commit(&description)
                })
                .await?
            }
            .await;
            if let Err(error) = applied {
                if let Some(server) = started.take() {
                    server.stop().await?;
                }
                if let Some(stamps) = restore.filter(|_| !engine.0.slot.is_closed()) {
                    ensure!(
                        Some(prior.executable()?) == old_stamp && selected.stamps()? == stamps,
                        "previous runtime changed"
                    );
                    let server = engine
                        .start_with(&prior, &selected)
                        .await
                        .context("unable to restore local runtime")?;
                    ensure!(server.stamps == stamps, "previous model changed");
                    let mut state = engine.state();
                    state.live = Some(server);
                    state.owner = owner;
                }
                return Err(error);
            }
            let mut state = engine.state();
            *engine.0.options.lock().unwrap() = Some(next);
            state.live = started;
            state.owner = owner;
            Ok(())
        })
        .await?
    }

    async fn launch_runtime(
        &self,
        options: &Options,
        selected: &Selection,
        cancel: &Cancellation,
    ) -> Result<Arc<Server>> {
        tokio::select! {
            biased;
            _=cancel.cancelled()=>anyhow::bail!("installation cancelled"),
            result=self.start_with(options,selected)=>result
        }
    }
}
