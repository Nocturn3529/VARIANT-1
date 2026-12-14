use super::*;

impl Smoke {
    pub(super) fn details_window(&mut self, app: &mut Desktop, ctx: &Context) -> bool {
        if self.step >= 30 {
            assert!(app.details_viewport().is_none() && !app.details_docked());
            return false;
        }
        if !matches!(self.step, 6 | 7 | 11) {
            return false;
        }
        if !app.deck.ready() {
            return true;
        }
        let dir = self.fixture_root();
        let chat = app.deck.current().unwrap();
        let prompt = "Keep the amber notebook in this conversation.";
        let window = app.details_viewport();
        let docked = app.details_docked();
        assert!(!docked || window.is_none());
        let label = match (self.step, self.answer_step) {
            (6, 0) if chat.draft == prompt => "Conversation details",
            (6, 1) if docked => {
                assert!(app.deck.agents.state().is_none());
                "Agents tab"
            }
            (6, 2) if docked && !app.deck.agents.waiting() && app.deck.agents.state().is_some() => {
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
                assert_eq!(chat.draft, prompt);
                "Queue tab"
            }
            (6, 3) if app.queue_selected() => "Detach details",
            (6, 4) if window.is_some() && app.manager.targets.contains_key("Dock details") => {
                if !self.capture_ready() {
                    return true;
                }
                assert!(app.queue_selected() && chat.draft == prompt);
                self.details_id = window;
                self.snapshot(ctx, "details-owner");
                app.capture_details(dir.join("details-window.png"));
                ""
            }
            (6, 5)
                if dir.join("details-owner.png").is_file()
                    && dir.join("details-window.png").is_file() =>
            {
                "Conversation details"
            }
            (6, 6) => {
                assert_eq!(window, self.details_id);
                assert!(app.queue_selected() && chat.draft == prompt);
                ctx.send_viewport_cmd_to(window.unwrap(), ViewportCommand::Close);
                ""
            }
            (6, 7) if docked => {
                assert!(app.queue_selected() && chat.draft == prompt);
                "Hide details"
            }
            (6, 8) if !docked => return false,
            (7, 8) if chat.pending.is_none() && chat.lines.len() == 2 => "Conversation details",
            (7, 9) if docked => "Detach details",
            (7, 10) if window.is_some() && app.manager.targets.contains_key("Dock details") => {
                assert_ne!(window, self.details_id);
                return false;
            }
            (11, 10) if docked && app.deck.active == self.second => {
                assert_ne!(self.first, self.second);
                assert_eq!(app.deck.chats[&self.first].lines.len(), 2);
                "Hide details"
            }
            (11, 11) if !docked => return false,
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
            "Native smoke step {} details {}",
            self.step, self.answer_step
        );
        true
    }
}
