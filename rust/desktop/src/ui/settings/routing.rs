use super::*;
use crate::deck::provider_recovery::Policy;

const WAIT: Duration = Duration::from_secs(12);

pub(super) struct Panel {
    epoch: u64,
    viewer: String,
    pending: Option<(String, Instant)>,
    policy: Option<Policy>,
}

impl Panel {
    pub(super) fn open(deck: &Deck, now: Instant) -> (Self, Value) {
        let mut panel = Self {
            epoch: deck.epoch,
            viewer: deck.active.clone(),
            pending: None,
            policy: None,
        };
        let cmd = panel.request(now);
        (panel, cmd)
    }

    pub(super) fn current(&self, deck: &Deck) -> bool {
        self.epoch == deck.epoch && self.viewer == deck.active && deck.ready()
    }

    fn request(&mut self, now: Instant) -> Value {
        let id = Uuid::new_v4().to_string();
        self.pending = Some((id.clone(), now));
        self.policy = None;
        json!({"type":"provider-recovery:get","request_id":id})
    }

    pub(super) fn failed(&mut self, value: &Value) -> bool {
        if self
            .pending
            .as_ref()
            .is_some_and(|(id, _)| value["request_id"] == *id)
        {
            self.pending = None;
            return true;
        }
        false
    }

    pub(super) fn receive(&mut self, value: &Value, now: Instant) {
        if let Some((id, started)) = &self.pending
            && value["request_id"] == *id
        {
            if now.duration_since(*started) < WAIT
                && value["operation"] == "get"
                && value["ok"] == true
            {
                self.policy = Policy::parse(&value["result"]);
            }
            self.pending = None;
        }
    }

    pub(super) fn draw(
        &mut self,
        ui: &mut Ui,
        manager: &mut sidebar::Manager,
        now: Instant,
    ) -> Option<Value> {
        if let Some((_, started)) = &self.pending {
            if now.duration_since(*started) >= WAIT {
                self.pending = None;
            } else {
                ui.ctx().request_repaint_after(Duration::from_millis(250));
            }
        }
        let mut command = None;
        ui.horizontal_wrapped(|ui| {
            ui.strong("Provider recovery");
            let button = ui.add_enabled(self.pending.is_none(), Button::new("Refresh"));
            manager.watch("Refresh recovery settings", &button);
            if button.clicked() {
                command = Some(self.request(now));
            }
        });
        ui.separator();
        ui.weak("Saved settings for this profile. The desktop never retries a failed request or switches providers automatically.");
        if let Some(policy) = &self.policy {
            ui.add_space(6.);
            ui.label(if policy.enabled {
                "Manual suggestions enabled"
            } else {
                "Manual suggestions off"
            });
            ui.weak(format!(
                "Saved limits   ·   {} attempts   ·   {} s maximum wait",
                policy.attempts, policy.wait
            ));
            ui.add_space(8.);
            ui.strong("Backup models");
            if policy.backups.is_empty() {
                ui.weak("No backup models saved.");
            }
            for (n, row) in policy.backups.iter().enumerate() {
                ui.label(format!("{}.   {row}", n + 1));
            }
            if !policy.auxiliary.is_empty() {
                ui.add_space(10.);
                ui.separator();
                ui.strong("Additional routes");
                ui.weak("These saved routes are inactive in the native desktop.");
                for (name, rows) in &policy.auxiliary {
                    ui.add_space(5.);
                    ui.label(*name);
                    for row in rows {
                        ui.weak(row);
                    }
                }
            }
        } else if self.pending.is_some() {
            ui.weak("Reading saved settings…");
        } else {
            ui.label("Couldn’t read provider recovery settings. Select Refresh to check again.");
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
        for (native, owned) in [(true, true), (false, true), (true, false)] {
            let (labels, cmd) = render(&Context::default(), None, 780., |ui| {
                ui.set_height(480.);
                navigation::sections(
                    ui,
                    Page::General,
                    native,
                    owned,
                    &d,
                    &mut sidebar::Manager::default(),
                );
                None
            });
            assert!(cmd.is_none());
            assert_eq!(labels.contains_key("Provider recovery"), native && owned);
            if native && owned {
                assert!(labels["Desktop control"].y + 12. <= 480.);
            }
        }
    }
}
