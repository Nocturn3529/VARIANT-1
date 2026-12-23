mod charts;

use super::*;
use crate::widgets::fit_font;
use std::borrow::Cow;
use std::collections::HashMap;

const PALETTE: [Color32; 6] = [BLUE, VIOLET, AMBER, TEAL, ROSE, MUTED];

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum Measure {
    #[default]
    Tokens,
    Requests,
    Runtime,
    Cached,
    Cost,
}

impl Measure {
    fn field(self) -> &'static str {
        match self {
            Self::Tokens => "tokens",
            Self::Requests => "requests",
            Self::Runtime => "inference_time_s",
            Self::Cached => "cached_prompt_tokens",
            Self::Cost => "cost_usd",
        }
    }
    fn title(self) -> &'static str {
        match self {
            Self::Tokens => "Tokens",
            Self::Requests => "Requests",
            Self::Runtime => "Inference time",
            Self::Cached => "Cached prompt tokens",
            Self::Cost => "Attributed API cost",
        }
    }
    fn format(self, x: f64) -> String {
        match self {
            Self::Tokens | Self::Cached => compact(x),
            Self::Requests => format!("{x:.0}"),
            Self::Runtime => duration(x),
            Self::Cost => money(x),
        }
    }
}

#[derive(Default, Clone, Copy)]
struct Selection {
    measure: Measure,
    hourly: bool,
}

fn rows(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}

fn key(v: &Value) -> Cow<'_, str> {
    let key = field(&v["key"], "");
    if key.is_empty() {
        Cow::Owned(format!(
            "{}:{}",
            field(&v["provider"], "unknown"),
            field(&v["model"], "")
        ))
    } else {
        Cow::Borrowed(key)
    }
}

fn provider(v: &Value) -> String {
    let provider = field(&v["provider"], "Unknown");
    let runtime = field(&v["runtime_id"], "");
    if provider == "local" && !runtime.is_empty() {
        format!(
            "Local · {}",
            runtime.replace("openai_compatible", "OpenAI-compatible")
        )
    } else {
        field(&v["provider_name"], provider).to_owned()
    }
}

struct Series<'a> {
    leaders: Vec<&'a Value>,
    groups: HashMap<Cow<'a, str>, usize>,
    other: bool,
}

impl<'a> Series<'a> {
    fn new(usage: &'a Value) -> Self {
        let mut leaders: Vec<_> = rows(&usage["models"])
            .iter()
            .filter(|v| v.is_object())
            .collect();
        leaders.sort_by(|a, b| n(&b["tokens"]).total_cmp(&n(&a["tokens"])));
        let groups = leaders
            .iter()
            .enumerate()
            .map(|(i, &row)| (key(row), i.min(5)))
            .collect();
        let other = leaders.len() > 5;
        leaders.truncate(5);
        Self {
            leaders,
            groups,
            other,
        }
    }

    fn label(&self, i: usize) -> (&str, String) {
        self.leaders.get(i).map_or_else(
            || ("Other", "Mixed".into()),
            |v| (field(&v["model"], "Unknown model"), provider(v)),
        )
    }

    fn values(&self, day: &Value, measure: Measure) -> [f64; 6] {
        let mut sums = [0.; 6];
        for entry in rows(&day["models"]) {
            if let Some(&index) = self.groups.get(&key(entry)) {
                sums[index] += n(&entry[measure.field()]);
            }
        }
        sums
    }
}

fn duration(seconds: f64) -> String {
    if seconds >= 3600. {
        format!("{:.1}h", seconds / 3600.)
    } else if seconds >= 60. {
        format!("{:.0}m", seconds / 60.)
    } else if seconds > 0. && seconds < 1. {
        format!("{:.0}ms", seconds * 1000.)
    } else {
        format!("{seconds:.0}s")
    }
}

fn latency(v: &Value) -> String {
    let x = n(v);
    if x <= 0. {
        DASH.into()
    } else if x >= 10000. {
        format!("{:.0}s", x / 1000.)
    } else if x >= 1000. {
        format!("{:.1}s", x / 1000.)
    } else {
        format!("{x:.0}ms")
    }
}

fn rate(v: &Value) -> String {
    let x = n(v);
    if x <= 0. {
        DASH.into()
    } else if x >= 100. {
        format!("{x:.0} tok/s")
    } else {
        format!("{x:.1} tok/s")
    }
}

fn percent(x: f64) -> String {
    if x >= 99. {
        format!("{x:.1}%")
    } else {
        format!("{x:.0}%")
    }
}

fn delta(v: &Value) -> String {
    let Some(x) = v.as_f64().filter(|x| x.is_finite()) else {
        return "No prior baseline".into();
    };
    let sign = if x > 0. { "+" } else { "" };
    if x.abs() >= 10. {
        format!("{sign}{x:.0}%")
    } else {
        format!("{sign}{x:.1}%")
    }
}

fn success(total: &Value) -> String {
    let ok = n(&total["successful_requests"]);
    let decided = ok + n(&total["failed_requests"]);
    if decided == 0. {
        DASH.into()
    } else {
        percent(number(&total["success_rate"]).unwrap_or(100. * ok / decided))
    }
}

