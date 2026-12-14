use super::*;
use crate::continuity::{Change, Setting};

impl Smoke {
    pub(super) fn continuity(&mut self, app: &mut Desktop, ctx: &Context) -> bool {
        if !matches!(self.step, 13 | 32) {
            return false;
        }
        if !app.deck.ready() {
            return true;
        }
        let c = &app.continuity;
        let p = c.policy.as_ref().filter(|_| c.active(&app.deck));
        if !c.waiting() && p.is_none() && !c.note.is_empty() {
            panic!("Synthetic Python settings read failed. {}", c.note);
        }
        let first = app.deck.active == self.first;
        let label = match (self.step, self.answer_step) {
            (_, 0) if first => {
                self.fixture_root();
                "Context"
            }
            (_, 1) => "Python tab",
            (13, 2) if p.is_some_and(|v| v.inherited && v.revision == 0) => "Save checkpoints",
            (13, 3) if c.reviewing() == Some(Change::Set(Setting::Save)) => {
                "Cancel Python settings"
            }
            (13, 4)
                if c.reviewing().is_none() && p.is_some_and(|v| v.inherited && v.revision == 0) =>
            {
                "Save checkpoints"
            }
            (13, 5) if c.reviewing() == Some(Change::Set(Setting::Save)) => {
                "Confirm Python settings"
            }
            (13, 6)
                if p.is_some_and(|v| {
                    v.revision == 1 && !v.inherited && v.effective == Setting::Save
                }) =>
            {
                assert!(c.note.contains("saved"));
                self.snapshot(ctx, "continuity");
                ""
            }
            (13, 7) if self.output.join("continuity.png").exists() => {
                app.change(Some(&self.second));
                ""
            }
            (13, 8)
                if app.deck.active == self.second
                    && p.is_some_and(|v| v.inherited && v.revision == 0) =>
            {
                app.change(Some(&self.first));
                ""
            }
            (13, 9)
                if first && p.is_some_and(|v| v.revision == 1 && v.effective == Setting::Save) =>
            {
                "Context"
            }
            (13, 10) => "Context",
            (13, 11) if !app.manager.targets.contains_key("Python tab") => return false,
            (32, 2)
                if p.is_some_and(|v| {
                    v.revision == 1 && v.blocked && v.effective == Setting::Off
                }) =>
            {
                "Review Python reset"
            }
            (32, 3) if c.reviewing() == Some(Change::Recover) => {
                self.snapshot(ctx, "recovery");
                ""
            }
            (32, 4) if self.output.join("recovery.png").exists() => "Cancel Python settings",
            (32, 5) if c.reviewing().is_none() && p.is_some_and(|v| v.blocked) => {
                "Review Python reset"
            }
            (32, 6) if c.reviewing() == Some(Change::Recover) => "Confirm Python settings",
            (32, 7)
                if p.is_some_and(|v| {
                    v.revision == 2 && !v.blocked && !v.inherited && v.effective == Setting::Off
                }) =>
            {
                assert!(c.note.contains("Reset"));
                return false;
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
            "Native smoke step {} continuity {}",
            self.step, self.answer_step
        );
        true
    }
}
