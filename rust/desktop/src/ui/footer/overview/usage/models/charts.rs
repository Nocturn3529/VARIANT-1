use super::*;
use chrono::NaiveDate;

fn date(v: &Value, long: bool) -> String {
    let s = field(v, DASH);
    NaiveDate::parse_from_str(s, "%Y-%m-%d").map_or_else(
        |_| s.to_owned(),
        |d| {
            d.format(if long { "%a %b %-d" } else { "%b %-d" })
                .to_string()
        },
    )
}

fn scale(peak: f64) -> f64 {
    if !peak.is_finite() || peak <= 1. {
        return 1.;
    }
    let power = 10f64.powf(peak.log10().floor());
    [1., 2., 5., 10.]
        .into_iter()
        .map(|m| m * power)
        .find(|&bound| bound >= peak)
        .unwrap_or(peak)
}

fn axis(peak: f64, measure: Measure) -> f64 {
    let high = scale(peak);
    match measure {
        Measure::Requests | Measure::Tokens | Measure::Cached => (high / 4.).ceil() * 4.,
        _ => high,
    }
}

fn legend(ui: &mut Ui, series: &Series<'_>) -> Option<usize> {
    let mut focus = None;
    let width = ui.available_width();
    ui.horizontal_wrapped(|ui| {
        for (i, &color) in PALETTE
            .iter()
            .enumerate()
            .take(series.leaders.len() + usize::from(series.other))
        {
            let (name, provider) = series.label(i);
            let text = format!("{name}  ·  {provider}");
            let size = (text.chars().count() as f32 * 6. + 23.)
                .clamp(95., 225.)
                .min(width);
            let (rect, hit) =
                ui.allocate_exact_size(vec2(size, 18.), Sense::focusable_noninteractive());
            let active = hit.has_focus() || hit.hovered();
            if active {
                focus = Some(i);
                ui.painter().rect_filled(rect, 0., RAISED);
            }
            ui.painter()
                .circle_filled(rect.left_center() + vec2(6., 0.), 3., color);
            fit_font(
                ui.painter(),
                Rect::from_min_max(rect.min + vec2(15., 0.), rect.max),
                &text,
                FontId::proportional(11.),
                if active { PAPER } else { SECONDARY },
            );
            hit.widget_info(|| WidgetInfo::labeled(Role::Label, hit.enabled(), &text));
            hit.on_hover_text(text);
        }
    });
    focus
}

fn empty_reason(
    t: &Value,
    measure: Measure,
    has_data: bool,
) -> Option<(&'static str, &'static str)> {
    if !has_data {
        Some((
            "No model usage recorded yet",
            "Completed local and cloud requests will appear here automatically.",
        ))
    } else if measure == Measure::Runtime && n(&t["timed_calls"]) == 0. {
        Some((
            "No measured runtime in this window",
            "Inference time is captured for new requests.",
        ))
    } else if measure == Measure::Cost && n(&t["exact_calls"]) + n(&t["estimated_calls"]) == 0. {
        Some((
            "No attributable API cost in this window",
            "Local calls stay unpriced. Supported cloud calls appear as exact or estimated costs.",
        ))
    } else {
        None
    }
}

