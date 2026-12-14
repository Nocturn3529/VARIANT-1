use super::{key, LocalEngine};
use anyhow::Result;

impl LocalEngine {
    pub fn prewarm(&self) -> bool {
        self.0.warming.borrow().1
    }

    pub fn publish_prewarm(&self, enabled: bool) -> Option<u64> {
        let mut revision = None;
        self.0.warming.send_if_modified(|(generation, setting)| {
            if *setting == enabled {
                return false;
            }
            *setting = enabled;
            *generation = generation.wrapping_add(1);
            revision = Some(*generation);
            true
        });
        revision
    }

    pub(super) fn invalidate_prewarm(&self) {
        self.0
            .warming
            .send_modify(|(generation, _)| *generation = generation.wrapping_add(1));
    }

    pub async fn reconcile_prewarm(
        &self,
        revision: u64,
        check: impl FnOnce() -> Result<(bool, String, String)> + Send + 'static,
    ) -> Result<()> {
        let mut changes = self.0.warming.subscribe();
        let (generation, enabled) = *changes.borrow_and_update();
        if generation != revision || !self.options()?.managed {
            return Ok(());
        }
        let _permit = tokio::select! {
            biased;
            _ = changes.changed() => return Ok(()),
            permit = self.0.slot.clone().acquire_owned() => permit?,
        };
        let _transition = self.0.lifecycle.lock().await;
        let (cloud, model, projector) = tokio::task::spawn_blocking(check).await??;
        if changes.has_changed()? || self.0.slot.is_closed() {
            return Ok(());
        }
        if !enabled {
            if cloud {
                self.stop().await?;
            }
            return Ok(());
        }
        let selected = {
            let state = self.state();
            if model.is_empty()
                || state.switching.is_some()
                || state.live.as_ref().is_some_and(|server| server.alive())
                || key(&state.selected.path) != key(&model)
                || key(&state.selected.projector) != key(&projector)
            {
                return Ok(());
            }
            state.selected.clone()
        };
        self.stop().await?;
        let server = tokio::select! {
            biased;
            _ = changes.changed() => return Ok(()),
            result = self.start(&selected) => result?,
        };
        {
            let mut state = self.state();
            if !changes.has_changed()? && state.switching.is_none() && !self.0.slot.is_closed() {
                state.live = Some(server);
                return Ok(());
            }
        }
        server.stop().await
    }
}
