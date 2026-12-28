use crate::art::*;
use eframe::egui::{self, *};

mod icons;
pub use icons::{Icon, symbol, symbol_at};
pub mod forms;

pub fn tool(ui: &mut Ui, tag: &str, rect: Rect, icon: Icon, on: bool) -> Response {
    let r = ui
        .interact(rect, ui.make_persistent_id(tag), Sense::click())
        .on_hover_text(tag);
    if r.hovered() || r.has_focus() || on {
        ui.painter()
            .rect_filled(rect.shrink(1.), 0., Color32::from_gray(37));
    }
    symbol(
        ui.painter(),
        rect.center(),
        icon,
        if on || r.hovered() || r.has_focus() {
            PAPER
        } else {
            SECONDARY
        },
    );
    r.widget_info(|| WidgetInfo::labeled(Role::Button, r.enabled(), tag));
    r.on_hover_cursor(CursorIcon::PointingHand)
}

pub fn label(p: &Painter, where_: Pos2, text: &str, size: f32, tint: Color32) {
    p.text(
        where_,
        Align2::LEFT_CENTER,
        text,
        FontId::proportional(size),
        tint,
    );
}

pub fn fit(p: &Painter, rect: Rect, text: &str, size: f32, tint: Color32) {
    fit_font(p, rect, text, FontId::proportional(size), tint)
}

pub fn fit_font(p: &Painter, rect: Rect, text: &str, font: FontId, tint: Color32) {
    if !rect.is_positive() {
        return;
    }
    let mut job = egui::text::LayoutJob::simple_singleline(text.into(), font, tint);
    job.wrap.max_width = rect.width().max(1.);
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    let galley = p.layout_job(job);
    p.galley(
        rect.left_center() - vec2(0., galley.size().y * 0.5),
        galley,
        tint,
    );
}

pub fn sub(ui: &mut Ui, rect: Rect, id: impl egui::AsIdSalt) -> Ui {
    let mut child = ui.new_child(
        UiBuilder::new()
            .id_salt(id)
            .max_rect(rect)
            .layout(Layout::top_down(Align::Min)),
    );
    child.set_clip_rect(rect.intersect(ui.clip_rect()));
    child
}
