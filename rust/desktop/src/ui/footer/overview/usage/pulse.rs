use super::*;
use std::time::Duration;

const SAMPLES: usize = 72;

#[derive(Clone, Copy, Default)]
struct Point {
    decode: f64,
    prefill: f64,
    requests: f64,
    ttft: f64,
    marker: bool,
    measured: bool,
}

#[derive(Clone)]
struct History {
    points: [Point; SAMPLES],
    tick: u64,
    stamp: Option<f64>,
    request: String,
    paused: Option<Value>,
}

impl Default for History {
    fn default() -> Self {
        Self {
            points: [Point::default(); SAMPLES],
            tick: 0,
            stamp: None,
            request: String::new(),
            paused: None,
        }
    }
}

impl History {
    fn update(&mut self, now: f64, frame: &Value) {
        if self.paused.is_some() {
            return;
        }
        let tick = (now * SAMPLES as f64 / 60.) as u64;
        let skip = tick.saturating_sub(self.tick).min(SAMPLES as u64) as usize;
        self.tick = tick;
        if skip > 0 {
            self.points.rotate_left(skip);
            self.points[SAMPLES - skip..].fill(Point::default());
        }
        let stamp = number(&frame["ts"]);
        if stamp.is_none() || stamp == self.stamp {
            return;
        }
        self.stamp = stamp;
        let request = field(&frame["request_id"], "");
        let marker = !request.is_empty() && request != self.request;
        if marker {
            request.clone_into(&mut self.request);
        }
        let latest = &mut self.points[SAMPLES - 1];
        *latest = Point {
            decode: n(&frame["decode_tps"]),
            prefill: n(&frame["prompt_tps"]),
            requests: n(&frame["requests_per_second"]),
            ttft: n(&frame["ttft_ms"]),
            marker: marker || latest.marker,
            measured: true,
        };
    }
}

fn state(frame: &Value) -> &'static str {
    match field(&frame["state"], "idle") {
        "prefill" => "Prefilling",
        "decode" => "Generating",
        "error" => "Request error",
        _ if frame["engine_ready"] == true => "Idle",
        _ => "Engine offline",
    }
}

fn model(name: &str) -> &str {
    let last = name.rsplit(['/', '\\']).next().unwrap_or_default();
    if last.is_empty() {
        return "Local model";
    }
    last.rsplit_once('.')
        .filter(|(_, ext)| ext.eq_ignore_ascii_case("gguf"))
        .map_or(last, |(base, _)| base)
}

fn tps(rate: f64) -> String {
    if rate >= 1000. {
        format!("{:.2}K", rate / 1000.)
    } else {
        format!("{rate:.0}")
    }
}

fn headline(ui: &mut Ui, data: &Value, live: bool) {
    let decode = n(&data["decode_tps"]);
    let prefill = n(&data["prompt_tps"]);
    let avg = n(&data["rolling_avg_decode_tps"]);
    let decoding = data["state"] == "decode";
    let detail = if decoding {
        if live { "Live stream" } else { "Last stream" }.into()
    } else if avg > 0. {
        format!("{avg:.1} tok/s · 5m avg")
    } else if data["status"] == "complete" {
        "Last request".into()
    } else {
        state(data).to_owned()
    };
    let prompts = count(&data["prompt_tokens"]);
    let prompt_detail = if n(&data["cached_prompt_tokens"]) > 0. {
        format!(
            "{prompts} prompt · {:.0}% cached",
            n(&data["cache_hit_pct"])
        )
    } else {
        format!("{prompts} prompt tokens")
    };
    let outcomes = if n(&data["rolling_completed"]) + n(&data["rolling_failed"]) > 0. {
        format!("{:.0}% success · 5m", n(&data["rolling_success_pct"]))
    } else {
        "No completed requests".into()
    };
    metrics(
        ui,
        &[
            Metric::new(
                "01   Generation / decode",
                if decode > 0. {
                    format!("{decode:.1} tok/s")
                } else {
                    DASH.into()
                },
                detail,
            )
            .color(BLUE),
            Metric::new(
                "02   Prompt / prefill",
                if prefill > 0. {
                    format!("{} tok/s", tps(prefill))
                } else {
                    DASH.into()
                },
                prompt_detail,
            )
            .color(VIOLET),
            Metric::new(
                "03   Request rate",
                number(&data["requests_per_second"])
                    .map_or_else(|| DASH.into(), |r| format!("{r:.2} req/s")),
                format!(
                    "{} active · {} queued · {outcomes}",
                    count(&data["active_requests"]),
                    count(&data["queue_depth"])
                ),
            )
            .color(TEAL),
        ],
    );
}

