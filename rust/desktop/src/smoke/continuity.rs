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
                "Session runtime"
            }
            (_, 1) => "Manage kernels",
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
            (13, 7) if self.output.join("continuity.png").exists() => "Close Kernel manager",
            (13, 8) if p.is_none() => {
                app.change(Some(&self.second));
                ""
            }
            (13, 9) if app.deck.active == self.second => "Session runtime",
            (13, 10 | 14) => "Manage kernels",
            (13, 11) if p.is_some_and(|v| v.inherited && v.revision == 0) => "Close Kernel manager",
            (13, 12) if p.is_none() => {
                app.change(Some(&self.first));
                ""
            }
            (13, 13) if first => "Session runtime",
            (13, 15)
                if first && p.is_some_and(|v| v.revision == 1 && v.effective == Setting::Save) =>
            {
                "Close Kernel manager"
            }
            (13, 16) if p.is_none() => return false,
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

impl Smoke {
    pub(super) fn checkpoint_restore(&mut self, app: &mut Desktop, ctx: &Context) {
        if !app.deck.ready() {
            return;
        }
        let c = &app.continuity;
        if self.first.is_empty() {
            self.first = fs::read_to_string(self.fixture_root().join("checkpoint-owner")).unwrap();
        }
        assert_eq!(app.deck.active, self.first);
        assert!(app.deck.current().unwrap().pending.is_none());
        if c.active(&app.deck) && !c.waiting() && c.policy.is_none() && !c.note.is_empty() {
            panic!("Checkpoint review failed. {}", c.note);
        }
        let label = match self.step {
            0 => "Context",
            1 => "Context Python",
            30 => "Session runtime",
            31 => "Manage kernels",
            2 if c.can_inspect() => {
                if !self.capture_ready() {
                    return;
                }
                self.snapshot(ctx, "checkpoint");
                ""
            }
            3 if self.output.join("checkpoint.png").exists() => "Review checkpoint",
            4 if c.preview().is_some() => {
                let p = c.preview().unwrap();
                assert_eq!(p.checkpoint, 1);
                assert_eq!((p.values, p.target), (1, 3));
                self.snapshot(ctx, "checkpoint-review");
                ""
            }
            5 if self.output.join("checkpoint-review.png").exists() => "Cancel checkpoint restore",
            6 if c.can_inspect() && c.outcome.is_none() => "Review checkpoint",
            7 if c.preview().is_some() => "Confirm checkpoint restore",
            8 if c.outcome.is_some() && c.policy.is_some() => {
                let result = c.outcome.as_ref().unwrap();
                assert_eq!(
                    (result.generation, result.restored, result.skipped),
                    (3, 1, 0)
                );
                assert!(result.lineage_saved && !c.can_inspect());
                let request = app.deck.inventory();
                app.post(request);
                ""
            }
            9 if app.deck.workers.contains_key(&self.first) && !app.deck.checking_inventory() => {
                let (pid, generation) = app.deck.workers[&self.first];
                assert_eq!(generation, c.outcome.as_ref().unwrap().generation);
                assert_eq!(app.deck.workers.len(), 1);
                assert_eq!(c.reviewable_worker(&app.deck), Some((pid, generation)));
                fs::write(self.output.join("checkpoint-worker.json"), pid.to_string()).unwrap();
                self.snapshot(ctx, "checkpoint-result");
                ""
            }
            10 if self.output.join("checkpoint-result.png").exists() => "Review Python close",
            11 if c.release_preview().is_some() => {
                if !self.capture_ready() {
                    return;
                }
                let preview = c.release_preview().unwrap();
                assert_eq!(
                    (preview.pid, preview.generation),
                    app.deck.workers[&self.first]
                );
                assert_eq!(preview.generation, 3);
                assert!(!c.writing());
                self.snapshot(ctx, "python-close-review");
                ""
            }
            12 if self.output.join("python-close-review.png").exists() => "Cancel Python close",
            13 if c.release_preview().is_none() && !c.waiting() => {
                assert!(c.note.starts_with("Python stays open."));
                let request = app.deck.inventory();
                app.post(request);
                ""
            }
            14 if !app.deck.checking_inventory() => {
                let pid = fs::read_to_string(self.output.join("checkpoint-worker.json"))
                    .unwrap()
                    .parse()
                    .unwrap();
                assert_eq!(c.reviewable_worker(&app.deck), Some((pid, 3)));
                fs::write(self.output.join("ready"), b"reviewed").unwrap();
                self.step = 22;
                return;
            }
            32 if c.policy.is_some() && !c.waiting() => {
                assert!(c.preview().is_none() && c.outcome.is_none() && !c.writing());
                fs::write(self.output.join("ready"), b"reopened").unwrap();
                self.step = 22;
                return;
            }
            _ => return,
        };
        if !label.is_empty() {
            let Some(&pos) = app.manager.targets.get(label) else {
                return;
            };
            if self.target.replace(pos) != Some(pos) {
                return;
            }
            self.target = None;
            self.click(pos);
        }
        self.step += 1;
        eprintln!("Native smoke step {} checkpoint", self.step);
    }
}
