use super::*;
use crate::deck::history::Action;

impl Smoke {
    pub(super) fn history_pages(&mut self, app: &mut Desktop, ctx: &Context) {
        if !app.deck.ready() || !app.deck.catalog_loaded {
            return;
        }
        let root = self.fixture_root();
        let chat = app.deck.current().unwrap();
        let owner = app.deck.active.clone();
        let draft = "Check the release notes";
        assert!(chat.pending.is_none() && app.deck.setting.is_none());
        let click = match self.step {
            0 => {
                assert!(chat.lines.is_empty() && chat.draft.is_empty());
                fs::write(root.join("setup-chat"), owner).unwrap();
                fs::write(root.join("ready"), b"empty").unwrap();
                self.step = 22;
                return;
            }
            30 => {
                assert_eq!(fs::read_to_string(root.join("setup-chat")).unwrap(), owner);
                assert_eq!(chat.lines.len(), 1000);
                assert_eq!(chat.lines[0].text, "Line 201");
                assert_eq!(app.deck.history_total(), Some(1201));
                app.deck.chats.get_mut(&owner).unwrap().draft = draft.into();
                ""
            }
            31 => "Earlier messages",
            32 if app
                .deck
                .earlier_lines()
                .is_some_and(|(_, start)| start == 101) =>
            {
                let lines = app.deck.earlier_lines().unwrap().0;
                assert_eq!(lines.len(), 100);
                assert_eq!(lines[0].text, "Line 101");
                assert_eq!(lines[99].text, "Line 200");
                assert_eq!(chat.draft, draft);
                if !self.capture_ready() {
                    return;
                }
                self.snapshot(ctx, "earlier");
                ""
            }
            33 if root.join("earlier.png").exists() => "Earlier messages",
            34 if app
                .deck
                .earlier_lines()
                .is_some_and(|(_, start)| start == 1) =>
            {
                "Earlier messages"
            }
            35 if app
                .deck
                .earlier_lines()
                .is_some_and(|(_, start)| start == 0) =>
            {
                assert_eq!(app.deck.earlier_lines().unwrap().0[0].text, "Line 0");
                assert!(
                    app.deck
                        .history_action(Action::Earlier, Instant::now())
                        .is_none()
                );
                if !self.capture_ready() {
                    return;
                }
                self.snapshot(ctx, "oldest");
                ""
            }
            36 if root.join("oldest.png").exists() => "Back to latest",
            37 if app.deck.earlier_lines().is_none() && app.deck.history_total() == Some(1201) => {
                assert_eq!(chat.lines[999].text, "Line 1200");
                assert_eq!(chat.draft, draft);
                "Detach chat"
            }
            38 => {
                let Some(view) = app.windows.active(&owner) else {
                    return;
                };
                assert!(chat.draft.is_empty() && app.deck.history_total().is_none());
                assert_eq!(view.deck.current().unwrap().draft, draft);
                let Some(cmd) = view.deck.history_action(Action::Earlier, Instant::now()) else {
                    return;
                };
                view.post(Some(cmd));
                ""
            }
            39 => {
                let Some(view) = app.windows.active(&owner) else {
                    return;
                };
                let Some((rows, start)) = view.deck.earlier_lines() else {
                    return;
                };
                assert_eq!(start, 101);
                assert_eq!(rows[0].text, "Line 101");
                if !self.capture_ready() {
                    return;
                }
                app.windows.capture(&owner, root.join("history-window.png"));
                ""
            }
            40 if root.join("history-window.png").exists() => "Dock chat",
            41 if app.windows.count() == 0 && app.deck.history_total() == Some(1201) => {
                assert_eq!(chat.draft, draft);
                assert_eq!(chat.lines.len(), 1000);
                assert!(app.deck.earlier_lines().is_none());
                fs::write(root.join("ready"), b"history verified").unwrap();
                self.step = 22;
                return;
            }
            _ => return,
        };
        if !click.is_empty() {
            let Some(&pos) = app.manager.targets.get(click) else {
                return;
            };
            self.click(pos);
        }
        self.step += 1;
        eprintln!("Native smoke step {}", self.step);
    }
}
