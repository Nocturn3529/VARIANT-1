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

fn hash(x: u32, y: u32) -> f32 {
    let n = x.wrapping_mul(1_597_334_677) ^ y.wrapping_mul(3_812_015_801);
    let n = (n ^ (n >> 16)).wrapping_mul(2_246_822_519);
    (n ^ (n >> 13)) as f32 / 4_294_967_296.
}

fn sprout(p: &Painter, base: Pos2, t: f32) {
    let palette = [
        0x265438, 0x437f35, 0x69ac2c, 0x8dd628, 0xaeeb39, 0xd1fd68, 0xebffad, 0x142209,
    ];
    let x0 = base.x + (t * 0.31).sin() * 28.;
    let bob = (t * 3.1).sin() * 0.85;
    let pixel = |x: f32, y: f32, color: usize, w: f32, h: f32| {
        let rgb = palette[color];
        let fill = Color32::from_rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8);
        p.rect_filled(
            Rect::from_min_size(
                pos2(x0.round() + x.round() * 2., base.y.round() + y.round() * 2.),
                vec2(w * 2., h * 2.),
            ),
            0.,
            fill,
        );
    };
    for index in 0..4 {
        let x = index as f32 * 4.5 - 7.5;
        let y = -2. - (t * 7. + index as f32 * 3.).sin().max(0.);
        pixel(x, y - 1., 1, 3., 3.);
        pixel(x, y, 3, 3., 1.);
    }
    for sign in [-1., 1.] {
        let top = -13. + bob;
        let length = if sign < 0. { 7.0 } else { 5. };
        let end = sign * 5.8 + (t * 2. + sign).sin() * 1.4;
        for j in 0..12 {
            let r = j as f32 / 11.;
            pixel(1.4 * sign + end * r * r, top + 1. - length * r, 3, 1., 1.);
        }
        pixel(end + 1.4 * sign - 1., top - length, 4, 3., 2.);
        pixel(end + 1.4 * sign - 1., top - length, 6, 2., 1.);
    }
    for row in 0..13 {
        let half = [3, 5, 6, 7, 8, 9, 9, 10, 10, 10, 10, 9, 8][row];
        for col in -half..half {
            let x = col as f32;
            let y = row as f32 - 14. + bob;
            let shade = (5. - (row as f32 * 0.28) - (x.abs() / 7.) - 0.09 * x
                + hash(row as u32, (col + 11) as u32))
            .clamp(0., 5.) as usize;
            pixel(x, y, shade, 1., 1.);
        }
    }
    let blink = if t % 4.3 < 0.14 { 1. } else { 4. };
    for x in [-4., 2.] {
        pixel(x, -7. + bob - blink * 0.6, 7, 2., blink);
    }
    pixel(-1., -5. + bob, 7, 1., 1.);
    pixel(-6., -10. + bob, 6, 2., 1.);
}

pub fn welcome(ui: &egui::Ui, rect: Rect, logo: &TextureHandle, animate: bool, writing: bool) {
    if rect.height() <= 39. {
        return;
    }
    let p = ui.painter_at(rect);
    let width = 230.0_f32.min(rect.width() * 0.66);
    if rect.height() <= 135. {
        wordmark(&p, logo, rect.center(), width);
        return;
    }
    let t = if animate {
        ui.input(|i| i.time) as f32
    } else {
        2.
    };
    if animate && ui.input(|i| i.focused) {
        ui.ctx().request_repaint_after(Duration::from_millis(84));
    }
    let short = rect.height() <= 205.;
    let mut scene = p.clone();
    scene.set_opacity(if writing {
        0.32
    } else if short {
        0.48
    } else {
        0.94
    });
    meadow::show(&scene, rect, t);
    let center = rect.center() + vec2(0., if short { 21. } else { -8. });
    wordmark(&p, logo, center, width);
    sprout(&p, center + vec2(width * 0.17, -width * 0.095), t);
}
