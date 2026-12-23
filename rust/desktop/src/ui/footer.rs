use super::*;

mod bar;
mod overview;
mod runtime;
mod surfaces;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Dialog {
    Overview,
    Updates,
    Kernels,
    Chat(turns::Control),
    Logs,
}

#[derive(Default)]
struct Window {
    open: bool,
    focus: bool,
    listed: bool,
}

impl Window {
    fn show(&mut self) {
        self.open = true;
        self.focus = true;
    }
}

#[derive(Default)]
pub(super) struct Footer {
    dialog: Option<Dialog>,
    overview: overview::Overview,
    detached: Window,
    monitor: Window,
    logs: activity::Monitor,
    runtime: runtime::Session,
    updates: settings::about::About,
}

impl Footer {
    pub(super) fn open_kernels(&mut self) {
        self.open(Dialog::Kernels);
    }

    pub(super) fn managing(&self) -> bool {
        self.dialog == Some(Dialog::Kernels)
    }

    pub(super) fn dismiss_popup(&mut self) -> bool {
        self.runtime.popup.take().is_some()
    }

    pub(super) fn blocking(&self) -> bool {
        self.dialog.is_some()
    }

    #[cfg(any(target_os = "macos", windows))]
    pub(super) fn covers(&self, bounds: Rect) -> bool {
        self.blocking()
            || self
                .runtime
                .popup
                .is_some_and(|rect| rect.intersects(bounds))
    }

    fn overview_open(&self) -> bool {
        self.dialog == Some(Dialog::Overview) || self.detached.open
    }

    pub(super) fn receive(&mut self, frame: &Value, deck: &Deck) -> bool {
        if self.overview_open() && self.overview.receive(frame, deck.epoch) {
            return true;
        }
        if self.managing() || self.runtime.popup.is_some() {
            self.runtime.receive(frame, deck);
        }
        false
    }

    fn open(&mut self, dialog: Dialog) {
        self.runtime.popup = None;
        if dialog == Dialog::Overview && self.detached.open {
            self.detached.show();
            return;
        }
        if dialog == Dialog::Updates {
            self.updates = Default::default();
        }
        self.dialog = Some(dialog);
    }
}

impl Desktop {
    pub(super) fn can_open_control(&self, kind: turns::Control) -> bool {
        use turns::Control;
        !self.pinned
            && !self.windows.contains(&self.deck.active)
            && self.deck.epoch > 0
            && self.deck.switching.is_none()
            && self.deck.current().is_some_and(|chat| chat.loaded)
            && match kind {
                Control::Usage => true,
                Control::Goal | Control::Queue => self.deck.supports_turn_controls(),
                Control::Agents | Control::Tools => {
                    self.deck.supports_turn_controls() && self.config.runtime == Runtime::Native
                }
            }
    }

    pub(super) fn showing_control(&self, kind: turns::Control) -> bool {
        self.footer_ui.dialog == Some(Dialog::Chat(kind))
            && self.footer_ui.runtime.current(&self.deck)
            && self.can_open_control(kind)
    }

    pub(super) fn open_control(&mut self, kind: turns::Control) {
        if !self.can_open_control(kind) {
            return;
        }
        self.menu = false;
        self.footer_ui.runtime = runtime::Session::start(&self.deck);
        self.footer_ui.open(Dialog::Chat(kind));
        if kind == turns::Control::Agents {
            self.request_agents(None);
        }
    }

    pub(super) fn tick_footer(&mut self, ctx: &Context) {
        let active = self.footer_ui.overview_open() && !self.pinned && !self.quit_active();
        let requests = self.footer_ui.overview.tick(ctx, active, self.deck.epoch);
        for request in requests {
            self.post(Some(request));
        }

        let owner = !self.windows.contains(&self.deck.active)
            && !self.pinned
            && !self.quit_active()
            && !self.settings.open
            && !self.tasks.open
            && self.deck.library.edit.is_none()
            && !self.deck.deletion.active();
        if let Some(Dialog::Chat(kind)) = self.footer_ui.dialog {
            if owner && self.showing_control(kind) {
                return;
            }
            self.footer_ui.dialog = None;
        }
        let managing = self.footer_ui.managing();
        let runtime = &mut self.footer_ui.runtime;
        if !owner || !runtime.current(&self.deck) || (!managing && runtime.popup.is_none()) {
            *runtime = Default::default();
            if managing {
                self.footer_ui.dialog = None;
            }
        } else if self.config.runtime == Runtime::Native {
            let safe = !self.continuity.release_waiting()
                && self.continuity.release_preview().is_none()
                && !self.continuity.writing();
            if safe && let Some(cmd) = runtime.poll(&mut self.deck, ctx) {
                self.post(Some(cmd));
            }
        }
    }
}
