use super::*;
use crate::browser::preferences::trace::Phase;

impl Smoke {
    pub(super) fn managed_trace(&mut self, app: &Desktop, ctx: &Context) -> bool {
        let p = &app.browser.preferences;
        assert!(
            p.error.is_empty(),
            "Browser settings failed during trace step {}",
            self.answer_step
        );
        if p.busy() || app.deck.active != self.second || !app.deck.ready() {
            return true;
        }
        let Some(chat) = app.deck.current() else {
            return true;
        };
        let action = match (self.step, self.answer_step) {
            (9, 10) if !app.menu && chat.route["model"] == "restart-indigo" => {
                self.fixture_root();
                assert!(chat.pending.is_none() && p.trace.is_none());
                "Settings"
            }
            (9, 11) if app.settings.open => "Browser settings",
            (9, 12) if p.current.is_some() => {
                assert!(p.can_arm(&app.deck) && !p.allow_next_trace);
                "Use managed browser…"
            }
            (9, 13) if p.confirm_managed => {
                assert!(!p.allow_next_trace);
                "Allow one trace"
            }
            (9, 14) if p.allow_next_trace => "Back",
            (9, 15) if !p.confirm_managed => {
                assert!(!p.allow_next_trace && p.trace.is_none());
                "Use managed browser…"
            }
            (9, 16) if p.confirm_managed => {
                assert!(!p.allow_next_trace);
                "Allow one trace"
            }
            (9, 17) if p.allow_next_trace => {
                if !self.capture_ready() {
                    return true;
                }
                self.snapshot(ctx, "managed-review");
                ""
            }
            (9, 18) if self.output.join("managed-review.png").is_file() => {
                "Allow browser and trace"
            }
            (9, 19)
                if !app.settings.open
                    && p.trace.as_ref().is_some_and(|t| t.phase() == Phase::Armed) =>
            {
                assert!(app.manager.targets.contains_key("Disarm"));
                if !self.capture_ready() {
                    return true;
                }
                self.snapshot(ctx, "trace-armed");
                ""
            }
            (9, 20) if self.output.join("trace-armed.png").is_file() => return false,
            (12, 20) if p.trace.as_ref().is_some_and(|t| t.phase() == Phase::Review) => {
                assert!(chat.pending.is_some());
                assert!(p.trace.as_ref().unwrap().sharing());
                if !self.capture_ready() {
                    return true;
                }
                self.snapshot(ctx, "trace-review");
                ""
            }
            (12, 21) if self.output.join("trace-review.png").is_file() => "Discard trace",
            (12, 22) if p.trace.is_none() && chat.pending.is_none() && chat.lines.len() == 2 => {
                assert!(!p.allow_next_trace);
                assert_eq!(
                    app.deck.notice,
                    "Trace permission and any private recording discarded."
                );
                self.answer_step = 14;
                return false;
            }
            _ => return true,
        };
        if !action.is_empty() {
            let Some(&pos) = app.manager.targets.get(action) else {
                return true;
            };
            if self.target.replace(pos) != Some(pos) {
                return true;
            }
            self.target = None;
            self.click(pos);
        }
        self.answer_step += 1;
        eprintln!("Native smoke step {} trace {}", self.step, self.answer_step);
        true
    }
}
