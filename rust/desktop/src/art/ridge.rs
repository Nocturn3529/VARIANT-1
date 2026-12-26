//! A cached print per surface. Distant terrain uses a small seed from the
//! current UI scope. The foreground only needs visible tool counts.
use super::*;
use chrono::Timelike;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Light {
    Dawn,
    Day,
    Dusk,
    Night,
}

impl Light {
    fn at(hour: u32) -> Self {
        match hour {
            5..=8 => Self::Dawn,
            9..=16 => Self::Day,
            17..=19 => Self::Dusk,
            _ => Self::Night,
        }
    }

    fn stone(self) -> Color32 {
        match self {
            Self::Dawn => Color32::from_rgb(188, 201, 201),
            Self::Day => Color32::from_rgb(209, 224, 186),
            Self::Dusk => Color32::from_rgb(234, 198, 153),
            Self::Night => Color32::from_rgb(157, 183, 207),
        }
    }
}

#[derive(Clone)]
struct Print {
    size: [usize; 2],
    seed: u32,
    light: Light,
    calls: Vec<usize>,
    handle: TextureHandle,
}

fn blend(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn noise(x: f32, y: f32) -> f32 {
    let (u, v) = (x.floor() as i32, y.floor() as i32);
    let row = |j| blend(hash(u as u32, j), hash((u + 1) as u32, j), x - u as f32);
    blend(row(v as u32), row((v + 1) as u32), y - v as f32)
}

fn tint(ink: Color32, level: f32) -> Color32 {
    let c = |a: u8, b: u8| blend(a as f32, b as f32, level.clamp(0., 1.)).round() as u8;
    Color32::from_rgb(
        c(INK.r(), ink.r()),
        c(INK.g(), ink.g()),
        c(INK.b(), ink.b()),
    )
}

fn contour(u: f32, knots: &[(f32, f32)]) -> f32 {
    let i = knots
        .partition_point(|(x, _)| *x < u)
        .clamp(1, knots.len() - 1);
    let (x, y) = knots[i - 1];
    let (xx, yy) = knots[i];
    blend(y, yy, (u - x) / (xx - x))
}

// Use a fixed scale so a new turn never changes the height of an old one.
pub(crate) fn summit(calls: usize) -> f32 {
    0.69 - 0.40 * (calls as f32 / (calls as f32 + 4.)).sqrt()
}

fn profile(u: f32, calls: &[usize], grit: f32) -> (f32, f32) {
    if calls.is_empty() {
        let crest = contour(
            u,
            &[
                (0., 0.65),
                (0.12, 0.73),
                (0.20, 0.70),
                (0.32, 0.79),
                (0.45, 0.70),
                (0.51, 0.60),
                (0.55, 0.63),
                (0.62, 0.43),
                (0.66, 0.48),
                (0.716, 0.30),
                (0.74, 0.28),
                (0.766, 0.17),
                (0.806, 0.315),
                (0.824, 0.34),
                (0.86, 0.50),
                (0.90, 0.53),
                (0.96, 0.42),
                (1., 0.50),
            ],
        );
        return (crest + grit, u - 0.766);
    }
    let i = (u * calls.len() as f32) as usize;
    let peak = summit(calls[i]);
    let dx = u * calls.len() as f32 - (i as f32 + 0.5);
    let next = if dx < 0. {
        i.saturating_sub(1)
    } else {
        (i + 1).min(calls.len() - 1)
    };
    let valley = peak.max(summit(calls[next])) + 0.1;
    let y = blend(peak, valley, dx.abs() * 2.) + grit * (14. * dx.abs()).min(1.);
    (y, dx / calls.len() as f32)
}

fn raster([w, h]: [usize; 2], light: Light, calls: &[usize], seed: u32) -> ColorImage {
    let mut image = ColorImage::filled([w, h], INK);
    let scene = calls.is_empty();
    let rock = light.stone();
    let distant = std::array::from_fn::<_, 15, _>(|i| {
        let u = (i as f32 + (hash(i as u32, seed) - 0.5) * 0.67) / 14.;
        let y = if i % 2 == 0 { 0.54 } else { 0.14 } + hash(i as u32 + 31, seed) * 0.28;
        (u, y)
    });
    let palette =
        [rock, GREEN].map(|ink| std::array::from_fn::<_, 161, _>(|i| tint(ink, i as f32 / 160.)));
    for x in 0..w {
        let u = x as f32 / w as f32;
        let grit = (noise(u * 47., 7.) - 0.5) * 0.062
            + (noise(u * 114., 9.) - 0.5) * 0.043
            + (noise(u * 277., 5.) - 0.5) * 0.028
            + (noise(u * 570., 4.) - 0.5) * 0.013;
        let (crest, axis) = profile(u, calls, grit);
        let far = if scene {
            contour(
                u,
                &[
                    (0., 0.54),
                    (0.07, 0.62),
                    (0.16, 0.56),
                    (0.30, 0.69),
                    (0.41, 0.56),
                    (0.46, 0.61),
                    (0.60, 0.36),
                    (0.73, 0.53),
                    (0.84, 0.44),
                    (0.926, 0.27),
                    (1., 0.44),
                ],
            )
        } else {
            contour(u, &distant) + grit
        } + grit * 0.84;
        let near = if scene {
            contour(
                u,
                &[
                    (0., 0.76),
                    (0.18, 0.90),
                    (0.33, 0.84),
                    (0.5, 0.9),
                    (0.68, 0.70),
                    (0.74, 0.76),
                    (0.835, 0.62),
                    (0.90, 0.67),
                    (1., 0.54),
                ],
            )
        } else {
            0.84 + 0.052 * (u * 13.).sin()
        } + grit * 0.55;
        let edge = contour(
            u,
            &[
                (0., 0.82),
                (0.13, 0.91),
                (0.33, 0.98),
                (0.62, 0.91),
                (0.75, 0.86),
                (0.80, 0.825),
                (0.87, 0.825),
                (0.94, 0.74),
                (1., 0.73),
            ],
        ) + grit * 0.31;
        let fade = if scene {
            (u.min(1. - u) * 21.).min(1.)
        } else {
            1.
        };
        for y in 0..h {
            let v = y as f32 / h as f32;
            let grain = hash(x as u32, y as u32);
            let mut value = 0.;
            if v >= far {
                value = if v - far < 1. / h as f32 {
                    0.2 + grain * 0.15
                } else if !scene && grain > 0.77 + (v - far) * 0.53 {
                    0.18 + 0.14 * noise((u + v * 0.12) * 120., v * 9.)
                } else if grain > 0.92 {
                    0.17
                } else {
                    0.045 + 0.035 * grain
                };
            } else if scene && light == Light::Night && grain > 0.9982 {
                value = 0.24 + 0.51 * hash(x as u32 + 3, y as u32);
            }
            if v >= crest && v < near {
                let offset = (noise(u * 24., v * 11.) - 0.5) * 0.026
                    + (noise(u * 101., v * 45.) - 0.5) * 0.012;
                let facing = axis < (v - crest) * 0.115 + offset;
                let q = u + v * if facing { 0.27 } else { -0.21 } + offset * 0.64;
                let ridges = noise(q * 56., v * 6.) * 0.58
                    + noise(q * 117., v * 14.) * 0.29
                    + noise(q * 232., v * 25.) * 0.13;
                let mut shade = (0.62 + (ridges - 0.5) * 2.95).clamp(0., 1.);
                if !facing {
                    shade *= 0.09 + 0.4 * noise(q * 132., v * 7.);
                }
                if scene && u < 0.53 {
                    shade *= 0.26;
                }
                let band = ((0.83 - v) * 1.82).clamp(0., 1.);
                let lit = (0.038 + band * 0.8) * shade;
                value = 0.025 + lit * 0.13 + grain * 0.024;
                if grain < lit * 0.89 + 0.024 {
                    value += 0.13 + 0.66 * shade * band;
                }
                if v - crest < 1.1 / h as f32 {
                    value = 0.27 + 0.48 * band + grain * 0.15;
                }
            }
            if scene && light == Light::Dawn && v < near {
                // Banks of mist, baked into the print.
                value += (1. - ((v - 0.64 + 0.025 * noise(u * 9., 5.)) * 12.).abs()).max(0.)
                    * (0.13 + grain * 0.12);
            }
            if v >= near {
                value = if v - near < 1. / h as f32 {
                    0.16 + grain * 0.16
                } else if grain > 0.91 {
                    0.11 + 0.14 * noise(u * 64., v * 22.)
                } else {
                    0.023
                };
            }
            if scene && v >= edge {
                value = if v - edge < 1. / h as f32 {
                    0.28 + grain * 0.17
                } else if grain > 0.92 {
                    0.18 * hash(x as u32 + 7, y as u32)
                } else {
                    0.
                };
            }
            if scene {
                value *= ((1. - v) * 12.).min(1.);
            }
            image[(x, y)] =
                palette[usize::from(v >= near)][(value * fade * 160.).clamp(0., 160.) as usize];
        }
        // A fringe of little conifers, in the foreground only.
        let seed = hash(x as u32, 1129);
        if seed > 0.68 && (!scene || (u - 0.83).abs() > 0.05) {
            let start = (if scene { edge } else { near } * h as f32).round() as usize;
            let tall = (h as f32
                * (0.014 + 0.16 * hash(x as u32, 35).powi(2))
                * (0.22 + (u - 0.4).abs() * 1.64)) as usize;
            for j in 0..tall {
                let span = (j as f32 * 0.23 * (0.27 + 0.7 * hash(x as u32, j as u32))) as usize;
                let y = start.saturating_sub(tall - j).min(h - 1);
                for k in x.saturating_sub(span)..=x {
                    image[(k, y)] = tint(
                        GREEN,
                        fade * if hash(k as u32, y as u32) > 0.8 {
                            0.22
                        } else {
                            0.03
                        },
                    );
                }
            }
        }
    }
    image
}

fn terrain(ui: &egui::Ui, p: &Painter, r: Rect, calls: &[usize], light: Light, slot: &str) {
    if !r.is_positive() {
        return;
    }
    let size = [
        r.width().round().clamp(1., 960.) as usize,
        r.height().round().clamp(1., 352.) as usize,
    ];
    let id = egui::Id::unique(("alpine print", ui.ctx().viewport_id(), slot));
    let seed = if calls.is_empty() {
        0
    } else {
        ui.scope_id().value() as u32
    };
    let cached = ui.data(|data| data.get_temp::<Print>(id));
    let print = cached
        .filter(|old| {
            old.size == size && old.light == light && old.calls == calls && old.seed == seed
        })
        .unwrap_or_else(|| {
            let handle = ui.ctx().load_texture(
                "Alpine print",
                raster(size, light, calls, seed),
                TextureOptions::NEAREST,
            );
            let print = Print {
                seed,
                size,
                light,
                calls: calls.to_vec(),
                handle,
            };
            ui.data_mut(|data| data.insert_temp(id, print.clone()));
            print
        });
    p.image(
        print.handle.id(),
        r,
        Rect::from_min_max(Pos2::ZERO, pos2(1., 1.)),
        Color32::WHITE,
    );
}

pub(super) fn welcome(ui: &egui::Ui, p: &Painter, area: Rect, logo: &TextureHandle, seconds: f64) {
    let light = Light::at(chrono::Local::now().hour());
    let width = (area.width() - 28.).clamp(1., 760.);
    let height = area.height().min((width * 0.425).clamp(184., 320.));
    let rect = Rect::from_center_size(
        area.center() + vec2(0., (area.height() - height) * 0.17),
        vec2(width, height),
    );
    terrain(ui, p, rect, &[], light, "welcome");
    let point = |x, y| rect.min + vec2(width * x, height * y);
    let t = seconds as f32;
    if light == Light::Night {
        for (i, (x, y)) in [
            (0.093, 0.135),
            (0.37, 0.088),
            (0.548, 0.245),
            (0.873, 0.172),
        ]
        .into_iter()
        .enumerate()
        {
            let at = point(x, y);
            let strength = 0.58 + 0.23 * (t * 1.1 + 2.4 * i as f32).sin();
            for size in [vec2(5., 1.), vec2(1., 5.)] {
                p.rect_filled(
                    Rect::from_center_size(at, size),
                    0.,
                    PAPER.gamma_multiply(strength),
                );
            }
        }
    } else {
        let sun = point(0.62, if light == Light::Day { 0.14 } else { 0.285 });
        let radius = (width * 0.016).clamp(4., 11.);
        for i in -(radius as i32)..=(radius as i32) {
            let half = (radius * radius - (i * i) as f32).max(0.).sqrt().round();
            if half > 0. && (light == Light::Day || i < 1 || i % 3 != 0) {
                p.rect_filled(
                    Rect::from_center_size(sun + vec2(0., i as f32), vec2(half * 2., 1.)),
                    0.,
                    light.stone(),
                );
            }
        }
    }
    pet::resting(p, point(0.83, 0.825), (width / 338.).clamp(1., 2.), seconds);
    let mark = (width * 0.425).min(296.);
    wordmark(p, logo, point(0.047 + mark * 0.5 / width, 0.351), mark);
}

pub(crate) fn trail(ui: &egui::Ui, rect: Rect, calls: &[usize]) {
    terrain(ui, &ui.painter_at(rect), rect, calls, Light::Day, "trail");
}

pub(crate) fn marker(p: &Painter, feet: Pos2) {
    pet::resting(p, feet, 1., 0.);
}

pub(super) fn sample(ui: &egui::Ui, rect: Rect) {
    let p = ui.painter_at(rect);
    terrain(ui, &p, rect, &[], Light::Day, "sample");
    pet::resting(
        &p,
        rect.min + vec2(rect.width() * 0.83, rect.height() * 0.825),
        0.64,
        0.,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_light_and_distinct_renders() {
        assert_eq!(
            [4, 5, 9, 17, 20, 23].map(Light::at),
            [
                Light::Night,
                Light::Dawn,
                Light::Day,
                Light::Dusk,
                Light::Night,
                Light::Night
            ]
        );
        let day = raster([213, 128], Light::Day, &[], 0);
        for light in [Light::Night, Light::Dawn, Light::Dusk] {
            assert_ne!(day.pixels(), raster([213, 128], light, &[], 0).pixels());
        }
        assert_eq!(
            day.pixels(),
            raster([213, 128], Light::Day, &[], 0).pixels()
        );
    }

    #[test]
    fn every_marker_is_on_the_peak_and_above_the_label() {
        let calls = [0, 1, 4, 7, 38, usize::MAX];
        for (i, &n) in calls.iter().enumerate() {
            let u = (i as f32 + 0.5) / calls.len() as f32;
            assert!((profile(u, &calls, 0.05).0 - summit(n)).abs() < 0.001);
            assert!((0.28..=0.7).contains(&summit(n)));
            if i != 0 {
                assert!(summit(n) < summit(calls[i - 1]));
            }
        }
        let _ = raster([1, 1], Light::Dawn, &[0], 0);
    }
}