pub(super) fn timeline(
    ui: &mut Ui,
    usage: &Value,
    series: &Series<'_>,
    measure: Measure,
) -> Option<usize> {
    let days = rows(&usage["daily"]);
    if let Some((title, info)) = empty_reason(
        &usage["totals"],
        measure,
        !series.leaders.is_empty() && !days.is_empty(),
    ) {
        empty(ui, title, info);
        return None;
    }
    let mut active = legend(ui, series);
    let values: Vec<_> = days.iter().map(|v| series.values(v, measure)).collect();
    let maximum = axis(
        values.iter().map(|row| row.iter().sum()).fold(0., f64::max),
        measure,
    );
    let (rect, hit) = ui.allocate_exact_size(vec2(ui.available_width(), 158.), Sense::hover());
    let p = ui.painter_at(rect);
    let chart = Rect::from_min_max(rect.min + vec2(58., 9.), rect.max - vec2(5., 26.));
    if !chart.is_positive() {
        return active;
    }
    for j in 0..=4 {
        let fraction = j as f32 / 4.;
        let y = chart.bottom() - fraction * chart.height();
        p.hline(chart.x_range(), y, (1., EDGE));
        p.text(
            pos2(chart.left() - 7., y),
            Align2::RIGHT_CENTER,
            measure.format(maximum * f64::from(fraction)),
            FontId::monospace(10.),
            MUTED,
        );
    }
    let step = chart.width() / days.len() as f32;
    let pointer = hit.hover_pos().filter(|pos| chart.contains(*pos));
    let index = pointer.map(|pos| (((pos.x - chart.left()) / step) as usize).min(days.len() - 1));
    if let (Some(index), Some(pos)) = (index, pointer) {
        let target = f64::from((chart.bottom() - pos.y) / chart.height()) * maximum;
        let mut cumulative = 0.;
        let total: f64 = values[index].iter().sum();
        let mut tip = format!(
            "{}  ·  {}",
            field(&days[index]["date"], DASH),
            measure.format(total)
        );
        for (i, value) in values[index].iter().enumerate().filter(|(_, v)| **v > 0.) {
            cumulative += value;
            if target < cumulative && active.is_none() {
                active = Some(i);
            }
            let (name, provider) = series.label(i);
            tip.push_str(&format!(
                "\n{name} · {provider}   {}",
                measure.format(*value)
            ));
        }
        hit.on_hover_text_at_pointer(tip);
    }
    let label_step = (48. / step).ceil().max(5.) as usize;
    let last = days.len() - 1;
    for (day, series) in values.iter().enumerate() {
        let x = chart.left() + step * (day as f32 + 0.5);
        let mut bottom = chart.bottom();
        for (i, &value) in series.iter().enumerate() {
            if value <= 0. {
                continue;
            }
            let height = (value / maximum).clamp(0., 1.) as f32 * chart.height();
            let cell =
                Rect::from_center_size(pos2(x, bottom - height * 0.5), vec2(step * 0.72, height));
            let dim = active.map_or_else(|| index.is_some_and(|d| d != day), |a| a != i);
            p.rect_filled(
                cell,
                0.,
                if dim {
                    PALETTE[i].gamma_multiply(0.32)
                } else {
                    PALETTE[i]
                },
            );
            bottom -= height;
        }
        if day == last || (day.is_multiple_of(label_step) && (last - day) as f32 * step >= 56.) {
            let align = if day == last {
                Align2::RIGHT_BOTTOM
            } else {
                Align2::CENTER_BOTTOM
            };
            p.text(
                pos2(if day == last { chart.right() } else { x }, rect.bottom()),
                align,
                date(&days[day]["date"], false),
                FontId::proportional(10.5),
                MUTED,
            );
        }
    }
    active
}

fn hours(day: &Value) -> [Option<&Value>; 24] {
    let mut out = [None; 24];
    for hour in rows(&day["hours"]) {
        if let Some(index @ 0..=23) = hour["hour"].as_u64() {
            out[index as usize] = Some(hour);
        }
    }
    out
}

