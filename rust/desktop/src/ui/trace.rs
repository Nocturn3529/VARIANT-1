use super::*;
use crate::browser::preferences::trace::{Phase, Trace};
use std::time::Instant;

fn status(ui: &mut Ui, area: Rect, trace: &Trace, manager: &mut sidebar::Manager) -> bool {
    let (description, action) = match trace.phase() {
        Phase::Armed => ("Trace allowed", "Disarm"),
        Phase::Recording => ("Recording trace", "Stop and discard"),
        Phase::Review => return false,
    };
    let remaining = trace.remaining(Instant::now());
    let action = if trace.sending() {
        "Discarding…"
    } else {
        action
    };
    let button = Rect::from_min_size(
        pos2(area.right() - 144., area.top() + 4.),
        vec2(134., area.height() - 8.),
    );
    ui.painter().rect_filled(area, 0., PANEL);
    ui.painter()
        .hline(area.x_range(), area.bottom(), (1., EDGE));
    let label = Rect::from_min_max(
        area.min + vec2(12., 0.),
        pos2(button.left() - 6., area.bottom()),
    );
    let title = format!("{description} · {remaining}s");
    let text = if area.width() > 550. {
        format!("Managed browser  /  {title}")
    } else {
        title
    };
    fit(
        ui.painter(),
        label,
        &text,
        12.,
        Color32::from_rgb(231, 195, 132),
    );
    let mut controls = sub(ui, button, "trace-action");
    if trace.sending() {
        controls.disable();
    }
    let response = controls.put(button, Button::new(action).corner_radius(2.));
    manager.watch(action, &response);
    response.clicked()
}

const ACCESS: &str = "Sharing saves the ZIP in this chat. Code and the selected model can read it, even after this turn ends.";
const SENSITIVE: &str = "The trace can include passwords, session cookies, typed input, request data, page content and screenshots from every managed tab in this chat.";

fn review(
    ctx: &Context,
    trace: &Trace,
    title: &str,
    manager: &mut sidebar::Manager,
) -> Option<bool> {
    let (bytes, digest) = trace.archive();
    let mut decision = None;
    let id = Id::unique(("share-managed-trace", trace.scope()));
    let seen = id.with("seen");
    let modal = Modal::new(id)
        .frame(
            Frame::new()
                .fill(PANEL)
                .stroke((1., EDGE))
                .corner_radius(3.)
                .inner_margin(16),
        )
        .show(ctx, |ui| {
            let size = ctx.content_rect().size();
            ui.set_width((size.x - 64.).clamp(242., 510.));
            ui.horizontal_wrapped(|ui| {
                ui.strong("Share browser trace?");
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.weak(format!("{}s left", trace.remaining(Instant::now())));
                });
            });
            ui.add(Label::new(title).truncate());
            ui.separator();
            let detail = ScrollArea::vertical()
                .id_salt(id.with("contents"))
                .max_height((size.y - 214.).clamp(78., 404.))
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    ui.label(ACCESS);
                    ui.add_space(6.);
                    ui.label(SENSITIVE);
                    ui.add_space(10.);
                    ui.weak(format!("ZIP  ·  {} bytes  ·  SHA-256", token_count(bytes)));
                    ui.add(Label::new(RichText::new(digest).monospace()).wrap());
                });
            let reviewed = ctx.data(|d| d.get_temp::<bool>(seen).unwrap_or(false));
            let bottom = detail.state.clamped_offset().y + detail.inner_rect.height();
            let at_end = bottom + 1. >= detail.content_size.y;
            if !reviewed && !ctx.will_discard() && at_end {
                ctx.data_mut(|d| d.insert_temp(seen, true));
                ctx.request_repaint();
            }
            ui.separator();
            let instruction = if trace.sending() {
                "Waiting for confirmation…"
            } else if reviewed {
                "Closing this review discards the private ZIP."
            } else {
                "Scroll to review the archive details."
            };
            ui.weak(instruction);
            ui.horizontal_wrapped(|ui| {
                let decline =
                    ui.add_enabled(!trace.sending(), Button::new("Discard").corner_radius(2.));
                manager.watch("Discard trace", &decline);
                let button = Button::new("Share ZIP with code and model").corner_radius(2.);
                let grant = ui.add_enabled(reviewed && trace.sharing(), button);
                manager.watch("Share trace", &grant);
                if decline.clicked() {
                    decision = Some(false)
                } else if grant.clicked() {
                    decision = Some(true)
                }
            });
        });
    if modal.should_close() && !trace.sending() {
        Some(false)
    } else {
        decision
    }
}

impl Desktop {
    pub(super) fn trace_owner(&self) -> bool {
        self.config.runtime == Runtime::Native
            && !self.pinned
            && self.browser.registered()
            && !self.windows.contains(&self.deck.active)
            && self.deck.epoch > 0
            && self.deck.switching.is_none()
    }

    pub(super) fn trace_response(&mut self, value: &mut Value) -> bool {
        if !matches!(
            value["type"].as_str(),
            Some("browser:trace:status" | "browser:trace:ack")
        ) {
            return false;
        }
        if self.trace_owner() {
            self.browser
                .preferences
                .trace_event(&self.deck, value, Instant::now());
        }
        if let Some(Value::String(proof)) = value.get_mut("review_id") {
            zeroize::Zeroize::zeroize(proof);
        }
        true
    }

    pub(super) fn trace_reviewing(&self) -> bool {
        self.browser
            .preferences
            .trace
            .as_ref()
            .is_some_and(|t| t.phase() == Phase::Review)
    }

    fn trace_decision(&mut self, share: bool) {
        if !self.trace_owner() {
            return;
        }
        let msg = self
            .browser
            .preferences
            .trace
            .as_mut()
            .and_then(|t| t.decide(&self.deck, share, Instant::now()));
        self.post(msg);
    }

    pub(super) fn trace_bar(&mut self, ui: &mut Ui, top: Rect) -> f32 {
        let Some(trace) = self
            .browser
            .preferences
            .trace
            .as_ref()
            .filter(|t| t.phase() != Phase::Review)
        else {
            return top.bottom();
        };
        let area = Rect::from_min_size(top.left_bottom(), vec2(top.width(), 32.));
        if status(ui, area, trace, &mut self.manager) {
            self.trace_decision(false);
        }
        area.bottom()
    }

    pub(super) fn review_trace(&mut self, ctx: &Context) {
        if !self.trace_reviewing()
            || self.reviews.pending.is_some()
            || self.computer.pending.is_some()
        {
            return;
        }
        if let Some(trace) = self.browser.preferences.trace.as_ref()
            && let Some(share) = review(ctx, trace, self.deck.title(), &mut self.manager)
        {
            self.trace_decision(share);
        }
    }
}
