use super::*;

fn fleck(x: i32, y: i32) -> f64 {
    let k = x
        .wrapping_mul(198491317)
        .wrapping_add(y.wrapping_mul(6542989)) as u32;
    let k = (k ^ (k >> 15)).wrapping_mul(2246822519);
    f64::from(k ^ (k >> 13)) / 4294967296.
}

pub(super) fn draw(t: f64) -> Sprite {
    pose(t, false)
}

pub(super) fn pose(t: f64, welcome: bool) -> Sprite {
    let mut p = Sprite::new(&[
        0x265438, 0x437f35, 0x69ac2c, 0x8dd628, 0xaeeb39, 0xd1fd68, 0xebffad, 0x142209, 0x24370c,
        0x517b1c,
    ]);
    let phase = (t + 0.4) % 21.;
    let right = smooth((phase - 1.2) / 3.1);
    let left = smooth((phase - 7.) / 4.2);
    let home = smooth((phase - 15.2) / 3.5);
    let walk = 14. * right - 49. * left + 35. * home;
    let vel = (PI * right).sin() - (PI * left).sin() + (PI * home).sin();
    let origin = if welcome { CX } else { round(CX + 22. + walk) };
    let stretch = (t * 2.6).sin() * 0.55 + vel.abs() * (walk * 1.45).sin() * 0.75;
    let reach =
        (PI * smooth((phase - 3.8) / 3.1)).sin() + (PI * smooth((phase - 11.3) / 3.6)).sin();
    let look = if welcome {
        -0.8
    } else {
        (phase * TAU / 21. - 0.38).cos()
    };
    let side = if look > 0.28 {
        1.
    } else if look < -0.28 {
        -1.
    } else {
        0.
    };

    for i in 0..7 {
        let n = i as f64;
        let age = ((t + n * 0.4 + 2.4) % 6.6) / 3.5;
        if age >= 1. {
            continue;
        }
        let v = if i % 2 == 1 { 1. } else { -1. };
        let x = origin + v * (10. + 8. * age + 2. * (n + 3. * age).sin());
        let y = BASE - 6. - (13. + (i % 4) as f64) * age + (age * 5. + n).sin();
        let tone = if age < 0.2 {
            1
        } else if age < 0.52 {
            3
        } else if age < 0.75 {
            1
        } else {
            0
        };
        p.dot(x, y, tone);
        if i % 3 == 0 && age < 0.57 {
            p.dot(x + v * round(4. * age), y + 1., 1);
        }
    }
    p.translate(origin, BASE);
    let lean = vel * 1.5 + side * 0.6;
    let top = -13. + stretch - reach;
    for dir in [-1., 1.] {
        let long = dir < 0.;
        let swing = 1.2 * (t * 2.1 + dir).sin() + dir * reach * 1.7;
        let tx = dir * if long { 4.5 } else { 6.6 } + swing - vel * 2.;
        let ty = top - if long { 7.5 } else { 5.4 } + (t * 2.1 + dir).cos() * 0.7 - 1.2 * reach;
        for i in 0..12 {
            let u = i as f64 / 11.;
            let x = dir * 1.4 + lean * (1. - u) + (tx - dir * 1.4) * u * u;
            p.block(
                x,
                top + 2. + (ty - top - 2.) * u,
                if i < 7 { 2 } else { 4 },
                2,
                1,
            );
        }
        p.block(tx - 1., ty - 1., 3, 3, 3);
        p.block(tx - 1., ty - 1., 5, 3, 2);
        p.block(tx - 1., ty, 4, 4, 1);
        p.dot(tx, ty - 1., 6);
        if long {
            p.block(tx - 1., ty - 2., 4, 2, 1);
            p.block(tx - 2., ty - 1., 3, 1, 2);
        }
    }
    for j in 0..4 {
        let i = j as f64;
        let u = i * 4.65 - 7. + (walk * 0.95 + i * 2.).sin() * vel.abs();
        let lift = round(
            (vel.abs() * 1.65 * (walk * 1.18 + i * PI).sin() + 0.45 * (t * 2.8 + i).sin()).max(0.),
        );
        p.block(u - 1., -4. - lift, 1, 3, 4);
        p.block(u - 1., -2. - lift, 3, 3, 2);
        p.block(u - 2., -1. - lift, 2, 4, 1);
    }
    // Blend the four lobes before shading so the outline follows each step.
    let lobes = [
        (
            lean,
            -7.7 + stretch * 0.45,
            8.2 - reach * 0.5,
            6.6 - stretch * 0.42 + reach * 0.8,
        ),
        (
            -6.2 + lean * 0.36,
            -5.7 + (t * 2.8).sin() * 0.54,
            4.05,
            3.76,
        ),
        (
            6.3 + lean * 0.36,
            -5.35 - (t * 2.5).cos() * 0.66,
            3.85,
            3.65,
        ),
        (1., -4., 7.55, 2.9),
    ];
    let edge = |x: f64, y: f64| {
        let mut strength: f64 = -10.;
        for (cx, cy, rx, ry) in lobes {
            let a = 1. - ((x - cx) / rx).powi(2) - ((y - cy) / ry).powi(2);
            strength = strength.max(a) + 0.025 * (1. - (a - strength).abs() * 3.).max(0.);
        }
        strength
    };
    for j in -17..0 {
        for i in -12..=12 {
            let (x, y) = (i as f64, j as f64);
            if edge(x, y) < 0. {
                continue;
            }
            let mut color = if y < -5. {
                4
            } else if y < -3. {
                3
            } else {
                2
            };
            if edge(x - 0.35, y - 1.) < 0. {
                color = 5;
            } else if edge(x + 0.32, y + 1.) < 0. {
                color = 1;
            } else if (x - lean).abs() > 6. {
                color -= 1;
            }
            if fleck(i, j) > 0.86 && (y < -10. || x.abs() > 6. || y > -4.) {
                color += if fleck(i, j + 1) > 0.52 { 1 } else { -1 };
            }
            p.dot(x, y, color.clamp(1, 5) as usize);
        }
    }
    let fx = round(lean * 0.7 + look * 1.8);
    let fy = round(-9. + stretch * 0.45 - reach);
    let blink = (t + 1.4) % 5.4 < 0.21 || (t + 1.) % 8.12 < 0.15;
    for x in [fx - 3., fx + 2.] {
        if blink {
            p.block(x, fy + 2., 7, 2, 1);
        } else {
            p.block(x, fy, 7, 2, 4);
            p.block(x, fy, 8, 2, 1);
        }
    }
    p.dot(fx - 0.4, fy + 3., 9);
    p.block(fx - 5., fy + 3., 5, 2, 1);
    p.block(fx + 4., fy + 3., 5, 2, 1);
    p
}

