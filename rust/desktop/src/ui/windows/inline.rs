// A comparison is an ordinary claimed chat with the same private socket,
// draft and handoff checks. Only its presentation changes.
use super::*;

pub(super) struct Split {
    pub(super) owner: String,
    below: bool,
    ratio: f32,
    secondary: bool,
}

impl Windows {
    pub(in crate::ui) fn has_inline(&self) -> bool {
        self.inline.is_some()
    }

    pub(in crate::ui) fn comparison_selected(&self) -> bool {
        self.inline
            .as_ref()
            .is_some_and(|split| split.secondary && self.entries.contains_key(&split.owner))
    }

    pub(in crate::ui) fn escape_inline(&mut self, ctx: &Context, epoch: u64) -> bool {
        let Some(split) = &self.inline else {
            return false;
        };
        let Some(window) = self.entries.get_mut(&split.owner) else {
            return false;
        };
        let focused = window.view.draft_had_focus(ctx);
        if !focused && ctx.memory(|m| m.focused().is_some()) {
            return false;
        }
        if focused
            && window.handoff.epoch == epoch
            && window.handoff.owner == split.owner
            && window.view.deck.active == split.owner
            && window.draft_moved
        {
            window.escape(ctx);
        }
        // Never forward a comparison key to the primary owner, even on
        // disconnect or while ownership is being returned.
        focused || split.secondary
    }

    pub(super) fn prune_inline(&mut self) {
        if self
            .inline
            .as_ref()
            .is_some_and(|s| !self.opening(&s.owner))
        {
            self.inline = None;
        }
    }
}

fn regions(area: Rect, below: bool, ratio: f32) -> Option<(Rect, Rect, Rect, bool)> {
    let wide = area.width() >= 686.;
    let tall = area.height() >= 624.;
    if !wide && !tall {
        return None;
    }
    let vertical = tall && (below || !wide);
    let (mut first, mut second) = (area, area);
    if vertical {
        let at = area.top()
            + (ratio * area.height())
                .clamp(312., area.height() - 312.)
                .round();
        first.max.y = at - 2.;
        second.min.y = at + 2.;
    } else {
        let at = area.left()
            + (ratio * area.width())
                .clamp(343., area.width() - 343.)
                .round();
        first.max.x = at - 2.;
        second.min.x = at + 2.;
    }
    let grip = if vertical {
        Rect::from_min_max(first.left_bottom(), second.right_top())
    } else {
        Rect::from_min_max(first.right_top(), second.left_bottom())
    };
    Some((first, second, grip, vertical))
}

impl Desktop {
    pub(in crate::ui) fn open_split_chat(&mut self, ctx: &Context, id: &str, below: bool) {
        if self.pinned
            || id.is_empty()
            || id == self.deck.active
            || self.deck.switching.is_some()
            || !self.windows.supported
            || self.windows.contains(id)
            || !self.deck.sessions.iter().any(|s| s.id == id && !s.archived)
        {
            return;
        }
        if self.windows.has_inline() {
            self.deck.notice = "Dock the comparison chat before opening another one.".into();
            return;
        }
        self.detach_from_sidebar(ctx, id);
        if self.windows.opening(id) {
            self.windows.inline = Some(Split {
                owner: id.into(),
                below,
                ratio: 0.5,
                secondary: true,
            });
            self.dock.cancel_drag();
            ctx.request_repaint();
        }
    }