fn chart(ui: &mut Ui, points: &[Point; SAMPLES]) {
    section(ui, "THROUGHPUT METRICS", "Inference pulse", "60 seconds");
    ui.horizontal_wrapped(|ui| {
        for (tag, color) in [
            ("Decode TPS", BLUE),
            ("Prefill TPS", VIOLET),
            ("Request", TEAL),
        ] {
            ui.label(RichText::new(format!("●  {tag}")).size(11.).color(color));
        }
    });
    let max_rate = |value: fn(&Point) -> f64, step: f64| {
        let highest = points.iter().map(value).fold(step, f64::max);
        (highest / step).ceil() * step
    };
    let max_decode = max_rate(|p| p.decode, 10.);
    let max_prefill = max_rate(|p| p.prefill, 100.);
    let (rect, hit) = ui.allocate_exact_size(vec2(ui.available_width(), 198.), Sense::hover());
    let p = ui.painter_at(rect);
    let area = rect.shrink2(vec2(4., 0.));
    let dx = area.width() / (SAMPLES - 1) as f32;
    let x = |i: usize| area.left() + i as f32 * dx;
    let top = area.top() + 18.;
    let decode_h = 90.;
    let base = top + decode_h;
    let bottom = area.bottom() - 18.;
    for (tag, y, max) in [
        ("Decode", rect.top(), max_decode),
        ("Prefill", base + 13., max_prefill),
    ] {
        p.text(
            pos2(area.left(), y),
            Align2::LEFT_TOP,
            tag,
            FontId::proportional(11.),
            SECONDARY,
        );
        p.text(
            pos2(area.right(), y),
            Align2::RIGHT_TOP,
            format!("{} tok/s", tps(max)),
            FontId::monospace(10.),
            MUTED,
        );
    }
    for y in [
        top,
        top + decode_h / 3.,
        top + decode_h * 2. / 3.,
        base,
        bottom,
    ] {
        p.hline(area.x_range(), y, (1., SOFT_LINE));
    }
    let mut mesh = Mesh::default();
    let mut curve = Vec::with_capacity(SAMPLES);
    for (i, point) in points.iter().enumerate() {
        let pos = pos2(x(i), base - (point.decode / max_decode) as f32 * decode_h);
        curve.push(pos);
        mesh.colored_vertex(pos, BLUE.gamma_multiply(0.28));
        mesh.colored_vertex(pos2(pos.x, base), Color32::TRANSPARENT);
        if i > 0 {
            let k = (i * 2) as u32;
            mesh.add_triangle(k - 2, k - 1, k);
            mesh.add_triangle(k, k - 1, k + 1);
        }
        if point.prefill > 0. {
            let h = (point.prefill / max_prefill) as f32 * (bottom - base - 32.);
            p.rect_filled(
                Rect::from_min_max(
                    pos2(pos.x - dx * 0.27, bottom - h),
                    pos2(pos.x + dx * 0.27, bottom),
                ),
                0.,
                VIOLET,
            );
        }
        if point.marker {
            p.circle_filled(pos2(pos.x, base + 8.), 2., TEAL);
        }
    }
    p.add(Shape::mesh(mesh));
    if let Some(&head) = curve.last() {
        p.circle_filled(head, 3., BLUE);
    }
    p.add(Shape::line(curve, Stroke::new(1.6, BLUE)));
    for (i, caption) in ["60s ago", "45s", "30s", "15s", "Now"].iter().enumerate() {
        let align = match i {
            0 => Align2::LEFT_BOTTOM,
            4 => Align2::RIGHT_BOTTOM,
            _ => Align2::CENTER_BOTTOM,
        };
        p.text(
            pos2(area.left() + area.width() * i as f32 / 4., area.bottom()),
            align,
            *caption,
            FontId::monospace(10.),
            MUTED,
        );
    }
    if let Some(pos) = hit.hover_pos() {
        let i = ((pos.x - area.left()) / dx)
            .round()
            .clamp(0., (SAMPLES - 1) as f32) as usize;
        let point = points[i];
        p.vline(x(i), top..=bottom, (1., MUTED));
        let ago = (SAMPLES - 1 - i) as f32 * 60. / (SAMPLES - 1) as f32;
        let detail = if point.measured {
            format!(
                "{ago:.0}s ago\nDecode  {:.1} tok/s\nPrefill  {:.0} tok/s\nRequests  {:.2} req/s\nTTFT  {:.0} ms",
                point.decode, point.prefill, point.requests, point.ttft
            )
        } else {
            format!("{ago:.0}s ago\nNo sample")
        };
        hit.on_hover_text_at_pointer(detail);
    }
}

