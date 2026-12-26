use eframe::egui::{
    self, Color32, ColorImage, Painter, Pos2, Rect, TextureHandle, TextureOptions, pos2, vec2,
};
use std::time::Duration;

pub const GREEN: Color32 = Color32::from_rgb(163, 230, 53);
pub const INK: Color32 = Color32::from_rgb(9, 10, 10);
pub const PANEL: Color32 = Color32::from_gray(20);
pub const RAISED: Color32 = Color32::from_gray(34);
pub const EDGE: Color32 = Color32::from_gray(42);
pub const SOFT_LINE: Color32 = Color32::from_gray(32);
pub const SECONDARY: Color32 = Color32::from_gray(200);
pub const MUTED: Color32 = Color32::from_gray(145);
pub const PAPER: Color32 = Color32::from_gray(234);

const STRONG: &str = "Geist Semibold";

pub fn semibold(size: f32) -> egui::FontId {
    egui::FontId::new(size, egui::FontFamily::Name(STRONG.into()))
}

pub fn desktop_fonts() -> egui::FontDefinitions {
    use egui::{FontData, FontDefinitions, FontFamily};
    let mut fonts = FontDefinitions::default();
    let body = FontFamily::Proportional;
    let bold = FontFamily::Name(STRONG.into());
    fonts
        .families
        .insert(bold.clone(), fonts.families[&body].clone());
    for (family, name, data) in [
        (
            body,
            "Geist",
            include_bytes!("../fonts/Geist-Regular.ttf").as_slice(),
        ),
        (
            bold,
            STRONG,
            include_bytes!("../fonts/Geist-SemiBold.ttf").as_slice(),
        ),
        (
            FontFamily::Monospace,
            "Geist Mono",
            include_bytes!("../fonts/GeistMono-Regular.ttf").as_slice(),
        ),
    ] {
        fonts
            .font_data
            .insert(name.into(), FontData::from_static(data).into());
        fonts
            .families
            .get_mut(&family)
            .unwrap()
            .insert(0, name.into());
    }
    fonts
}

pub fn logo(ctx: &egui::Context) -> TextureHandle {
    let svg = include_str!("../../../assets/branding/logo-wordmark-light.svg")
        .replace("fill=\"#F8F8F7\"", "fill=\"none\"")
        .replace("#0A0A0A", "#EDEDED")
        .replace("#65A30D", "#A3E635");
    let tree = resvg::usvg::Tree::from_str(&svg, &resvg::usvg::Options::default())
        .expect("bundled wordmark");
    let mut pixels = resvg::tiny_skia::Pixmap::new(1136, 300).unwrap();
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::from_scale(0.3, 0.3),
        &mut pixels.as_mut(),
    );
    ctx.load_texture(
        "VARIANT-1",
        ColorImage::from_rgba_premultiplied([1136, 300], pixels.data()),
        TextureOptions::LINEAR,
    )
}

pub fn wordmark(p: &Painter, logo: &TextureHandle, center: Pos2, width: f32) {
    p.image(
        logo.id(),
        Rect::from_center_size(center, vec2(width, width / 3.786)),
        Rect::from_min_max(Pos2::ZERO, pos2(1., 1.)),
        Color32::WHITE,
    );
}

mod meadow;
mod pet;
pub(crate) mod ridge;

pub fn setup_art(ui: &egui::Ui, rect: Rect, animate: bool) {
    let t = pet::time(ui, "model setup", animate, Canvas::Meadow);
    pet::garden(&ui.painter_at(rect), rect, t);
}

fn hash(x: u32, y: u32) -> f32 {
    let n = x.wrapping_mul(1_597_334_677) ^ y.wrapping_mul(3_812_015_801);
    let n = (n ^ (n >> 16)).wrapping_mul(2_246_822_519);
    (n ^ (n >> 13)) as f32 / 4_294_967_296.
}

#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Canvas {
    #[default]
    Ridgeline,
    Meadow,
    Fireflies,
    Cells,
    Mascot,
    Logo,
}

