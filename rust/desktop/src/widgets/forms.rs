//! Shared sizing and controls for the settings sheet and composer menus.
use super::*;

pub fn strong(ui: &Ui, size: f32) -> FontId {
    let mut font = TextStyle::Heading.resolve(ui.style());
    font.size = size;
    font
}

pub fn style(ui: &mut Ui) {
    let style = ui.style_mut();
    style.spacing.item_spacing = vec2(8., 7.);
    style.spacing.interact_size.y = 27.;
    style.spacing.button_padding = vec2(9., 4.);
    for (kind, size) in [
        (TextStyle::Body, 13.),
        (TextStyle::Button, 12.5),
        (TextStyle::Heading, 16.),
        (TextStyle::Small, 11.5),
    ] {
        if let Some(font) = style.text_styles.get_mut(&kind) {
            font.size = size;
        }
    }
    let v = &mut style.visuals;
    v.weak_text_color = Some(Color32::from_gray(158));
    v.extreme_bg_color = INK;
    v.widgets.noninteractive.bg_stroke = Stroke::new(1., Color32::from_gray(43));
    v.selection.bg_fill = Color32::from_gray(51);
    for widget in [
        &mut v.widgets.inactive,
        &mut v.widgets.hovered,
        &mut v.widgets.active,
        &mut v.widgets.open,
    ] {
        widget.corner_radius = 5.into();
        widget.expansion = 0.;
    }
}

/// Local to the Settings sheet. The model picker has its own density and radii.
pub fn settings_style(ui: &mut Ui, compact: bool) {
    let narrow = ui.available_width() < 480.;
    let s = ui.style_mut();
    s.spacing.item_spacing = vec2(8., if compact { 7. } else { 10. });
    s.spacing.button_padding = vec2(if narrow { 8. } else { 10. }, 5.);
    s.spacing.interact_size.y = if compact { 28. } else { 32. };
    s.spacing.icon_spacing = 6.;
    s.spacing.combo_width = 112.;
    s.spacing.text_edit_width = 180.;
    for (kind, size) in [
        (TextStyle::Body, 13.5),
        (TextStyle::Button, 12.5),
        (TextStyle::Monospace, 12.),
        (TextStyle::Heading, 16.),
        (TextStyle::Small, 12.),
    ] {
        if let Some(font) = s.text_styles.get_mut(&kind) {
            font.size = size;
        }
    }
    let v = &mut s.visuals;
    v.weak_text_color = Some(Color32::from_gray(168));
    v.extreme_bg_color = INK;
    v.faint_bg_color = Color32::from_gray(26);
    v.widgets.noninteractive.bg_stroke = Stroke::new(1., Color32::from_gray(47));
    v.selection.bg_fill = Color32::from_gray(60);
    v.selection.stroke = Stroke::new(1., PAPER);
    for (widget, fill, line, text) in [
        (&mut v.widgets.inactive, 32, 59, 223),
        (&mut v.widgets.hovered, 43, 102, 245),
        (&mut v.widgets.active, 53, 164, 255),
        (&mut v.widgets.open, 44, 122, 248),
    ] {
        widget.corner_radius = CornerRadius::ZERO;
        widget.expansion = 0.;
        widget.weak_bg_fill = Color32::from_gray(fill);
        widget.bg_fill = Color32::from_gray(fill);
        widget.bg_stroke = Stroke::new(1., Color32::from_gray(line));
        widget.fg_stroke.color = Color32::from_gray(text);
    }
}

pub fn caption(title: &str) -> RichText {
    RichText::new(title.to_uppercase())
        .font(FontId::monospace(11.5))
        .extra_letter_spacing(0.8)
        .color(Color32::from_gray(184))
}

pub fn subheading(ui: &mut Ui, title: impl Into<String>) {
    ui.add(
        Label::new(
            RichText::new(title.into())
                .font(strong(ui, 15.))
                .color(PAPER),
        )
        .wrap(),
    );
}

pub fn context(ui: &mut Ui, label: &str, target: &str) {
    ui.horizontal(|ui| {
        ui.label(caption(label));
        ui.add(Label::new(RichText::new(target).font(strong(ui, 13.5)).color(PAPER)).truncate())
            .on_hover_text(target);
    });
}

/// A separate surface for data the user needs to inspect before an action.
pub fn inset<T>(ui: &mut Ui, content: impl FnOnce(&mut Ui) -> T) -> T {
    Frame::new()
        .fill(INK)
        .inner_margin(Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            content(ui)
        })
        .inner
}

