use crate::{art::*, widgets::*};
use eframe::egui::*;
use engine::{Command, Download, Engine, Phase, State, Tab};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::Duration,
};

mod chrome;
mod downloads;
mod engine;
#[cfg(feature = "smoke")]
mod probe;
#[cfg(test)]
mod tests;

pub(crate) struct Browser {
    pub(crate) open: bool,
    profile: PathBuf,
    engine: Engine,
    pages: HashMap<String, Controls>,
    shown: Option<(String, u64)>,
    #[cfg(feature = "smoke")]
    pub(crate) probe: probe::Probe,
}

#[derive(Default)]
struct Controls {
    addresses: HashMap<u64, chrome::Address>,
    active: Option<u64>,
    focus: bool,
    pending: Option<Command>,
}

#[derive(Default)]
struct Targets {
    #[cfg(feature = "smoke")]
    centers: HashMap<String, Pos2>,
}

impl Targets {
    fn watch(&mut self, _name: &str, _hit: &Response) {
        #[cfg(feature = "smoke")]
        if _hit.enabled() && _hit.interact_rect.contains(_hit.rect.center()) {
            self.centers.insert(_name.into(), _hit.rect.center());
        }
    }
}

impl Browser {
    pub(crate) fn new(profile: &Path) -> Self {
        Self {
            open: false,
            profile: profile.to_owned(),
            engine: Engine::new(profile),
            pages: HashMap::new(),
            shown: None,
            #[cfg(feature = "smoke")]
            probe: Default::default(),
        }
    }

    pub(crate) fn hide(&mut self) {
        if let Some((owner, _)) = self.shown.take()
            && let Some(page) = self.pages.get_mut(&owner)
        {
            page.pending = None;
            page.focus = false;
        }
        self.engine.hide();
        #[cfg(feature = "smoke")]
        self.probe.clear();
    }

    pub(crate) fn disconnect(&mut self) {
        self.hide();
        self.open = false;
        self.pages.clear();
        self.engine = Engine::new(&self.profile);
    }

    pub(crate) fn close_deleted(&mut self, affected: &[String]) {
        if self
            .shown
            .as_ref()
            .is_some_and(|(owner, _)| affected.contains(owner))
        {
            self.hide();
            self.open = false;
        }
        for owner in affected {
            self.pages.remove(owner);
        }
        self.engine.close_deleted(affected);
    }

    pub(crate) fn keyboard(&mut self, ctx: &Context, owner: &str) -> bool {
        let Some((_, id)) = self.shown.as_ref().filter(|(chat, _)| chat == owner) else {
            return false;
        };
        let Some(controls) = self.pages.get_mut(owner) else {
            return false;
        };
        controls.keyboard(ctx, owner, *id)
    }

    pub(crate) fn panel(
        &mut self,
        ui: &mut Ui,
        frame: &eframe::Frame,
        bounds: Rect,
        owner: &str,
        covered: bool,
    ) {
        let bounds = bounds.intersect(ui.clip_rect());
        if !self.open
            || covered
            || !ui.is_enabled()
            || owner.is_empty()
            || bounds.width() < 240.
            || bounds.height() < 96.
        {
            self.hide();
            return;
        }
        if self.shown.as_ref().is_some_and(|(chat, _)| chat != owner) {
            self.hide();
        }
        let mut state = self.engine.snapshot(owner);
        if state.tabs.is_empty() && state.error.is_none() {
            self.engine.command(owner, Command::Add);
            state = self.engine.snapshot(owner);
        }
        let mut panel = sub(ui, bounds, ("windows-browser", owner));
        let controls = self.pages.entry(owner.to_owned()).or_default();
        let mut targets = Targets::default();
        let Some(active) = state.tabs.iter().find(|tab| Some(tab.id) == state.active) else {
            self.hide();
            panel.centered_and_justified(|ui| {
                ui.label(state.error.as_deref().unwrap_or("Browser unavailable."));
            });
            return;
        };
        let (guest, action) = controls.draw(&mut panel, owner, &state, active, &mut targets);
        #[cfg(feature = "smoke")]
        self.probe.observe(owner, active, &state, targets);
        if let Some(command) = action {
            #[cfg(feature = "smoke")]
            if let Command::Save(id) = command {
                self.probe.prepare_save(&mut self.engine, id);
            }
            let changed = matches!(
                command,
                Command::Close(_) | Command::Select(_) | Command::Add
            );
            self.engine.command(owner, command);
            ui.ctx().request_repaint();
            if changed {
                self.hide();
                return;
            }
        }
        if self
            .shown
            .as_ref()
            .is_none_or(|(chat, id)| chat != owner || *id != active.id)
        {
            self.shown = Some((owner.to_owned(), active.id));
        }
        if active.loading || state.downloads.iter().any(downloads::busy) {
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }
        if guest.width() < 1. || guest.height() < 1. || ctx_blocked(ui.ctx()) {
            self.engine.hide();
        } else if !active.loading && active.url.is_empty() {
            self.engine.hide();
            if guest.height() > 56. && state.error.is_none() {
                panel.painter().with_clip_rect(guest).text(
                    guest.center(),
                    Align2::CENTER_CENTER,
                    "Enter an address to open a page.",
                    FontId::proportional(12.),
                    MUTED,
                );
            }
        } else {
            self.engine
                .present(frame, ui.ctx(), owner, active.id, guest);
        }
    }
}

fn ctx_blocked(ctx: &Context) -> bool {
    Popup::is_any_open(ctx) || ctx.input(|i| i.viewport().minimized == Some(true))
}
