use eframe::egui::{
    self, Color32, ColorImage, Painter, Pos2, Rect, TextureHandle, TextureOptions, pos2, vec2,
};
use std::time::Duration;

pub const GREEN: Color32 = Color32::from_rgb(163, 230, 53);
pub const INK: Color32 = Color32::from_rgb(10, 11, 11);
pub const PANEL: Color32 = Color32::from_rgb(20, 20, 20);
pub const EDGE: Color32 = Color32::from_gray(41);
pub const MUTED: Color32 = Color32::from_gray(163);
pub const PAPER: Color32 = Color32::from_gray(233);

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

fn hash(x: u32, y: u32) -> f32 {
    let mut a = x.wrapping_mul(0x9e3779b9) ^ y.wrapping_mul(0xa341316c);
    a = (a ^ (a >> 16)).wrapping_mul(0x7feb352d);
    ((a ^ (a >> 15)) & 65535) as f32 / 65535.
}

fn sprout(p: &Painter, base: Pos2, t: f32) {
    let palette = [
        0x265438, 0x437f35, 0x69ac2c, 0x8dd628, 0xaeeb39, 0xd1fd68, 0xebffad, 0x142209,
    ];
    let x0 = base.x + (t * 0.31).sin() * 34.;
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
    let blink = if t % 4.3 < 0.14 { 1. } else { 3. };
    for x in [-4., 2.] {
        pixel(x, -7. + bob - blink * 0.6, 7, 1.5, blink);
    }
    pixel(-1., -5. + bob, 7, 1., 1.);
    pixel(-6., -10. + bob, 6, 2., 1.);
}

pub fn welcome(ui: &egui::Ui, rect: Rect, logo: &TextureHandle, animate: bool) {
    if rect.height() < 120. {
        return;
    }
    let p = ui.painter_at(rect);
    let t = if animate {
        ui.input(|i| i.time) as f32
    } else {
        2.
    };
    if animate && ui.input(|i| i.focused) {
        ui.ctx().request_repaint_after(Duration::from_millis(84));
    }
    let center = rect.center() - vec2(0., rect.height() * 0.019);
    let width = 240.0_f32.min(rect.width() * 0.66);
    wordmark(&p, logo, center, width);
    sprout(&p, center + vec2(width * 0.17, -width * 0.09), t);
    if rect.height() < 270. {
        return;
    }
    let w = (rect.width() / 2.) as i32;
    let tones = [0x102019, 0x182e20, 0x244429, 0x386032, 0x63933c, 0x99c44a];
    let dot = |x: f32, y: f32, shade: usize| {
        let c = tones[shade];
        p.rect_filled(
            Rect::from_min_size(pos2(x.round(), y.round()), vec2(2., 2.)),
            0.,
            Color32::from_rgb((c >> 16) as u8, (c >> 8) as u8, c as u8),
        );
    };
    for layer in (0..3).rev() {
        let i = layer as f32;
        for col in 0..w {
            let u = col as f32;
            let edge = (u / w as f32 - 0.5).abs() * 2.;
            let x = rect.left() + u * 2.;
            let y = rect.bottom()
                - ((0.045 + 0.155 * edge.powf(2.7)) * (1. + i * 0.16) + 0.05 * i) * rect.height()
                + 8. * (u * 0.046 + i * 3.).sin()
                + 6. * (0.105 * u + 0.8 * i).sin()
                + 3. * (0.22 * u + i).sin();
            p.rect_filled(
                Rect::from_min_max(pos2(x, y.round()), pos2(x + 2., rect.bottom())),
                0.,
                Color32::from_rgb(11, 18, 14),
            );
            if hash(col as u32, 500 + layer) > 0.14 {
                dot(x, y, 3 - layer as usize)
            }
            for d in 1..24 {
                if hash(col as u32, d + layer * 140) < 0.64 * 0.84_f32.powi(d as i32) {
                    dot(
                        x,
                        y + 2. * d as f32,
                        (2_usize).saturating_sub(layer as usize + d as usize / 6),
                    )
                }
            }
        }
    }
    for n in 0..72 {
        let x = rect.left() + hash(n, 6) * rect.width() + 6. * (0.5 * t + n as f32).sin();
        let y = rect.top()
            + rect.height() * (0.12 + 0.8 * hash(n, 9))
            + 7. * (0.38 * t + 2. * n as f32).cos();
        let strength = (t * 0.9 + n as f32 * 0.51).cos().max(0.) * hash(n, 32);
        if strength > 0.09 {
            dot(x, y, (strength * 5.) as usize)
        }
    }
}
