use super::*;
use crate::deck::provider_recovery::Policy;
mod edit;
mod editor;
use crate::ui::local_models::rows as model_rows;
use edit::{Draft, Receipt};

const WAIT: Duration = Duration::from_secs(12);
const UNCERTAIN: &str =
    "The save is unconfirmed. Refresh to verify the profile before making another change.";
const UNAVAILABLE: &str =
    "Couldn’t verify provider recovery settings. Refresh to read the current profile.";
const EXPIRED: &str = "The editing window expired. Select Edit to read the latest settings.";

enum Operation {
    Get,
    Edit,
    Confirm(Receipt),
}
impl Operation {
    fn name(&self) -> &'static str {
        match self {
            Self::Get => "get",
            Self::Edit => "edit",
            Self::Confirm(_) => "confirm",
        }
    }
    fn failure(&self) -> &'static str {
        if matches!(self, Self::Confirm(_)) {
            UNCERTAIN
        } else {
            UNAVAILABLE
        }
    }
}

pub(super) struct Panel {
    epoch: u64,
    viewer: String,
    pending: Option<(String, Instant, Operation)>,
    policy: Option<Policy>,
    editable: bool,
    draft: Option<Box<Draft>>,
    note: &'static str,
}

impl Panel {
    pub(super) fn editing(&self) -> bool {
        self.draft.is_some()
    }

    pub(super) fn saving(&self) -> bool {
        matches!(self.pending, Some((_, _, Operation::Confirm(_))))
    }

    pub(super) fn open(deck: &Deck, now: Instant) -> (Self, Value) {
        let mut panel = Self {
            epoch: deck.epoch,
            viewer: deck.active.clone(),
            pending: None,
            policy: None,
            editable: deck.provider_recovery_edit && deck.recovery.native,
            draft: None,
            note: "",
        };
        let cmd = panel.request(now);
        (panel, cmd)
    }

    pub(super) fn current(&self, deck: &Deck) -> bool {
        self.epoch == deck.epoch
            && self.viewer == deck.active
            && deck.ready()
            && (!self.editable || deck.provider_recovery_edit && deck.recovery.native)
    }

    fn request(&mut self, now: Instant) -> Value {
        self.read(Operation::Get, now)
    }

    fn read(&mut self, operation: Operation, now: Instant) -> Value {
        let id = Uuid::new_v4().to_string();
        let cmd = json!({"type":format!("provider-recovery:{}",operation.name()), "request_id":id});
        self.pending = Some((id, now, operation));
        self.policy = None;
        self.draft = None;
        self.note = "";
        cmd
    }

    fn begin_edit(&mut self, now: Instant) -> Option<Value> {
        if !self.editable || self.policy.is_none() || self.pending.is_some() || self.draft.is_some()
        {
            return None;
        }
        Some(self.read(Operation::Edit, now))
    }

    fn confirm(&mut self, now: Instant) -> Option<Value> {
        if !self.editable || self.pending.is_some() {
            return None;
        }
        let id = Uuid::new_v4().to_string();
        let Some((cmd, receipt)) = self.draft.take()?.approve(&id, now) else {
            self.note = EXPIRED;
            return None;
        };
        self.pending = Some((id, now, Operation::Confirm(receipt)));
        self.policy = None;
        self.note = "";
        Some(cmd)
    }

    pub(super) fn failed(&mut self, value: &Value) -> bool {
        if let Some((id, _, operation)) = &self.pending
            && value["request_id"] == *id
        {
            self.note = operation.failure();
            self.pending = None;
            return true;
        }
        false
    }

    pub(super) fn receive(&mut self, value: &Value, now: Instant) {
        if value["type"] != "provider-recovery:result"
            || self
                .pending
                .as_ref()
                .is_none_or(|(id, _, _)| value["request_id"] != *id)
        {
            return;
        }
        let Some((_, started, operation)) = self.pending.take() else {
            return;
        };
        self.note = operation.failure();
        if now.saturating_duration_since(started) >= WAIT || value["operation"] != operation.name()
        {
            return;
        }
        if value["ok"] != true || value.get("error").is_some() {
            if value["ok"] == false
                && value.get("result").is_none()
                && matches!(operation, Operation::Confirm(_))
                && matches!(
                    value["error"]["code"].as_str(),
                    Some("revision_conflict" | "invalid_routing_setting")
                )
            {
                self.note = "Settings were not saved. Refresh to review the latest choices.";
            }
            return;
        }
        let result = &value["result"];
        match operation {
            Operation::Get => self.policy = Policy::parse(result),
            Operation::Edit if self.editable => {
                if let Some(draft) = Draft::read(result, started) {
                    self.draft = Some(Box::new(draft));
                    self.policy = Policy::parse(result);
                }
            }
            Operation::Confirm(receipt) if self.editable => {
                if let Some(policy) = receipt.verify(result) {
                    self.policy = Some(policy);
                    self.note = "Saved for this profile. You choose whether to retry a message or switch providers.";
                }
                return;
            }
            _ => return,
        }
        if self.policy.is_some() {
            self.note = "";
        }
    }

