//! Keyboard-first navigation. Display names, shortcuts and diagrams describe
//! the available actions. Only the owning Desktop can dispatch one.
use super::*;

const SCOPES: [&str; 5] = ["All", "Panels", "Layouts", "Settings", "Chats"];
const ROW: f32 = 43.;

fn band(ui: &mut Ui, height: f32) -> Rect {
    ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover())
        .0
}

fn shortcut(action: &Action) -> Option<&'static str> {
    let mac = cfg!(target_os = "macos");
    Some(match action {
        Action::NewChat => {
            if mac {
                "⌘ N"
            } else {
                "Ctrl N"
            }
        }
        Action::Pane(Pane::Files) => {
            if mac {
                "⌘ J"
            } else {
                "Ctrl J"
            }
        }
        Action::Pane(Pane::Changes) => {
            if mac {
                "⌘ G"
            } else {
                "Ctrl G"
            }
        }
        Action::Pane(Pane::Browser) => {
            if mac {
                "⇧ ⌘ L"
            } else {
                "Shift Ctrl L"
            }
        }
        Action::Pane(Pane::Terminal) => "Ctrl `",
        _ => return None,
    })
}

fn diagram(p: &Painter, rect: Rect, tiles: &[(Pane, Rect)], active: bool) {
    let transform =
        emath::RectTransform::from_to(Rect::from_min_max(Pos2::ZERO, pos2(1., 1.)), rect);
    for &(pane, tile) in tiles {
        let region = transform.transform_rect(tile).shrink(0.9);
        if region.is_positive() {
            let tint = if pane == Pane::Chat {
                if active { GREEN } else { SECONDARY }
            } else if active {
                MUTED
            } else {
                Color32::from_gray(79)
            };
            p.rect_filled(region, 0., tint);
        }
    }
}

fn row(
    ui: &mut Ui,
    index: usize,
    item: &Item,
    active: bool,
    preview: Option<&[(Pane, Rect)]>,
) -> Response {
    let rect = band(ui, ROW);
    let hit = ui.interact(
        rect,
        ui.make_persistent_id(("command result", index, &item.label, item.group)),
        Sense::click(),
    );
    let p = ui.painter_at(rect);
    let highlighted = active || hit.has_focus();
    if highlighted {
        p.rect_filled(rect, 0., RAISED);
        p.rect_filled(Rect::from_min_size(rect.min, vec2(2., ROW)), 0., GREEN);
    }
    p.hline(rect.x_range(), rect.bottom() - 0.5, (1., SOFT_LINE));
    let wide = rect.width() >= 455.;
    let margin = if wide { 18. } else { 10. };
    let at = rect.left_center() + vec2(margin, 0.);
    let tone = if highlighted { GREEN } else { MUTED };
    p.text(
        at,
        Align2::LEFT_CENTER,
        format!("{:02}", index + 1),
        FontId::monospace(11.),
        tone,
    );
    let mut right = rect.right() - margin;
    if let Some(tiles) = preview {
        let r = Rect::from_center_size(pos2(right - 27., at.y), vec2(54., 27.));
        diagram(&p, r, tiles, highlighted);
        right = r.left() - 12.;
    } else if let Some(shortcut) = shortcut(&item.action) {
        let b = p.text(
            pos2(right - 6., at.y),
            Align2::RIGHT_CENTER,
            shortcut,
            FontId::monospace(11.),
            if highlighted { PAPER } else { SECONDARY },
        );
        let badge = b.expand2(vec2(6., 3.));
        p.rect_stroke(
            badge,
            0.,
            (1., Color32::from_gray(if highlighted { 77 } else { 52 })),
            StrokeKind::Inside,
        );
        right = badge.left() - 12.;
    }
    let left = at.x + if wide { 37. } else { 28. };
    let mut name = rect.with_min_x(left).with_max_x(right);
    if wide {
        let group = rect.with_min_x(rect.right() - 232.).with_max_x(right);
        fit_font(
            &p,
            group,
            &item.group.to_uppercase(),
            FontId::monospace(10.5),
            if highlighted { SECONDARY } else { MUTED },
        );
        name.max.x = group.left() - 14.;
    } else {
        name.max.y -= 12.;
        let sub = name.translate(vec2(0., 15.));
        fit_font(&p, sub, item.group, FontId::monospace(10.), MUTED);
    }
    fit(
        &p,
        name,
        &item.label,
        if wide { 15.5 } else { 13.5 },
        if highlighted { PAPER } else { SECONDARY },
    );
    let label = format!("{} · {}", item.label, item.group);
    hit.widget_info(|| WidgetInfo::selected(Role::Button, hit.enabled(), active, &label));
    hit.on_hover_text(label)
        .on_hover_cursor(CursorIcon::PointingHand)
}