fn fireflies(p: &Painter, rect: Rect, t: f32) {
    for i in 0..64 {
        let phase = hash(i, 1) * std::f32::consts::TAU;
        let drift = t.mul_add(0.25 + hash(i, 3) * 0.3, phase);
        let at = rect.left_top()
            + vec2(
                hash(i, 4) * rect.width() + drift.sin() * 12.,
                hash(i, 5) * rect.height() + (drift * 1.6).cos() * 9.,
            );
        let light = (0.55 + 0.45 * (phase + t * 1.3).cos()) * (0.45 + hash(i, 2) * 0.55);
        for (radius, glow) in [(9., 0.05), (4., 0.17), (1.45, 0.96)] {
            p.circle_filled(at, radius, GREEN.gamma_multiply(glow * light));
        }
    }
}

fn cells(p: &Painter, rect: Rect, t: f32, pitch: f32) {
    for y in 0..(rect.height() / pitch).ceil().min(60.) as u32 {
        for x in 0..(rect.width() / pitch).ceil() as u32 {
            let n = hash(x, y);
            if n > 0.58 {
                continue;
            }
            let at = rect.min + vec2(x as f32 + 0.5, y as f32 + 0.5) * pitch;
            let distance = at.distance(rect.center()) / pitch;
            let wave = (distance * 0.62 - t * 1.4 + n * 2.).sin();
            let opacity = (0.16 + wave * 0.12) * (distance / 10.).min(1.);
            let tile = Rect::from_center_size(at, vec2(1., 1.) * (pitch - 4.) * (0.6 + n * 0.5));
            p.rect_filled(tile, 0., GREEN.gamma_multiply(opacity));
        }
    }
}

pub fn welcome(
    ui: &egui::Ui,
    rect: Rect,
    logo: &TextureHandle,
    animate: bool,
    writing: bool,
    canvas: Canvas,
    session: &str,
) {
    if rect.height() <= 39. || !ui.is_rect_visible(rect) {
        return;
    }
    let p = ui.painter_at(rect);
    // The asset includes transparent padding. Its 556-unit content box
    // corresponds to the 34-point mark in the chat layout.
    let width = (34.0_f32 * 3786. / 556.).min(rect.width());
    if rect.height() <= 135. || canvas == Canvas::Logo {
        wordmark(&p, logo, rect.center(), width);
        return;
    }
    let seconds = pet::time(ui, session, animate, canvas);
    let t = seconds as f32;
    let short = rect.height() <= 205.;
    let mut scene = p.clone();
    scene.set_opacity(if writing {
        0.32
    } else if short {
        0.48
    } else {
        0.94
    });
    match canvas {
        Canvas::Ridgeline => {
            ridge::welcome(ui, &scene, rect, logo, seconds);
            return;
        }
        Canvas::Meadow => meadow::show(&scene, rect, t),
        Canvas::Fireflies => fireflies(&scene, rect, t),
        Canvas::Cells => cells(&scene, rect, t, (rect.width() / 46.).max(17.)),
        Canvas::Mascot | Canvas::Logo => (),
    }
    let center = rect.center() + vec2(0., if short { 21. } else { -8. });
    pet::paint(&p, center, session, seconds);
    wordmark(&p, logo, center, width);
}

/// Static samples never advance the active chat's animation clock.
pub(crate) fn canvas_sample(ui: &egui::Ui, rect: Rect, logo: &TextureHandle, scene: Canvas) {
    let p = ui.painter_at(rect);
    p.rect_filled(rect, 0., INK);
    match scene {
        Canvas::Ridgeline => ridge::sample(ui, rect),
        Canvas::Meadow => {
            let landscape =
                Rect::from_center_size(rect.center(), vec2(rect.height() * 4.37, rect.height()));
            pet::garden(
                &p,
                landscape.translate(vec2(-landscape.width() * 0.12, 0.)),
                0.,
            );
        }
        Canvas::Fireflies => fireflies(&p, rect, 0.),
        Canvas::Cells => cells(&p, rect, 1., 10.),
        Canvas::Mascot => pet::sample(&p, rect.center()),
        Canvas::Logo => wordmark(&p, logo, rect.center(), rect.width().min(104.) * 0.9),
    }
}
