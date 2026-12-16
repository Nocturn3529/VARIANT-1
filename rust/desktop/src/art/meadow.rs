use super::*;
use egui::Mesh;

fn gradient(mesh: &mut Mesh, rect: Rect, to: Color32) {
    let i = mesh.vertices.len() as u32;
    mesh.colored_vertex(rect.left_top(), Color32::TRANSPARENT);
    mesh.colored_vertex(rect.right_top(), Color32::TRANSPARENT);
    mesh.colored_vertex(rect.left_bottom(), to);
    mesh.colored_vertex(rect.right_bottom(), to);
    mesh.add_triangle(i, i + 1, i + 2);
    mesh.add_triangle(i + 2, i + 1, i + 3);
}

pub(super) fn show(p: &Painter, rect: Rect, t: f32) {
    let w = rect.width() * 0.5;
    let h = rect.height() * 0.5;
    if w < 1. {
        return;
    }
    let mut mesh = Mesh::default();
    let tones = [
        0x102019u32,
        0x182e20,
        0x244429,
        0x386032,
        0x63933c,
        0x99c44a,
        0xd1ef77,
    ]
    .map(|c| Color32::from_rgb((c >> 16) as u8, (c >> 8) as u8, c as u8));
    let at = |x: f32, y: f32| rect.min + vec2(x.round(), y.round()) * 2.;
    let ridge = |x: f32, i: f32| {
        let edge = (x / w - 0.5).abs() * 2.;
        h - ((0.04 + 0.155 * edge.powf(2.7)) * (1. + i * 0.16) + 0.05 * i) * h
            + (h / 250.).min(1.)
                * (4. * (x * 0.046 + i * 3.).sin()
                    + 3. * (x * 0.105 + i * 0.8).sin()
                    + 1.6 * (x * 0.22 + i).sin())
    };
    let dot = |m: &mut Mesh, x: f32, y: f32, color| {
        m.add_colored_rect(Rect::from_min_size(at(x, y), vec2(2., 2.)), color)
    };
    gradient(
        &mut mesh,
        Rect::from_min_max(at(0., h * 0.52), rect.max),
        Color32::from_rgba_unmultiplied(22, 39, 25, 117),
    );
    for i in (0..3u32).rev() {
        for col in 0..w.ceil() as u32 {
            let x = col as f32;
            let y = ridge(x, i as f32).round();
            if y >= h {
                continue;
            }
            mesh.add_colored_rect(
                Rect::from_min_max(at(x, y), at(x + 1., h.ceil())),
                Color32::from_rgb(11, 18, 14),
            );
            if hash(col, i + 500) > 0.14 {
                dot(&mut mesh, x, y, tones[3 - i as usize]);
            }
            if hash(col, 12 * i + 38) > 0.81 {
                dot(&mut mesh, x, y - 1., tones[2 - i as usize]);
            }
            for d in 1..26.min((h - y).ceil() as u32) {
                if hash(col, d + 140 * i) < 0.64 * 0.84_f32.powi(d as i32) {
                    dot(
                        &mut mesh,
                        x,
                        y + d as f32,
                        tones[2usize.saturating_sub((i + d / 6) as usize)],
                    );
                }
            }
        }
    }
    gradient(
        &mut mesh,
        Rect::from_min_max(at(0., h - 24.), rect.max),
        Color32::from_rgba_unmultiplied(9, 10, 10, 238),
    );
    for i in 0..110.min((w / 4.) as u32) {
        let x = hash(i, 19) * w;
        let edge = (x / w - 0.5).abs() * 2.;
        let y = ridge(x, if i % 4 == 0 { 1. } else { 0. });
        let height = ((0.3 + hash(i, 2).powi(3)) * (3.3 + (h * 0.09).min(21.) * edge.powf(1.7)))
            .round()
            .max(1.);
        let sway = 0.13 * height * ((x * 0.064 + t * 1.6).sin() + 0.5 * (t * 2.4 + i as f32).sin());
        let tint = |tone: usize| tones[tone].gamma_multiply(0.32 + 0.64 * edge);
        let mut left = x;
        for j in 1..=height as u32 {
            let d = j as f32;
            let u = d / height;
            left = x + u * (sway * u + 3. * (i as f32).sin());
            dot(&mut mesh, left, y - d, tint(if u < 0.5 { 1 } else { 2 }));
            if j % 4 == 0 {
                let side = if j % 8 == 0 { 1. } else { -1. };
                dot(&mut mesh, left + side, y - d - 1., tint(2));
                dot(&mut mesh, left + side * 2., y - d - 2., tint(3));
            }
        }
        if height > 8. && i % 3 == 0 {
            mesh.add_colored_rect(
                Rect::from_min_size(at(left - 1., y - height - 1.), vec2(6., 4.)),
                tint(4),
            );
            dot(&mut mesh, left, y - height - 2., tint(5));
        } else {
            dot(&mut mesh, left, y - height, tint(3));
        }
    }
    for i in 0..62 {
        let u = (hash(i, 16) + t * (0.022 + hash(i, 95) * 0.048)).fract();
        let x = hash(i, 87) * w + 8. * (i as f32 + t * 0.64).sin() + u * 9.;
        let y = ridge(x, 1.) - u * (22. + hash(i, 12) * h * 0.58);
        let clear =
            ((((x - w / 2.) / 82.).hypot((y - h / 2. + 6.) / 50.) - 1.) * 1.7).clamp(0., 1.);
        let alpha =
            (std::f32::consts::PI * u).sin() * clear * (0.34 + 0.32 * (i as f32 + t * 1.6).sin());
        if alpha > 0.02 {
            dot(
                &mut mesh,
                x,
                y,
                tones[if i % 6 == 0 { 6 } else { 5 }].gamma_multiply(alpha),
            );
            if i % 7 == 0 {
                mesh.add_colored_rect(
                    Rect::from_min_size(at(x - 1., y - 1.), vec2(6., 6.)),
                    tones[5].gamma_multiply(alpha * 0.25),
                );
            }
        }
    }
    p.add(mesh);
}
