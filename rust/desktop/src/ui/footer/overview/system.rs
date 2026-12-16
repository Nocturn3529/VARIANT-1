use super::*;
use std::collections::{BTreeMap, VecDeque};

mod chart;
const SLOTS: usize = 60;
const DASH: &str = "—";
const BLUE: Color32 = Color32::from_rgb(110, 168, 254);
const VIOLET: Color32 = Color32::from_rgb(180, 156, 242);
const AMBER: Color32 = Color32::from_rgb(242, 179, 111);
const TEAL: Color32 = Color32::from_rgb(79, 209, 191);
const ROSE: Color32 = Color32::from_rgb(242, 143, 174);

#[derive(Clone, Copy, Default)]
struct Reading {
    total: Option<f64>,
    app: Option<f64>,
}

impl Reading {
    fn percent(row: &Value) -> Self {
        let total = num(&row["utilization_pct"]).map(|v| v.min(100.));
        let app = total
            .zip(num(&row["variant1_utilization_pct"]))
            .map(|(t, a)| a.min(t));
        Self { total, app }
    }
}

#[derive(Default)]
struct Series {
    points: VecDeque<(u64, Reading)>,
}

impl Series {
    fn push(&mut self, second: u64, reading: Reading) {
        self.points
            .retain(|(at, _)| *at < second && second - *at < SLOTS as u64);
        self.points.push_back((second, reading));
    }

    fn samples(&self, now: u64) -> [Reading; SLOTS] {
        let mut points = [Reading::default(); SLOTS];
        for (at, pair) in &self.points {
            if let Some(i) = now.checked_sub(*at).filter(|&i| i < SLOTS as u64) {
                points[SLOTS - 1 - i as usize] = *pair;
            }
        }
        points
    }
}

#[derive(Default)]
pub(super) struct History {
    start: Option<Instant>,
    cpu: Series,
    ram: Series,
    disk: Series,
    #[cfg(target_os = "macos")]
    rates: Series,
    #[cfg(target_os = "macos")]
    latest_disk: Option<(Instant, mac::Disk)>,
    gpu: BTreeMap<u64, Series>,
    latest: Value,
}

