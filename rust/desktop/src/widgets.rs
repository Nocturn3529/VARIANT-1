use crate::art::*;
use eframe::egui::{self, *};

#[derive(Clone, Copy)]
pub enum Icon {
    Sidebar,
    Detach,
    Folder,
    #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
    Changes,
    Terminal,
    Plus,
    Clock,
    Search,
    Gear,
    Model,
    Chevron,
    Send,
    Dock,
    Pulse,
    Close,
    #[cfg(target_os = "macos")]
    Globe,
}

pub fn symbol(p: &Painter, center: Pos2, icon: Icon, color: Color32) {
    let stroke = Stroke::new(1.2, color);
    let a = |x, y| center + vec2(x, y);
    let line = |x, y, u, v| {
        p.line_segment([a(x, y), a(u, v)], stroke);
    };
    let frame = |w, h| {
        p.rect_stroke(
            Rect::from_center_size(center, vec2(w, h)),
            1.,
            stroke,
            StrokeKind::Inside,
        );
    };
    match icon {
        Icon::Detach => {
            line(-1., -5., -6., -5.);
            line(-6., -5., -6., 6.);
            line(-6., 6., 5., 6.);
            line(5., 6., 5., 1.);
            line(-1., 1., 6., -6.);
            line(1., -6., 6., -6.);
            line(6., -6., 6., -1.);
        }
        Icon::Clock => {
            p.circle_stroke(center, 6.5, stroke);
            line(0., -3.5, 0., 0.);
            line(0., 0., 3., 1.5);
        }
        #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
        Icon::Changes => {
            frame(11., 14.);
            line(-2.2, -2.6, 2.2, -2.6);
            line(0., -4.8, 0., -0.4);
            line(-2.2, 3., 2.2, 3.);
        }
        Icon::Terminal => {
            line(-6., -4., -2., 0.);
            line(-2., 0., -6., 4.);
            line(0., 4., 6., 4.);
        }
        Icon::Folder => {
            line(-6., -5., -1., -5.);
            line(-1., -5., 1., -3.);
            line(1., -3., 6., -3.);
            line(6., -3., 6., 5.);
            line(6., 5., -6., 5.);
            line(-6., 5., -6., -5.);
        }
        Icon::Sidebar | Icon::Dock => {
            frame(14., 12.);
            let x = if matches!(icon, Icon::Sidebar) {
                -3.
            } else {
                3.
            };
            line(x, -5., x, 5.)
        }
        Icon::Plus => {
            line(-5., 0., 5., 0.);
            line(0., -5., 0., 5.)
        }
        Icon::Search => {
            p.circle_stroke(a(-1., -1.), 4.5, stroke);
            line(2., 2., 6., 6.)
        }
        Icon::Gear => {
            p.circle_stroke(center, 2., stroke);
            p.circle_stroke(center, 5., stroke);
            for n in 0..8 {
                let q = Vec2::angled(n as f32 * std::f32::consts::FRAC_PI_4);
                p.line_segment([center + q * 5., center + q * 7.], Stroke::new(2., color));
            }
        }
        Icon::Model => {
            line(-7., -3., 0., -6.5);
            line(0., -6.5, 7., -3.);
            for n in 0..3 {
                let y = n as f32 * 3. - 3.;
                line(-7., y, 0., y + 3.5);
                line(0., y + 3.5, 7., y);
            }
        }
        Icon::Chevron => {
            line(-3., -1.5, 0., 1.5);
            line(0., 1.5, 3., -1.5)
        }
        Icon::Send => {
            line(0., -6., 0., 6.);
            line(0., -6., -5., -1.);
            line(0., -6., 5., -1.)
        }
        Icon::Close => {
            line(-4., -4., 4., 4.);
            line(-4., 4., 4., -4.)
        }
        Icon::Pulse => {
            line(-7., 1., -4., 1.);
            line(-4., 1., -1., -5.);
            line(-1., -5., 2., 5.);
            line(2., 5., 4., 1.);
            line(4., 1., 7., 1.)
        }
        #[cfg(target_os = "macos")]
        Icon::Globe => {
            p.circle_stroke(center, 6., stroke);
            line(-6., 0., 6., 0.);
            p.add(Shape::ellipse_stroke(center, vec2(2.6, 6.), stroke));
        }
    }
}

pub fn tool(ui: &mut Ui, tag: &str, rect: Rect, icon: Icon, on: bool) -> Response {
    let r = ui
        .interact(rect, ui.make_persistent_id(tag), Sense::click())
        .on_hover_text(tag);
    if r.hovered() || r.has_focus() || on {
        ui.painter()
            .rect_filled(rect.shrink(1.), 4., Color32::from_gray(37));
    }
    symbol(
        ui.painter(),
        rect.center(),
        icon,
        if on || r.hovered() { PAPER } else { MUTED },
    );
    r.widget_info(|| WidgetInfo::labeled(Role::Button, true, tag));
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
    let mut job =
        egui::text::LayoutJob::simple_singleline(text.into(), FontId::proportional(size), tint);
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
