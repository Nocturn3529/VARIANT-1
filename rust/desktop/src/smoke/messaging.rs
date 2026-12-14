use super::*;
use crate::messaging::{Decision, Tab};

impl Smoke {
    pub(super) fn messaging(&mut self, app: &Desktop, ctx: &Context) -> bool {
        if !matches!(self.step, 13 | 32) {
            return false;
        }
        if !app.deck.ready() || self.first != app.deck.active {
            return true;
        }
        let panel = app.settings.messaging.as_deref();
        if let Some(p) = panel {
            assert!(
                !p.saving() && p.notice.is_empty(),
                "Unexpected messaging state: {}",
                p.notice
            );
            if p.waiting() {
                return true;
            }
            assert!(p.editable());
            let data = p.data.as_ref().unwrap();
            assert!(!data.enabled && !data.policies["telegram"].connected);
            assert!(data.policies["telegram"].users.contains("7"));
            assert!(data.policies["telegram"].rooms.contains("-723"));
            assert_eq!(data.pending.len(), 1);
            assert_eq!(data.pending[0].user, "0042");
            assert_eq!(data.pending[0].request.as_deref(), Some("fixture-1"));
            assert_eq!(data.paired.len(), 1);
            assert_eq!(data.paired[0].user, "7");
        }
        let review = panel.and_then(|p| p.review.as_ref().map(|(d, _)| *d));
        let label = match (self.step, self.answer_step) {
            (_, 0) => {
                self.fixture_root();
                assert!(!app.settings.open && panel.is_none());
                "Settings"
            }
            (_, 1) if app.settings.open => "Messaging",
            (32, 2) if panel.is_some() && review.is_none() => "Close settings",
            (32, 3) | (13, 21) if !app.settings.open && panel.is_none() => return false,
            (13, 2) if panel.is_some() && review.is_none() => {
                if !self.capture_ready() {
                    return true;
                }
                self.snapshot(ctx, "messaging");
                ""
            }
            (13, 3) if self.output.join("messaging.png").exists() => "Approve…",
            (13, 4) if review == Some(Decision::Approve) => {
                if !self.capture_ready() {
                    return true;
                }
                self.snapshot(ctx, "pairing-review");
                ""
            }
            (13, 5) if self.output.join("pairing-review.png").exists() => "Cancel",
            (13, 6) if review.is_none() => "Deny…",
            (13, 7) if review == Some(Decision::Deny) => "Refresh messaging",
            (13, 8) if panel.is_some() && review.is_none() => "Messaging Policy",
            (13, 9) if panel.is_some_and(|p| p.tab == Tab::Policy) => "Enable gateway…",
            (13, 10) if let Some(change) = panel.and_then(|p| p.policy_review()) => {
                assert!(change.adapter.is_empty() && !change.previous && change.value);
                if !self.capture_ready() {
                    return true;
                }
                self.snapshot(ctx, "policy-review");
                ""
            }
            (13, 11) if self.output.join("policy-review.png").exists() => "Cancel",
            (13, 12) if panel.is_some_and(|p| p.policy_review().is_none()) => "Messaging Paired",
            (13, 13) if panel.is_some_and(|p| p.tab == Tab::Paired) => "Revoke…",
            (13, 14) if review == Some(Decision::Revoke) => "Cancel",
            (13, 15) if review.is_none() => "Messaging Setup",
            (13, 16) if panel.is_some_and(|p| p.tab == Tab::Setup) => "telegram Edit sender rules",
            (13, 17)
                if panel
                    .and_then(|p| p.setup.as_ref()?.form.as_ref())
                    .is_some_and(|form| !form.reviewed) =>
            {
                "Review setup…"
            }
            (13, 18)
                if let Some(form) = panel.and_then(|p| p.setup.as_ref()?.form.as_ref())
                    && form.reviewed
                    && self.capture_ready() =>
            {
                assert!(form.token.is_empty() && form.users == "7" && form.rooms == "-723");
                self.snapshot(ctx, "sender-rules");
                ""
            }
            (13, 19) if self.output.join("sender-rules.png").exists() => "Cancel",
            (13, 20)
                if panel.is_some_and(|p| p.setup.as_ref().is_some_and(|s| s.form.is_none())) =>
            {
                "Close settings"
            }
            _ => return true,
        };
        if !label.is_empty() {
            let Some(&pos) = app.manager.targets.get(label) else {
                return true;
            };
            if self.target.replace(pos) != Some(pos) {
                return true;
            }
            self.target = None;
            self.click(pos);
        }
        self.answer_step += 1;
        eprintln!(
            "Native smoke step {} messaging {}",
            self.step, self.answer_step
        );
        true
    }
}
