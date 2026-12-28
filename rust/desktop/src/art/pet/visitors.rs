use super::*;

pub(super) fn moth(t: f64) -> Sprite {
    let mut p = Sprite::new(&[
        0x092e21, 0x16513a, 0x177454, 0x28a968, 0x6ad754, 0xaded4a, 0xd9ff82, 0xf1ffcd, 0x0d251d,
    ]);
    let cycle = t * TAU / 16.;
    let lift = (0.55 + 0.45 * (cycle * 2. + 0.8).cos()).powf(1.12);
    let sway = (cycle - 0.7).sin();
    let roll = (cycle - 0.7).cos();
    let x = CX + 36. * sway + 9. * (3. * cycle).sin();
    let y =
        (BASE - 10. - lift * (3.2 + 0.84 * (cycle * 6.).cos()) + 0.56 * (t * 5.1).sin()).max(16.);
    for i in 0..7 {
        let n = i as f64;
        let u = (t * 0.64 + n * 0.147) % 1.;
        let d = if i % 2 == 1 { -1. } else { 1. };
        p.dot(
            x + d * (11. + u * 11.) + 2. * (t + n).sin(),
            y - 1. + u * 6. + (n * 17.).sin() * 4.,
            if u > 0.67 {
                1
            } else if u > 0.29 {
                2
            } else {
                4
            },
        );
    }
    p.translate(x, y);
    let beat = 0.5 + 0.5 * (TAU * (1.35 * t + 0.36 * (cycle * 2.).sin())).cos();
    let fold = (0.68 * beat + 0.32 * (4. * cycle).cos().powi(2)) * (0.38 + 0.62 * lift);
    for s in [-1., 1.] {
        let spread = 1.04 - 0.45 * fold - s * roll * 0.05;
        for upper in [false, true] {
            let slope = if upper {
                0.23 - 0.33 * fold
            } else {
                0.03 - 0.12 * fold
            } + s * 0.055 * roll;
            let mut mark = |u: i32, v: f64, k: usize| {
                let u = u as f64;
                p.dot(
                    s * round(1. + u * spread),
                    v + u * slope + if upper { -1. } else { 1.2 },
                    k,
                );
            };
            let limit = if upper { 16 } else { 12 };
            for i in 0..=limit {
                let u = i as f64 / limit as f64;
                let mid = if upper { -u * 8.6 } else { 3.95 * u };
                let radius =
                    if upper { 6.45 } else { 4.65 } * (PI * (u * 0.94 + 0.035)).sin().powf(0.66);
                for j in round(mid - radius) as i32..=round(mid + radius) as i32 {
                    let j = j as f64;
                    let edge = (j - mid).abs() / radius;
                    let mut shade = if upper && edge <= 0.82 { 3 } else { 2 };
                    if upper && j < mid + 0.5 {
                        shade = if u > 0.54 { 5 } else { 4 };
                    }
                    if !upper && j > mid + 0.1 {
                        shade = 3;
                    }
                    if edge > 0.8 && j < mid && upper {
                        shade = 6;
                    }
                    if i < 3 {
                        shade = 2;
                    }
                    if upper && i > 12 && j > mid {
                        shade = 3;
                    }
                    mark(i, j, shade);
                }
            }
            for i in 1..limit {
                let u = i as f64 / limit as f64;
                mark(
                    i,
                    if upper { -round(9. * u) } else { round(4. * u) },
                    if i < 5 {
                        1
                    } else if upper {
                        3
                    } else {
                        2
                    },
                );
                if upper && (6..=10).contains(&i) {
                    mark(i, -4. - (i - 6) as f64 * 1.55, 3);
                }
            }
            let details: &[(i32, f64, usize)] = if upper {
                &[
                    (9, -6., 1),
                    (10, -6., 1),
                    (11, -6., 1),
                    (9, -7., 1),
                    (11, -7., 1),
                    (9, -8., 1),
                    (10, -8., 1),
                    (11, -8., 1),
                    (10, -7., 7),
                    (6, -5., 6),
                    (8, -8., 6),
                    (13, -10., 7),
                ]
            } else {
                &[
                    (7, 3., 5),
                    (7, 4., 4),
                    (8, 3., 5),
                    (5, 4., 4),
                    (10, 6., 4),
                    (11, 7., 4),
                    (12, 8., 5),
                ]
            };
            for &(u, v, b) in details {
                mark(u, v, b);
            }
        }
    }
    for j in (0..=4).rev() {
        let n = j as f64;
        let u = round(0.6 * (t * 3. - n * 0.7).sin() - roll * n * 0.28);
        p.block(
            u - 1.,
            n + 2.,
            if j == 4 {
                6
            } else if j % 2 == 1 {
                3
            } else {
                4
            },
            3,
            1,
        );
    }
    p.oval(0., 1., 2.4, 2.8, 2);
    for s in [-1., 1.] {
        let end = s * (3. + (t * 3. + s).sin());
        p.line(s, -4., s * 2., -8., 1);
        p.line(s * 2., -8., end, -10., 5);
        p.block(end, -11., 6, 2, 2);
        p.block(s * 3., 3., 4, 1, 2);
    }
    p.oval(0., -1., 4.6, 4., 3);
    p.oval(0., -1., 4., 3.8, 5);
    p.block(-2., -5., 6, 5, 1);
    p.block(-3., -4., 6, 3, 1);
    let blink = (t + 0.37) % 4.7 < 0.18;
    for s in [-1., 1.] {
        let u = if s > 0. { 1. } else { -3. };
        p.block(
            u,
            if blink { 0. } else { -2. },
            8,
            2,
            if blink { 1 } else { 3 },
        );
        if !blink {
            p.dot(u, -2., 1);
        }
        p.dot(s * 3., 1., 6);
    }
    p.dot(0., 1., 3);
    p
}