struct Card<'a> {
    name: String,
    hardware: String,
    color: Color32,
    metrics: [(&'static str, String); 4],
    series: &'a Series,
    axis: String,
    rate: bool,
    available: bool,
}

fn num(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .filter(|v| v.is_finite() && (0.0..=1e18).contains(v))
}
fn value(v: Option<f64>, format: impl FnOnce(f64) -> String) -> String {
    v.map_or_else(|| DASH.to_owned(), format)
}
fn pct(n: f64) -> String {
    if n > 0. && n < 10. {
        format!("{n:.1}%")
    } else {
        format!("{:.0}%", n.min(100.))
    }
}
fn gb(n: f64) -> String {
    if n < 1024. {
        format!("{n:.1} MB")
    } else {
        format!("{:.1} GB", n / 1024.)
    }
}
fn speed(n: f64) -> String {
    if n >= 1073741824. {
        format!("{:.2} GB/s", n / 1073741824.)
    } else if n >= 1048576. {
        format!("{:.1} MB/s", n / 1048576.)
    } else if n >= 1024. {
        format!("{:.1} KB/s", n / 1024.)
    } else {
        format!("{n:.0} B/s")
    }
}
fn title(row: &Value, default: &str) -> String {
    row["name"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(default)
        .chars()
        .filter(|c| !c.is_control())
        .take(92)
        .collect()
}
fn temperature(row: &Value) -> String {
    value(num(&row["temperature_c"]), |v| format!("{v:.0} °C"))
}
fn power(row: &Value) -> String {
    value(num(&row["power_draw_w"]), |v| format!("{v:.1} W"))
}
fn gpu_rows(frame: &Value) -> impl Iterator<Item = (u64, &Value)> {
    frame["gpus"]
        .as_array()
        .into_iter()
        .flatten()
        .take(16)
        .enumerate()
        .filter(|(_, v)| v.is_object())
        .map(|(i, row)| (row["index"].as_u64().unwrap_or(i as u64), row))
        .filter(|(i, _)| *i < 256)
}

impl History {
    pub(super) fn record(&mut self, now: Instant, frame: &Value) {
        let second = now
            .saturating_duration_since(*self.start.get_or_insert(now))
            .as_secs();
        for (stream, name) in [
            (&mut self.cpu, "cpu"),
            (&mut self.ram, "memory"),
            (&mut self.disk, "disk"),
        ] {
            stream.push(second, Reading::percent(&frame[name]));
        }
        self.gpu.retain(|_, s| {
            s.points
                .back()
                .is_some_and(|(at, _)| second.saturating_sub(*at) < 60)
        });
        for (id, row) in gpu_rows(frame) {
            if self.gpu.len() < 16 || self.gpu.contains_key(&id) {
                self.gpu
                    .entry(id)
                    .or_default()
                    .push(second, Reading::percent(row));
            }
        }
        let keys = [
            "cpu",
            "memory",
            "disk",
            "gpus",
            "ram_total_mb",
            "ram_available_mb",
            "variant1_rss_mb",
        ];
        self.latest = keys
            .into_iter()
            .filter_map(|k| frame.get(k).map(|v| (k.to_owned(), v.clone())))
            .collect();
    }

    #[cfg(target_os = "macos")]
    pub(super) fn disk(&mut self, at: Instant, reading: Option<mac::Disk>) {
        let second = at
            .saturating_duration_since(*self.start.get_or_insert(at))
            .as_secs();
        self.latest_disk = reading.map(|d| (at, d));
        self.rates.push(
            second,
            reading.map_or_else(Reading::default, |r| Reading {
                total: Some(r.read_bytes_per_second + r.write_bytes_per_second),
                app: Some(r.write_bytes_per_second),
            }),
        );
    }

    fn processor(&self) -> Card<'_> {
        let cpu = &self.latest["cpu"];
        let device = title(cpu, "Processor");
        let hardware = match cpu["logical_processors"].as_u64().filter(|n| *n > 0) {
            Some(n) => format!("{device} · {n} logical"),
            None => device,
        };
        Card {
            name: "CPU".into(),
            hardware,
            color: BLUE,
            metrics: [
                ("Utilization", value(num(&cpu["utilization_pct"]), pct)),
                (
                    "Speed",
                    value(num(&cpu["speed_mhz"]), |v| format!("{:.2} GHz", v / 1000.)),
                ),
                ("Temperature", temperature(cpu)),
                ("Power", power(cpu)),
            ],
            axis: "100%".into(),
            series: &self.cpu,
            rate: false,
            available: cpu.is_object(),
        }
    }

    fn memory(&self) -> Card<'_> {
        let memory = &self.latest["memory"];
        let total = num(&memory["total_mb"])
            .or_else(|| num(&self.latest["ram_total_mb"]))
            .filter(|n| *n > 0.);
        let hardware =
            total.map_or_else(|| "System memory".into(), |v| format!("{} usable", gb(v)));
        Card {
            name: "Memory".into(),
            hardware,
            color: VIOLET,
            metrics: [
                ("In use", value(num(&memory["used_mb"]), gb)),
                (
                    "Available",
                    value(
                        num(&memory["available_mb"])
                            .or_else(|| num(&self.latest["ram_available_mb"])),
                        gb,
                    ),
                ),
                (
                    "VARIANT-1",
                    value(
                        num(&memory["variant1_used_mb"])
                            .or_else(|| num(&self.latest["variant1_rss_mb"])),
                        gb,
                    ),
                ),
                ("Total", value(total, gb)),
            ],
            axis: value(total, gb),
            series: &self.ram,
            rate: false,
            available: total.is_some(),
        }
    }

    fn drive(&self, _now: Instant) -> Card<'_> {
        let disk = &self.latest["disk"];
        #[cfg(target_os = "macos")]
        if num(&disk["utilization_pct"]).is_none() && num(&disk["read_bytes_per_second"]).is_none()
        {
            let fresh = self
                .latest_disk
                .filter(|(at, _)| _now.saturating_duration_since(*at) < Duration::from_secs(4))
                .map(|(_, d)| d);
            let seconds = _now
                .saturating_duration_since(self.start.unwrap_or(_now))
                .as_secs();
            let peak = self
                .rates
                .samples(seconds)
                .iter()
                .filter_map(|p| p.total)
                .reduce(f64::max);
            return Card {
                name: "Disk".into(),
                hardware: "System storage · Disk I/O".into(),
                color: AMBER,
                metrics: [
                    (
                        "Throughput",
                        value(
                            fresh.map(|d| d.read_bytes_per_second + d.write_bytes_per_second),
                            speed,
                        ),
                    ),
                    (
                        "Read speed",
                        value(fresh.map(|d| d.read_bytes_per_second), speed),
                    ),
                    (
                        "Write speed",
                        value(fresh.map(|d| d.write_bytes_per_second), speed),
                    ),
                    ("Peak · 60 s", value(peak, speed)),
                ],
                axis: String::new(),
                series: &self.rates,
                rate: true,
                available: fresh.is_some(),
            };
        }
        Card {
            name: title(disk, "Disk"),
            hardware: "System storage · Disk I/O".into(),
            color: AMBER,
            metrics: [
                ("Active time", value(num(&disk["utilization_pct"]), pct)),
                (
                    "Read speed",
                    value(num(&disk["read_bytes_per_second"]), speed),
                ),
                (
                    "Write speed",
                    value(num(&disk["write_bytes_per_second"]), speed),
                ),
                (
                    "Response",
                    value(num(&disk["response_time_ms"]), |v| format!("{v:.2} ms")),
                ),
            ],
            axis: "100%".into(),
            series: &self.disk,
            rate: false,
            available: disk.is_object(),
        }
    }

    fn graphics<'a>(&self, id: u64, series: &'a Series, index: usize) -> Card<'a> {
        let found = gpu_rows(&self.latest).find(|(i, _)| *i == id);
        let row = found.map_or(&Value::Null, |(_, r)| r);
        let vram = match (num(&row["vram_used_mb"]), num(&row["vram_total_mb"])) {
            (Some(n), Some(t)) if t > 0. => format!("{:.1} / {}", n / 1024., gb(t)),
            _ => DASH.into(),
        };
        Card {
            name: if id == 0 && found.is_none() {
                "GPU".into()
            } else {
                format!("GPU {id}")
            },
            hardware: title(row, "GPU telemetry unavailable"),
            color: [TEAL, ROSE, BLUE, VIOLET][index % 4],
            metrics: [
                ("Utilization", value(num(&row["utilization_pct"]), pct)),
                ("VRAM", vram),
                ("Temperature", temperature(row)),
                ("Power", power(row)),
            ],
            axis: "100%".into(),
            series,
            rate: false,
            available: found.is_some(),
        }
    }

    pub(super) fn show(&self, ui: &mut Ui, height: f32, live: bool, now: Instant) {
        let fallback = Series::default();
        let mut cards = vec![self.processor(), self.memory(), self.drive(now)];
        if self.gpu.is_empty() {
            cards.push(self.graphics(0, &fallback, 0));
        } else {
            for (i, (id, s)) in self.gpu.iter().enumerate() {
                cards.push(self.graphics(*id, s, i));
            }
        }
        let w = ui.available_width();
        let columns = if w < 650. { 1 } else { 2 };
        let rows = cards.len().div_ceil(columns);
        let width = (w - 6. * (columns - 1) as f32) / columns as f32;
        let h = ((height - 6.) * 0.5).max(if width < 395. { 205. } else { 198. });
        let (bounds, _) =
            ui.allocate_exact_size(vec2(w, (h + 6.) * rows as f32 - 6.), Sense::hover());
        let second = now
            .saturating_duration_since(self.start.unwrap_or(now))
            .as_secs();
        for (i, c) in cards.into_iter().enumerate() {
            let origin = bounds.min
                + vec2(
                    (i % columns) as f32 * (width + 6.),
                    (i / columns) as f32 * (h + 6.),
                );
            let rect = Rect::from_min_size(origin, vec2(width, h));
            if ui.is_rect_visible(rect) {
                c.draw(ui, rect, i, live, second);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn only_one_sample_per_second_with_real_gaps_and_bounded_history() {
        let mut series = Series::default();
        for i in 0..80 {
            if i == 70 {
                continue;
            }
            for n in [0., 2.] {
                series.push(
                    i,
                    Reading {
                        total: Some(i as f64 + n),
                        app: None,
                    },
                );
            }
        }
        let p = series.samples(79);
        assert_eq!(series.points.len(), 59);
        assert_eq!(p[0].total, Some(22.));
        assert_eq!(p[50].total, None);
        assert_eq!(p[59].total, Some(81.));
        assert!(series.samples(140).into_iter().all(|v| v.total.is_none()));
    }
    #[test]
    fn absent_values_stay_distinct_from_idle_measurements_and_gpu_ids_follow_devices() {
        let mut history = History::default();
        let now = Instant::now();
        history.record(now,&json!({"cpu":{"utilization_pct":0},"memory":{"used_mb":1024,"total_mb":2048,"utilization_pct":50,"variant1_utilization_pct":71},"gpus":[{"index":2,"name":"GPU B","utilization_pct":84},{"index":0,"utilization_pct":20}]}));
        assert_eq!(history.processor().metrics[0].1, "0%");
        assert_eq!(history.processor().metrics[2].1, DASH);
        assert_eq!(history.memory().metrics[0].1, "1.0 GB");
        assert_eq!(history.ram.samples(0)[59].app, Some(50.));
        history.record(
            now + Duration::from_secs(1),
            &json!({"gpus":[{"index":0,"utilization_pct":31}]}),
        );
        assert!(!history.graphics(2, &history.gpu[&2], 1).available);
        assert_eq!(history.gpu[&2].samples(1)[58].total, Some(84.));
        assert_eq!(history.gpu[&0].samples(1)[59].total, Some(31.));
    }
}
