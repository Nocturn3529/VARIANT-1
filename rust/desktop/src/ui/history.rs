use super::*;
use crate::deck::history::{Action, Header, MatchWindow};
use std::time::Instant;

impl Desktop {
    pub(super) fn history_bar(&mut self, ui: &mut Ui, bounds: Rect) -> Rect {
        let now = Instant::now();
        let Some(status) = self.deck.history_header(now) else {
            return bounds;
        };
        if status.waiting {
            ui.ctx().request_repaint_after(Duration::from_millis(250));
        }
        let two_lines =
            status.offer_match && status.viewing && status.earlier && bounds.width() < 340.;
        let multiple = self
            .deck
            .library
            .match_position(&self.deck.active)
            .filter(|&(_, n)| n > 1 && (status.offer_match || status.inspecting));
        let separate = multiple.is_some() && bounds.width() < 550.;
        let height = bounds
            .height()
            .min(if two_lines { 56. } else { 32. } + if separate { 24. } else { 0. });
        let bar = Rect::from_min_size(bounds.min, vec2(bounds.width(), height));
        ui.painter().rect_filled(bar, 0., PANEL);
        ui.painter()
            .hline(bar.x_range(), bar.bottom(), Stroke::new(1., EDGE));
        let mut bar = bar;
        if let Some((cursor, count)) = multiple {
            let place = if separate {
                bar.max.y -= 24.;
                Rect::from_min_size(bar.left_bottom(), vec2(bar.width(), 24.))
            } else {
                bar.max.x -= 142.;
                Rect::from_min_size(bar.right_top(), vec2(142., bar.height()))
            };
            let mut nav = sub(ui, place, ("match-navigation", &self.deck.active));
            let mut step = None;
            nav.with_layout(Layout::left_to_right(Align::Center), |ui| {
                ui.add_enabled_ui(self.deck.ready() && !status.waiting, |ui| {
                    if ui
                        .small_button("Prev")
                        .on_hover_text("Previous matching message")
                        .clicked()
                    {
                        step = Some(false);
                    }
                    ui.label(format!("{} / {count}", cursor + 1));
                    if ui
                        .small_button("Next")
                        .on_hover_text("Next matching message")
                        .clicked()
                    {
                        step = Some(true);
                    }
                });
            });
            if let Some(forward) = step
                && self.deck.library.step_match(&self.deck.active, forward)
            {
                self.deck.history_action(Action::CloseMatch, now);
                let command = self.deck.history_action(Action::ViewMatch, now);
                self.post(command);
                ui.ctx().request_repaint();
                return Rect::from_min_max(pos2(bounds.left(), bounds.top() + height), bounds.max);
            }
        }
        let mut strip = sub(
            ui,
            bar.shrink2(vec2(8., 4.)),
            ("history-bar", &self.deck.active, status.inspecting),
        );
        if let Some(action) = controls(&mut strip, &status, self.deck.ready(), &mut self.manager) {
            let cmd = self.deck.history_action(action, now);
            self.post(cmd);
        }
        Rect::from_min_max(pos2(bounds.left(), bounds.top() + height), bounds.max)
    }
}

fn controls(
    strip: &mut Ui,
    status: &Header,
    ready: bool,
    manager: &mut sidebar::Manager,
) -> Option<Action> {
    let mut action = None;
    let enabled = ready && !status.waiting;
    let bounds = strip.max_rect();
    let rows = if bounds.height() > 24. { 2 } else { 1 };
    for row in 0..rows {
        let mut rect = bounds;
        rect.min.y += row as f32 * 24.;
        rect.max.y = rect.bottom().min(rect.top() + 24.);
        sub(strip, rect, row).with_layout(Layout::left_to_right(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 6.;
            let mut button = |ui: &mut Ui, label: &str, kind| {
                let response = ui.add_enabled(
                    enabled || kind == Action::CloseMatch,
                    Button::new(RichText::new(label).size(12.)),
                );
                manager.watch(label, &response);
                if response.clicked() {
                    action = Some(kind);
                }
            };
            if row == 0 && status.earlier {
                button(ui, "Earlier messages", Action::Earlier);
            }
            if row == 0 && status.viewing {
                button(ui, "Back to latest", Action::Latest);
            }
            if row + 1 != rows {
                return;
            }
            if status.stale {
                button(ui, "Reload history", Action::Reload);
            }
            if status.offer_match {
                button(ui, "View match", Action::ViewMatch);
            }
            if status.inspecting {
                button(ui, "Close match", Action::CloseMatch);
            }
            if ui.available_width() > 35. {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.add(
                        Label::new(RichText::new(&status.label).color(MUTED).size(12.)).truncate(),
                    )
                    .on_hover_text(&status.label);
                });
            }
        });
    }
    action
}

