use super::*;

const AMBER: Color32 = Color32::from_rgb(239, 194, 94);

pub(super) fn color(agent: &Agent) -> Color32 {
    match (agent.outcome.as_str(), agent.status.as_str()) {
        ("blocked", _) => AMBER,
        (_, "running") => GREEN,
        (_, "failed" | "error") => Color32::LIGHT_RED,
        (_, "completed") => SECONDARY,
        _ => MUTED,
    }
}

fn elapsed(ms: u64) -> String {
    if ms < 1000 {
        return format!("{ms} ms");
    }
    let secs = ms / 1000;
    if secs < 60 {
        format!("{:.1} s", ms as f64 / 1000.)
    } else if secs < 3600 {
        format!("{}m {:02}s", secs / 60, secs % 60)
    } else {
        format!("{}h {:02}m", secs / 3600, (secs / 60) % 60)
    }
}

fn stamp(ms: u64) -> String {
    chrono::DateTime::from_timestamp_millis(ms as i64)
        .map(|t| {
            t.with_timezone(&chrono::Local)
                .format("%b %-d · %H:%M:%S")
                .to_string()
        })
        .unwrap_or_default()
}

fn span(runs: &[Option<(u64, u64)>]) -> Option<(u64, u64)> {
    let mut iter = runs.iter().flatten().copied();
    let first = iter.next()?;
    Some(iter.fold(first, |(a, b), (start, end)| (a.min(start), b.max(end))))
}

fn position(time: u64, (start, end): (u64, u64)) -> f32 {
    (time - start) as f32 / (end - start).max(1) as f32
}

pub(super) fn lanes(ui: &mut Ui, snapshot: &Snapshot) -> Option<Action> {
    let runs = &snapshot.intervals;
    let extent = span(runs)?;
    let width = ui.available_width();
    if width < 185. {
        return None;
    }
    ui.add_space(4.);
    let label_width = (width * 0.25).clamp(53., 139.);
    let seconds_width = if width < 300. { 57. } else { 80. };
    let track = |r: Rect| {
        Rect::from_min_max(
            r.min + vec2(label_width, 0.),
            r.max - vec2(seconds_width, 0.),
        )
    };
    let (header, _) = ui.allocate_exact_size(vec2(width, 18.), Sense::hover());
    let time = FontId::monospace(11.);
    fit_font(
        ui.painter(),
        Rect::from_min_max(header.min, header.max - vec2(seconds_width, 0.)),
        if width >= 315. {
            "RUNS  /  SNAPSHOT"
        } else {
            "RUNS"
        },
        time.clone(),
        MUTED,
    );
    ui.painter().text(
        header.right_center(),
        Align2::RIGHT_CENTER,
        elapsed(extent.1 - extent.0),
        time.clone(),
        SECONDARY,
    );
    let mut inspect = None;
    for (i, run) in runs.iter().enumerate() {
        let Some((start, end)) = *run else {
            continue;
        };
        let agent = &snapshot.rows[i];
        let (r, hit) = ui.allocate_exact_size(vec2(width, 22.), Sense::click());
        let elapsed = elapsed(end - start);
        let state = if agent.outcome == "blocked" {
            "reported blocked"
        } else {
            agent.status.as_str()
        };
        let description = format!(
            "Inspect {} · {state} · {elapsed} · {} – {}{}",
            label(agent),
            stamp(start),
            stamp(end),
            if agent.status == "running" {
                " at snapshot"
            } else {
                ""
            }
        );
        hit.widget_info(|| WidgetInfo::labeled(Role::Button, hit.enabled(), &description));
        if ui.is_rect_visible(r) {
            let p = ui.painter();
            if hit.hovered() || hit.has_focus() {
                p.rect_filled(r, 0., RAISED);
            }
            let bar = track(r);
            let left = bar.left() + (bar.width() - 2.) * position(start, extent);
            let right = bar.left() + (bar.width() - 2.) * position(end, extent);
            fit_font(
                p,
                Rect::from_min_max(r.min, bar.left_bottom() - vec2(5., 0.)),
                label(agent),
                time.clone(),
                PAPER,
            );
            p.hline(bar.x_range(), r.center().y, (1., EDGE));
            p.rect_filled(
                Rect::from_min_max(
                    pos2(left, r.center().y - 3.),
                    pos2(right + 2., r.center().y + 3.),
                ),
                0.,
                color(agent),
            );
            if agent.status == "running" {
                p.vline(
                    right + 1.,
                    r.center().y - 6. ..=r.center().y + 6.,
                    (2., color(agent)),
                );
            }
            fit_font(
                p,
                Rect::from_min_max(bar.right_top() + vec2(6., 0.), r.max),
                &elapsed,
                time.clone(),
                color(agent),
            );
        }
        if hit
            .on_hover_text(description)
            .on_hover_cursor(CursorIcon::PointingHand)
            .clicked()
        {
            inspect = Some(Action::Detail(i));
        }
    }
    if runs.iter().any(Option::is_none) {
        ui.weak("Only runs with known times are plotted.");
    }
    inspect
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn run_lanes_share_the_same_origin_and_handle_partial_or_zero_spans() {
        assert_eq!(span(&[None]), None);
        let extent = span(&[Some((540, 680)), None, Some((100, 900))]).unwrap();
        assert_eq!(extent, (100, 900));
        assert!((position(540, extent) - 0.55).abs() < 0.0001);
        assert_eq!(position(200, (200, 200)), 0.);
        assert_eq!(elapsed(125_000), "2m 05s");
    }
}
