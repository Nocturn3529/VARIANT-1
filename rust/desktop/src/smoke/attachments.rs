use super::*;
use eframe::egui::{DroppedFile, RawInput};
use std::{path::Path, sync::Arc};

#[derive(Debug)]
struct Drop(PathBuf);

impl DroppedFile for Drop {
    fn path(&self) -> &Path {
        &self.0
    }
    fn bytes(&self) -> Result<Vec<u8>, String> {
        panic!("Only bounded file reads are allowed")
    }
}

impl Smoke {
    pub(crate) fn add_drops(&mut self, input: &mut RawInput) {
        for path in self.dropped.drain(..) {
            input.dropped_files.push(Arc::new(Drop(path)));
        }
    }

    fn drop_into(&mut self, app: &Desktop, files: &[&str]) {
        self.fixture_root();
        self.input.push(Event::PointerMoved(app.composer.center()));
        self.dropped
            .extend(files.iter().map(|name| self.output.join(name)));
    }

    pub(super) fn attachments(&mut self, app: &mut Desktop, ctx: &Context) -> bool {
        if !matches!(self.step, 6 | 13 | 32) {
            return false;
        }
        if !app.deck.ready() {
            return true;
        }
        let chat = app.deck.current().unwrap();
        assert!(chat.inline_attachments, "Host lacks inline attachments");
        let visible = chat.files.items();
        if self.step == 32 {
            if app.deck.active != self.first {
                return true;
            }
            assert!(visible.is_empty());
            assert_eq!(chat.lines.len(), 4);
            assert_eq!(chat.lines[0].chips.len(), 2);
            assert_eq!(chat.lines[0].chips[0].name, "Notes 東京.txt");
            assert_eq!(chat.lines[0].chips[1].name, "Pixel.png");
            assert_eq!(chat.lines[2].chips[0].name, "Followup.md");
            assert!(
                app.deck.chats[&self.second]
                    .lines
                    .iter()
                    .all(|l| l.chips.is_empty())
            );
            return false;
        }
        match (self.step, self.answer_step) {
            (6, 0) if !chat.draft.is_empty() => {
                if cfg!(windows) {
                    let rgba = [32, 112, 208, 255, 239, 136, 60, 255].repeat(4);
                    let image = eframe::egui::ColorImage::from_rgba_unmultiplied([4, 2], &rgba);
                    self.input.push(Event::PasteImage(Arc::new(image)));
                } else {
                    self.answer_step = 3;
                    return true;
                }
            }
            (6, 1) if visible.len() == 1 => {
                assert!(visible[0].chip.image);
                assert_eq!(visible[0].chip.name, "Pasted image.png");
                self.snapshot(ctx, "paste-draft");
            }
            (6, 2) if self.output.join("paste-draft.png").is_file() => {
                let Some(&pos) = app.manager.targets.get("Remove Pasted image.png") else {
                    return true;
                };
                if self.target.replace(pos) != Some(pos) {
                    return true;
                }
                self.target = None;
                self.click(pos);
            }
            (6, 3) if visible.is_empty() && !chat.draft.is_empty() => {
                self.drop_into(app, &["Notes 東京.txt", "Pixel.png", "Remove me.txt"])
            }
            (6, 4) if visible.len() == 3 => {
                let Some(&pos) = app.manager.targets.get("Remove Remove me.txt") else {
                    return true;
                };
                if self.target.replace(pos) != Some(pos) {
                    return true;
                }
                self.target = None;
                self.click(pos);
            }
            (6, 5) if visible.len() == 2 => self.snapshot(ctx, "attachments"),
            (6, 6) if self.output.join("attachments.png").is_file() => {
                self.answer_step = 3;
                return false;
            }
            (13, 3) if app.deck.active == self.first => {
                assert_eq!(chat.lines[0].chips.len(), 2);
                assert!(visible.is_empty());
                self.drop_into(app, &["Followup.md"]);
            }
            (13, 4) if visible.len() == 1 => app.change(Some(&self.second)),
            (13, 5) if app.deck.active == self.second => {
                assert!(visible.is_empty() && chat.lines.iter().all(|l| l.chips.is_empty()));
                app.change(Some(&self.first))
            }
            (13, 6) if app.deck.active == self.first => {
                assert!(chat.draft.is_empty() && visible.len() == 1);
                assert_eq!(visible[0].chip.name, "Followup.md");
                self.snapshot(ctx, "attachment-only");
            }
            (13, 7) if self.output.join("attachment-only.png").is_file() => {
                self.click(app.send.center())
            }
            (13, 8) if chat.pending.is_none() && chat.lines.len() == 4 => {
                assert!(chat.files.is_empty());
                assert_eq!(chat.lines[2].chips[0].name, "Followup.md");
                assert_eq!(chat.lines[3].text, "Only the follow-up file arrived.");
                self.snapshot(ctx, "conversation");
                self.step = 14;
            }
            _ => return true,
        }
        self.answer_step += 1;
        eprintln!(
            "Native smoke step {} Attachments {}",
            self.step, self.answer_step
        );
        true
    }
}