fn summary(ui: &mut Ui, usage: &Value) {
    let t = &usage["totals"];
    let week = &usage["week_over_week"]["change_pct"];
    let mut token = if n(&t["cached_prompt_tokens"]) > 0. {
        format!(
            "{} cached ({})",
            compact(n(&t["cached_prompt_tokens"])),
            percent(n(&t["cache_share"]) * 100.)
        )
    } else {
        "Input + output".into()
    };
    if n(&t["uncached_prompt_tokens"]) > 0. {
        token.push_str(&format!(
            " · {} uncached",
            compact(n(&t["uncached_prompt_tokens"]))
        ));
    }
    let mut calls = if success(t) == DASH {
        "Awaiting outcomes".into()
    } else {
        format!("{} success", success(t))
    };
    if n(&t["failed_requests"]) > 0. {
        calls.push_str(&format!(" · {} failed", count(&t["failed_requests"])));
    } else {
        calls.push_str(" · No failures");
    }
    if n(&t["exact_calls"]) + n(&t["estimated_calls"]) > 0. {
        calls.push_str(&format!(
            " · {} API",
            price(&t["cost_usd"], field(&t["cost_status"], ""))
        ));
    }
    for (key, detail) in [("tokens", &mut token), ("requests", &mut calls)] {
        if week[key].is_number() {
            detail.push_str(&format!(" · {} WoW", delta(&week[key])));
        }
    }
    let runtime = if n(&t["timed_calls"]) > 0. {
        Metric::new(
            "Inference time",
            duration(n(&t["inference_time_s"])),
            format!(
                "{} measured · {} average",
                count(&t["timed_calls"]),
                latency(&t["avg_latency_ms"])
            ),
        )
    } else {
        Metric::new("Inference time", DASH, "No measured runtime")
    };
    let local = n(&t["local_requests"]);
    let routed = local + n(&t["cloud_requests"]);
    let mut route = Metric::new("Route split", DASH, "Awaiting routed requests");
    if routed > 0. {
        let share = (local / routed * 100.).round();
        route.value = format!("{share:.0}% local · {:.0}% cloud", 100. - share);
        route.detail = format!(
            "{} local · {} cloud",
            count(&t["local_requests"]),
            count(&t["cloud_requests"])
        );
        route.split = Some((local / routed) as f32);
    }
    metrics(
        ui,
        &[
            Metric::new("Total tokens", compact(n(&t["tokens"])), token),
            Metric::new("Requests", count(&t["requests"]), calls),
            runtime,
            route,
        ],
    );
}

fn timing(t: &Value, kind: &str) -> (String, String) {
    let median = &t[format!("p50_{kind}_ms")];
    let (value, label) = if n(median) > 0. {
        (median, "P50")
    } else {
        (&t[format!("avg_{kind}_ms")], "Avg")
    };
    (
        latency(value),
        format!(
            "{label} · {} p95 · {} p99",
            latency(&t[format!("p95_{kind}_ms")]),
            latency(&t[format!("p99_{kind}_ms")])
        ),
    )
}

fn table(ui: &mut Ui, series: &Series<'_>, focus: Option<usize>) {
    if series.leaders.is_empty() {
        empty(
            ui,
            "Awaiting model traffic",
            "Performance rows appear after the first completed request.",
        );
        return;
    }
    ScrollArea::horizontal()
        .id_salt("performance")
        .min_scrolled_width(1.)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            let width = ui.available_width().max(940.);
            let table = ui
                .allocate_space(vec2(width, 26. + series.leaders.len() as f32 * 42.))
                .1;
            let p = ui.painter_at(table);
            let bounds = [0., 0.213, 0.346, 0.49, 0.634, 0.769, 1.];
            let cell = |row: Rect, i: usize| {
                Rect::from_min_max(
                    pos2(row.left() + width * bounds[i] + 5., row.top()),
                    pos2(row.left() + width * bounds[i + 1] - 6., row.bottom()),
                )
            };
            for (i, label) in [
                "Model",
                "Reliability",
                "Latency",
                "TTFT",
                "Throughput",
                "Token mix",
            ]
            .iter()
            .enumerate()
            {
                fit_font(
                    &p,
                    cell(Rect::from_min_size(table.min, vec2(width, 26.)), i),
                    label,
                    FontId::proportional(11.),
                    MUTED,
                );
            }
            for (i, &m) in series.leaders.iter().enumerate() {
                let r = Rect::from_min_size(
                    table.min + vec2(0., 26. + 42. * i as f32),
                    vec2(width, 42.),
                );
                let hovered = ui.rect_contains_pointer(r);
                if hovered || focus == Some(i) {
                    p.rect_filled(r, 0., RAISED);
                }
                p.hline(r.x_range(), r.top(), (1., EDGE));
                let (name, runtime) = series.label(i);
                let stats = [
                    (name.to_owned(), runtime),
                    (
                        success(m),
                        format!(
                            "{} ok · {} failed",
                            count(&m["successful_requests"]),
                            count(&m["failed_requests"])
                        ),
                    ),
                    (
                        latency(&m["avg_latency_ms"]),
                        format!(
                            "{} p95 · {} p99",
                            latency(&m["p95_latency_ms"]),
                            latency(&m["p99_latency_ms"])
                        ),
                    ),
                    (
                        latency(&m["avg_ttft_ms"]),
                        format!(
                            "{} p95 · {} p99",
                            latency(&m["p95_ttft_ms"]),
                            latency(&m["p99_ttft_ms"])
                        ),
                    ),
                    (
                        rate(&m["generation_tps"]),
                        format!("{} prefill", rate(&m["prefill_tps"])),
                    ),
                    (
                        format!(
                            "{} / {}",
                            compact(n(&m["avg_prompt_tokens"])),
                            compact(n(&m["avg_completion_tokens"]))
                        ),
                        format!(
                            "Prompt / output · {} p50 · {} p95",
                            compact(n(&m["p50_tokens"])),
                            compact(n(&m["p95_tokens"]))
                        ),
                    ),
                ];
                for (j, (primary, detail)) in stats.into_iter().enumerate() {
                    let slot = cell(r, j);
                    let top = Rect::from_min_size(slot.min + vec2(0., 5.), vec2(slot.width(), 20.));
                    fit_font(
                        &p,
                        top,
                        &primary,
                        semibold(12.),
                        if j == 0 { PALETTE[i] } else { PAPER },
                    );
                    fit_font(
                        &p,
                        top.translate(vec2(0., 16.)),
                        &detail,
                        FontId::proportional(10.5),
                        MUTED,
                    );
                    ui.interact(
                        slot,
                        ui.make_persistent_id(("model stat", i, j)),
                        Sense::hover(),
                    )
                    .on_hover_text(format!("{primary}\n{detail}"));
                }
            }
        });
}

