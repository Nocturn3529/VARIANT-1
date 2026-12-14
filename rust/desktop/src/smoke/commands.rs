use super::*;

impl Smoke {
    pub(super) fn commands(&mut self, app: &Desktop, ctx: &Context) -> bool {
        if !matches!(self.step, 13 | 32) {
            return false;
        }
        if !app.deck.ready() || app.deck.active != self.first {
            return true;
        }
        let chat = app.deck.current().unwrap();
        let messages = &chat.lines;
        if self.step == 32 {
            assert_eq!(messages.len(), 6);
            assert_eq!(messages[2].text, "/system-status [arguments omitted]");
            assert!(messages[3].text.contains("without arguments"));
            assert_eq!(messages[4].text, "/remember");
            assert!(messages[5].text.contains("no longer saves facts"));
            assert!(messages.iter().all(|m| !m.text.contains("discard-me")));
            assert!(chat.pending.is_none() && chat.draft.is_empty() && chat.notice.is_empty());
            return false;
        }
        let input = if self.answer_step < 3 {
            "/system-status discard-me"
        } else {
            "/remember discard-me"
        };
        if chat.pending.is_some() || !chat.controls_idle() {
            return true;
        }
        match self.answer_step {
            0 | 3 if messages.len() == (if self.answer_step == 0 { 2 } else { 4 }) => {
                self.click(app.composer.left_top() + vec2(65., 23.));
            }
            1 | 4 => self.input.push(Event::Text(input.into())),
            2 | 5 if chat.draft == input => self.click(app.send.center()),
            6 if messages.len() == 6 => {
                assert!(messages.iter().all(|m| !m.text.contains("discard-me")));
                assert!(chat.notice.is_empty());
                self.snapshot(ctx, "conversation");
                self.step = 14;
                return true;
            }
            _ => return true,
        }
        self.answer_step += 1;
        eprintln!(
            "Native smoke step {} command {}",
            self.step, self.answer_step
        );
        true
    }
}