pub fn tab(ui: &mut Ui, title: &str, active: bool) -> Response {
    let width = ui
        .painter()
        .layout_no_wrap(title.into(), FontId::monospace(12.), PAPER)
        .size()
        .x;
    segment(ui, title, width.ceil() + 20., active)
}

pub fn section(ui: &mut Ui, title: &str) {
    let inline = ui.layout().is_horizontal();
    if !inline {
        ui.add_space(5.);
    }
    let hit = ui.label(caption(title));
    if !inline && hit.rect.right() + 32. < ui.max_rect().right() {
        ui.painter().hline(
            hit.rect.right() + 12. ..=ui.max_rect().right(),
            hit.rect.center().y,
            (1., Color32::from_gray(49)),
        );
    }
}

pub fn row<T>(
    ui: &mut Ui,
    title: &str,
    detail: &str,
    width: f32,
    controls: impl FnOnce(&mut Ui) -> T,
) -> T {
    let available = ui.available_width();
    let stacked = available < width + 196.;
    let left = if stacked {
        available
    } else {
        available - width - 20.
    };
    let p = ui.painter();
    let name = p.layout(title.into(), strong(ui, 13.5), PAPER, left);
    let hint = p.layout(
        detail.into(),
        FontId::proportional(12.5),
        Color32::from_gray(165),
        left,
    );
    let h = name.size().y
        + if detail.is_empty() {
            0.
        } else {
            hint.size().y + 4.
        };
    let (_, rect) = ui.allocate_space(vec2(available, h.max(32.) + 8.));
    let at = rect.left_center() - vec2(0., h / 2.);
    let p = ui.painter();
    if !detail.is_empty() {
        p.galley(at + vec2(0., name.size().y + 4.), hint, MUTED);
    }
    p.galley(at, name, PAPER);
    if stacked {
        return ui.horizontal_wrapped(controls).inner;
    }
    let buttons = Rect::from_center_size(
        rect.right_center() - vec2(width / 2., 0.),
        vec2(width, rect.height()),
    );
    controls(
        &mut ui.new_child(
            UiBuilder::new()
                .max_rect(buttons)
                .layout(Layout::right_to_left(Align::Center)),
        ),
    )
}

pub fn switch(ui: &mut Ui, name: &str, value: &mut bool) -> Response {
    let (hit, mut r) = ui.allocate_exact_size(vec2(40., 28.), Sense::click());
    if r.clicked() {
        *value = !*value;
        r.mark_changed();
    }
    r.widget_info(|| WidgetInfo::selected(Role::CheckBox, r.enabled(), *value, name));
    let p = ui.painter();
    let on = *value;
    let rect = Rect::from_center_size(hit.center(), vec2(38., 20.));
    let bg = if on { GREEN } else { Color32::from_gray(63) };
    p.rect_filled(rect, 0., bg);
    let slider = Rect::from_center_size(
        rect.center() + vec2(if on { 9. } else { -9. }, 0.),
        vec2(14., 14.),
    );
    p.rect_filled(slider, 0., if on { INK } else { PAPER });
    if r.hovered() || r.has_focus() {
        p.rect_stroke(rect.expand(2.), 0., (1., PAPER), StrokeKind::Inside);
    }
    r.on_hover_cursor(CursorIcon::PointingHand)
}

pub fn segment(ui: &mut Ui, name: &str, width: f32, active: bool) -> Response {
    let (rect, r) = ui.allocate_exact_size(vec2(width, 30.), Sense::click());
    let p = ui.painter();
    let color = if active {
        PAPER
    } else if r.hovered() || r.has_focus() {
        Color32::from_gray(50)
    } else {
        RAISED
    };
    p.rect_filled(rect, 0., color);
    if r.has_focus() {
        p.rect_stroke(
            rect.shrink(2.),
            0.,
            (1., if active { INK } else { PAPER }),
            StrokeKind::Inside,
        );
    }
    p.text(
        rect.center(),
        Align2::CENTER_CENTER,
        name,
        FontId::monospace(12.),
        if active { INK } else { SECONDARY },
    );
    r.widget_info(|| WidgetInfo::selected(Role::Button, r.enabled(), active, name));
    r.on_hover_cursor(CursorIcon::PointingHand)
}
