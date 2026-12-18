use super::{
    key,
    library::{Selection, Stamp},
    LocalEngine,
};
use anyhow::{ensure, Context, Result};

#[derive(PartialEq, Eq)]
pub struct LocalPrewarm {
    warming: (u64, bool),
    sequence: u64,
    instance: Option<Option<String>>,
    selected: Selection,
    executable: Option<(String, Stamp)>,
}

impl LocalPrewarm {
    pub fn paths(&self) -> Option<(&str, &str, &str)> {
        let (binary, _) = self.executable.as_ref()?;
        (!self.selected.path.is_empty()).then_some((
            self.selected.path.as_str(),
            self.selected.projector.as_str(),
            binary,
        ))
    }
}

impl LocalEngine {
    fn with_prewarm_target<T>(&self, visit: impl FnOnce(LocalPrewarm) -> Result<T>) -> Result<T> {
        let _permit = self.0.slot.try_acquire().context("engine busy")?;
        let _transition = self.0.lifecycle.try_lock().context("engine busy")?;
        let state = self.state();
        ensure!(state.switching.is_none(), "model changing");
        let executable = self
            .options()
            .ok()
            .filter(|o| o.managed)
            .and_then(|o| Some((o.binary.to_str()?.to_owned(), o.executable().ok()?)));
        let target = LocalPrewarm {
            warming: *self.0.warming.borrow(),
            sequence: state.sequence,
            instance: state
                .live
                .as_ref()
                .filter(|server| server.alive())
                .map(|s| s.instance_id()),
            selected: state.selected.visible(),
            executable,
        };
        visit(target)
    }

    pub fn prewarm_target(&self) -> Result<LocalPrewarm> {
        self.with_prewarm_target(Ok)
    }

    pub fn publish_reviewed_prewarm(&self, reviewed: &LocalPrewarm, enabled: bool) -> Result<()> {
        self.with_prewarm_target(|current| {
            ensure!(&current == reviewed, "local model changed");
            let changed = self.0.warming.send_if_modified(|setting| {
                if *setting != reviewed.warming {
                    return false;
                }
                *setting = (setting.0.wrapping_add(1), enabled);
                true
            });
            ensure!(changed, "startup preference changed");
            Ok(())
        })
    }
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
