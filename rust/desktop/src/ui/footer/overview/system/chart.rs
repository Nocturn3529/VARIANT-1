use super::*;

fn key(p: &Painter, at: Pos2, name: &str, color: Color32) {
    p.rect_filled(Rect::from_center_size(at, Vec2::splat(6.)), 0., color);
    label(p, at + vec2(8., 0.), name, 10.5, SECONDARY);
}

impl Card<'_> {
    pub(super) fn draw(&self, ui: &mut Ui, rect: Rect, index: usize, live: bool, second: u64) {
        let p = ui.painter().with_clip_rect(ui.clip_rect().intersect(rect));
        let signal = if live {
            self.color
        } else {
            self.color.gamma_multiply(0.58)
        };
        let top = Rect::from_min_size(rect.min, vec2(rect.width(), 37.));
        p.rect_filled(rect, 0., INK);
        p.rect_filled(top, 0., Color32::from_gray(23));
        p.rect_stroke(rect, 0., (1., EDGE), StrokeKind::Inside);
        p.hline(top.x_range(), top.bottom(), (1., EDGE));
        let reserved = (rect.width() - 196.).clamp(68., 110.);
        fit_font(
            &p,
            Rect::from_min_max(
                top.min + vec2(12., 0.),
                top.left_bottom() + vec2(reserved - 4., 0.),
            ),
            &self.name,
            semibold(14.),
            PAPER,
        );
        let at = top.left_center() + vec2(reserved, 0.);
        let names = if self.rate {
            ("Read", "Write")
        } else {
            ("Total", "VARIANT-1")
        };
        let mut end = at.x;
        if rect.width() >= 270. {
            key(&p, at, names.0, signal.gamma_multiply(0.43));
            key(&p, at + vec2(48., 0.), names.1, signal);
            end += if self.rate { 96. } else { 125. };
        }
        let chip_w = (top.right() - end - 20.).min(210.);
        if chip_w >= 82. {
            let w = (p
                .layout_no_wrap(self.hardware.clone(), FontId::monospace(10.5), MUTED)
                .size()
                .x
                + 28.)
                .min(chip_w);
            let chip = Rect::from_min_size(top.right_center() - vec2(w + 10., 11.), vec2(w, 22.));
            p.rect_stroke(chip, 0., (1., Color32::from_gray(48)), StrokeKind::Inside);
            let linked = live && self.available;
            if linked {
                p.circle_filled(chip.left_center() + vec2(10., 0.), 2.4, GREEN);
            }
            fit_font(
                &p,
                Rect::from_min_max(
                    chip.min + vec2(if linked { 18. } else { 8. }, 0.),
                    chip.max - vec2(6., 0.),
                ),
                &self.hardware,
                FontId::monospace(10.5),
                SECONDARY,
            );
        }
        let title = ui.interact(
            top,
            ui.scope_id().with(("system device", index)),
            Sense::hover(),
        );
        title.widget_info(|| {
            WidgetInfo::labeled(
                Role::Label,
                true,
                format!("{} · {}", self.name, self.hardware),
            )
        });
        let help = if self.rate {
            "Read and write throughput across reporting storage devices."
        } else {
            "Total includes VARIANT-1. The native app share covers its host, Python kernels and managed local model where reported."
        };
        title.on_hover_text(format!("{}\n{help}", self.hardware));

        let meters = Rect::from_min_max(
            pos2(
                rect.right() - (rect.width() * 0.305).clamp(110., 152.),
                top.bottom() + 5.,
            ),
            rect.max - vec2(11., 5.),
        );
        let chart = Rect::from_min_max(
            pos2(rect.left() + 11., top.bottom() + 10.),
            pos2(meters.left() - 12., rect.bottom() - 26.),
        );
        self.chart(ui, &p, chart, signal, second, index);
        for (i, (name, value)) in self.metrics.iter().enumerate() {
            let height = meters.height() / 4.;
            let area = Rect::from_min_size(
                meters.min + vec2(0., i as f32 * height),
                vec2(meters.width(), height),
            );
            if i > 0 {
                p.hline(area.x_range(), area.top(), (1., SOFT_LINE));
            }
            let mut field = area;
            field.max.y = area.center().y - 1.;
            fit(&p, field, &name.to_uppercase(), 10., MUTED);
            field.min.y = field.max.y - 2.;
            field.max.y = area.max.y;
            fit_font(
                &p,
                field,
                value,
                semibold(13.),
                if value == DASH { MUTED } else { PAPER },
            );
            let response = ui.interact(
                area,
                ui.scope_id().with(("system metric", index, i)),
                Sense::hover(),
            );
            let detail = if value == DASH {
                "Unavailable for this device"
            } else {
                value
            };
            let state = if !live && value != DASH {
                " · Last known"
            } else {
                ""
            };
            let description = format!("{} · {name} · {detail}{state}", self.name);
            response.widget_info(|| WidgetInfo::labeled(Role::Label, true, &description));
            response.on_hover_text(description);
        }
    }

    fn chart(&self, ui: &mut Ui, p: &Painter, r: Rect, signal: Color32, second: u64, index: usize) {
        if !r.is_positive() {
            return;
        }
        let samples = self.series.samples(second);
        let peak = if self.rate {
            samples.iter().filter_map(|s| s.total).fold(0., f64::max)
        } else {
            100.
        };
        p.rect_filled(r, 0., Color32::from_gray(17));
        for x in 1..32 {
            p.vline(
                r.left() + r.width() * x as f32 / 32.,
                r.y_range(),
                (1., Color32::from_gray(30)),
            );
        }
        for y in 1..10 {
            p.hline(
                r.x_range(),
                r.top() + r.height() * y as f32 / 10.,
                (1., Color32::from_gray(30)),
            );
        }
        let step = r.width() / SLOTS as f32;
        let width = (step - 0.65).max(1.);
        for (i, sample) in samples.iter().enumerate() {
            for (v, tint) in [
                (sample.total, signal.gamma_multiply(0.43)),
                (sample.app, signal),
            ] {
                if let Some(n) = v.filter(|v| *v > 0.) {
                    let h = ((n / peak).min(1.) as f32 * r.height()).max(1.);
                    let start = pos2(
                        r.left() + step * (i as f32 + 0.5) - width / 2.,
                        r.bottom() - h,
                    );
                    p.rect_filled(Rect::from_min_size(start, vec2(width, h)), 0., tint);
                }
            }
        }
        p.rect_stroke(r, 0., (1., EDGE), StrokeKind::Inside);
        let scale = if self.rate {
            value(
                samples.iter().filter_map(|s| s.total).reduce(f64::max),
                speed,
            )
        } else {
            self.axis.clone()
        };
        let mono = FontId::monospace(10.);
        p.text(
            r.right_top() - vec2(5., -5.),
            Align2::RIGHT_TOP,
            scale,
            mono.clone(),
            MUTED,
        );
        p.text(
            r.right_bottom() - vec2(5., 4.),
            Align2::RIGHT_BOTTOM,
            "0",
            mono.clone(),
            MUTED,
        );
        p.text(
            r.left_bottom() + vec2(0., 5.),
            Align2::LEFT_TOP,
            "60s ago",
            mono.clone(),
            MUTED,
        );
        p.text(
            r.right_bottom() + vec2(0., 5.),
            Align2::RIGHT_TOP,
            "Now",
            mono.clone(),
            MUTED,
        );
        if !samples.iter().any(|v| v.total.is_some()) {
            p.text(
                r.center(),
                Align2::CENTER_CENTER,
                if self.available {
                    "Waiting for samples"
                } else {
                    "No readings"
                },
                FontId::proportional(11.),
                MUTED,
            );
        }
        let response = ui.interact(
            r,
            ui.scope_id().with(("system graph", index)),
            Sense::hover(),
        );
        response.widget_info(|| {
            WidgetInfo::labeled(
                Role::Label,
                true,
                format!("{} over the last 60 seconds", self.name),
            )
        });
        if let Some(pointer) = response.hover_pos() {
            let i = (((pointer.x - r.left()) / step) as usize).min(SLOTS - 1);
            let sample = samples[i];
            p.vline(
                r.left() + (i as f32 + 0.5) * step,
                r.y_range(),
                (1., PAPER.gamma_multiply(0.6)),
            );
            let when = if i == SLOTS - 1 {
                "Now".into()
            } else {
                format!("{}s ago", SLOTS - 1 - i)
            };
            let text = if self.rate {
                let read = sample.total.zip(sample.app).map(|(t, w)| (t - w).max(0.));
                format!(
                    "{when}\nRead   {}\nWrite   {}",
                    value(read, speed),
                    value(sample.app, speed)
                )
            } else {
                format!(
                    "{when}\nTotal   {}\nVARIANT-1   {}",
                    value(sample.total, pct),
                    value(sample.app, pct)
                )
            };
            response.on_hover_text(text);
        }
    }
}
