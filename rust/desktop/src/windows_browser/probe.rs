use super::*;

#[derive(Default)]
pub(crate) struct Probe {
    owner: String,
    active: Option<u64>,
    targets: Targets,
    download: Option<Download>,
    pub(crate) title: String,
    pub(crate) url: String,
    pub(crate) count: usize,
    pub(crate) ready: bool,
    pub(crate) error: Option<String>,
    save: Option<(u64, PathBuf)>,
}

impl Probe {
    pub(super) fn observe(&mut self, owner: &str, tab: &Tab, state: &State, targets: Targets) {
        self.owner = owner.to_owned();
        self.active = Some(tab.id);
        self.title.clone_from(&tab.title);
        self.url.clone_from(&tab.url);
        self.ready = !tab.loading;
        self.count = state.tabs.len();
        self.download = state.downloads.iter().find(|d| d.tab == tab.id).cloned();
        self.error.clone_from(&state.error);
        self.targets = targets;
    }

    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }

    pub(crate) fn target(&self, label: &str) -> Option<Pos2> {
        self.targets.centers.get(label).copied()
    }

    pub(crate) fn offer(&self, name: &str, source: &str) -> bool {
        self.download
            .as_ref()
            .is_some_and(|d| d.phase == Phase::Review && d.name == name && d.source == source)
    }

    pub(crate) fn saving(&self, total: u64) -> bool {
        self.download.as_ref().is_some_and(|d| {
            d.phase == Phase::Saving
                && d.total == Some(total)
                && d.received > 0
                && d.received < total
        })
    }

    pub(crate) fn finished(&self, cancelled: bool) -> bool {
        self.download.as_ref().is_some_and(|d| {
            d.phase
                == if cancelled {
                    Phase::Cancelled
                } else {
                    Phase::Done
                }
        })
    }

    pub(crate) fn save_to(&mut self, output: &Path, name: &str) {
        assert!(matches!(name, "cancel.txt" | "complete.txt"));
        let offer = self.download.as_ref().unwrap();
        assert_eq!(offer.phase, Phase::Review);
        let home = output.parent().unwrap().parent().unwrap();
        let path = home.join("download-check").join(name);
        assert!(
            path.is_absolute() && !path.exists() && !path.starts_with(output.parent().unwrap())
        );
        self.save = Some((offer.id, path));
    }

    pub(super) fn prepare_save(&mut self, engine: &mut Engine, id: u64) {
        if let Some((expected, path)) = self.save.take() {
            assert_eq!(id, expected);
            engine.smoke_save_to(path);
        }
    }
}

impl Browser {
    pub(crate) fn smoke_hidden(&self) -> bool {
        self.engine.visible().is_none()
    }

    pub(crate) fn smoke_loaded(&self, owner: &str, url: &str, title: &str) -> bool {
        self.probe.owner == owner
            && self.probe.url == url
            && self.probe.title == title
            && self.probe.ready
            && self
                .probe
                .active
                .is_some_and(|id| self.engine.visible() == Some((owner, id)))
    }

    pub(crate) fn smoke_anchor(&self, owner: &str, selector: &str) -> bool {
        self.probe.active.is_some_and(|id| {
            self.engine.visible() == Some((owner, id))
                && self.engine.smoke_click(owner, id, selector)
        })
    }
}
