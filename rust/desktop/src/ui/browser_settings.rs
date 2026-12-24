use super::*;
use crate::browser::preferences::{Action, Scope};
use std::time::Instant;

fn hit(ui: &mut Ui, manager: &mut sidebar::Manager, text: &str, enabled: bool) -> bool {
    let button = ui.add_enabled(enabled, Button::new(text));
    manager.watch(text, &button);
    button.clicked()
}

#[derive(PartialEq, Eq)]
enum Hit {
    Review,
    Decide(Action),
}

fn bar(
    ui: &mut Ui,
    manager: &mut sidebar::Manager,
    composer: Rect,
    bottom: f32,
    action: Action,
    busy: bool,
    managed: bool,
) -> (f32, Option<Hit>) {
    let (text, button) = match action {
        Action::Choose if managed => ("Choose a browser for this chat.", "Use built-in"),
        Action::Choose => (
            "External browser unavailable for this chat.",
            "Use built-in",
        ),
        Action::Retry if managed => ("Managed browser selected. Retry this action?", "Retry"),
        Action::Retry => ("Built-in browser selected. Retry this action?", "Retry"),
        Action::Refresh => ("Check this chat’s browser choice.", "Refresh"),
        Action::Cancel => ("Browser choice changed. Cancel this request.", ""),
    };
    let options = action == Action::Choose && managed;
    let buttons = if options { 252. } else { 174. };
    let stacked = composer.width() < 510.;
    let rect = Rect::from_min_max(
        pos2(composer.left(), bottom - if stacked { 60. } else { 36. }),
        pos2(composer.right(), bottom),
    );
    ui.painter()
        .rect(rect, 0., PANEL, (1., EDGE), StrokeKind::Inside);
    let text_area = Rect::from_min_max(
        rect.min + vec2(10., 0.),
        if stacked {
            rect.right_top() + vec2(-8., 29.)
        } else {
            rect.right_bottom() - vec2(buttons + 4., 0.)
        },
    );
    fit(
        ui.painter(),
        text_area,
        if busy { "Checking browser…" } else { text },
        12.,
        PAPER,
    );
    let mut row = sub(
        ui,
        Rect::from_min_max(
            rect.right_bottom() - vec2(buttons, if stacked { 31. } else { 36. }),
            rect.max - vec2(6., 0.),
        ),
        ("browser-choice", button),
    );
    let mut choice = None;
    row.spacing_mut().button_padding = vec2(8., 4.);
    row.spacing_mut().item_spacing.x = 6.;
    row.with_layout(Layout::right_to_left(Align::Center), |ui| {
        if hit(ui, manager, "Cancel", !busy) {
            choice = Some(Hit::Decide(Action::Cancel));
        }
        if options && hit(ui, manager, "Managed…", !busy) {
            choice = Some(Hit::Review);
        }
        if !button.is_empty() && hit(ui, manager, button, !busy) {
            choice = Some(Hit::Decide(action));
        }
    });
    (rect.top() - 6., choice)
}

impl Desktop {
    pub(super) fn browser_choice(&mut self, ui: &mut Ui, composer: Rect, top: f32) -> f32 {
        let prefs = &mut self.browser.preferences;
        let Some(action) = prefs.prompt() else {
            return top;
        };
        let (top, choice) = bar(
            ui,
            &mut self.manager,
            composer,
            top,
            action,
            prefs.busy() || !self.deck.ready(),
            prefs.managed_available && prefs.current.as_ref().is_some_and(|s| s.selection.managed),
        );
        if choice == Some(Hit::Review) && prefs.can_manage(&self.deck) {
            prefs.cancel_managed();
            prefs.confirm_managed = true;
            self.leave_settings();
            self.settings.review_browser();
        } else if let Some(Hit::Decide(clicked)) = choice {
            let command = prefs.decide(&self.deck, clicked, Instant::now());
            self.post(command);
        }
        top
    }

