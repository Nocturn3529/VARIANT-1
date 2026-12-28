use super::*;

pub(super) fn surface(ui: &Ui, rect: Rect, focus: Id, engaged: bool) {
    let p = ui.painter();
    let edge = if engaged {
        Color32::from_gray(89)
    } else {
        Color32::from_gray(57)
    };
    p.rect(rect, 0., PANEL, (1., edge), StrokeKind::Inside);
    let line = rect.shrink2(vec2(14., 0.));
    p.hline(line.x_range(), rect.bottom() - 53., (1., EDGE));
    // Keyboard focus has a fixed origin even as the draft grows upward.
    let amount = if settings::reduced_motion(ui.ctx()) {
        if engaged { 1. } else { 0. }
    } else {
        ui.ctx()
            .animate_bool_with_time(focus.with("focus rule"), engaged, 0.14)
    };
    if amount > 0. {
        p.rect_filled(
            Rect::from_min_size(rect.min, vec2(32. * amount, 2.)),
            0.,
            GREEN,
        );
    }
}

pub(super) fn model(
    p: &Painter,
    hit: &Response,
    text: &str,
    provider: Option<&str>,
    pinned: bool,
    open: bool,
) {
    let r = hit.rect;
    let on = open || hit.has_focus();
    p.rect(
        r,
        0.,
        if on || hit.hovered() { EDGE } else { SOFT_LINE },
        (
            1.,
            if on {
                SECONDARY
            } else {
                Color32::from_gray(53)
            },
        ),
        StrokeKind::Inside,
    );
    let compact = r.width() < 104.;
    let icon = !compact || r.width() < 65.;
    let chevron = !pinned && r.width() >= 65.;
    if icon {
        let center = if compact {
            r.center()
        } else {
            r.left_center() + vec2(16., 0.)
        };
        symbol(p, center, Icon::Model, if open { GREEN } else { SECONDARY });
    }
    if chevron {
        symbol_at(
            p,
            r.right_center() - vec2(14., 0.),
            Icon::ChevronDown,
            SECONDARY,
            14.,
        );
    }
    if !compact || !icon {
        let name = Rect::from_min_max(
            r.min + vec2(if icon { 31. } else { 8. }, 0.),
            r.max - vec2(if chevron { 25. } else { 8. }, 0.),
        );
        picker::fit_model(p, name, text, provider, 12.5, PAPER);
    }
}

pub(super) fn submit(ui: &Ui, hit: &Response, enabled: bool, stop: bool, queued: bool) {
    let p = ui.painter();
    let on = hit.has_focus() || hit.hovered();
    let color = if !enabled {
        RAISED
    } else if on {
        Color32::WHITE
    } else {
        PAPER
    };
    let glyph = if enabled { INK } else { MUTED };
    p.rect(
        hit.rect,
        0.,
        color,
        (
            1.,
            if enabled {
                color
            } else {
                Color32::from_gray(55)
            },
        ),
        StrokeKind::Inside,
    );
    if hit.has_focus() {
        p.rect_stroke(hit.rect.expand(2.), 0., (1., GREEN), StrokeKind::Outside);
    }
    let at = hit.rect.center();
    if stop {
        p.rect_filled(Rect::from_center_size(at, Vec2::splat(11.)), 0., INK);
    } else if queued {
        // A second line below the arrow distinguishes a queued follow-up
        // from steering an in-flight reply, even without color.
        symbol_at(p, at - vec2(0., 2.), Icon::Send, glyph, 14.);
        p.hline(at.x - 6. ..=at.x + 6., at.y + 7., (1.5, glyph));
    } else {
        symbol_at(p, at, Icon::Send, glyph, 19.);
    }
}

pub(super) fn palette(ui: &mut Ui, right: f32, y: f32) -> bool {
    let rect = Rect::from_center_size(pos2(right - 34., y), vec2(60., 30.));
    let hit = ui.interact(
        rect,
        ui.make_persistent_id("composer commands"),
        Sense::click(),
    );
    let on = hit.hovered() || hit.has_focus();
    let p = ui.painter();
    if on {
        p.rect_filled(rect, 0., RAISED);
    }
    let ink = if on { PAPER } else { MUTED };
    symbol_at(
        p,
        rect.left_center() + vec2(10., 0.),
        Icon::Search,
        ink,
        14.,
    );
    p.text(
        rect.right_center() - vec2(5., 0.),
        Align2::RIGHT_CENTER,
        if cfg!(target_os = "macos") {
            "⌘ K"
        } else {
            "Ctrl K"
        },
        FontId::monospace(11.),
        ink,
    );
    hit.widget_info(|| WidgetInfo::labeled(Role::Button, hit.enabled(), "Open command palette"));
    hit.on_hover_text("Find an action or chat")
        .on_hover_cursor(CursorIcon::PointingHand)
        .clicked()
}