pub(super) fn show_match(ui: &mut Ui, bounds: Rect, window: &MatchWindow) {
    let mut area = sub(ui, bounds, ("match-window", &window.request));
    ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(&mut area, |ui| {
            let width = ui.available_width().min(760.);
            let inset = ((ui.available_width() - width) * 0.5).max(8.);
            ui.add_space(8.);
            ui.horizontal_top(|ui| {
                ui.add_space(inset);
                ui.vertical(|ui| {
                    ui.set_width((width - 24.).max(1.));
                    if window.before {
                        ui.weak("Earlier messages omitted");
                    }
                    for (index, row) in window.rows.iter().enumerate() {
                        let selected = index == window.focus;
                        let role = if row.user { "You" } else { "Assistant" };
                        ui.separator();
                        let marker = if selected {
                            ui.label(
                                RichText::new(format!("{role}   ·   Match"))
                                    .strong()
                                    .color(Color32::from_rgb(162, 195, 222)),
                            )
                        } else {
                            ui.weak(role)
                        };
                        if selected {
                            let key = ui.scope_id().with("match-position");
                            let first = ui.data_mut(|data| {
                                let first = data.get_temp::<bool>(key).is_none();
                                data.insert_temp(key, true);
                                first
                            });
                            if first {
                                marker.scroll_to_me(Some(Align::Min));
                            }
                        }
                        let length = row.text.chars().count() as u64;
                        if row.text.is_empty() {
                            ui.weak("No text in this message");
                        } else {
                            if row.offset != 0 || length < row.total {
                                ui.weak(format!(
                                    "Characters {}–{} of {}",
                                    row.offset + 1,
                                    row.offset + length,
                                    row.total
                                ));
                            }
                            ui.add(
                                Label::new(RichText::new(&row.text).color(if selected {
                                    PAPER
                                } else {
                                    Color32::from_gray(192)
                                }))
                                .wrap()
                                .selectable(true),
                            );
                        }
                        ui.add_space(10.);
                    }
                    if window.after {
                        ui.separator();
                        ui.weak("Later messages omitted");
                    }
                });
            });
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_and_search_actions_fit_narrow_and_wide_timelines() {
        for width in [260., 550.] {
            for inspecting in [false, true] {
                let status = Header {
                    label: if inspecting {
                        "Loading search match…"
                    } else {
                        "102–201 of 1201"
                    }
                    .into(),
                    earlier: !inspecting,
                    viewing: !inspecting,
                    stale: false,
                    waiting: inspecting,
                    offer_match: !inspecting,
                    inspecting,
                };
                let ctx = Context::default();
                let height = if width < 340. && !inspecting {
                    48.
                } else {
                    24.
                };
                let rect = Rect::from_min_size(pos2(8., 8.), vec2(width - 16., height));
                let mut hit = None;
                for _ in 0..2 {
                    let mut input = RawInput::default();
                    if let Some(pos) = hit {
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
                    let mut action = None;
                    let mut output = ctx.run_ui(input, |ui| {
                        action = controls(
                            &mut sub(ui, rect, "test"),
                            &status,
                            true,
                            &mut sidebar::Manager::default(),
                        );
                    });
                    output.textures_delta.clear();
                    if hit.is_some() {
                        assert!(
                            action
                                == Some(if inspecting {
                                    Action::CloseMatch
                                } else {
                                    Action::ViewMatch
                                })
                        );
                        break;
                    }
                    assert!(action.is_none());
                    for shape in output.shapes {
                        if let Shape::Text(text) = shape.shape {
                            let label = text.galley.text();
                            let center = text.visual_bounding_rect().center();
                            assert!(
                                rect.contains(center),
                                "{label} at {center:?}, bounds {rect:?}"
                            );
                            if label
                                == if inspecting {
                                    "Close match"
                                } else {
                                    "View match"
                                }
                            {
                                hit = Some(center);
                            }
                        }
                    }
                    assert!(hit.is_some());
                }
            }
        }
    }
}
