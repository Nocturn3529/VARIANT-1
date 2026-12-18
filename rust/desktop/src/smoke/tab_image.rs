use super::*;

impl Smoke {
    pub(super) fn tab_image(&mut self, app: &mut Desktop, ctx: &Context) -> bool {
        if !matches!(self.step, 16 | 17 | 19 | 32) || !app.deck.ready() {
            return false;
        }
        let chat = app.deck.current().unwrap();
        let files = chat.files.items();
        assert!(chat.inline_attachments && chat.pending.is_none() && chat.draft.is_empty());
        if self.step == 17 || self.step == 32 {
            assert!(files.is_empty());
            return false;
        }
        if self.first != app.deck.active {
            return true;
        }
        let loaded = app.browser.loaded(&self.first, "shared", 2);
        let label = match (self.step, self.answer_step) {
            (16, 0 | 4 | 8) if loaded => {
                self.fixture_root();
                assert!(files.is_empty());
                "Attach files"
            }
            (16, 1 | 5 | 9) => "Capture visible tab",
            (16, 2) if app.manager.targets.contains_key("Add tab image") => {
                assert!(files.is_empty());
                if !self.capture_ready() {
                    return true;
                }
                self.snapshot(ctx, "tab-image");
                ""
            }
            (16, 3) if self.output.join("tab-image.png").is_file() => "Cancel tab image",
            (16, 6) if app.manager.targets.contains_key("Add tab image") => {
                app.browser.fixture_select(&self.first, 0);
                ""
            }
            (16, 7) if app.browser.loaded(&self.first, "first", 2) => {
                assert!(files.is_empty() && chat.notice.contains("changed"));
                app.browser.fixture_select(&self.first, 1);
                ""
            }
            (16, 10) if files.is_empty() => "Add tab image",
            (16, 11) if files.len() == 1 && loaded => {
                assert!(chat.notice.is_empty());
                assert_eq!(files[0].chip.name, "Tab image 1.png");
                assert!(files[0].chip.image);
                if !self.capture_ready() {
                    return true;
                }
                self.snapshot(ctx, "tab-draft");
                ""
            }
            (16, 12) if self.output.join("tab-draft.png").is_file() => return false,
            (19, 12) if loaded => {
                assert_eq!(files.len(), 1);
                assert!(app.deck.chats[&self.second].files.is_empty());
                "Remove Tab image 1.png"
            }
            (19, 13) if files.is_empty() => return false,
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
            "Native smoke step {} tab image {}",
            self.step, self.answer_step
        );
        true
    }
}
