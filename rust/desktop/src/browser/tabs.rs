use super::*;
use eframe::egui::scroll_area::ScrollBarVisibility;

const ADD: f32 = 28.;
const CLOSE: f32 = 22.;

enum Action {
    Select(usize),
    Close(usize),
    Add,
}

impl Group {
    fn change(&mut self, action: Action) {
        self.reveal = true;
        match action {
            Action::Add => self.add(),
            Action::Select(i) => {
                self.current = i;
                self.focus = false;
                self.error.clear();
                self.dirty = true;
            }
            Action::Close(i) => {
                if self.bound == self.tabs[i].meta.id {
                    self.bound.clear();
                }
                self.tabs.remove(i);
                if self.tabs.is_empty() {
                    self.add();
                } else if i < self.current {
                    self.current -= 1;
                } else if i == self.current {
                    self.current = i.min(self.tabs.len() - 1);
                    self.focus = self.tabs[self.current].address.is_empty();
                    self.error.clear();
                }
                self.dirty = true;
            }
        }
    }

    pub(super) fn strip(&mut self, ui: &mut Ui, rect: Rect, owner: &str) {
        let mut strip = sub(ui, rect, ("browser-tabs", owner));
        let button = Rect::from_min_max(pos2(rect.right() - ADD, rect.top()), rect.max);
        let reveal = std::mem::take(&mut self.reveal) || self.dirty;
        let mut change = chrome::button(
            &mut strip,
            button,
            "New browser tab",
            Icon::Plus,
            self.tabs.len() < store::LIMIT,
            false,
        )
        .then_some(Action::Add);
        let mut right = button.left();
        if self.save_failed {
            right -= 15.;
            let dot = Rect::from_center_size(pos2(right + 7., rect.center().y), Vec2::splat(12.));
            strip
                .interact(dot, strip.make_persistent_id("save-status"), Sense::hover())
                .on_hover_text("Could not save tabs for this chat.");
            strip
                .painter()
                .circle_filled(dot.center(), 3., Color32::LIGHT_RED);
        }
        let space = Rect::from_min_max(rect.min, pos2(right, rect.bottom()));
        let mut tabs = sub(&mut strip, space, "scroll");
        let count = self.tabs.len();
        let cap = (space.width() / count as f32).clamp(94., 220.);
        ScrollArea::horizontal()
            .id_salt(("tabs", owner))
            .auto_shrink([false, false])
            .scroll_bar_visibility(ScrollBarVisibility::AlwaysHidden)
            .show(&mut tabs, |ui| {
                ui.spacing_mut().item_spacing.x = 0.;
                ui.horizontal(|ui| {
                    for (i, tab) in self.tabs.iter().enumerate() {
                        let active = i == self.current;
                        let title = tab.title.borrow();
                        let title = if title.is_empty() {
                            "New tab"
                        } else {
                            title.as_str()
                        };
                        let measured = ui
                            .painter()
                            .layout_no_wrap(title.into(), FontId::proportional(11.), PAPER)
                            .size()
                            .x;
                        let marker = if tab.meta.agent { 14. } else { 0. };
                        let width = (measured.ceil() + 61. + marker).clamp(84., cap);
                        let (_, area) = ui.allocate_space(vec2(width, rect.height()));
                        let key = ui.make_persistent_id(("browser-tab", &tab.meta.id));
                        let mut tab_area = area;
                        tab_area.max.x -= CLOSE;
                        let close_area = Rect::from_min_max(tab_area.right_top(), area.max);
                        let hit = ui.interact(tab_area, key, Sense::click());
                        hit.widget_info(|| {
                            WidgetInfo::selected(Role::Tab, ui.is_enabled(), active, title)
                        });
                        if active && reveal || hit.gained_focus() {
                            ui.scroll_to_rect(area, None);
                        }
                        let hovered = ui.rect_contains_pointer(area);
                        let close = ui.interact(close_area, key.with("close"), Sense::click());
                        close.widget_info(|| {
                            WidgetInfo::labeled(Role::Button, true, format!("Close {title}"))
                        });
                        if close.clicked() || close.middle_clicked() || hit.middle_clicked() {
                            change = Some(Action::Close(i));
                        } else if hit.clicked() {
                            hit.request_focus();
                            if !active {
                                change = Some(Action::Select(i));
                            }
                        } else if hit.has_focus() && change.is_none() {
                            ui.memory_mut(|m| {
                                m.set_focus_lock_filter(
                                    key,
                                    EventFilter {
                                        horizontal_arrows: true,
                                        ..Default::default()
                                    },
                                )
                            });
                            let direction = ui.input_mut(|input| {
                                if input.consume_key(Modifiers::NONE, Key::ArrowRight) {
                                    1
                                } else if input.consume_key(Modifiers::NONE, Key::ArrowLeft) {
                                    count - 1
                                } else {
                                    0
                                }
                            });
                            if direction != 0 {
                                let next = (i + direction) % count;
                                let id = ui
                                    .make_persistent_id(("browser-tab", &self.tabs[next].meta.id));
                                ui.memory_mut(|m| m.request_focus(id));
                                change = Some(Action::Select(next));
                            }
                        }
                        if !ui.is_rect_visible(area) {
                            continue;
                        }
                        let p = ui.painter();
                        if hovered || hit.has_focus() {
                            p.rect_filled(area.shrink2(vec2(2., 3.)), 0., PANEL);
                        }
                        let color = if active || hovered { PAPER } else { SECONDARY };
                        let mid = area.center().y;
                        symbol(
                            p,
                            pos2(area.left() + 16., mid),
                            Icon::Globe,
                            if active { color } else { MUTED },
                        );
                        let label = Rect::from_min_max(
                            area.min + vec2(30., 0.),
                            tab_area.max - vec2(4. + marker, 0.),
                        );
                        fit(p, label, title, 11., color);
                        if tab.meta.agent {
                            let center = pos2(tab_area.right() - 8., mid);
                            p.circle_stroke(center, 3., Stroke::new(1., MUTED));
                            if tab.meta.retain() {
                                p.circle_filled(center, 1.5, MUTED);
                            }
                        }
                        if active || hovered || close.has_focus() {
                            if close.hovered() || close.has_focus() {
                                p.rect_filled(
                                    Rect::from_center_size(close_area.center(), Vec2::splat(18.)),
                                    0.,
                                    RAISED,
                                );
                            }
                            symbol(
                                p,
                                close_area.center(),
                                Icon::Close,
                                if close.hovered() { PAPER } else { MUTED },
                            );
                        }
                        if active {
                            p.rect_filled(
                                Rect::from_min_max(
                                    area.left_bottom() + vec2(8., -2.),
                                    area.max - vec2(8., 0.),
                                ),
                                0.,
                                PAPER,
                            );
                        }
                        hit.on_hover_cursor(CursorIcon::PointingHand)
                            .on_hover_text(title);
                        close
                            .on_hover_cursor(CursorIcon::PointingHand)
                            .on_hover_text("Close tab");
                    }
                });
            });
        if let Some(action) = change {
            self.change(action);
            ui.ctx().request_repaint();
        }
    }
}