    pub(super) fn draw(
        &mut self,
        ui: &mut Ui,
        manager: &mut sidebar::Manager,
        now: Instant,
    ) -> Option<Value> {
        if let Some((_, started, operation)) = &self.pending {
            if now.duration_since(*started) >= WAIT {
                self.note = operation.failure();
                self.pending = None;
            } else {
                ui.ctx().request_repaint_after(Duration::from_millis(250));
            }
        }
        if self.draft.as_ref().is_some_and(|d| !d.current(now)) {
            self.draft = None;
            self.note = EXPIRED;
        }
        let mut command = None;
        model_rows::split(
            ui,
            160.,
            |ui| forms::section(ui, "Recovery policy"),
            |ui| {
                let button = ui.add_enabled(self.pending.is_none(), Button::new("Refresh"));
                manager.watch("Refresh recovery settings", &button);
                if button.clicked() {
                    command = Some(self.request(now));
                }
                if self.editable
                    && self.policy.is_some()
                    && self.draft.is_none()
                    && ui.button("Edit").clicked()
                {
                    command = self.begin_edit(now);
                }
            },
        );
        ui.separator();
        if !self.note.is_empty() {
            ui.label(self.note);
        }
        if let Some(draft) = self.draft.as_mut() {
            ui.ctx().request_repaint_after(Duration::from_secs(1));
            return match editor::draw(ui, draft) {
                editor::Action::Stay => None,
                editor::Action::Save => self.confirm(now),
                editor::Action::Discard => {
                    self.draft = None;
                    None
                }
            };
        }
        ui.weak("Saved settings for this profile. The desktop never retries a failed request or switches providers automatically.");
        if let Some(policy) = &self.policy {
            model_rows::inset(ui, |ui| {
                model_rows::status(
                    ui,
                    if policy.enabled {
                        "Manual suggestions enabled"
                    } else {
                        "Manual suggestions off"
                    },
                    policy.enabled,
                );
                model_rows::value(ui, "Attempts", &policy.attempts.to_string());
                model_rows::value(ui, "Maximum wait", &format!("{} s", policy.wait));
            });
            ui.add_space(8.);
            forms::section(ui, "Backup models");
            if policy.backups.is_empty() {
                ui.weak("No backup models saved.");
            }
            for (n, row) in policy.backups.iter().enumerate() {
                ui.separator();
                model_rows::meta(ui, format!("{:02}    {row}", n + 1));
            }
            if !policy.auxiliary.is_empty() {
                ui.add_space(10.);
                ui.separator();
                forms::section(ui, "Additional routes");
                ui.weak("These saved routes are inactive in the native desktop.");
                for (name, rows) in &policy.auxiliary {
                    ui.add_space(5.);
                    ui.label(*name);
                    for row in rows {
                        model_rows::meta(ui, row.as_str());
                    }
                }
            }
        } else if let Some((_, _, operation)) = &self.pending {
            ui.weak(if matches!(operation, Operation::Confirm(_)) {
                "Saving the reviewed settings…"
            } else {
                "Reading saved settings…"
            });
        }
        command
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::render;
    use super::*;

    fn deck() -> Deck {
        let mut deck = Deck::default();
        deck.online(12);
        deck.active = "viewer".into();
        deck.chats.entry("viewer".into()).or_default().loaded = true;
        deck.service_key_review = true;
        deck.web_search_choices = true;
        deck
    }

    fn result(cmd: &Value) -> Value {
        json!({"type":"provider-recovery:result","operation":"get","ok":true,"request_id":cmd["request_id"],
           "result":{"config":{"enabled":true,"max_attempts":3,"max_wait_seconds":60,"fallback_routes":[
            {"provider":"synthetic","mode":"cloud","model":"backup"}],"auxiliary_routes":{}},
           "revision":"1".repeat(64),"profiles":["internal_json","internal_prose","vision"],"capabilities":{
           "automatic_retry":false,"automatic_reroute":false,"manual_offers":true,"auxiliary_dispatch":false,"confirmation_required":true}}})
    }

    #[test]
    fn provider_recovery_refresh_is_manual_and_correlated_to_the_same_viewer() {
        let now = Instant::now();
        let mut d = deck();
        let (mut p, cmd) = Panel::open(&d, now);
        assert_eq!(
            cmd,
            json!({"type":"provider-recovery:get","request_id":cmd["request_id"]})
        );
        let recheck = p.request(now);
        assert_ne!(cmd, recheck);
        p.receive(&result(&cmd), now);
        assert!(p.pending.is_some() && p.policy.is_none());
        p.receive(&result(&recheck), now);
        assert!(p.pending.is_none() && p.policy.is_some());
        let (labels, out) = render(&Context::default(), None, 580., |ui| {
            p.draw(ui, &mut sidebar::Manager::default(), now)
        });
        assert!(
            out.is_none()
                && labels.contains_key("Refresh")
                && labels.contains_key("Manual suggestions enabled")
        );
        assert!(p.current(&d));
        d.active = "other".into();
        assert!(!p.current(&d));
        d.active = "viewer".into();
        d.online(13);
        assert!(!p.current(&d));
        let next = p.request(now);
        p.receive(&result(&next), now + WAIT);
        assert!(p.pending.is_none() && p.policy.is_none());
        let next = p.request(now);
        assert!(p.failed(&next));
        p.receive(&result(&next), now);
        assert!(p.policy.is_none());
    }

    #[test]
    fn provider_recovery_is_limited_to_native_main_window() {
        let d = deck();
        for owned in [true, false] {
            let (labels, cmd) = render(&Context::default(), None, 780., |ui| {
                ui.set_height(480.);
                navigation::sections(
                    ui,
                    Page::General,
                    owned,
                    &d,
                    &mut sidebar::Manager::default(),
                );
                None
            });
            assert!(cmd.is_none());
            assert_eq!(labels.contains_key("Provider recovery"), owned);
            if owned {
                assert!(labels["Desktop control"].y + 12. <= 480.);
            }
        }
    }
}
