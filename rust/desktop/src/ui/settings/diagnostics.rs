use super::*;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Level {
    Ok,
    Info,
    Warning,
    Critical,
}

impl Level {
    fn parse(value: &Value) -> Option<Self> {
        Some(match value.as_str()? {
            "ok" => Self::Ok,
            "info" => Self::Info,
            "warn" => Self::Warning,
            "critical" => Self::Critical,
            _ => return None,
        })
    }

    fn label(self) -> RichText {
        let (name, color) = match self {
            Self::Ok => ("OK", GREEN),
            Self::Info => ("Info", MUTED),
            Self::Warning => ("Warning", Color32::from_rgb(220, 184, 123)),
            Self::Critical => ("Critical", Color32::LIGHT_RED),
        };
        RichText::new(name).size(12.).color(color)
    }
}

struct Finding {
    level: Level,
    title: String,
    detail: String,
    fix: String,
}

enum Report {
    Idle,
    Waiting { request: String, until: Instant },
    Ready(Vec<Finding>),
    Failed,
}

fn line(field: &Value, limit: usize, optional: bool) -> Option<String> {
    let text = field.as_str()?;
    if text.len() > limit || (!optional && text.is_empty()) || text.trim() != text
        || text.chars().any(|c| {
            c.is_control() || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
    {
        return None;
    }
    Some(text.to_owned())
}

impl Report {
    fn parse(value: &Value, runtime: bool) -> Option<Self> {
        let heading = if runtime {
            if value["type"] != "inference:doctor" || value["runtime_id"] != "" {
                return None;
            }
            "check"
        } else {
            if value["type"] != "doctor:result" {
                return None;
            }
            "title"
        };
        if value.get("error").is_some() || value.get("ok").is_some_and(|ok| ok != true) {
            return None;
        }
        let summary = Level::parse(&value["summary"])?;
        let items = value["findings"]
            .as_array()
            .filter(|rows| (1..=256).contains(&rows.len()))?;
        let mut findings = Vec::with_capacity(items.len());
        for item in items {
            findings.push(Finding {
                level: Level::parse(&item["level"])?,
                title: line(&item[heading], 256, false)?,
                detail: line(&item["detail"], 512, false)?,
                fix: line(&item["fix"], 512, true)?,
            });
        }
        (findings.iter().map(|row| row.level).max() == Some(summary))
            .then_some(Self::Ready(findings))
    }

    fn matches(&self, value: &Value) -> bool {
        matches!(self, Self::Waiting { request, .. } if value["request_id"] == *request)
    }

    fn draw(&self, ui: &mut Ui, heading: &str) {
        if matches!(self, Self::Idle) {
            return;
        }
        ui.add_space(12.);
        ui.strong(heading);
        ui.separator();
        match self {
            Self::Idle => (),
            Self::Failed => {
                ui.label("Report unavailable. Run checks again to refresh it.");
            }
            Self::Waiting { until, .. } => {
                ui.weak("Reading settings…");
                ui.ctx()
                    .request_repaint_after(until.saturating_duration_since(Instant::now()));
            }
            Self::Ready(rows) => {
                for row in rows {
                    ui.add_space(4.);
                    ui.horizontal_wrapped(|ui| {
                        ui.label(row.level.label());
                        ui.label(RichText::new(&row.title).strong());
                    });
                    ui.add(Label::new(&row.detail).wrap().selectable(true));
                    if !row.fix.is_empty() {
                        ui.add(
                            Label::new(RichText::new(&row.fix).color(MUTED))
                                .wrap()
                                .selectable(true),
                        );
                    }
                    ui.add_space(3.);
                }
            }
        }
    }
}

pub(super) struct Panel {
    epoch: u64,
    profile: Report,
    runtime: Report,
}

#[cfg(feature = "smoke")]
impl Settings {
    pub(crate) fn diagnostics_complete(&self) -> bool {
        self.diagnostics.as_ref().is_some_and(|panel| {
            matches!(panel.profile, Report::Ready(_)) && matches!(panel.runtime, Report::Ready(_))
        })
    }
}

impl Panel {
    pub(super) fn new(epoch: u64) -> Self {
        Self {
            epoch,
            profile: Report::Idle,
            runtime: Report::Idle,
        }
    }

    fn waiting(&self) -> bool {
        matches!(self.profile, Report::Waiting { .. })
            || matches!(self.runtime, Report::Waiting { .. })
    }

    fn run(&mut self, epoch: u64, now: Instant) -> Option<[Value; 2]> {
        if self.waiting() || epoch == 0 || epoch != self.epoch {
            return None;
        }
        let until = now + Duration::from_secs(15);
        let profile = Uuid::new_v4().to_string();
        let runtime = Uuid::new_v4().to_string();
        self.profile = Report::Waiting {
            request: profile.clone(),
            until,
        };
        self.runtime = Report::Waiting {
            request: runtime.clone(),
            until,
        };
        Some([
            json!({"type":"doctor:run","request_id":profile}),
            json!({"type":"inference:doctor","runtime_id":"","findings_only":true,"request_id":runtime}),
        ])
    }

    fn expire(&mut self, now: Instant) {
        for report in [&mut self.profile, &mut self.runtime] {
            if matches!(report, Report::Waiting { until, .. } if now >= *until) {
                *report = Report::Failed;
            }
        }
    }

    pub(super) fn receive(&mut self, value: &Value, now: Instant) {
        self.expire(now);
        if self.profile.matches(value) {
            self.profile = Report::parse(value, false).unwrap_or(Report::Failed);
        } else if self.runtime.matches(value) {
            self.runtime = Report::parse(value, true).unwrap_or(Report::Failed);
        }
    }

    pub(super) fn failed(&mut self, value: &Value) -> bool {
        for report in [&mut self.profile, &mut self.runtime] {
            if report.matches(value) {
                *report = Report::Failed;
                return true;
            }
        }
        false
    }

    pub(super) fn draw(
        &mut self,
        ui: &mut Ui,
        epoch: u64,
        manager: &mut sidebar::Manager,
    ) -> Option<[Value; 2]> {
        let now = Instant::now();
        if epoch != self.epoch || epoch == 0 {
            *self = Self::new(epoch);
        }
        self.expire(now);
        ui.strong("Diagnostics");
        ui.label("Review this profile and its model settings. Checks run locally without starting services, contacting providers or changing settings.");
        ui.add_space(6.);
        let run = ui.add_enabled(
            epoch > 0 && !self.waiting(),
            Button::new("Run checks").corner_radius(2),
        );
        manager.watch("Run checks", &run);
        let commands = if run.clicked() {
            self.run(epoch, now)
        } else {
            None
        };
        self.profile.draw(ui, "Profile");
        self.runtime.draw(ui, "Model runtime");
        commands
    }
}

#[cfg(test)]
mod tests;
