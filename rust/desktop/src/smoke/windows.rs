use super::*;
use crate::deck::attachments::File;
mod controls;

impl Smoke {
    pub(super) fn chat_windows(&mut self, app: &mut Desktop, ctx: &Context) -> bool {
        if self.step == 32 {
            assert_eq!(app.windows.count(), 0);
            if app.deck.ready() && app.deck.active == self.first {
                controls::verify(app);
            }
            assert!(
                app.deck
                    .chats
                    .values()
                    .all(|c| c.draft.is_empty() && c.files.is_empty())
            );
            return false;
        }
        if !matches!(self.step, 6 | 13) {
            return false;
        }
        let base = self.fixture_root();
        let first = &self.first;
        let second = &self.second;
        let prompt = "Keep the amber notebook in this conversation.";
        let Some(chat) = app.deck.current() else {
            return true;
        };
        if !app.deck.ready() {
            return true;
        }
        if self.step == 6 {
            match self.answer_step {
                0 if chat.draft == prompt => {
                    if !self.sidebar_action(app, &app.deck.active, "Detach chat") {
                        return true;
                    }
                }
                1 if app.windows.count() == 1 => {
                    app.detach(ctx);
                    app.change(Some(first));
                    assert_eq!(app.windows.count(), 1);
                }
                2 => {
                    let Some(view) = app.windows.active(first) else {
                        return true;
                    };
                    assert!(chat.draft.is_empty() && chat.files.is_empty());
                    assert_eq!(view.deck.current().unwrap().draft, prompt);
                    assert!(view.deck.current().unwrap().inline_attachments);
                    assert!(view.composer.is_positive());
                    if view.deck.agents.state().is_none() {
                        let cmd = view.deck.read_agents(None).unwrap();
                        view.post(Some(cmd));
                        return true;
                    }
                    if view.deck.agents.waiting() {
                        return true;
                    }
                    assert_eq!(
                        view.deck
                            .agents
                            .state()
                            .unwrap()
                            .snapshot
                            .as_ref()
                            .unwrap()
                            .total,
                        0
                    );
                    self.snapshot(ctx, "window-owner");
                    app.windows.capture(first, base.join("chat-window.png"));
                }
                3 if base.join("chat-window.png").is_file()
                    && base.join("window-owner.png").is_file() =>
                {
                    let view = app.windows.active(first).unwrap();
                    let cmd = view.deck.submit().unwrap();
                    assert!(view.deck.submit().is_none());
                    view.post(Some(cmd));
                    app.windows.close(first);
                }
                4 => {
                    let Some(view) = app.windows.active(first) else {
                        return true;
                    };
                    let c = view.deck.current().unwrap();
                    if c.pending.is_some() || c.lines.len() != 2 {
                        return true;
                    }
                    assert_eq!(c.lines[1].text, "The amber notebook is here.");
                    let Some(&pos) = app.manager.targets.get("Dock chat") else {
                        return true;
                    };
                    self.click(pos);
                }
                5 if app.windows.count() == 0 && chat.lines.len() == 2 => {
                    assert_eq!(chat.lines[0].text, prompt);
                    self.step = 7;
                    self.answer_step = 0;
                    return true;
                }
                _ => return true,
            }
        } else {
            match self.answer_step {
                0 if app.deck.active == *first && app.deck.can_attach() => {
                    let c = app.deck.chats.get_mut(first).unwrap();
                    c.draft = "NEVER-SEND".into();
                    c.files
                        .add(vec![
                            File::from_bytes("Fixture.txt", b"NEVER-SEND".to_vec()).unwrap(),
                        ])
                        .unwrap();
                    app.detach(ctx);
                }
                1 if app.windows.active(first).is_some() => {
                    assert!(chat.draft.is_empty() && chat.files.is_empty());
                    let view = app.windows.active(first).unwrap();
                    let c = view.deck.chats.get_mut(first).unwrap();
                    assert_eq!(c.draft, "NEVER-SEND");
                    assert_eq!(c.files.items().len(), 1);
                    c.draft.push_str(" edited");
                    app.change(Some(second));
                }
                2 if app.deck.active == *second && app.deck.ready() => {
                    app.change(Some(first));
                    assert_eq!(&app.deck.active, second);
                    assert!(app.deck.switching.is_none());
                    app.detach(ctx);
                }
                3 if app.windows.active(second).is_some() => {
                    assert_eq!(app.windows.count(), 2);
                    app.detach(ctx);
                    assert_eq!(app.windows.count(), 2);
                    assert!(
                        app.windows
                            .active(second)
                            .unwrap()
                            .deck
                            .current()
                            .unwrap()
                            .draft
                            .is_empty()
                    );
                    app.windows.close(first);
                }
                4 if app.windows.count() == 1 => {
                    assert_eq!(app.deck.active, *second);
                    assert!(app.windows.active(second).is_some());
                    assert_eq!(app.deck.chats[first].draft, "NEVER-SEND edited");
                    assert_eq!(app.deck.chats[first].files.items().len(), 1);
                    app.windows.request_close(ctx, second);
                }
                5 if app.windows.count() == 0 && app.deck.active == *second => {
                    assert_eq!(app.deck.chats[first].draft, "NEVER-SEND edited");
                    if !self.sidebar_action(app, &first.clone(), "Detach chat") {
                        return true;
                    }
                }
                // Detaching an inactive row keeps the current selection in the main window.
                6 if app.deck.active == *second && app.windows.active(first).is_some() => {
                    assert!(chat.draft.is_empty() && chat.files.is_empty());
                    assert_eq!(
                        app.windows
                            .active(first)
                            .unwrap()
                            .deck
                            .current()
                            .unwrap()
                            .draft,
                        "NEVER-SEND edited"
                    );
                }
                7 if app.windows.active(first).is_some() => app.windows.disconnect(first),
                8 if app.windows.count() == 0 && app.deck.active == *second => {
                    assert_eq!(app.deck.chats[first].draft, "NEVER-SEND edited");
                    assert_eq!(app.deck.chats[first].files.items().len(), 1);
                    app.change(Some(first));
                }
                9 if app.windows.count() == 0 && app.deck.active == *first => {
                    assert_eq!(chat.draft, "NEVER-SEND edited");
                    assert_eq!(chat.files.items().len(), 1);
                    let c = app.deck.chats.get_mut(first).unwrap();
                    c.draft.clear();
                    c.files.remove(0);
                    app.detach(ctx);
                }
                10.. => return self.window_controls(app, ctx),
                _ => return true,
            }
        }
        self.answer_step += 1;
        eprintln!(
            "Native smoke step {} window {}",
            self.step, self.answer_step
        );
        true
    }
}
