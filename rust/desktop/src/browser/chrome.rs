use super::*;

pub(super) const TABS: f32 = 30.;
pub(super) const NAV: f32 = 38.;
pub(super) const OPTIONS: f32 = 32.;
pub(super) const SEARCH: f32 = 31.;

#[derive(Default)]
pub(super) struct Request {
    pub navigate: bool,
    pub capture: bool,
    pub add: bool,
    pub console: bool,
    pub inspect: bool,
    pub outline: bool,
    #[cfg(feature = "smoke")]
    pub go: Option<Pos2>,
    #[cfg(feature = "smoke")]
    pub outline_target: Option<Pos2>,
}

pub(super) fn button(
    ui: &mut Ui,
    rect: Rect,
    name: &str,
    icon: Icon,
    enabled: bool,
    active: bool,
) -> bool {
    icon_button(ui, rect, name, Glyph::Standard(icon), enabled, active)
}

pub(super) enum Glyph {
    Standard(Icon),
    Inspector,
    Popup,
}

pub(super) fn icon_button(
    ui: &mut Ui,
    rect: Rect,
    name: &str,
    icon: Glyph,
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
    let tint = if !enabled {
        SECONDARY.gamma_multiply(0.4)
    } else if hot || active {
        PAPER
    } else {
        SECONDARY
    };
    let p = ui.painter();
    let center = rect.center();
    let stroke = Stroke::new(1.3, tint);
    match icon {
        Glyph::Standard(icon) => symbol(p, center, icon, tint),
        Glyph::Popup => {
            let window = Rect::from_center_size(center, vec2(16., 14.));
            if active {
                p.rect_filled(window, 2., PAPER);
            }
            let ink = Stroke::new(1.3, if active { INK } else { tint });
            p.rect_stroke(window, 2., stroke, StrokeKind::Inside);
            p.line_segment([center + vec2(-7., -3.), center + vec2(7., -3.)], ink);
            let plus = center + vec2(0., 1.7);
            p.line_segment([plus - vec2(3., 0.), plus + vec2(3., 0.)], ink);
            if !active {
                p.line_segment([plus - vec2(0., 3.), plus + vec2(0., 3.)], ink);
            }
        }
        Glyph::Inspector => {
            for side in [-1., 1.] {
                p.add(Shape::line(
                    vec![
                        center + vec2(side * 3., -4.),
                        center + vec2(side * 7., 0.),
                        center + vec2(side * 3., 4.),
                    ],
                    stroke,
                ));
            }
            p.line_segment([center + vec2(-1., 6.), center + vec2(1., -6.)], stroke);
        }
    }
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

const SINGLE_ROW: f32 = 496.;
pub(super) fn height(width: f32) -> f32 {
    if width < SINGLE_ROW { NAV + 31. } else { NAV }
}

#[derive(Default, Clone, Copy)]
pub(super) struct Controls {
    pub ready: bool,
    pub capture: bool,
    pub add: bool,
    pub tools: bool,
    pub idle: bool,
}

pub(super) struct Layout {
    pub field: Rect,
    pub nav: [Rect; 3],
    pub go: Rect,
    pub tools: [Rect; 7],
}

impl Layout {
    pub(super) fn new(rect: Rect) -> Self {
        let narrow = rect.width() < SINGLE_ROW;
        let step = if rect.width() < 350. { 26. } else { 31. };
        let size = Vec2::splat(step - 2.);
        let y = rect.top() + NAV * 0.5;
        let start = rect.left() + 5.;
        let end = rect.right() - 5.;
        let nav = std::array::from_fn(|i| {
            Rect::from_center_size(pos2(start + (i as f32 + 0.5) * step, y), size)
        });
        let go = Rect::from_center_size(pos2(end - step * if narrow { 0.5 } else { 7.5 }, y), size);
        let field = Rect::from_min_max(
            pos2(nav[2].right() + 3., y - 14.),
            pos2(go.left() - 3., y + 14.),
        );
        let tools = std::array::from_fn(|i| {
            if narrow {
                let width = (rect.width() - 10.) / 7.;
                Rect::from_center_size(
                    pos2(start + width * (i as f32 + 0.5), rect.bottom() - 16.),
                    vec2(width - 2., 28.),
                )
            } else {
                Rect::from_center_size(pos2(end - (6.5 - i as f32) * step, y), size)
            }
        });
        Self {
            field,
            nav,
            go,
            tools,
        }
    }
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
        controls: Controls,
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
        let shape = Layout::new(rect);
        let [previous, next, reload_rect] = shape.nav;
        let [copy, camera, find, outline, new_tab, console, inspector] = shape.tools;
        let can_back = self
            .view
            .as_ref()
            .is_some_and(|v| v.can_go_back().unwrap_or(false));
        let can_forward = self
            .view
            .as_ref()
            .is_some_and(|v| v.can_go_forward().unwrap_or(false));
        let back = button(ui, previous, "Back", Icon::Back, can_back, false);
        let forward = button(ui, next, "Forward", Icon::Forward, can_forward, false);
        let stopping = self.view.is_some()
            && self.loading.get()
            && controls.idle
            && !self.meta.agent
            && !self.meta.internal;
        let reload = if stopping {
            button(ui, reload_rect, "Stop loading", Icon::Close, true, false)
        } else {
            button(ui, reload_rect, "Reload", Icon::Refresh, true, false)
        };
        if reload && stopping {
            self.stop_loading();
        } else if back || forward || reload {
            self.outline = None;
            self.stop_inspection();
            self.downloads.start_navigation();
            self.find = None;
            if let Some(view) = &self.view {
                self.address.clone_from(&self.loaded);
                let outcome = if back {
                    view.go_back()
                } else if forward {
                    view.go_forward()
                } else {
                    view.reload()
                };
                if outcome.is_err() {
                    self.address_failure("Could not navigate this page.", None);
                }
            } else if !self.loaded.is_empty() && self.address == self.loaded {
                request.navigate = true;
            } else {
                *focus = true;
            }
        }
        let can_go = self.view.is_none()
            || self.address != self.loaded
            || ui.memory(|m| m.has_focus(editor));
        let hit = input(
            ui,
            shape.field,
            editor,
            &mut self.address,
            "Address or search",
            std::mem::take(focus),
            store::MAX_URL,
        )
        .on_hover_text("⌘-click a page link to review opening or copying it.");
        if hit.changed() {
            self.failure = None;
            self.outline = None;
        }
        if (hit.clicked() || hit.gained_focus())
            && let Some(view) = self.view.as_ref()
        {
            window::focus_controls(view);
        }
        request.navigate |= hit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        if can_go {
            request.navigate |= button(
                ui,
                shape.go,
                "Go",
                Icon::Forward,
                !self.address.trim().is_empty(),
                false,
            );
            #[cfg(feature = "smoke")]
            {
                request.go = Some(shape.go.center());
            }
        }
        let stable = !request.navigate && !back && !forward && !reload;
        let ready = controls.ready && self.address == self.loaded && stable;
        let blank = controls.idle
            && stable
            && self.loaded.is_empty()
            && self.address.is_empty()
            && self.view.is_none()
            && !self.meta.internal
            && !self.meta.agent;
        if !can_go && ready {
            self.popup_control(ui, shape.go, ready);
        } else {
            self.popup.cancel();
        }
        if button(ui, copy, "Copy URL", Icon::Copy, ready || blank, false) {
            ui.ctx().copy_text(if blank {
                "about:blank".into()
            } else {
                self.loaded.clone()
            });
        }
        if button(
            ui,
            camera,
            if ready && !controls.capture {
                "Keep the chat visible and ready to accept an image to capture this tab."
            } else {
                "Capture visible tab…"
            },
            Icon::Camera,
            (ready && controls.capture) || blank,
            false,
        ) {
            if blank {
                self.address_failure("Open a page to capture it.", None);
                *focus = true;
            } else {
                request.capture = true;
            }
        }
        if button(
            ui,
            find,
            "Find in page",
            Icon::Search,
            ready || blank,
            self.find.is_some(),
        ) {
            self.toggle_find(ui.ctx());
            if let Some(view) = &self.view {
                window::focus_controls(view);
            }
        }
        let can_outline = controls.tools && stable && (ready || self.outline.is_some());
        #[cfg(feature = "smoke")]
        {
            request.outline_target = can_outline.then_some(outline.center());
        }
        request.outline = button(
            ui,
            outline,
            "Page outline · jump to a heading or link",
            Icon::List,
            can_outline,
            self.outline.is_some(),
        );
        request.add = button(
            ui,
            new_tab,
            "New browser tab",
            Icon::Plus,
            controls.add,
            false,
        );
        let tools = controls.tools && stable;
        request.console = button(
            ui,
            console,
            "Browser console and diagnostics",
            Icon::Terminal,
            tools,
            self.diagnostics.open,
        );
        request.inspect = icon_button(
            ui,
            inspector,
            "Web Inspector…",
            Glyph::Inspector,
            tools,
            self.diagnostics.inspecting(),
        );
        request
    }
}