fn fractions(frame: &Value) -> [f64; 3] {
    let total = n(&frame["time_to_last_token_s"]);
    if total > 0. {
        let first = (n(&frame["ttft_ms"]) / 1000. / total).min(1.);
        let decode = (n(&frame["generation_time_s"]) / total).min(1. - first);
        [first, decode, (1. - first - decode).max(0.)]
    } else {
        match field(&frame["state"], "") {
            "prefill" => [1., 0., 0.],
            "decode" => [0., 1., 0.],
            _ => [0.; 3],
        }
    }
}

fn timing(value: f64, seconds: bool) -> String {
    if value <= 0. {
        DASH.into()
    } else if seconds {
        format!("{value:.2} s")
    } else if value >= 100. {
        format!("{value:.0} ms")
    } else {
        format!("{value:.1} ms")
    }
}

fn latency(ui: &mut Ui, data: &Value) {
    let ttft = n(&data["ttft_ms"]);
    let (status, color) = if ttft == 0. {
        ("Awaiting request", MUTED)
    } else if ttft < 500. {
        ("Within target", TEAL)
    } else {
        ("Above target", AMBER)
    };
    section(ui, "LATENCY METRICS", "Current response", status);
    let request = field(&data["request_id"], "");
    if request.is_empty() {
        caption(ui, "Waiting for a local inference request");
    } else {
        line(
            ui,
            &format!("Request  #{request}"),
            FontId::monospace(11.),
            SECONDARY,
        );
        let input = if n(&data["cached_prompt_tokens"]) > 0. {
            format!(
                "{} cached + {} prefetched",
                count(&data["cached_prompt_tokens"]),
                count(&data["processed_prompt_tokens"])
            )
        } else {
            format!("{} prompt", count(&data["prompt_tokens"]))
        };
        caption(
            ui,
            &format!("{input} → {} output tokens", count(&data["output_tokens"])),
        );
    }
    let rect = ui.allocate_space(vec2(ui.available_width(), 7.)).1;
    ui.painter().rect_filled(rect, 0., EDGE);
    let mut start = rect.left();
    for (ratio, color) in fractions(data).into_iter().zip([VIOLET, BLUE, TEAL]) {
        let width = rect.width() * ratio as f32;
        if width > 0. {
            ui.painter().rect_filled(
                Rect::from_min_size(pos2(start, rect.top()), vec2(width, rect.height())),
                0.,
                color,
            );
            start += width;
        }
    }
    ui.horizontal_wrapped(|ui| {
        for (tag, color) in [
            ("Queue", MUTED),
            ("TTFT / prefill", VIOLET),
            ("Decode", BLUE),
            ("Finalize", TEAL),
        ] {
            ui.label(RichText::new(format!("● {tag}")).size(10.).color(color));
        }
    });
    metrics(
        ui,
        &[
            Metric::new(
                "Time to first token",
                timing(ttft, false),
                "Prompt to first output",
            ),
            Metric::new(
                "Time per output token",
                timing(n(&data["tpot_ms"]), false),
                "Average inter-token gap",
            ),
            Metric::new(
                "Total generation time",
                timing(n(&data["generation_time_s"]), true),
                "Decode phase only",
            ),
            Metric::new(
                "Time to last token",
                timing(n(&data["time_to_last_token_s"]), true),
                "End-to-end completion",
            ),
        ],
    );
    line(ui, "TTFT target   < 500 ms", semibold(12.), color);
    track(ui, ttft / 800., Some(500. / 800.), color);
    let p95 = n(&data["rolling_p95_ttft_ms"]);
    caption(
        ui,
        &if ttft <= 0. {
            "No completed token yet".into()
        } else if p95 > 0. {
            format!("{p95:.0} ms p95 · 5 minute window")
        } else {
            format!(
                "{:.0} ms {} target",
                (500. - ttft).abs(),
                if ttft < 500. { "below" } else { "above" }
            )
        },
    );
}

