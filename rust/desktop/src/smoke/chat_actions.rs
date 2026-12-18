use super::*;

impl Smoke {
    pub(super) fn chat_actions(&mut self, app: &Desktop, ctx: &Context) -> bool {
        if !matches!(self.step, 6 | 7 | 11) {
            return false;
        }
        if !app.deck.ready() {
            return true;
        }
        let dir = self.fixture_root();
        let chat = app.deck.current().unwrap();
        let prompt = "Keep the amber notebook in this conversation.";
        if self.step == 6 && chat.draft != prompt {
            assert_eq!(self.answer_step, 0);
            return true;
        }
        let target = |name| app.manager.targets.contains_key(name);
        let label = match (self.step, self.answer_step) {
            (6, 0) => {
                self.original_composer = Some(app.composer);
                "Chats and windows"
            }
            (6, 1) => {
                assert!(app.deck.agents.state().is_none());
                "Agents"
            }
            (6, 2)
                if !app.deck.agents.waiting()
                    && app.deck.agents.state().is_some()
                    && self.capture_ready() =>
            {
                assert_eq!(
                    app.deck
                        .agents
                        .state()
                        .unwrap()
                        .snapshot
                        .as_ref()
                        .unwrap()
                        .total,
                    0
                );
                assert_eq!(self.original_composer, Some(app.composer));
                self.snapshot(ctx, "agents");
                ""
            }
            (6, 3) if dir.join("agents.png").is_file() => "Close Agents",
            (6, 4) if app.deck.agents.state().is_none() => "Chats and windows",
            (6, 5) => "Message queue",
            (6, 6) if target("Close Message queue") && self.capture_ready() => {
                assert_eq!(self.original_composer, Some(app.composer));
                self.snapshot(ctx, "empty-queue");
                ""
            }
            (6, 7) if dir.join("empty-queue.png").is_file() => "Close Message queue",
            (6, 8) if !target("Close Message queue") => {
                assert_eq!(self.original_composer, Some(app.composer));
                return false;
            }
            (7, 8) if chat.pending.is_none() && chat.lines.len() == 2 => "Context",
            (7, 9) if target("Refresh usage") => "Close Context usage",
            (7, 10) if !target("Refresh usage") => return false,
            (11, 10) if app.deck.active == self.second => {
                assert_ne!(self.first, self.second);
                assert_eq!(app.deck.chats[&self.first].lines.len(), 2);
                assert!(app.deck.agents.state().is_none());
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
            "Native smoke step {} chat actions {}",
            self.step, self.answer_step
        );
        true
    }
}
