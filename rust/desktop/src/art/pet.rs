//! Empty-chat canvas from motion/garden at 460fbe8. Paint whole source pixels,
//! then snap each boundary to the physical pixel grid without filtering.
use super::*;
use egui::Mesh;
use std::f64::consts::{PI, TAU};

mod sprout;
pub(crate) use sprout::garden;
mod visitors;

const WIDTH: usize = 140;
const HEIGHT: usize = 34;
const CX: f64 = WIDTH as f64 / 2.;
const BASE: f64 = HEIGHT as f64 - 3.;
const PERIOD: f64 = 0.084; // ceil(1000 / 12) milliseconds

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Species {
    Sprout,
    Moth,
    Snail,
}

fn species(chat: &str) -> Species {
    // The original kernelSeed hashes JS UTF-16 code units.
    let seed = chat.encode_utf16().fold(2166136261u32, |n, c| {
        (n ^ u32::from(c)).wrapping_mul(16777619)
    });
    match seed % 10 {
        9 => Species::Snail,
        8 => Species::Moth,
        _ => Species::Sprout,
    }
}

#[derive(Clone, Default)]
struct Clock {
    next: Option<f64>,
    frame: u64,
    seen: Option<u64>,
}

impl Clock {
    fn tick(&mut self, frame: u64, now: f64, focused: bool) -> f64 {
        if self.seen.is_some_and(|n| frame.saturating_sub(n) > 1) {
            *self = Self::default();
        }
        self.seen = Some(frame);
        if focused {
            let next = self.next.get_or_insert(now + PERIOD);
            if now >= *next {
                self.frame += 1;
                // Allow display refresh rounding without drifting toward 10 fps
                // on a 60 Hz screen. A long stall never triggers catch-up ticks.
                *next = if now - *next < PERIOD { *next } else { now } + PERIOD;
            }
        } else {
            self.next = None;
        }
        self.frame as f64 / 12.
    }
}

pub(super) fn time(ui: &egui::Ui, chat: &str, animate: bool, canvas: Canvas) -> f64 {
    let key = ui.scope_id().with(("garden", chat, canvas));
    let frame = ui.ctx().cumulative_frame_nr();
    let (now, focused) = ui.input(|i| (i.time, i.focused));
    let (t, next) = ui.data_mut(|d| {
        let clock = d.get_temp_mut_or_default::<Clock>(key);
        if !animate {
            *clock = Clock::default();
            return (0., None);
        }
        let t = clock.tick(frame, now, focused);
        (t, clock.next)
    });
    if let Some(next) = next {
        ui.ctx()
            .request_repaint_after(Duration::from_secs_f64((next - now).clamp(0., PERIOD)));
    }
    t
}

// JS Math.round has ties toward positive infinity, including negative offsets.
fn round(x: f64) -> f64 {
    (x + 0.5).floor()
}
fn smooth(x: f64) -> f64 {
    let x = x.clamp(0., 1.);
    x * x * (3. - 2. * x)
}

struct Sprite {
    pixels: [[u32; WIDTH]; HEIGHT],
    palette: &'static [u32],
    x: i32,
    y: i32,
    mirror: bool,
}

impl Sprite {
    fn new(palette: &'static [u32]) -> Self {
        Self {
            pixels: [[0; WIDTH]; HEIGHT],
            palette,
            x: 0,
            y: 0,
            mirror: false,
        }
    }

    fn translate(&mut self, x: f64, y: f64) {
        self.x = round(x) as i32;
        self.y = round(y) as i32;
    }

    fn dot(&mut self, x: f64, y: f64, color: usize) {
        self.block(x, y, color, 1, 1);
    }

    fn block(&mut self, x: f64, y: f64, color: usize, w: i32, h: i32) {
        let u = round(x) as i32;
        let x = self.x + if self.mirror { -u - w } else { u };
        let y = self.y + round(y) as i32;
        for j in y.max(0)..(y + h).min(HEIGHT as i32) {
            for i in x.max(0)..(x + w).min(WIDTH as i32) {
                self.pixels[j as usize][i as usize] = self.palette[color];
            }
        }
    }

    fn line(&mut self, x: f64, y: f64, u: f64, v: f64, color: usize) {
        let steps = (u - x).abs().max((v - y).abs()).ceil().max(1.);
        for i in 0..=steps as i32 {
            self.dot(
                x + (u - x) * i as f64 / steps,
                y + (v - y) * i as f64 / steps,
                color,
            );
        }
    }

    fn oval(&mut self, x: f64, y: f64, rx: f64, ry: f64, color: usize) {
        let limit = ry.floor() as i32;
        for j in -limit..=limit {
            let half = round(rx * (1. - (j * j) as f64 / (ry * ry + 0.15)).sqrt());
            self.block(x - half, y + j as f64, color, half as i32 * 2 + 1, 1);
        }
    }

    fn mesh(&self, center: Pos2, scale: f32) -> Mesh {
        // The mascot canvas bottom is always 17 points above the brand's center.
        let origin = center - vec2(WIDTH as f32, HEIGHT as f32 * 2. + 17.);
        self.at(origin, scale, 2.)
    }

    fn at(&self, origin: Pos2, scale: f32, pitch: f32) -> Mesh {
        let at = |x: usize, y: usize| {
            let pt = origin + vec2(x as f32, y as f32) * pitch;
            pos2(
                (pt.x * scale).round() / scale,
                (pt.y * scale).round() / scale,
            )
        };
        let mut mesh = Mesh::default();
        for (y, row) in self.pixels.iter().enumerate() {
            let mut x = 0;
            while x < WIDTH {
                let color = row[x];
                let start = x;
                x += 1;
                while x < WIDTH && row[x] == color {
                    x += 1;
                }
                if color != 0 {
                    let [_, r, g, b] = color.to_be_bytes();
                    mesh.add_colored_rect(
                        Rect::from_min_max(at(start, y), at(x, y + 1)),
                        Color32::from_rgb(r, g, b),
                    );
                }
            }
        }
        mesh
    }
}

pub(super) fn resting(p: &Painter, feet: Pos2, pitch: f32, seconds: f64) {
    let origin = feet - vec2(CX as f32, BASE as f32) * pitch;
    p.add(sprout::pose(seconds, true).at(origin, p.pixels_per_point(), pitch));
}

pub(super) fn sample(p: &Painter, center: Pos2) {
    // At rest the sprout stands 22 source pixels to the right of the logo center.
    p.add(sprout::draw(0.).mesh(center + vec2(-44., 44.), p.pixels_per_point()));
}

pub(super) fn paint(p: &Painter, center: Pos2, chat: &str, seconds: f64) {
    let sprite = match species(chat) {
        Species::Sprout => sprout::draw(seconds),
        Species::Moth => visitors::moth(seconds),
        Species::Snail => visitors::snail(seconds),
    };
    p.add(sprite.mesh(center, p.pixels_per_point()));
}

#[cfg(test)]
mod tests;
