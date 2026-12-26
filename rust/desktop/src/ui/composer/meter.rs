use super::*;

const N: usize = 30;

fn amount(value: u64) -> String {
    match value {
        0..=999 => value.to_string(),
        1000..=999_999 => format!("{:.1}k", value as f64 / 1000.),
        _ => format!("{:.1}m", value as f64 / 1_000_000.),
    }
}

// Sample each occupied segment at its midpoint. An unknown breakdown
// stays monochrome, and even a small non-zero request gets a mark.
fn segments(input: Option<&crate::context::Input>) -> [Color32; N] {
    let mut colors = [RAISED; N];
    let Some(input) = input else {
        return colors;
    };
    let Some(limit) = input.limit.filter(|&n| n > 0) else {
        return colors;
    };
    let filled = (u128::from(input.tokens.min(limit)) * N as u128).div_ceil(limit.into()) as usize;
    for (i, color) in colors[..filled].iter_mut().enumerate() {
        *color = if let Some([messages, tools, _]) = input.breakdown {
            let midpoint = ((2 * i + 1) as u128 * u128::from(input.tokens)) / (2 * filled) as u128;
            if midpoint < u128::from(messages) {
                GREEN
            } else if midpoint < u128::from(messages) + u128::from(tools) {
                Color32::from_rgb(133, 186, 246)
            } else {
                Color32::from_gray(164)
            }
        } else {
            PAPER
        };
    }
    colors
}

const DIM: Color32 = Color32::from_gray(164);
const CATEGORIES: [&str; 7] = [
    "Messages", "Tools", "Skills", "MCPs", "Plugins", "Memory", "Other",
];

fn cell(ui: &mut Ui, height: f32) -> Rect {
    let (_, r) = ui.allocate_space(vec2(ui.available_width(), height));
    r.shrink2(vec2(14., 0.))
}

fn right(p: &Painter, r: Rect, text: &str, color: Color32) -> Rect {
    p.text(
        r.right_center(),
        Align2::RIGHT_CENTER,
        text,
        FontId::monospace(11.),
        color,
    )
}

fn value_row(ui: &mut Ui, title: &str, value: &str) {
    let rect = cell(ui, 22.);
    let p = ui.painter();
    let count = right(p, rect, value, PAPER);
    fit(
        p,
        Rect::from_min_max(rect.min, pos2(count.left() - 6., rect.bottom())),
        title,
        11.,
        DIM,
    );
}

fn capacity(ui: &mut Ui, usage: &crate::context::Usage) {
    let input = usage.latest.as_ref();
    let limit = input.map_or(usage.window, |i| i.limit);
    let reserve = input.and_then(|i| i.reserve);
    let remaining = input.and_then(|i| i.remaining());
    let rect = cell(ui, 13.);
    let step = (rect.width() + 2.5) / N as f32;
    for (index, tone) in segments(input).into_iter().enumerate() {
        let r = Rect::from_min_size(
            rect.min + vec2(index as f32 * step, 0.),
            vec2(step - 2.5, 13.),
        );
        ui.painter().rect(
            r,
            1.5,
            tone,
            (0.75, if tone == RAISED { EDGE } else { tone }),
            StrokeKind::Inside,
        );
    }
    ui.add_space(6.);
    let rect = cell(ui, 17.);
    let note = match (input, remaining) {
        (Some(_), Some(tokens)) => format!("{} free before reply reserve", amount(tokens)),
        (Some(i), None) => format!("{} input tokens", token_count(i.tokens)),
        _ if usage.projection.is_some() => "Waiting for the first measured request".into(),
        _ => "Waiting for the first model request".into(),
    };
    let p = ui.painter();
    let mut end = rect.right();
    if let Some(n) = input.and_then(|i| i.cached) {
        end = right(p, rect, &format!("{} cached", amount(n)), DIM).left() - 4.;
    }
    fit_font(
        p,
        Rect::from_min_max(rect.min, pos2(end, rect.bottom())),
        &note,
        FontId::monospace(11.),
        DIM,
    );
    ui.add_space(7.);
    value_row(
        ui,
        "Context window",
        &limit.map_or_else(|| "Unknown".into(), amount),
    );
    value_row(
        ui,
        "Reply reserve",
        &reserve.map_or_else(|| "—".into(), amount),
    );
    let headroom = remaining
        .zip(reserve)
        .map(|(free, reply)| free.saturating_sub(reply));
    value_row(
        ui,
        "Input headroom after reply reserve",
        &headroom.map_or_else(|| "Unknown".into(), amount),
    );
    if let Some(projected) = usage.projection {
        value_row(ui, "Estimated next request", &amount(projected));
    }
    ui.add_space(9.);
}

