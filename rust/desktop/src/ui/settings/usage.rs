use super::*;
use std::time::Duration;

mod report;
#[cfg(test)]
mod tests;

const TIMEOUT: Duration = Duration::from_secs(20);
const TYPE: &str = "model:usage:summary";

pub(super) struct Panel {
    epoch: u64,
    session: String,
    pub(super) days: u8,
    pending: Option<(String, Instant)>,
    report: Option<report::Report>,
}

impl Panel {
    pub(super) fn open(deck: &Deck, now: Instant) -> Option<(Self, Value)> {
        if !Page::Usage.enabled(deck) || deck.active.is_empty() {
            return None;
        }
        let mut panel = Self {
            epoch: deck.epoch,
            session: deck.active.clone(),
            days: 1,
            pending: None,
            report: None,
        };
        let command = panel.request(1, now)?;
        Some((panel, command))
    }

    pub(super) fn current(&self, deck: &Deck) -> bool {
        Page::Usage.enabled(deck) && deck.active == self.session && deck.epoch == self.epoch
    }

    fn request(&mut self, days: u8, now: Instant) -> Option<Value> {
        if self.pending.is_some() || !matches!(days, 1 | 7 | 30) {
            return None;
        }
        self.days = days;
        self.report = None;
        let id = Uuid::new_v4().to_string();
        let command = json!({"type":TYPE,"session_id":self.session,"request_id":id,"days":days});
        self.pending = Some((id, now + TIMEOUT));
        Some(command)
    }

    fn expire(&mut self, now: Instant) {
        if self
            .pending
            .as_ref()
            .is_some_and(|(_, expires)| now >= *expires)
        {
            self.pending = None;
        }
    }

    fn take(&mut self, value: &Value) -> bool {
        if self
            .pending
            .as_ref()
            .is_none_or(|(id, _)| value["request_id"] != *id)
        {
            return false;
        }
        self.pending = None;
        true
    }

    pub(super) fn failed(&mut self, value: &Value) -> bool {
        self.take(value)
    }

    pub(super) fn receive(&mut self, value: &Value, now: Instant) {
        self.expire(now);
        if self.take(value)
            && value["type"] == TYPE
            && value["session_id"] == self.session
            && value["days"] == self.days
            && value["ok"] == true
            && value.get("error").is_none()
        {
            self.report = report::Report::parse(&value["result"], self.days);
        }
    }

    pub(super) fn draw(&mut self, ui: &mut Ui, now: Instant) -> Option<Value> {
        self.expire(now);
        let mut read = None;
        ui.add_enabled_ui(self.pending.is_none(), |ui| {
            ui.horizontal_wrapped(|ui| {
                for (days, label) in [(1, "Today"), (7, "7 days"), (30, "30 days")] {
                    if ui.selectable_label(self.days == days, label).clicked() && self.days != days
                    {
                        read = Some(days);
                    }
                }
                if ui.button("Refresh").clicked() {
                    read = Some(self.days);
                }
            });
        });
        if let Some(days) = read {
            return self.request(days, now);
        }
        ui.add_space(6.);
        if let Some((_, expires)) = self.pending.as_ref() {
            ui.weak("Reading usage from this profile…");
            ui.ctx()
                .request_repaint_after(expires.saturating_duration_since(now));
        } else if let Some(report) = &self.report {
            report.draw(ui);
        } else {
            ui.label("Usage is unavailable. Choose Refresh to check this profile again.");
        }
        None
    }
}