// The setup illustration has its own 236 x 54 grid. Keep the hills and the
// smaller, left-facing idle pose on the same physical pixel boundaries.
pub(crate) fn garden(p: &Painter, rect: Rect, t: f64) {
    let mut mesh = Mesh::default();
    let scale = p.pixels_per_point();
    let point = |x: f64, y: f64| {
        let v = rect.min
            + vec2(
                x as f32 * rect.width() / 236.,
                y as f32 * rect.height() / 54.,
            );
        pos2((v.x * scale).round() / scale, (v.y * scale).round() / scale)
    };
    let mut dot = |x: f64, y: f64, rgb: u32, alpha: f64| {
        let [_, r, g, b] = rgb.to_be_bytes();
        mesh.add_colored_rect(
            Rect::from_min_max(point(x, y), point(x + 1., y + 1.)),
            Color32::from_rgba_unmultiplied(r, g, b, (alpha * 255.).round() as u8),
        );
    };
    let ridge = |x: f64, i: f64| {
        round(
            34. + i * 5.5
                + 6. * (0.032 * x + i * 0.93).sin()
                + 2.6 * (0.089 * x - 0.4 * i).sin()
                + 4. * (0.018 * x + i * 0.5).cos(),
        )
    };
    for col in 0..236 {
        let x = col as f64;
        let light = 0.22 + 0.68 * (-(x - 236. * 0.73).powi(2) / 2650.).exp();
        for (i, tone) in [0x355436, 0x548536, 0x7bab38, 0x91cf41]
            .into_iter()
            .enumerate()
        {
            let y = ridge(x, i as f64);
            for d in 0..9 {
                let at = y + d as f64;
                if at < 54.
                    && (d == 0 || fleck(col + d, i as i32 * 12 - d) < 0.49 - d as f64 * 0.057)
                {
                    let a = (1. - smooth((at - 38.) / 16.)) * light;
                    if d == 0 {
                        dot(x, at, tone, a * 0.72);
                    } else {
                        dot(x, at, 0x355925, a * 0.62);
                    }
                }
            }
        }
    }
    for (x, n, dir) in [
        (14., 4, 1.),
        (32., 6, -1.),
        (54., 3, 1.),
        (111., 4, -1.),
        (127., 8, 1.),
        (136., 3, -1.),
        (198., 5, -1.),
        (212., 10, 1.),
        (223., 6, 1.),
    ] {
        for k in 0..n {
            let u = x + round(dir * (k as f64 / n as f64).powi(2) * 3.);
            let y = ridge(x, 1.) - k as f64;
            dot(u, y, if k == n - 1 { 0x93c043 } else { 0x486c30 }, 1.);
            if k == (n as f64 * 0.56).floor() as i32 {
                dot(u - dir, y - 1., 0x698b38, 1.);
                dot(u - dir + 1., y - 1., 0x698b38, 1.);
            }
        }
    }
    for i in 0..72 {
        let x = fleck(i, 8) * 236.;
        let y = fleck(i, 9) * 36.;
        if x >= 85. && y >= 5. {
            dot(
                round(x),
                round(y),
                if i % 3 == 0 { 0xebffad } else { 0x8dd628 },
                0.12 + fleck(i, 11) * 0.46,
            );
        }
    }
    let base = round(236. * 0.713 + 1.5 * (t * 1.2).sin()) - CX;
    for (y, row) in pose(t, true).pixels.iter().enumerate() {
        for (x, color) in row.iter().enumerate() {
            if *color != 0 {
                dot(base + x as f64, 36. - BASE + y as f64, *color, 1.);
            }
        }
    }
    p.add(mesh);
}