pub(super) fn show(ui: &mut Ui, data: Option<&Value>, live: bool) -> bool {
    let id = ui.make_persistent_id("60s");
    let now = ui.input(|i| i.time);
    let mut history = if data.is_some() {
        ui.data(|d| d.get_temp::<History>(id)).unwrap_or_default()
    } else {
        History::default()
    };
    let frame = data.unwrap_or(&Value::Null);
    if live {
        history.update(now, frame);
    }
    let paused = history.paused.is_some();
    let displayed = history.paused.as_ref().unwrap_or(frame);
    let status = if paused {
        "Paused"
    } else if !live {
        "Waiting"
    } else {
        state(displayed)
    };
    let color = match status {
        "Waiting" | "Engine offline" | "Paused" => MUTED,
        "Request error" => AMBER,
        _ => TEAL,
    };
    header(
        ui,
        "Local LLM inference",
        "Real-time throughput and response latency for the selected local runtime",
        status,
        color,
    );
    let mut refresh = false;
    let mut toggle = false;
    ui.horizontal_wrapped(|ui| {
        refresh = choice(ui, "Refresh", false).clicked();
        let title = if paused {
            "Paused"
        } else if live {
            "Live"
        } else {
            "Waiting"
        };
        toggle = ui
            .add_enabled_ui(data.is_some(), |ui| {
                choice(ui, title, paused)
                    .on_hover_text(if paused {
                        "Resume local telemetry"
                    } else {
                        "Pause the display only"
                    })
                    .clicked()
            })
            .inner;
        if data.is_some() {
            let runtime = field(&displayed["runtime_name"], "Local runtime");
            let managed = if displayed["runtime_managed"] == true {
                "VARIANT-1-managed"
            } else {
                "Connected endpoint"
            };
            ui.label(
                RichText::new(format!(
                    "Active runtime   {} · {runtime} · {managed}",
                    model(field(&displayed["model"], ""))
                ))
                .size(11.5)
                .color(SECONDARY),
            );
        }
    });
    if data.is_none() {
        panel(ui, |ui| {
            empty(
                ui,
                "Waiting for local telemetry",
                "Refresh to request a new snapshot.",
            )
        });
    } else {
        headline(ui, displayed, live && !paused);
        split(
            ui,
            345.,
            |ui| {
                panel(ui, |ui| chart(ui, &history.points));
            },
            |ui| {
                panel(ui, |ui| latency(ui, displayed));
            },
        );
    }
    if toggle {
        history.paused = if paused { None } else { Some(frame.clone()) };
        ui.ctx().request_repaint();
    } else if live && !paused {
        ui.ctx().request_repaint_after(Duration::from_millis(834));
    }
    ui.data_mut(|d| d.insert_temp(id, history));
    refresh
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn pulse_counts_new_samples_and_distinct_request_markers_only_once() {
        let mut history = History::default();
        let mut frame = json!({"ts":1.,"request_id":"first","decode_tps":12.});
        history.update(1., &frame);
        history.update(1.1, &frame);
        assert!(history.points.last().unwrap().marker);
        history.update(2., &frame);
        assert!(!history.points.last().unwrap().measured);
        frame["ts"] = 2.into();
        history.update(2.2, &frame);
        assert_eq!(history.points.iter().filter(|p| p.marker).count(), 1);
        history.paused = Some(frame.clone());
        history.update(70., &json!({"ts":3,"request_id":"next"}));
        assert_eq!(history.stamp, Some(2.));
        history.paused = None;
        history.update(71., &frame);
        assert!(history.points.iter().all(|p| !p.measured));
    }

    #[test]
    fn waterfall_stays_bounded_with_overlapping_or_missing_timings() {
        assert_eq!(fractions(&json!({"state":"decode"})), [0., 1., 0.]);
        assert_eq!(
            fractions(&json!({"ttft_ms":250,"generation_time_s":2,"time_to_last_token_s":1})),
            [0.25, 0.75, 0.]
        );
        assert_eq!(fractions(&Value::Null), [0.; 3]);
        assert_eq!(model(r"C:\models\small.GGUF"), "small");
    }
}