fn categories(ui: &mut Ui, input: Option<&crate::context::Input>, height: f32) {
    // The native host currently attributes messages, tools and other. The
    // intervening rows are zero placeholders in its session-context schema.
    let values = match input {
        None => Some([0; 7]),
        Some(i) => i
            .breakdown
            .map(|[messages, tools, other]| [messages, tools, 0, 0, 0, 0, other]),
    };
    for (index, name) in CATEGORIES.into_iter().enumerate() {
        let r = cell(ui, ((height - 135.) / 7.).clamp(22., 27.5));
        let p = ui.painter();
        p.hline(r.left() - 14. ..=r.right() + 14., r.top(), (1., SOFT_LINE));
        label(p, r.left_center(), name, 11., PAPER);
        let n = values.map(|a| a[index]);
        let pct = match (n, input.and_then(|i| i.limit)) {
            (Some(0), _) => "0.0%".into(),
            (Some(v), Some(w)) if w > 0 => format!("{:.1}%", v.min(w) as f64 * 100. / w as f64),
            _ => "—".into(),
        };
        right(p, r, &pct, DIM);
        right(
            p,
            r.translate(vec2(-49., 0.)),
            &n.map_or_else(|| "—".into(), amount),
            MUTED,
        );
        let width = (r.width() - 165.).max(0.);
        let track = Rect::from_min_size(r.left_center() + vec2(74., -1.), vec2(width, 2.));
        p.rect_filled(track, 1., Color32::from_gray(38));
        if let (Some(tokens), Some(i)) = (n, input)
            && tokens > 0
            && i.tokens > 0
        {
            let length = (width * tokens as f32 / i.tokens as f32).max(1.).min(width);
            p.rect_filled(
                Rect::from_min_size(track.min, vec2(length, 2.)),
                1.,
                SECONDARY,
            );
        }
        if let Some(tokens) = n {
            ui.interact(r,ui.make_persistent_id(("context category",index)),Sense::hover()).on_hover_text(if input.is_none(){
                "No model input measured yet.".to_owned()
            } else if (2..6).contains(&index) {
                "This category is not measured separately. Its tokens may be included in other rows.".to_owned()
            } else {format!("Estimated {} tokens",token_count(tokens))});
        }
    }
}

impl Desktop {
    fn context_footer(&mut self, ui: &mut Ui, source: &str) {
        let rect = cell(ui, 36.);
        let refresh = sub(ui, rect, "context refresh")
            .add_enabled_ui(self.can_refresh_chat(), |ui| {
                let btn =
                    Rect::from_center_size(rect.right_center() - vec2(32., 0.), vec2(70., 26.));
                header::link(ui, btn, Icon::Refresh, "Refresh")
            })
            .inner;
        self.manager.watch("Refresh usage", &refresh);
        if refresh.clicked() {
            for cmd in self.deck.refresh_usage() {
                self.post(Some(cmd));
            }
        }
        let mut end = rect.right() - 75.;
        if self.can_open_control(turns::Control::Tools) {
            enum Shortcut {
                Kernels,
                Tools,
            }
            for (name, icon, tag, action) in [
                (
                    "Manage Python kernels",
                    Icon::Terminal,
                    "Context Python",
                    Shortcut::Kernels,
                ),
                (
                    "Open tool catalog",
                    Icon::Sliders,
                    "Context tools",
                    Shortcut::Tools,
                ),
            ] {
                let btn =
                    Rect::from_center_size(pos2(end - 12., rect.center().y), Vec2::splat(24.));
                let hit = tool(ui, name, btn, icon, false);
                self.manager.watch(tag, &hit);
                if hit.clicked() {
                    match action {
                        Shortcut::Tools => {
                            self.open_control(turns::Control::Tools);
                        }
                        Shortcut::Kernels if self.deck.ready() => {
                            self.footer_ui.open_kernels();
                        }
                        Shortcut::Kernels => {}
                    }
                    ui.close();
                }
                end -= 26.;
            }
        }
        fit(
            ui.painter(),
            Rect::from_min_max(rect.min, pos2(end - 2., rect.bottom())),
            source,
            11.,
            DIM,
        );
    }