pub(super) fn activity(ui: &mut Ui, usage: &Value, measure: Measure) {
    let zone = field(&usage["hour_timezone"], "UTC");
    section(
        ui,
        "USAGE RHYTHM",
        &format!("{} by hour", measure.title()),
        &format!("7 days · {zone}"),
    );
    let recent = &usage["recent_activity"];
    let peak = &usage["peak_hours"][0];
    metrics(
        ui,
        &[
            Metric::new(
                "Last 24 hours",
                count(&recent["last_24h_requests"]),
                format!("{} tokens", compact(n(&recent["last_24h_tokens"]))),
            ),
            Metric::new(
                "Previous 24 hours",
                count(&recent["prev_24h_requests"]),
                "Completed and failed attempts",
            ),
            Metric::new(
                "24 hour change",
                delta(&recent["change_24h_pct"]),
                "Request volume",
            ),
            Metric::new(
                "Peak hour",
                peak["hour"]
                    .as_u64()
                    .map_or_else(|| DASH.into(), |v| format!("{v:02}:00")),
                format!("{zone} · {} requests", count(&peak["requests"])),
            ),
        ],
    );
    let days = rows(&usage["hourly_activity"]);
    let days = &days[days.len().saturating_sub(7)..];
    let field_name = measure.field();
    let values: Vec<_> = days.iter().map(hours).collect();
    let peak = values
        .iter()
        .flatten()
        .flatten()
        .map(|v| n(&v[field_name]))
        .fold(0., f64::max);
    if usage["hourly_available"] != true || peak == 0. {
        empty(
            ui,
            "No hourly activity for this metric",
            "Daily history is preserved. New requests fill the hourly chart.",
        );
        return;
    }
    let chart = ui
        .allocate_space(vec2(ui.available_width(), 22. + days.len() as f32 * 21.))
        .1;
    let p = ui.painter_at(chart);
    let left = chart.left() + 77.;
    let step = ((chart.right() - left) / 24.).max(1.);
    for h in [0, 6, 12, 18, 23] {
        let x = left + step * (h as f32 + 0.5);
        p.text(
            pos2(x.min(chart.right() - 7.), chart.top()),
            Align2::CENTER_TOP,
            format!("{h:02}"),
            FontId::monospace(10.),
            MUTED,
        );
    }
    for (d, row) in values.iter().enumerate() {
        let y = chart.top() + 31. + d as f32 * 21.;
        let day = &days[d]["date"];
        p.text(
            pos2(left - 8., y),
            Align2::RIGHT_CENTER,
            date(day, true),
            FontId::proportional(10.),
            SECONDARY,
        );
        for (h, entry) in row.iter().enumerate() {
            let x = left + step * h as f32;
            let r = Rect::from_min_size(pos2(x, y - 10.), vec2(step, 20.));
            let tile = r.shrink(1.);
            p.rect_filled(tile, 0., EDGE);
            let Some(item) = entry else {
                continue;
            };
            let value = n(&item[field_name]);
            if value > 0. {
                p.rect_filled(
                    tile,
                    0.,
                    BLUE.gamma_multiply(0.16 + 0.84 * (value / peak.max(1.)) as f32),
                );
            }
            let hit = ui.interact(
                r,
                ui.make_persistent_id(("hour", d, h)),
                Sense::focusable_noninteractive(),
            );
            let title = format!(
                "{} · {h:02}:00 {zone}    {}",
                field(day, DASH),
                measure.format(value)
            );
            hit.widget_info(|| WidgetInfo::labeled(Role::Label, hit.enabled(), &title));
            if hit.hovered() || hit.has_focus() {
                p.rect_stroke(tile, 0., (1., PAPER), StrokeKind::Inside);
                hit.on_hover_text(format!(
                    "{title}\n{} successful · {} failed · {} cancelled",
                    count(&item["successful"]),
                    count(&item["failed"]),
                    count(&item["cancelled"])
                ));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn timeline_groups_by_host_key_and_keeps_leaders_when_metric_changes() {
        let rows: Vec<_> = (0..7)
            .map(|i| {
                json!({"key":format!("p{i}:x"),"model":"x","tokens":i+1,
            "requests":7-i,"cost_usd":i,"cached_prompt_tokens":i,"inference_time_s":0.5})
            })
            .collect();
        let usage = json!({"models":rows});
        let series = Series::new(&usage);
        assert_eq!(series.leaders.len(), 5);
        assert!(series.other);
        assert_eq!(
            series.values(&usage, Measure::Tokens),
            [7., 6., 5., 4., 3., 3.]
        );
        assert_eq!(
            series.values(&usage, Measure::Requests),
            [1., 2., 3., 4., 5., 13.]
        );
        assert_eq!(
            series.values(&usage, Measure::Runtime),
            [0.5, 0.5, 0.5, 0.5, 0.5, 1.]
        );
        for m in [Measure::Cached, Measure::Cost] {
            assert_eq!(series.values(&usage, m), [6., 5., 4., 3., 2., 1.]);
        }
        assert_eq!(
            series.values(
                &json!({"models":[{"key":"unknown","tokens":123}]}),
                Measure::Tokens
            ),
            [0.; 6]
        );
    }

    #[test]
    fn chart_bounds_hours_and_empty_pricing() {
        assert_eq!(scale(0.), 1.);
        assert_eq!(scale(42.), 50.);
        assert_eq!(axis(0., Measure::Tokens), 4.);
        assert_eq!(axis(1., Measure::Requests), 4.);
        assert_eq!(axis(2., Measure::Cached), 4.);
        assert_eq!(axis(1., Measure::Runtime), 1.);
        let activity = json!({"hours":[{"hour":23,"requests":4},{"hour":24,"requests":5},{"hour":-1,"requests":7}]});
        let bins = hours(&activity);
        assert_eq!(bins[23].unwrap()["requests"], 4);
        assert!(bins[0].is_none());
        assert!(empty_reason(&json!({"unpriced_calls":1}), Measure::Cost, true).is_some());
        assert_eq!(
            success(&json!({"successful_requests":2,"failed_requests":2,"cancelled_requests":10})),
            "50%"
        );
        assert_eq!(
            success(&json!({"cancelled_requests":5,"success_rate":0})),
            DASH
        );
    }
}
