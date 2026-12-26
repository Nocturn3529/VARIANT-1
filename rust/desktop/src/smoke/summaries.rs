use super::*;
use crate::deck::{ReasoningSource, Step};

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
            if turn.steps.len() == 2
                && app.manager.targets.contains_key("Expanded reasoning")
                && app.manager.targets.contains_key("Expanded summary")
            {
                let marker = self.fixture_root().join(format!("summary-{color}"));
                if !marker.exists() {
                    verify_text(&turn.steps, color, true);
                    if self.step == 7 {
                        self.snapshot(ctx, "summary-live");
                    }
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
        verify_text(&chat.lines[1].steps, color, false);
        assert!(!chat.lines[1].text.contains("Notebook comparison"));
        if matches!(self.step, 7 | 12) {
            assert!(!app.manager.targets.contains_key("Expanded summary"));
            assert!(!app.manager.targets.contains_key("Expanded reasoning"));
            return false;
        }
        if self.answer_step == 0 {
            let Some(&pos) = app.manager.targets.get("Reasoning summary") else {
                return true;
            };
            if self.target.replace(pos) != Some(pos) {
                return true;
            }
            assert!(!app.manager.targets.contains_key("Expanded summary"));
            assert!(!app.manager.targets.contains_key("Expanded reasoning"));
            if self.step == 13 {
                self.snapshot(ctx, "summary-collapsed");
            }
            self.target = None;
            self.click(pos);
            self.answer_step = 1;
            return true;
        }
        if !app.manager.targets.contains_key("Expanded summary") {
            return true;
        }
        if self.answer_step == 1 {
            let Some(&pos) = app.manager.targets.get("Reasoning") else {
                return true;
            };
            self.click(pos);
            self.answer_step = 2;
            return true;
        }
        if !app.manager.targets.contains_key("Expanded reasoning") {
            return true;
        }
        if self.step == 13 && self.answer_step == 2 {
            self.snapshot(ctx, "summary");
            self.answer_step = 3;
        }
        self.step == 13 && !self.output.join("summary.png").exists()
    }
}

fn verify_text(steps: &[Step], color: &str, live: bool) {
    assert_eq!(steps.len(), 2);
    for (source, text, suffix) in [
        (
            ReasoningSource::Text,
            format!("Notebook comparison · {color}"),
            " · matched",
        ),
        (
            ReasoningSource::Summary,
            format!("Outline for the {color} notebook"),
            " · 範囲",
        ),
    ] {
        let item = steps
            .iter()
            .find_map(|step| match step {
                Step::Summary(row) if row.source == source => Some(row),
                _ => None,
            })
            .expect("One entry per returned channel");
        assert_eq!(item.running, live);
        assert!(live || item.revision >= 2);
        assert_eq!(item.text, if live { text } else { text + suffix });
    }
}
