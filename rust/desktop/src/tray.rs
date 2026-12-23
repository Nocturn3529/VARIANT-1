use crate::host::Runtime;
use eframe::egui::{Context, Response, Ui};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos::Item;

#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "windows")]
use windows::Item;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux::Item;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    Show,
    Settings,
    LiveLogs,
    Quit,
}

impl Action {
    #[cfg(any(target_os = "macos", target_os = "windows", test))]
    fn enqueue(self, pending: &std::cell::Cell<Option<Self>>) {
        if pending.get() != Some(Self::Quit) {
            pending.set(Some(self));
        }
    }

    pub(crate) fn request_quit(self, ctx: &Context, reviewing: bool) -> bool {
        if self != Self::Quit || reviewing {
            crate::host::activation::show_root(ctx);
        }
        self == Self::Quit
    }
}

#[derive(Default)]
pub(crate) struct Menu {
    item: Option<Item>,
    notice: Option<&'static str>,
}

#[cfg(target_os = "macos")]
const LABEL: &str = "Show V1 in the menu bar for this launch";
#[cfg(target_os = "windows")]
const LABEL: &str = "Show a taskbar notification icon for this launch";
#[cfg(target_os = "linux")]
const LABEL: &str = "Show a system tray icon for this launch";

fn eligible(runtime: Runtime, pinned: bool, trial: bool, connected: bool, installed: bool) -> bool {
    runtime == Runtime::Native && !pinned && !trial && (connected || installed)
}

impl Menu {
    #[cfg(target_os = "macos")]
    pub(crate) fn for_start(&mut self, ctx: &Context) -> bool {
        match Item::install(ctx) {
            Ok(item) => {
                self.item = Some(item);
                true
            }
            Err(reason) => {
                self.notice = Some(reason);
                false
            }
        }
    }

    pub fn poll(&mut self) -> Option<Action> {
        self.item.as_mut()?.poll()
    }

    pub fn preferences(
        &mut self,
        ui: &mut Ui,
        runtime: Runtime,
        pinned: bool,
        trial: bool,
        connected: bool,
    ) {
        if eligible(runtime, pinned, trial, connected, self.item.is_some()) {
            let _ = draw(ui, &mut self.item, &mut self.notice, Item::install);
        }
    }
}

fn draw<T>(
    ui: &mut Ui,
    item: &mut Option<T>,
    notice: &mut Option<&'static str>,
    install: impl FnOnce(&Context) -> Result<T, &'static str>,
) -> Response {
    let mut enabled = item.is_some();
    let response = ui.checkbox(&mut enabled, LABEL);
    if response.changed() {
        *notice = None;
        if enabled {
            match install(ui.ctx()) {
                Ok(value) => *item = Some(value),
                Err(reason) => *notice = Some(reason),
            }
        } else {
            *item = None;
        }
    }
    if let Some(reason) = *notice {
        ui.label(reason);
    }
    ui.weak("Show restores the main window. Settings and Live Logs keep any open editor in place. Quit checks for unsaved work.");
    ui.add_space(4.);
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{Event, Modifiers, PointerButton, Pos2, RawInput, Rect, vec2};

    #[test]
    fn navigating_never_replaces_a_queued_quit() {
        let pending = std::cell::Cell::new(None);
        for action in [Action::Settings, Action::LiveLogs, Action::Show] {
            action.enqueue(&pending);
            assert_eq!(pending.take(), Some(action));
            Action::Quit.enqueue(&pending);
            action.enqueue(&pending);
            assert_eq!(pending.take(), Some(Action::Quit));
        }
    }

    #[test]
    fn menu_quit_only_requests_review_and_can_reveal_an_existing_prompt() {
        use eframe::egui::{ViewportCommand, ViewportId};

        let ctx = Context::default();
        let mut input = RawInput::default();
        let root = input.viewports.get_mut(&ViewportId::ROOT).unwrap();
        root.minimized = Some(true);
        root.occluded = Some(true);
        for (action, reviewing, quit, show) in [
            (Action::Show, false, false, true),
            (Action::Settings, false, false, true),
            (Action::LiveLogs, false, false, true),
            (Action::Settings, true, false, true),
            (Action::LiveLogs, true, false, true),
            (Action::Show, true, false, true),
            (Action::Quit, false, true, false),
            (Action::Quit, true, true, true),
        ] {
            let result = ctx.run_logic(&input, |ctx| {
                assert_eq!(action.request_quit(ctx, reviewing), quit);
            });
            let mut commands = Vec::new();
            for (id, sent) in result.viewport_commands {
                assert_eq!(id, ViewportId::ROOT);
                commands.extend(sent);
            }
            if show {
                assert_eq!(
                    commands,
                    [
                        ViewportCommand::Visible(true),
                        ViewportCommand::Minimized(false),
                        ViewportCommand::Focus,
                    ]
                );
            } else {
                assert!(commands.is_empty());
            }
        }
    }

    #[test]
    fn only_a_regular_native_main_can_offer_a_menu() {
        for mode in [Runtime::Native, Runtime::Python, Runtime::Adapter] {
            for trial in [false, true] {
                for pinned in [false, true] {
                    assert_eq!(
                        eligible(mode, pinned, trial, true, false),
                        mode == Runtime::Native && !trial && !pinned
                    );
                    assert!(!eligible(mode, pinned, trial, false, false));
                }
            }
        }
        assert!(eligible(Runtime::Native, false, false, false, true));
        assert_eq!(Menu::default().poll(), None);
    }

    #[test]
    fn installation_needs_a_click_and_a_second_click_removes_it() {
        for width in [260., 500.] {
            let ctx = Context::default();
            let mut item = None;
            let mut notice = None;
            let mut attempts = 0_usize;
            let mut target = None;
            for (click, installed, expected) in [
                (false, false, 0),
                (true, false, 1),
                (false, false, 1),
                (true, true, 2),
                (false, true, 2),
                (true, false, 2),
            ] {
                let mut input = RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 300.))),
                    ..Default::default()
                };
                if click {
                    let pos = target.unwrap();
                    input.events.push(Event::PointerMoved(pos));
                    for pressed in [true, false] {
                        input.events.push(Event::PointerButton {
                            pos,
                            button: PointerButton::Primary,
                            pressed,
                            modifiers: Modifiers::NONE,
                        });
                    }
                }
                let mut output = ctx.run_ui(input, |ui| {
                    let response = draw(ui, &mut item, &mut notice, |_| {
                        attempts += 1;
                        if attempts == 1 {
                            Err("Menu unavailable")
                        } else {
                            Ok(())
                        }
                    });
                    let center = response.rect.center();
                    assert!(ui.clip_rect().contains(center));
                    target = Some(center);
                });
                output.textures_delta.clear();
                assert_eq!(attempts, expected);
                assert_eq!(item.is_some(), installed);
                assert_eq!(notice.is_some(), expected == 1);
            }
        }
    }
}
