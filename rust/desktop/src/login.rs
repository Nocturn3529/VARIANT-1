use crate::host::Config;
use eframe::egui::Ui;
use std::time::{Duration, Instant};

mod macos;
#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Login {
    Off,
    On,
    Approval,
    Unavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct State {
    login: Login,
    hidden: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Change {
    Register,
    Unregister,
    Hide,
    Show,
}

impl Change {
    fn applies(self, before: State) -> bool {
        match self {
            Self::Register => before.login == Login::Off,
            Self::Unregister => matches!(before.login, Login::On | Login::Approval),
            Self::Hide => !before.hidden,
            Self::Show => before.hidden,
        }
    }

    fn result(self, after: State) -> Option<&'static str> {
        match self {
            Self::Register if after.login == Login::On => Some("Open at login is on."),
            Self::Register if after.login == Login::Approval => Some(APPROVAL),
            Self::Unregister if after.login == Login::Off => Some("Open at login is off."),
            Self::Hide if after.hidden => {
                Some("Future desktop launches will start in the menu bar.")
            }
            Self::Show if !after.hidden => Some("Future desktop launches will show the window."),
            _ => None,
        }
    }

    fn review(self) -> (&'static str, &'static str) {
        match self {
            Self::Register => (
                "Ask macOS to open this app when you sign in. The regular native profile will start its host. Enabled schedules and background work can run.",
                "Turn on at login",
            ),
            Self::Unregister => (
                "Remove this app from login items. The current session and scheduled tasks will keep running until you quit.",
                "Remove from login items",
            ),
            Self::Hide => (
                "Start this copy of VARIANT-1 in the V1 menu bar on future desktop launches, including login. The host will still run. Use Show VARIANT-1 to restore the window or Quit to close it.",
                "Start in menu bar",
            ),
            Self::Show => (
                "Show the main window on future desktop launches. This leaves your login setting unchanged.",
                "Start with window",
            ),
        }
    }
}

const APPROVAL: &str = "Check System Settings → General → Login Items for macOS approval.";
const CHECK: &str = "The change is unconfirmed. Refresh startup settings and check System Settings → General → Login Items.";
const STALE: &str = "Startup settings changed or expired. Review the current settings again.";

trait Control {
    fn read(&self) -> State;
    fn apply(&self, change: Change) -> bool;
}

#[derive(Default)]
pub(crate) struct Preferences {
    snapshot: Option<(State, Instant)>,
    pending: Option<Change>,
    notice: Option<&'static str>,
}

impl Preferences {
    pub(crate) fn show(&mut self, ui: &mut Ui, config: &Config) {
        if let Some(system) = macos::System::for_app(config) {
            self.panel(ui, &system, Instant::now());
        }
    }

    fn refresh(&mut self, system: &dyn Control, now: Instant) {
        self.snapshot = Some((system.read(), now));
        self.pending = None;
        self.notice = None;
    }

    fn confirm(&mut self, system: &dyn Control, now: Instant) {
        let Some(change) = self.pending.take() else {
            return;
        };
        let Some((before, at)) = self.snapshot.take() else {
            return;
        };
        if now.saturating_duration_since(at) >= Duration::from_secs(120)
            || !change.applies(before)
            || system.read() != before
        {
            self.notice = Some(STALE);
            return;
        }
        let accepted = system.apply(change);
        let after = system.read();
        self.notice = Some(if accepted {
            change.result(after).unwrap_or(CHECK)
        } else {
            CHECK
        });
    }

    fn panel(&mut self, ui: &mut Ui, system: &dyn Control, now: Instant) {
        crate::widgets::forms::section(ui, "Startup");
        if crate::widgets::forms::row(
            ui,
            "Open at login",
            "Review how VARIANT-1 starts when you sign in.",
            196.,
            |ui| {
                ui.button(if self.snapshot.is_none() {
                    "Read startup settings"
                } else {
                    "Refresh startup settings"
                })
            },
        )
        .clicked()
        {
            self.refresh(system, now);
        }
        if let Some((state, _)) = self.snapshot {
            ui.label(match state.login {
                Login::On => "Open at login is on.",
                Login::Off => "Open at login is off.",
                Login::Approval => APPROVAL,
                Login::Unavailable => {
                    "Login items require macOS 13 or later and an installed application."
                }
            });
            ui.label(if state.hidden {
                "Starts in the menu bar."
            } else {
                "Starts with the main window."
            });
            if let Some(change) = self.pending {
                let (effects, action) = change.review();
                ui.label(effects);
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Cancel").clicked() {
                        self.pending = None;
                    } else if ui.button(action).clicked() {
                        self.confirm(system, now);
                    }
                });
            } else {
                ui.horizontal_wrapped(|ui| {
                    for (change, label) in [
                        (Change::Register, "Open at login…"),
                        (Change::Unregister, "Remove from login items…"),
                        (Change::Hide, "Start hidden…"),
                        (Change::Show, "Start with window…"),
                    ] {
                        if change.applies(state) && ui.button(label).clicked() {
                            self.pending = Some(change);
                        }
                    }
                });
            }
        }
        if let Some(message) = self.notice {
            ui.label(message);
        }
    }
}

pub(crate) fn begin_hidden(config: &Config, install: impl FnOnce() -> bool) -> bool {
    should_hide(
        crate::startup::desktop_launch(),
        || macos::System::for_app(config).is_some_and(|app| app.hidden()),
        install,
    )
}

fn should_hide(
    desktop: bool,
    requested: impl FnOnce() -> bool,
    install: impl FnOnce() -> bool,
) -> bool {
    desktop && requested() && install()
}

#[derive(Default)]
pub(crate) enum Start {
    #[default]
    Visible,
    Pending,
    Hidden,
}

impl Start {
    pub(crate) fn first_frame(&mut self, ctx: &eframe::egui::Context) {
        if matches!(self, Self::Pending) {
            *self = Self::Hidden;
            ctx.send_viewport_cmd(eframe::egui::ViewportCommand::Visible(false));
        }
    }

    pub(crate) fn failed(&mut self, ctx: &eframe::egui::Context) {
        if matches!(self, Self::Hidden) {
            *self = Self::Visible;
            ctx.send_viewport_cmd(eframe::egui::ViewportCommand::Visible(true));
        }
    }
}