impl Palette {
    fn tabs(&mut self, ui: &mut Ui) -> bool {
        let bar = band(ui, 34.);
        let compact = bar.width() < 348.;
        let mut x = bar.left() + if compact { 2. } else { 8. };
        let mut changed = false;
        ui.painter()
            .hline(bar.x_range(), bar.bottom() - 0.5, (1., EDGE));
        for scope in SCOPES {
            let selected = self.scope == scope;
            let pad = if compact { 4. } else { 10. };
            let font = FontId::proportional(if compact { 11. } else { 12.5 });
            let w = ui
                .painter()
                .layout_no_wrap(scope.into(), font.clone(), PAPER)
                .size()
                .x
                + pad * 2.;
            let r = Rect::from_min_size(pos2(x, bar.top()), vec2(w, bar.height()));
            let hit = ui
                .interact(
                    r,
                    ui.make_persistent_id(("command scope", scope)),
                    Sense::click(),
                )
                .on_hover_cursor(CursorIcon::PointingHand);
            hit.widget_info(|| WidgetInfo::selected(Role::Tab, hit.enabled(), selected, scope));
            if selected {
                ui.painter().hline(
                    r.shrink2(vec2(pad, 0.)).x_range(),
                    bar.bottom() - 1.,
                    (2., GREEN),
                );
            }
            ui.painter().text(
                r.center(),
                Align2::CENTER_CENTER,
                scope,
                font,
                if selected || hit.hovered() || hit.has_focus() {
                    PAPER
                } else {
                    MUTED
                },
            );
            if hit.clicked() {
                self.scope = scope;
                changed = true;
            }
            x = r.right();
        }
        changed
    }