fn performance(ui: &mut Ui, usage: &Value, series: &Series<'_>, focus: Option<usize>) {
    let t = &usage["totals"];
    section(
        ui,
        "OBSERVED REQUESTS",
        "Performance & reliability",
        &format!("{} leading models", series.leaders.len()),
    );
    let (response, latency_detail) = timing(t, "latency");
    let (first, ttft_detail) = timing(t, "ttft");
    metrics(
        ui,
        &[
            Metric::new(
                "Success rate",
                success(t),
                format!(
                    "{} successful · {} failed · {} cancelled",
                    count(&t["successful_requests"]),
                    count(&t["failed_requests"]),
                    count(&t["cancelled_requests"])
                ),
            ),
            Metric::new("Response latency", response, latency_detail),
            Metric::new("Time to first token", first, ttft_detail),
            Metric::new(
                "Tokens per request",
                compact(n(&t["avg_tokens"])),
                format!(
                    "{} prompt · {} output · {} p50 · {} p95",
                    compact(n(&t["avg_prompt_tokens"])),
                    compact(n(&t["avg_completion_tokens"])),
                    compact(n(&t["p50_tokens"])),
                    compact(n(&t["p95_tokens"]))
                ),
            ),
        ],
    );
    table(ui, series, focus);
}

pub(super) fn show(ui: &mut Ui, data: Option<&Value>, live: bool) {
    let id = ui.make_persistent_id("metric and usage chart");
    let mut selection = ui.data(|d| d.get_temp::<Selection>(id)).unwrap_or_default();
    let status = if live {
        "Live telemetry"
    } else if data.is_some() {
        "Last reported usage"
    } else {
        "Waiting for model usage"
    };
    header(
        ui,
        "Model usage",
        "Local and cloud activity · Last 30 days",
        status,
        if live { TEAL } else { MUTED },
    );
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 3.;
        for (name, measure) in [
            ("Tokens", Measure::Tokens),
            ("Requests", Measure::Requests),
            ("Inference time", Measure::Runtime),
            ("Cached", Measure::Cached),
            ("Cost", Measure::Cost),
        ] {
            if choice(ui, name, selection.measure == measure).clicked() {
                selection.measure = measure;
            }
        }
    });
    let Some(usage) = data else {
        panel(ui, |ui| {
            empty(
                ui,
                "Waiting for model usage",
                "Local and cloud activity will appear here when reported.",
            )
        });
        ui.data_mut(|d| d.insert_temp(id, selection));
        return;
    };
    summary(ui, usage);
    let series = Series::new(usage);
    let mut focus = None;
    panel(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            if choice(ui, "30 days", !selection.hourly).clicked() {
                selection.hourly = false;
            }
            if choice(ui, "Activity", selection.hourly).clicked() {
                selection.hourly = true;
            }
        });
        let measure = selection.measure;
        if selection.hourly {
            charts::activity(ui, usage, measure);
        } else {
            section(
                ui,
                "DAILY BREAKDOWN",
                &format!("{} per day", measure.title()),
                "",
            );
            focus = charts::timeline(ui, usage, &series, measure);
        }
    });
    panel(ui, |ui| performance(ui, usage, &series, focus));
    ui.data_mut(|d| d.insert_temp(id, selection));
}
