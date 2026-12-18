use super::*;
use crate::deck::Step;

impl Smoke {
    pub(super) fn summaries(&mut self, app: &Desktop, ctx: &Context) -> bool {
        if !matches!(self.step, 7 | 12 | 13 | 32) {
            return false;
        }
        let Some(chat) = app.deck.current() else {
            return true;
        };
        let color = if self.step == 12 { "indigo" } else { "amber" };
        if let Some(turn) = chat.pending.as_ref() {
            if let [Step::Summary(summary)] = turn.steps.as_slice()
                && summary.running
            {
                assert_eq!(summary.text, format!("Public outline for {color}"));
                let marker = self.fixture_root().join(format!("summary-{color}"));
                if !marker.exists() {
                    fs::write(marker, b"seen").unwrap();
                }
            }
            return true;
        }
        if !app.deck.ready() || chat.lines.len() != 2 {
            return true;
        }
        if matches!(self.step, 13 | 32) && app.deck.active != self.first {
            return true;
        }
        let [Step::Summary(summary)] = chat.lines[1].steps.as_slice() else {
            panic!("Expected one public summary")
        };
        assert!(!summary.running && summary.revision >= 2);
        assert_eq!(summary.text, format!("Public outline for {color} · 範囲"));
        if matches!(self.step, 7 | 12) {
            return false;
        }
        if self.answer_step == 0 {
            let Some(&pos) = app.manager.targets.get("Reasoning summary") else {
                return true;
            };
            if self.target.replace(pos) != Some(pos) {
                return true;
            }
            self.target = None;
            self.click(pos);
            self.answer_step = 1;
            return true;
        }
        if !app.manager.targets.contains_key("Expanded summary") {
            return true;
        }
        if self.step == 13 && self.answer_step == 1 {
            self.snapshot(ctx, "summary");
            self.answer_step = 2;
        }
        self.step == 13 && !self.output.join("summary.png").exists()
    }
}
