use super::*;
use serde::Deserialize;

pub(super) const TYPE: &str = "performance:summary";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct System {
    logical_cpus: Option<u64>,
    cpu_percent: Option<f64>,
    total_bytes: Option<u64>,
    available_bytes: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Local {
    window_s: u64,
    limit: u64,
    active: u64,
    completed: u64,
    failed: u64,
    cancelled: u64,
    output_tokens: u64,
    avg_decode_tps: Option<f64>,
    avg_first_token_ms: Option<f64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Report {
    schema: String,
    system: System,
    local: Local,
}

fn memory(bytes: u64) -> String {
    let mib = bytes as f64 / (1024. * 1024.);
    if mib >= 1024. {
        format!("{:.1} GiB", mib / 1024.)
    } else if mib >= 1. {
        format!("{mib:.1} MiB")
    } else {
        format!("{bytes} B")
    }
}

fn rate(n: f64) -> String {
    if !(0.01..1e7).contains(&n) {
        format!("{n:.2e}")
    } else {
        format!("{n:.2}")
            .trim_end_matches('0')
            .trim_end_matches('.')
            .into()
    }
}

impl Report {
    pub(super) fn parse(raw: &Value) -> Option<Self> {
        if raw["system"].as_object()?.len() != 4 || raw["local"].as_object()?.len() != 9 {
            return None;
        }
        let report: Self = serde_json::from_value(raw.clone()).ok()?;
        let s = &report.system;
        let l = &report.local;
        let finished = l
            .completed
            .checked_add(l.failed)?
            .checked_add(l.cancelled)?;
        if report.schema != "variant1.performance-summary.v1"
            || s.logical_cpus == Some(0)
            || s.cpu_percent
                .is_some_and(|n| s.logical_cpus.is_none() || !(0.0..=100.).contains(&n))
            || s.total_bytes == Some(0)
            || s.available_bytes
                .is_some_and(|n| s.total_bytes.is_none_or(|total| n > total))
            || l.window_s != 300
            || l.limit != 512
            || finished > l.limit
            || l.completed == 0
                && (l.output_tokens != 0
                    || l.avg_decode_tps.is_some()
                    || l.avg_first_token_ms.is_some())
            || [l.avg_decode_tps, l.avg_first_token_ms]
                .into_iter()
                .flatten()
                .any(|n| !n.is_finite() || n <= 0.)
        {
            return None;
        }
        Some(report)
    }

    fn draw(&self, ui: &mut Ui) {
        forms::subheading(ui, "This computer");
        let s = &self.system;
        forms::inset(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.monospace(s.cpu_percent.map_or_else(
                    || "CPU usage unavailable".into(),
                    |n| format!("{}% CPU", rate(n)),
                ));
                if let Some(count) = s.logical_cpus {
                    ui.weak(format!("Logical CPUs  {count}"));
                }
            });
            ui.monospace(match (s.total_bytes, s.available_bytes) {
                (Some(total), Some(free)) => {
                    format!("Memory  {} available of {}", memory(free), memory(total))
                }
                (Some(total), None) => {
                    format!("Memory  {} total · availability unknown", memory(total))
                }
                _ => "Memory unavailable".into(),
            });
        });
        ui.weak("CPU and memory cover the whole system. Refresh for a new reading.");
        ui.add_space(6.);
        forms::subheading(ui, "Local inference  ·  Last 5 minutes");
        let l = &self.local;
        forms::inset(ui, |ui| {
            ui.monospace(format!("{} active now", l.active));
            ui.monospace(format!(
                "{} completed  ·  {} failed  ·  {} cancelled",
                l.completed, l.failed, l.cancelled
            ));
            if l.completed > 0 {
                ui.add_space(4.);
                ui.monospace(format!("Output tokens  {}", l.output_tokens));
                for (label, value, unit) in [
                    ("Average decode speed", l.avg_decode_tps, "tokens/s"),
                    ("Average time to first token", l.avg_first_token_ms, "ms"),
                ] {
                    let measured = value.map_or_else(
                        || "unavailable".to_owned(),
                        |v| format!("{} {unit}", rate(v)),
                    );
                    ui.monospace(format!("{label}  {measured}"));
                }
            }
        });
        ui.weak("Up to 512 finished llama.cpp requests across chats since this host started. Tokens and timings cover successful requests only.");
    }
}

impl Panel {
    pub(super) fn check_performance(&mut self, now: Instant) -> Option<Value> {
        if !self.performance_enabled || self.pending.is_some() {
            return None;
        }
        let id = Uuid::new_v4().to_string();
        let command = json!({"type":TYPE,"request_id":id,"session_id":self.session});
        self.pending = Some((id, now + TIMEOUT));
        self.show_performance = true;
        self.performance = None;
        Some(command)
    }
    fn leave_performance(&mut self) {
        self.show_performance = false;
        self.pending = None;
        self.performance = None;
    }
    pub(super) fn draw_performance(&mut self, ui: &mut Ui, now: Instant) -> Option<Value> {
        let mut back = false;
        let mut refresh = false;
        ui.horizontal_wrapped(|ui| {
            back = ui.button("Back to usage").clicked();
            refresh = ui
                .add_enabled(self.pending.is_none(), Button::new("Refresh"))
                .clicked();
        });
        if back {
            self.leave_performance();
            return None;
        }
        if refresh {
            return self.check_performance(now);
        }
        ui.add_space(6.);
        if let Some((_, until)) = &self.pending {
            ui.weak("Reading performance…");
            ui.ctx()
                .request_repaint_after(until.saturating_duration_since(now));
        } else if let Some(report) = &self.performance {
            report.draw(ui);
        } else {
            ui.label("Performance is unavailable. Choose Refresh to check again.");
        }
        None
    }
}

#[cfg(test)]
mod tests;