pub(super) fn snail(t: f64) -> Sprite {
    let mut p = Sprite::new(&[
        0x132d1a, 0x25592d, 0x378644, 0x63ad39, 0x91d436, 0xb1ef43, 0xd8fc7c, 0xf1ffbe,
    ]);
    let phase = t * TAU / 24.;
    let going = (phase + 0.24).cos();
    let pace = going.abs();
    let wiggle = (t * 3.8).sin();
    p.translate(CX + 33. * (phase + 0.24).sin(), BASE - 1.);
    p.mirror = going <= 0.;
    let pull = smooth((0.33 - pace) / 0.33);
    let squish = pace * wiggle;
    let turn = smooth(pace / 0.24);
    for i in 0..9 {
        let age = (t * 0.51 + i as f64 * 0.109) % 1.;
        if age > 0.86 || age > pace + 0.1 {
            continue;
        }
        p.block(
            -13. - age * 18.,
            -1. - age * age * (3. + (i % 3) as f64) + 0.5 * (t * 1.5 + i as f64).cos(),
            if age > 0.52 {
                1
            } else if age > 0.26 {
                2
            } else {
                4
            },
            if i % 3 == 0 { 2 } else { 1 },
            1,
        );
    }
    let head = round(1. + (8. + squish - pull * 1.5) * turn);
    let cy = round(-5. + (t * 2.1).cos() * 0.45 + pull);
    for i in round(-6. - 8. * turn) as i32..=head as i32 + 3 {
        let i = i as f64;
        let wave = (t * 4. - i * 0.86).sin();
        let top = round(1. + 4.5 * smooth((i + 14.) / 10.) + 0.38 * wave);
        p.block(i, -top, 3, 1, top as i32);
        p.block(i, -2., 4, 1, 2);
        p.dot(i, -top, 5);
        if wave < 0.35 {
            p.dot(i, 0., 2);
        }
    }
    let x = round(-3. * turn + squish * 0.6);
    let y = -10. + round(0.54 * (t * 3.8 - 0.8).sin());
    p.oval(x, y, 8.6, 8.6, 1);
    p.oval(x, y, 8., 8., 3);
    p.oval(x - 1., y - 1., 7.3, 7., 4);
    for i in 0..134 {
        let a = i as f64 * 0.103 + 0.12 * (t * 3.8).sin();
        let r = 1.2 + i as f64 * 0.051;
        let xx = x + a.cos() * r;
        let yy = y + a.sin() * r;
        p.block(xx, yy, 2, 2, 2);
        p.dot(xx, yy, 1);
        p.dot(
            x + a.cos() * (r + 0.96),
            y + a.sin() * (r + 0.96),
            if i % 15 > 10 { 6 } else { 5 },
        );
    }
    p.block(x - 4., y - 7., 6, 4, 1);
    p.block(x - 5., y - 6., 7, 2, 1);
    let lean = 1.5 * (t * 1.8).sin();
    p.line(-5., y - 7., -5. + lean, y - 10., 3);
    p.block(-6. + lean, y - 11., 4, 3, 2);
    p.block(-4. + lean, y - 12., 5, 3, 2);
    p.block(-3. + lean, y - 12., 6, 2, 1);
    p.block(-8. + lean, y - 11., 3, 2, 2);
    p.block(-9. + lean, y - 12., 5, 2, 1);
    let blink = (t + 0.1) % 5.2 < 0.26;
    for s in [0., 1.] {
        let tx = head + if s > 0. { 4. } else { -1. } + round((2. * t + s).sin() * 0.6);
        let ty = cy - 7. - s + round(3. * pull + 0.6 * (2.25 * t + s).sin());
        p.line(head - 1. + s * 3., cy - 1., tx, ty, 4);
        p.line(head + s * 3., cy - 1., tx + 1., ty, 5);
        p.oval(tx, ty, 2., 2., 5);
        p.block(tx - 1., ty - 2., 6, 3, 1);
        p.block(
            tx,
            if blink { ty } else { ty - 1. },
            0,
            2,
            if blink { 1 } else { 3 },
        );
    }
    p.oval(head, cy, 4.1, 4.2, 4);
    p.oval(head + 1., cy - 1., 3.8, 3.0, 5);
    p.block(head + 1., cy, 1, 2, 1);
    p.dot(head + 3., cy - 1., 1);
    p.block(head - 2., cy - 1., 6, 2, 1);
    p.block(head + 1., cy + 2., 4, 2, 1);
    p
}
