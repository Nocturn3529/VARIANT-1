use super::*;

pub(super) const TABS: f32 = 30.;
pub(super) const NAV: f32 = 38.;
pub(super) const OPTIONS: f32 = 32.;
pub(super) const SEARCH: f32 = 31.;

#[derive(Default)]
pub(super) struct Request {
    pub navigate: bool,
    pub capture: bool,
    #[cfg(feature = "smoke")]
    pub go: Option<Pos2>,
}

pub(super) fn button(
    ui: &mut Ui,
    rect: Rect,
    name: &str,
    icon: Icon,
    enabled: bool,
    active: bool,
) -> bool {
    let enabled = enabled && ui.is_enabled();
    let hit = ui.interact(
        rect,
        ui.make_persistent_id(name),
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    hit.widget_info(|| WidgetInfo::labeled(Role::Button, enabled, name));
    let hot = enabled && (hit.hovered() || hit.has_focus());
    if hot || active {
        ui.painter()
            .rect_filled(rect, 0., if hot { RAISED } else { PANEL });
    }
    symbol(
        ui.painter(),
        rect.center(),
        icon,
        if !enabled {
            SECONDARY.gamma_multiply(0.3)
        } else if hot || active {
            PAPER
        } else {
            SECONDARY
        },
    );
    let clicked = enabled && hit.clicked();
    hit.on_hover_cursor(if enabled {
        CursorIcon::PointingHand
    } else {
        CursorIcon::Default
    })
    .on_hover_text(name);
    clicked
}

pub(super) fn input(
    ui: &mut Ui,
    rect: Rect,
    id: Id,
    text: &mut String,
    hint: &'static str,
    focus: bool,
    limit: usize,
) -> Response {
    let frame = Frame::NONE
        .inner_margin(Margin::symmetric(8, 0))
        .fill(Color32::from_rgb(5, 6, 6))
        .stroke(Stroke::new(
            1.,
            if ui.memory(|m| m.has_focus(id)) {
                MUTED
            } else {
                EDGE
            },
        ));
    let field = ui.put(
        rect,
        TextEdit::singleline(text)
            .id(id)
            .font(FontId::monospace(11.))
            .text_color(PAPER)
            .frame(frame)
            .hint_text(hint)
            .char_limit(limit)
            .align(Align2::LEFT_CENTER)
            .desired_width(rect.width()),
    );
    if focus {
        field.request_focus();
    }
    if (field.gained_focus() || focus)
        && let Some(mut state) = TextEdit::load_state(ui.ctx(), id)
    {
        state
            .cursor
            .set_char_range(Some(text::CCursorRange::select_all_str(text)));
        state.store(ui.ctx(), id);
    }
    field
}

impl Tab {
    pub(super) fn address_id(&self, ui: &Ui) -> Id {
        ui.make_persistent_id(("browser-address", &self.meta.id))
    }
    pub(super) fn bar(
        &mut self,
        ui: &mut Ui,
        rect: Rect,
        focus: &mut bool,
        capture: bool,
        ready: bool,
    ) -> Request {
        let editor = self.address_id(ui);
        let mut request = Request::default();
        let mut nav = sub(ui, rect, ("browser-nav", &self.meta.id));
        if self.popup.active() {
            self.find = None;
            self.downloads.invalidate();
            let close =
                Rect::from_center_size(rect.right_center() - vec2(20., 0.), Vec2::splat(26.));
            let text = rect.shrink2(vec2(8., 0.)).with_max_x(close.min.x);
            nav.painter().with_clip_rect(text).text(
                text.left_center(),
                Align2::LEFT_CENTER,
                format!(
                    "Pop-up   {}",
                    self.popup.origin().unwrap_or_else(|| "Blank page".into())
                ),
                FontId::proportional(12.),
                PAPER,
            );
            if button(&mut nav, close, "Close pop-up", Icon::Close, true, false) {
                self.popup.close();
            }
            return request;
        }
        if self.downloads.controls_active() {
            self.popup.cancel();
            nav.horizontal_centered(|ui| {
                ui.add_space(5.);
                self.downloads.controls(ui, self.view.as_ref());
            });
            return request;
        }
        let ui = &mut nav;
        let size = if rect.width() < 350. { 24. } else { 28. };
        let step = size + if rect.width() < 350. { 2. } else { 3. };
        let left = rect.left() + 6.;
        let right = rect.right() - 6.;
        let square = |x| Rect::from_center_size(pos2(x, rect.center().y), Vec2::splat(size));
        let start = |i: f32| square(left + size / 2. + i * step);
        let end = |i: f32| square(right - size / 2. - i * step);
        let can_back = self
            .view
            .as_ref()
            .is_some_and(|v| v.can_go_back().unwrap_or(false));
        let can_forward = self
            .view
            .as_ref()
            .is_some_and(|v| v.can_go_forward().unwrap_or(false));
        let back = button(ui, start(0.), "Back", Icon::Back, can_back, false);
        let forward = button(ui, start(1.), "Forward", Icon::Forward, can_forward, false);
        let reload = button(
            ui,
            start(2.),
            "Reload",
            Icon::Refresh,
            self.view.is_some(),
            false,
        );
        if (back || forward || reload)
            && let Some(view) = &self.view
        {
            self.downloads.start_navigation();
            self.find = None;
            if back {
                let _ = view.go_back();
            } else if forward {
                let _ = view.go_forward();
            } else {
                let _ = view.reload();
            }
        }
        let can_go = self.view.is_none()
            || self.address != self.loaded
            || ui.memory(|m| m.has_focus(editor));
        let field = Rect::from_min_max(
            pos2(left + 3. * step, rect.center().y - 14.),
            pos2(
                right - 3. * step - if can_go || ready { step } else { 0. },
                rect.center().y + 14.,
            ),
        );
        let hit = input(
            ui,
            field,
            editor,
            &mut self.address,
            "Address",
            std::mem::take(focus),
            store::MAX_URL,
        );
        request.navigate = hit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        if can_go {
            let go = end(3.);
            request.navigate |= button(
                ui,
                go,
                "Go",
                Icon::Forward,
                !self.address.trim().is_empty(),
                false,
            );
            #[cfg(feature = "smoke")]
            {
                request.go = Some(go.center());
            }
        }
        let ready = ready
            && self.address == self.loaded
            && !request.navigate
            && !back
            && !forward
            && !reload;
        if !can_go && ready {
            self.popup_control(ui, end(3.), ready);
        } else {
            self.popup.cancel();
        }
        if button(ui, end(2.), "Copy URL", Icon::Copy, ready, false) {
            ui.ctx().copy_text(self.loaded.clone());
        }
        request.capture = button(
            ui,
            end(1.),
            "Capture visible tab…",
            Icon::Camera,
            ready && capture,
            false,
        );
        if button(
            ui,
            end(0.),
            "Find in page",
            Icon::Search,
            ready,
            self.find.is_some(),
        ) {
            self.toggle_find(ui.ctx());
        }
        request
    }
}