    pub(super) fn context_meter(&mut self, ui: &mut Ui, edge: f32) {
        let space = edge - self.model.right();
        let wide = space >= 90.;
        let size = vec2(if wide { 86. } else { 28. }, 28.);
        let meter_rect =
            Rect::from_center_size(self.model.right_center() + vec2(size.x / 2. + 3., 0.), size);
        let id = Id::unique(("usage", &self.deck.active, self.deck.epoch));
        let allowed = self.can_open_control(turns::Control::Usage)
            && !self.menu
            && !self.footer_ui.blocking();
        let meter = ui.interact(
            meter_rect,
            id,
            if allowed {
                Sense::click()
            } else {
                Sense::hover()
            },
        );
        meter.widget_info(|| WidgetInfo::labeled(Role::Button, allowed, "Context usage"));
        let latest = self
            .deck
            .current()
            .and_then(|chat| chat.usage.latest.as_ref());
        let fraction = latest.and_then(|i| i.fraction());
        let dot = meter_rect.left_center() + vec2(14., 0.);
        let p = ui.painter();
        let open = Popup::is_id_open(ui.ctx(), Popup::default_response_id(&meter));
        if open || meter.hovered() || meter.has_focus() {
            p.rect_filled(meter_rect, 0., Color32::from_gray(38));
        }
        p.circle_stroke(dot, 6., (2.4, Color32::from_gray(70)));
        if let Some(ratio) = fraction.filter(|&v| v > 0.) {
            let points = (0..=32)
                .map(|i| {
                    dot + Vec2::angled(std::f32::consts::TAU * (ratio * i as f32 / 32. - 0.25)) * 6.
                })
                .collect();
            p.add(Shape::line(points, (2.4, GREEN)));
        }
        if wide {
            let text = fraction.map_or_else(|| "Context".into(), |r| format!("{:.1}%", 100. * r));
            label(
                p,
                dot + vec2(13., 0.),
                &text,
                11.5,
                if meter.hovered() || open {
                    PAPER
                } else {
                    MUTED
                },
            );
        }
        if !allowed {
            return;
        }
        self.manager.watch("Context", &meter);
        let width = (ui.ctx().content_rect().width() - 24.).clamp(236., 378.);
        let max_height = (meter_rect.top() - 129.).max(64.);
        Popup::from_toggle_button_response(&meter)
            .align(RectAlign::TOP_START)
            .gap(8.)
            .width(width)
            .frame(super::popup_frame(0))
            .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| self.context_panel(ui, id, width, max_height));