    pub(in crate::ui) fn render_split(
        &mut self,
        ui: &mut Ui,
        area: Rect,
        blocked: bool,
    ) -> Option<Rect> {
        let Some(split) = self.windows.inline.as_mut() else {
            return Some(area);
        };
        let Some(window) = self.windows.entries.get_mut(&split.owner) else {
            return Some(area);
        };
        if !window.draft_moved
            || window.handoff.owner != split.owner
            || window.handoff.epoch != self.deck.epoch
        {
            return Some(area);
        }
        let key = ("comparison", &split.owner, window.handoff.epoch);
        if std::mem::take(&mut window.focus) {
            split.secondary = true;
        }
        let (primary, secondary) =
            if let Some((a, b, grip, vertical)) = regions(area, split.below, split.ratio) {
                let hit = ui
                    .interact(
                        grip,
                        ui.make_persistent_id((key, "resize")),
                        Sense::click_and_drag(),
                    )
                    .on_hover_cursor(if vertical {
                        CursorIcon::ResizeVertical
                    } else {
                        CursorIcon::ResizeHorizontal
                    });
                ui.painter().rect_filled(
                    grip,
                    0.,
                    if hit.hovered() || hit.dragged() {
                        MUTED
                    } else {
                        EDGE
                    },
                );
                if hit.dragged()
                    && let Some(p) = hit.interact_pointer_pos()
                {
                    split.ratio = if vertical {
                        (p.y - area.top()) / area.height()
                    } else {
                        (p.x - area.left()) / area.width()
                    };
                } else if hit.double_clicked() {
                    split.ratio = 0.5;
                }
                (Some(a), b)
            } else {
                let mut bar = sub(
                    ui,
                    Rect::from_min_size(area.min, vec2(area.width(), 30.)),
                    (key, "switch"),
                );
                bar.horizontal(|ui| {
                    ui.selectable_value(&mut split.secondary, false, "Main chat");
                    ui.selectable_value(&mut split.secondary, true, "Comparison");
                });
                let body = Rect::from_min_max(area.min + vec2(0., 30.), area.max);
                if !split.secondary {
                    return Some(body);
                }
                (None, body)
            };
        if !blocked && primary.is_some() {
            if let Some(p) = ui.input(|i| {
                i.pointer
                    .interact_pos()
                    .filter(|_| i.pointer.primary_pressed())
            }) {
                split.secondary = secondary.contains(p);
            } else if ui.memory(|m| m.has_focus(Id::unique(("draft", &self.deck.active)))) {
                split.secondary = false;
            } else if ui.memory(|m| m.has_focus(Id::unique(("draft", &split.owner)))) {
                split.secondary = true;
            }
        }
        let mut pane = sub(ui, secondary, key);
        if blocked {
            pane.disable();
        }
        pane.painter().rect_filled(secondary, 0., INK);
        let bar = Rect::from_min_size(secondary.min, vec2(secondary.width(), 32.));
        pane.painter().rect_filled(bar, 0., PANEL);
        let button = Rect::from_center_size(bar.right_center() - vec2(45., 0.), vec2(82., 24.));
        let title = Rect::from_min_max(bar.min + vec2(8., 0.), bar.max - vec2(95., 0.));
        fit(pane.painter(), title, window.view.deck.title(), 13., PAPER);
        if window.handoff.phase == Phase::Live {
            window.dock |= pane.put(button, Button::new("Dock chat")).clicked();
            if window.dock || !pane.is_enabled() {
                pane.disable();
            }
            let mut body = Rect::from_min_max(bar.left_bottom(), secondary.max);
            if !window.handoff.notice.is_empty() {
                fit(
                    pane.painter(),
                    Rect::from_min_size(body.min, vec2(body.width(), 26.)),
                    window.handoff.notice,
                    12.,
                    MUTED,
                );
                body.min.y += 26.;
            }
            if !blocked
                && !self.settings.open
                && !self.tasks.open
                && !self.menu
                && !self.deck.deletion.active()
                && self.deck.library.edit.is_none()
            {
                let modal = window.view.attachments.reviewing();
                if modal {
                    pane.disable();
                }
                if !window.dock
                    && pane.is_enabled()
                    && window.view.link.is_some()
                    && window.view.deck.active == split.owner
                    && window.view.deck.epoch == window.handoff.epoch
                {
                    window.view.conversation(&mut pane, body, split.secondary);
                }
                #[cfg(any(windows, target_os = "linux", test))]
                window.view.attachment_modal(ui.ctx(), window.dock);
            }
        } else if window.handoff.phase == Phase::Unconfirmed {
            window.check |= pane.put(button, Button::new("Check status")).clicked();
        } else {
            pane.centered_and_justified(|ui| ui.weak("Checking chat status…"));
        }
        if window.dock || window.check {
            ui.ctx().request_repaint();
        }
        primary
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn escape_follows_the_comparison_draft_even_after_egui_clears_focus() {
        let ctx = Context::default();
        let dir = tempfile::tempdir().unwrap();
        let mut view = Desktop::surface(
            Config::fixture(dir.path()),
            Link::disconnected(),
            logo(&ctx),
            true,
        );
        view.deck.online(7);
        view.deck.active = "b".into();
        view.deck.chats.entry("b".into()).or_default().loaded = true;
        let mut handoff = Transfer::new("b".into(), 7);
        handoff.phase = Phase::Live;
        let mut windows = Windows {
            inline: Some(Split {
                owner: "b".into(),
                below: false,
                ratio: 0.5,
                secondary: false,
            }),
            ..Default::default()
        };
        windows.entries.insert(
            "b".into(),
            Window {
                previous: None,
                handoff,
                view: Box::new(view),
                draft_moved: true,
                reading: false,
                focus: false,
                dock: false,
                quit: false,
                check: false,
                #[cfg(feature = "smoke")]
                capture: None,
            },
        );
        let id = Id::unique(("draft", "b"));
        let mut out = ctx.run_ui(RawInput::default(), |ui| {
            ui.add(TextEdit::singleline(&mut String::new()).id(id))
                .request_focus();
        });
        out.textures_delta.clear();
        let mut out = ctx.run_ui(
            RawInput {
                events: vec![Event::Key {
                    key: Key::Escape,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: Modifiers::NONE,
                }],
                ..Default::default()
            },
            |_| {
                assert!(windows.escape_inline(&ctx, 7));
                assert!(windows.escape_inline(&ctx, 8));
                ctx.memory_mut(|m| m.request_focus(Id::unique(("draft", "a"))));
                assert!(!windows.escape_inline(&ctx, 7));
                assert!(!windows.comparison_selected());
                windows.inline.as_mut().unwrap().secondary = true;
                assert!(windows.comparison_selected());
            },
        );
        out.textures_delta.clear();
    }

    #[test]
    fn two_owners_have_disjoint_input_rectangles_at_each_resize_limit() {
        for below in [false, true] {
            for ratio in [-1., 0.5, 2.] {
                for (width, height) in [(900., 712.), (686., 400.), (528., 634.)] {
                    let area = Rect::from_min_size(pos2(10., 30.), vec2(width, height));
                    let (first, second, divider, vertical) = regions(area, below, ratio).unwrap();
                    assert!(!first.intersects(second));
                    assert!(area.contains_rect(first) && area.contains_rect(second));
                    assert!(divider.is_positive());
                    assert_eq!(vertical, height >= 624. && (below || width < 686.));
                }
            }
        }
        assert!(regions(Rect::from_min_size(Pos2::ZERO, vec2(600., 420.)), true, 0.5).is_none());
    }
}
