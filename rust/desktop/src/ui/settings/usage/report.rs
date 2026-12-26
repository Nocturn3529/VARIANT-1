use super::*;
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Price {
    Exact,
    Estimated,
    Partial,
    Unavailable,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Totals {
    requests: u64,
    successful_requests: u64,
    failed_requests: u64,
    cancelled_requests: u64,
    local_requests: u64,
    cloud_requests: u64,
    tokens: u64,
    cost_status: Price,
    cost_usd: Option<f64>,
}

impl Totals {
    fn valid(&self) -> bool {
        self.local_requests.checked_add(self.cloud_requests) == Some(self.requests)
            && self
                .successful_requests
                .checked_add(self.failed_requests)
                .and_then(|n| n.checked_add(self.cancelled_requests))
                == Some(self.requests)
            && match self.cost_status {
                Price::Unavailable => self.cost_usd.is_none(),
                _ => self.cost_usd.is_some_and(|c| c.is_finite() && c >= 0.),
            }
    }

    fn cost(&self) -> String {
        let Some(usd) = self.cost_usd else {
            return "Unavailable".into();
        };
        let label = match self.cost_status {
            Price::Exact => "exact",
            Price::Estimated => "estimated",
            Price::Partial => "partial",
            Price::Unavailable => return "Unavailable".into(),
        };
        let amount = if usd == 0. {
            "0.00".into()
        } else if !(0.000001..1e12).contains(&usd) {
            format!("{usd:.5e}")
        } else {
            let display = format!("{usd:.6}");
            let decimals = display.trim_end_matches('0').len();
            display[..decimals.max(display.len() - 4)].to_owned()
        };
        format!("{amount} USD ({label})")
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Attempt {
    route: String,
    category: String,
    outcome: String,
    total_tokens: Option<u64>,
    images: u64,
}

impl Attempt {
    fn valid(&self) -> bool {
        matches!(self.route.as_str(), "local" | "cloud")
            && matches!(self.category.as_str(), "agent" | "compaction")
            && matches!(
                self.outcome.as_str(),
                "pending" | "succeeded" | "failed" | "cancelled"
            )
    }

    fn tokens(&self) -> String {
        self.total_tokens
            .map_or_else(|| "—".into(), |n| n.to_string())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Report {
    schema: String,
    start: String,
    end: String,
    totals: Totals,
    ledger_available: bool,
    ledger_failures: u64,
    aggregate_incomplete: bool,
    recent: Vec<Attempt>,
}

fn day(date: &str) -> Option<u32> {
    if date.len() != 10
        || !date.bytes().enumerate().all(|(i, c)| match i {
            4 | 7 => c == b'-',
            _ => c.is_ascii_digit(),
        })
    {
        return None;
    }
    let year: u32 = date[..4].parse().ok()?;
    let month = date[5..7].parse::<usize>().ok()?.checked_sub(1)?;
    let day: u32 = date[8..].parse().ok()?;
    let leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let lengths = [
        31,
        28 + u32::from(leap),
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    if !(1..=*lengths.get(month)?).contains(&day) {
        return None;
    }
    let y = year.checked_sub(1)?;
    Some(y * 365 + y / 4 - y / 100 + y / 400 + lengths[..month].iter().sum::<u32>() + day)
}

impl Report {
    pub(super) fn parse(value: &Value, days: u8) -> Option<Self> {
        let rows = value["recent"].as_array()?;
        if value["totals"].get("cost_usd").is_none()
            || rows.len() > 32
            || rows.iter().any(|r| r.get("total_tokens").is_none())
        {
            return None;
        }
        let report = Self::deserialize(value).ok()?;
        if report.schema != "variant1.usage-summary.v1"
            || day(&report.start)? + u32::from(days) != day(&report.end)? + 1
            || !report.totals.valid()
            || !report.recent.iter().all(Attempt::valid)
        {
            return None;
        }
        Some(report)
    }

    pub(super) fn draw(&self, ui: &mut Ui) {
        ui.horizontal_wrapped(|ui| {
            forms::subheading(ui, "Profile totals");
            if self.start == self.end {
                ui.weak(format!("{} UTC", self.end));
            } else {
                ui.weak(format!("{} to {} UTC", self.start, self.end));
            }
        });
        if self.aggregate_incomplete {
            ui.label("Some totals were not confirmed since launch. Usage may be missing.");
        }
        if !self.ledger_available {
            ui.label("The request ledger is unavailable. Only recorded totals are shown.");
        }
        if self.ledger_failures > 0 {
            ui.label(format!(
                "Profile ledger failures since launch (all dates)  {}",
                self.ledger_failures
            ));
        }
        let t = &self.totals;
        ui.add_space(4.);
        let metrics = [
            ("Requests", t.requests.to_string()),
            ("Succeeded", t.successful_requests.to_string()),
            ("Failed", t.failed_requests.to_string()),
            ("Cancelled", t.cancelled_requests.to_string()),
            ("Local", t.local_requests.to_string()),
            ("Cloud", t.cloud_requests.to_string()),
            ("Known tokens", t.tokens.to_string()),
            ("Cost", t.cost()),
        ];
        forms::inset(ui, |ui| {
            let count = if ui.available_width() >= 520. { 4 } else { 2 };
            for (index, row) in metrics.chunks(count).enumerate() {
                if index != 0 {
                    ui.separator();
                }
                ui.columns(count, |columns| {
                    for (column, (label, value)) in columns.iter_mut().zip(row) {
                        column.spacing_mut().item_spacing.y = 3.;
                        column.label(RichText::new(*label).size(12.).color(MUTED));
                        let size = if value.len() > 10 { 12. } else { 16. };
                        column.add(
                            Label::new(RichText::new(value).monospace().size(size).color(PAPER))
                                .wrap()
                                .selectable(true),
                        );
                    }
                });
            }
        });
        if matches!(t.cost_status, Price::Partial) {
            ui.weak("Some requests have no price. The amount includes known costs only.");
        }
        ui.add_space(4.);
        forms::subheading(ui, "Recent requests in this chat");
        ui.weak("Newest first, from the last 32 requests across all chats since launch. The selected date range applies only to profile totals.");
        if self.recent.is_empty() {
            ui.label("No requests from this chat in the recent list.");
            return;
        }
        ui.add_space(4.);
        if self.recent.iter().any(|r| r.total_tokens.is_none()) {
            ui.weak("A dash means the token count was not reported.");
        }
        if ui.available_width() >= 450.
            && self
                .recent
                .iter()
                .all(|r| r.images < 1_000_000 && r.total_tokens.unwrap_or(0) < 1_000_000_000)
        {
            Grid::new("usage-requests")
                .striped(true)
                .spacing(vec2(12., 4.))
                .show(ui, |ui| {
                    for name in ["Route", "Category", "Outcome", "Tokens", "Images"] {
                        ui.weak(name);
                    }
                    ui.end_row();
                    for r in &self.recent {
                        ui.label(&r.route);
                        ui.label(&r.category);
                        ui.label(&r.outcome);
                        ui.monospace(r.tokens());
                        ui.monospace(r.images.to_string());
                        ui.end_row();
                    }
                });
        } else {
            for r in &self.recent {
                ui.horizontal_wrapped(|ui| {
                    ui.label(&r.route);
                    ui.label(&r.category);
                    ui.strong(&r.outcome);
                });
                ui.monospace(format!("Tokens {}    Images {}", r.tokens(), r.images));
                ui.separator();
            }
        }
    }
}