        meter
            .on_hover_cursor(CursorIcon::PointingHand)
            .on_hover_text("Context usage and session budget");
    }

    fn context_panel(&mut self, ui: &mut Ui, id: Id, width: f32, max_height: f32) {
        ui.set_width(width);
        ui.spacing_mut().item_spacing.y = 0.;
        let Some(chat) = self.deck.current() else {
            return;
        };
        let usage = &chat.usage;
        let input = usage.latest.as_ref();
        let source = if usage.previous {
            "Last known input"
        } else if input.is_some_and(|i| i.estimated) {
            "Estimated input"
        } else if input.is_some() {
            "Last model input"
        } else {
            "Session context"
        };
        let cap = cell(ui, 63.);
        let p = ui.painter();
        p.rect_filled(cap.expand2(vec2(14., 0.)), 0., RAISED);
        p.hline(
            cap.left() - 14. ..=cap.right() + 14.,
            cap.bottom(),
            (1., EDGE),
        );
        label(p, cap.min + vec2(0., 18.), source, 11., DIM);
        let title = match input.and_then(|i| i.fraction()) {
            Some(r) => format!("{:.1}% used", 100. * r),
            None if input.is_some() => "Window unknown".into(),
            None => "Awaiting measurement".into(),
        };
        let limit = input.map_or(usage.window, |i| i.limit);
        let total = format!(
            "{} / {}",
            input.map_or_else(|| "—".into(), |i| amount(i.tokens)),
            limit.map_or_else(|| "—".into(), amount)
        );
        let line = Rect::from_min_max(cap.min + vec2(0., 29.), cap.max - vec2(0., 8.));
        let count = right(p, line, &total, DIM);
        fit_font(
            p,
            Rect::from_min_max(line.min, pos2(count.left() - 6., line.bottom())),
            &title,
            forms::strong(ui, 14.),
            PAPER,
        );
        let close_rect = Rect::from_center_size(cap.right_top() + vec2(-5., 16.), Vec2::splat(20.));
        let close = tool(ui, "Close Context usage", close_rect, Icon::Close, false);
        self.manager.watch("Close Context usage", &close);
        if close.clicked() {
            ui.close();
        }
        use crate::deck::budget::{Budget, Status};
        let show_budget = self.deck.recovery.native
            && match &chat.budget {
                Budget::Initial => false,
                Budget::Recorded(Status::Clear, rows) => !rows.is_empty(),
                _ => true,
            };
        ScrollArea::vertical()
            .id_salt(id.with("usage-details"))
            .max_height(max_height)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                ui.add_space(13.);
                capacity(ui, usage);
                categories(ui, input, max_height);
                if show_budget {
                    Frame::new()
                        .inner_margin(Margin::symmetric(14, 5))
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing.y = 4.;
                            budget::section(ui, &chat.budget);
                        });
                }
            });
        self.context_footer(ui, source);
        if self.footer_ui.blocking() {
            ui.close();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn short_context_panel_fits_all_categories_before_the_first_request() {
        let ctx = Context::default();
        desktop_style(&ctx);
        let mut usage = crate::context::Usage::default();
        usage.window = Some(8192);
        let mut output = ctx.run_ui(RawInput::default(), |ui| {
            ui.set_width(378.);
            ui.spacing_mut().item_spacing.y = 0.;
            ui.add_space(13.);
            capacity(ui, &usage);
            categories(ui, None, 308.);
            assert!(ui.min_rect().height() <= 308.);
        });
        output.textures_delta.clear();
        let mut labels = Vec::new();
        for clipped in output.shapes {
            if let Shape::Text(text) = clipped.shape {
                assert!(
                    clipped
                        .clip_rect
                        .contains(text.visual_bounding_rect().center())
                );
                labels.push(text.galley.text().to_owned());
            }
        }
        for title in CATEGORIES.into_iter().chain([
            "Context window",
            "8.2k",
            "Reply reserve",
            "Input headroom after reply reserve",
        ]) {
            assert!(labels.iter().any(|v| v == title), "missing {title}");
        }
    }

    #[test]
    fn meter_marks_known_occupancy_and_preserves_unknown_input() {
        use crate::context::Input;
        let mut input = Input {
            tokens: 1,
            limit: None,
            estimated: false,
            cached: None,
            captured: None,
            reserve: None,
            breakdown: None,
        };
        let empty = segments(None);
        assert_eq!(segments(Some(&input)), empty);
        input.limit = Some(u64::MAX);
        let tiny = segments(Some(&input));
        assert_eq!(tiny[0], PAPER);
        assert_eq!(tiny[1..], empty[1..]);
        input.tokens = u64::MAX;
        input.breakdown = Some([u64::MAX, 0, 0]);
        assert_eq!(segments(Some(&input)), [GREEN; N]);
        input.limit = Some(10);
        input.tokens = 5;
        input.breakdown = Some([2, 3, 0]);
        let mixed = segments(Some(&input));
        assert_eq!(&mixed[..6], &[GREEN; 6]);
        assert_eq!(mixed[6], Color32::from_rgb(133, 186, 246));
        assert_eq!(mixed[15..], empty[15..]);
    }
}
