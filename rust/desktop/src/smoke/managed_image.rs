use super::*;

impl Smoke {
    pub(super) fn managed_image(&mut self, app: &mut Desktop, ctx: &Context) -> bool {
        if !app.deck.ready() || app.deck.active != self.second {
            return true;
        }
        let chat = app.deck.current().unwrap();
        if chat.pending.is_some() || chat.lines.len() != 2 {
            return true;
        }
        assert!(
            chat.inline_attachments && chat.draft.is_empty() && chat.notice.is_empty(),
            "Managed tab unavailable at step {}",
            self.answer_step
        );
        let files = chat.files.items();
        let label = match self.answer_step {
            14 | 20 => {
                self.fixture_root();
                assert!(files.is_empty());
                "Attach files"
            }
            15 | 21 => "Review managed tabs",
            16 if app.manager.targets.contains_key("Preview managed tab") => {
                if !self.capture_ready() {
                    return true;
                }
                self.snapshot(ctx, "managed-tabs");
                ""
            }
            17 if self.output.join("managed-tabs.png").is_file() => "Preview managed tab",
            18 if app.manager.targets.contains_key("Add tab image") => {
                assert!(files.is_empty());
                if !self.capture_ready() {
                    return true;
                }
                self.snapshot(ctx, "managed-image");
                ""
            }
            19 if self.output.join("managed-image.png").is_file() => "Cancel tab image",
            22 => "Preview managed tab",
            23 if files.is_empty() => "Add tab image",
            24 if files.len() == 1 => {
                assert!(files[0].chip.image);
                assert_eq!(files[0].chip.name, "Tab image 1.png");
                assert!(app.deck.chats[&self.first].files.is_empty());
                "Remove Tab image 1.png"
            }
            25 if files.is_empty() => return false,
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
            "Native smoke step {} browser {}",
            self.step, self.answer_step
        );
        true
    }
}