    pub(super) fn browser_settings(&mut self, ui: &mut Ui) -> Option<Value> {
        let main = self.trace_owner();
        let prefs = &mut self.browser.preferences;
        let active = prefs.prompt().is_some();
        let available = self.deck.ready() && !prefs.busy() && !active && prefs.trace.is_none();
        let can_arm = main && prefs.can_arm(&self.deck);
        let repeat = can_arm && prefs.reselecting();
        let idle = available && self.deck.current().is_some_and(|c| c.pending.is_none());
        let mut command = None;
        ui.horizontal(|ui| {
            ui.strong("This chat");
            ui.add(Label::new(RichText::new(self.deck.title()).weak()).truncate());
        });
        if prefs.trace.is_some() {
            ui.label("Close Settings to review or discard this chat’s trace.");
        }
        if prefs.allow_next_trace && !can_arm {
            prefs.cancel_managed();
        }
        if prefs.confirm_managed && (prefs.can_manage(&self.deck) || repeat) {
            ui.add_space(6.);
            if repeat {
                ui.strong("Allow a trace in this chat?");
                ui.label("Confirming closes all managed tabs and stops the browser for this chat. A new browser starts on the next browser request. Other chats stay open.");
            } else {
                ui.strong("Allow a managed browser for this chat?");
                ui.label("The agent can use a separate browser without a visible window. Video recording is off. You’ll need to approve the browser again after restarting VARIANT-1.");
            }
            if active {
                ui.weak("You’ll still need to choose Retry to continue the waiting action.");
            }
            if can_arm {
                ui.separator();
                let check = ui.checkbox(
                    &mut prefs.allow_next_trace,
                    "Allow one trace on my next turn",
                );
                self.manager.watch("Allow one trace", &check);
                ui.label("For two minutes, the agent can start a trace during your next turn. It can capture passwords, cookies, typed input, requests, screenshots and page contents across this chat’s managed tabs.");
                ui.weak("You’ll decide separately whether to share the ZIP with code and the model. You can stop and discard it at any time.");
            }
            let tracing = prefs.allow_next_trace;
            let action = if repeat {
                "Close tabs and allow trace"
            } else if tracing {
                "Allow browser and trace"
            } else {
                "Allow for this chat"
            };
            ui.add_space(6.);
            ui.horizontal_wrapped(|ui| {
                if hit(ui, &mut self.manager, "Back", true) {
                    prefs.cancel_managed();
                } else if hit(ui, &mut self.manager, action, !repeat || tracing) {
                    command = prefs.allow_managed(&self.deck, Instant::now());
                    if (active || tracing) && command.is_some() {
                        self.settings.toggle();
                    }
                }
            });
            return command;
        }
        prefs.cancel_managed();
        if active {
            ui.label("Close Settings to respond to the browser request above the composer.");
        } else if let Some(state) = &prefs.current {
            let source = if state.inherited {
                "Using default"
            } else {
                "Chat choice"
            };
            ui.label(format!("{} · {}", state.selection.label, source));
            ui.weak(
                if state.selection.managed && state.requires_choice && !prefs.managed_available {
                    "Unavailable in this desktop"
                } else {
                    state.summary
                },
            );
            if !state.selection.embedded
                && hit(ui, &mut self.manager, "Use built-in for this chat", idle)
            {
                command = prefs.select(&self.deck, Scope::Chat, Instant::now());
            }
        }
        if idle
            && (prefs.can_manage(&self.deck) || repeat)
            && hit(
                ui,
                &mut self.manager,
                if repeat {
                    "Review tracing…"
                } else {
                    "Use managed browser…"
                },
                true,
            )
        {
            prefs.confirm_default = false;
            prefs.confirm_managed = true;
        }
        if self.deck.epoch == 0 {
            ui.weak("Offline");
        } else if prefs.busy() {
            ui.weak("Checking browser…");
        } else if !prefs.error.is_empty() {
            ui.label(prefs.error);
        }
        ui.separator();
        ui.strong("Default browser");
        if let Some(default) = prefs.default {
            ui.label(default.label);
            if !default.embedded {
                if prefs.confirm_default {
                    ui.label("Switch every chat using the default to the built-in browser? Chats with their own selection stay unchanged.");
                    ui.horizontal_wrapped(|ui| {
                        if hit(ui, &mut self.manager, "Cancel", true) {
                            prefs.confirm_default = false;
                        }
                        if hit(ui, &mut self.manager, "Change default", idle) {
                            command = prefs.select(&self.deck, Scope::Default, Instant::now());
                        }
                    });
                } else if hit(ui, &mut self.manager, "Set built-in as default", idle) {
                    prefs.confirm_default = true;
                }
            }
        }
        ui.weak("Built-in tabs belong to one chat. Site sign-ins end when you quit.");
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            if hit(ui, &mut self.manager, "Refresh", available) {
                command = prefs.refresh(&self.deck, Instant::now());
            }
            if hit(ui, &mut self.manager, "List saved recordings", available) {
                command = prefs.recordings(&self.deck, Instant::now());
            }
        });
        if let Some(rows) = &prefs.recordings {
            if rows.is_empty() {
                ui.weak("No saved recordings for this chat.");
            }
            for (name, bytes) in rows {
                ui.horizontal(|ui| {
                    ui.weak(format!("{} bytes", token_count(*bytes)));
                    ui.add(Label::new(name).truncate());
                });
            }
        }
        command
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decision_and_cancel_fit_above_the_composer_at_every_width() {
        for width in [298., 350., 498., 510., 760.] {
            for (action, managed) in [
                (Action::Choose, false),
                (Action::Choose, true),
                (Action::Retry, false),
                (Action::Retry, true),
                (Action::Refresh, false),
                (Action::Cancel, false),
            ] {
                let ctx = Context::default();
                let input = RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width + 32., 400.))),
                    ..Default::default()
                };
                let composer = Rect::from_min_size(pos2(16., 254.), vec2(width, 108.));
                let mut top = 0.;
                let mut output = ctx.run_ui(input, |ui| {
                    let result = bar(
                        ui,
                        &mut sidebar::Manager::default(),
                        composer,
                        composer.top() - 10.,
                        action,
                        false,
                        managed,
                    );
                    top = result.0;
                    assert!(result.1.is_none());
                });
                output.textures_delta.clear();
                let space = Rect::from_min_max(pos2(composer.left(), top), composer.right_top());
                let mut labels = vec![];
                for shape in output.shapes {
                    if let Shape::Text(text) = shape.shape {
                        let bounds = text.visual_bounding_rect();
                        assert!(
                            space.contains_rect(bounds) && shape.clip_rect.contains_rect(bounds)
                        );
                        assert!(labels.iter().all(|prev| !bounds.intersects(*prev)));
                        labels.push(bounds);
                    }
                }
                assert_eq!(
                    labels.len(),
                    if action == Action::Cancel {
                        2
                    } else if action == Action::Choose && managed {
                        4
                    } else {
                        3
                    }
                );
            }
        }
    }
}
