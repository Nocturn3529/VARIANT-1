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
            (16, 0) if loaded && app.browser.visible_page(&self.first).is_some() => {
                let Some(pos) = app.browser.detach_target else {
                    return true;
                };
                self.click(pos);
                ""
            }
            (16, 1)
                if loaded
                    && app.browser.is_detached_view(&self.first)
                    && app.pane_slot("Browser").is_none() =>
            {
                assert_eq!(app.window_count(), 1);
                assert!(app.manager.targets.contains_key("Pin Browser"));
                "Attach files"
            }
            (16, 2) if app.manager.targets.contains_key("Capture visible tab") => {
                "Capture visible tab"
            }
            (16, 3) if app.manager.targets.contains_key("Cancel tab image") => {
                assert_eq!(app.window_count(), 1);
                assert!(files.is_empty());
                "Cancel tab image"
            }
            (16, 4) if loaded && app.browser.is_detached_view(&self.first) => {
                assert!(files.is_empty());
                "Chats and windows"
            }
            (16, 5) if app.manager.targets.contains_key("Dock Browser window") => {
                "Dock Browser window"
            }
            (16, 6)
                if loaded
                    && app.window_count() == 0
                    && !app.browser.is_detached_view(&self.first)
                    && app.browser.sample_for_smoke(&self.first, ctx) =>
            {
                ""
            }
            (16, 7) if loaded => {
                let Some(pos) = app.browser.outline_target else {
                    return true;
                };
                if self.target.replace(pos) != Some(pos) {
                    return true;
                }
                self.target = None;
                self.click(pos);
                ""
            }
            (16, 8) if loaded && app.browser.outline_heading_for_smoke(&self.first).is_some() => {
                self.snapshot(ctx, "tab-outline");
                ""
            }
            (16, 9) if loaded && self.output.join("tab-outline.png").exists() => {
                let Some(pos) = app.browser.outline_heading_for_smoke(&self.first) else {
                    return true;
                };
                if self.target.replace(pos) != Some(pos) {
                    return true;
                }
                self.target = None;
                self.click(pos);
                ""
            }
            (16, 10..=16) if loaded && app.browser.visible_page(&self.first).is_some() => {
                let Some(pos) = app
                    .browser
                    .viewport_click_for_smoke(&self.first, (self.answer_step - 10) as u8)
                else {
                    return true;
                };
                if self.target.replace(pos) != Some(pos) {
                    return true;
                }
                self.target = None;
                self.click(pos);
                ""
            }
            (16, 17 | 21 | 25)
                if loaded
                    && app.browser.automatic_for_smoke(&self.first)
                    && app.browser.visible_page(&self.first).is_some() =>
            {
                self.fixture_root();
                assert!(files.is_empty());
                "Attach files"
            }
            (16, 18 | 22 | 26) => "Capture visible tab",
            (16, 19) if app.manager.targets.contains_key("Add tab image") => {
                assert!(files.is_empty());
                if !self.capture_ready() {
                    return true;
                }
                self.snapshot(ctx, "tab-image");
                ""
            }
            (16, 20) if self.output.join("tab-image.png").is_file() => "Cancel tab image",
            (16, 23) if app.manager.targets.contains_key("Add tab image") => {
                app.browser.fixture_select(&self.first, 0);
                ""
            }
            (16, 24) if app.browser.loaded(&self.first, "first", 2) => {
                assert!(files.is_empty() && chat.notice.contains("changed"));
                app.browser.fixture_select(&self.first, 1);
                ""
            }
            (16, 27) if files.is_empty() => "Add tab image",
            (16, 28) if files.len() == 1 && loaded => {
                assert!(chat.notice.is_empty());
                assert_eq!(files[0].chip.name, "Tab image 1.png");
                assert!(files[0].chip.image);
                if !self.capture_ready() {
                    return true;
                }
                self.snapshot(ctx, "tab-draft");
                ""
            }
            (16, 29) if self.output.join("tab-draft.png").is_file() => return false,
            (19, 29) if loaded => {
                assert_eq!(files.len(), 1);
                assert!(app.deck.chats[&self.second].files.is_empty());
                "Remove Tab image 1.png"
            }
            (19, 30) if files.is_empty() => return false,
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