    pub(super) fn draw(&mut self, ctx: &Context, choices: &[Item]) -> (bool, Option<Action>) {
        let mut close = false;
        let mut action = None;
        let modal = Modal::new(Id::unique("navigation palette"))
            .frame(composer::popup_frame(0))
            .backdrop_color(Color32::from_black_alpha(143))
            .show(ctx, |ui| {
                let width = (ctx.content_rect().width() - 32.).clamp(232., 640.);
                let rows = ((ctx.content_rect().height() - 176.) / ROW)
                    .floor()
                    .clamp(1., 9.);
                ui.set_width(width);
                ui.spacing_mut().item_spacing = Vec2::ZERO;
                let header = band(ui, 34.);
                let at = header.left_center() + vec2(17., 2.);
                ui.painter().rect_filled(
                    Rect::from_center_size(at + vec2(6., 0.), vec2(12., 2.)),
                    0.,
                    GREEN,
                );
                ui.painter().text(
                    at + vec2(22., 0.),
                    Align2::LEFT_CENTER,
                    "COMMAND PALETTE",
                    FontId::monospace(11.),
                    SECONDARY,
                );
                let exit =
                    Rect::from_center_size(header.right_center() - vec2(33., -2.), vec2(42., 22.));
                let hit = ui.interact(exit, ui.make_persistent_id("close palette"), Sense::click());
                hit.widget_info(|| {
                    WidgetInfo::labeled(Role::Button, hit.enabled(), "Close command palette")
                });
                ui.painter().rect(
                    exit,
                    0.,
                    if hit.hovered() || hit.has_focus() {
                        RAISED
                    } else {
                        PANEL
                    },
                    (1., EDGE),
                    StrokeKind::Inside,
                );
                ui.painter().text(
                    exit.center(),
                    Align2::CENTER_CENTER,
                    "Esc",
                    FontId::monospace(11.),
                    SECONDARY,
                );
                close |= hit.on_hover_cursor(CursorIcon::PointingHand).clicked();

                let key = |k| ctx.input_mut(|i| take_key(i, Modifiers::NONE, k));
                let up = key(Key::ArrowUp);
                let down = key(Key::ArrowDown);
                let open = key(Key::Enter);
                let input = band(ui, 48.);
                symbol_at(
                    ui.painter(),
                    input.left_center() + vec2(24., 0.),
                    Icon::Search,
                    SECONDARY,
                    19.,
                );
                let field = input
                    .shrink2(vec2(0., 9.))
                    .with_min_x(input.left() + 45.)
                    .with_max_x(input.right() - 13.);
                let entry = ui.put(
                    field,
                    TextEdit::singleline(&mut self.query)
                        .id(Id::unique("command search"))
                        .frame(Frame::NONE)
                        .desired_width(field.width())
                        .font(FontId::proportional(if width > 420. { 19. } else { 15. }))
                        .char_limit(300)
                        .hint_text(if width > 420. {
                            "Find an action or chat…"
                        } else {
                            "Find an action…"
                        }),
                );
                let changed = self.tabs(ui) || entry.changed();
                let start = std::mem::take(&mut self.focus);
                if start || changed || up || down {
                    if up || down {
                        ui.memory_mut(|m| m.move_focus(FocusDirection::None));
                    }
                    entry.request_focus();
                }
                if changed {
                    self.selected = 0;
                }
                let found = results(choices, &self.query, self.scope);
                self.selected = self.selected.min(found.len().saturating_sub(1));
                if up || down {
                    self.advance(found.len(), up);
                }
                let moved = ctx.input(|i| i.pointer.delta() != Vec2::ZERO);
                ScrollArea::vertical()
                    .id_salt("command results")
                    .animated(false)
                    .min_scrolled_height(1.)
                    .max_height(rows * ROW)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if found.is_empty() {
                            let rect = band(ui, rows * ROW);
                            fit(
                                ui.painter(),
                                rect.shrink2(vec2(18., 0.)),
                                "No matches. Try another search.",
                                14.,
                                SECONDARY,
                            );
                        }
                        for (index, item) in found.iter().enumerate() {
                            let diagram = if let Action::Layout(name) = &item.action {
                                self.layouts
                                    .iter()
                                    .find(|(id, _)| id == name)
                                    .map(|(_, tiles)| tiles.as_slice())
                            } else {
                                None
                            };
                            let active = self.selected == index;
                            let hit = row(ui, index, item, active, diagram);
                            if moved && hit.hovered() && !up && !down && !changed {
                                self.selected = index;
                            }
                            if hit.clicked() {
                                action = Some(item.action.clone());
                            }
                            if active && (up || down || changed || start) {
                                hit.scroll_to_me(None);
                            }
                        }
                    });
                if open {
                    action = found.get(self.selected).map(|item| item.action.clone());
                }
                let footer = band(ui, 34.);
                let p = ui.painter();
                p.hline(footer.x_range(), footer.top(), (1., EDGE));
                let number = if found.is_empty() {
                    0
                } else {
                    self.selected + 1
                };
                p.text(
                    footer.right_center() - vec2(15., 0.),
                    Align2::RIGHT_CENTER,
                    format!("{number:02} / {:02}", found.len()),
                    FontId::monospace(11.),
                    SECONDARY,
                );
                let hint = if width > 360. {
                    "↑ ↓  Navigate      Enter  Open"
                } else {
                    "↑ ↓  Enter"
                };
                p.text(
                    footer.left_center() + vec2(16., 0.),
                    Align2::LEFT_CENTER,
                    hint,
                    FontId::monospace(11.),
                    MUTED,
                );
            });
        (close || modal.should_close(), action)
    }
}
