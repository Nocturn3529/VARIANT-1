use super::*;
use crate::workbench::Owner;

const AMBER: &str = "# Field notes\n\nAmber notebook\n\nReview the deployment checklist.";
const INDIGO: &str = "# Field notes\n\nIndigo notebook\n\nCheck the latest release.";

impl Smoke {
    fn replace_editor(&mut self, value: &str) {
        for pressed in [true, false] {
            self.input.push(Event::Key {
                key: eframe::egui::Key::A,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: Modifiers::COMMAND,
            });
        }
        self.input.push(Event::Text(value.into()));
    }

    pub(super) fn files(&mut self, app: &mut Desktop, ctx: &Context) -> bool {
        let project = self.fixture_root().join("Field notes");
        assert_eq!(project.canonicalize().unwrap(), project);
        #[cfg(windows)]
        let project = super::files_windows::local_project(project);
        if self.assign_project(app, project.clone()) {
            return true;
        }
        if !matches!(self.step, 13 | 32) {
            return false;
        }
        if !app.deck.ready() || app.files.busy() {
            return true;
        }
        let Some(item) = app.deck.sessions.iter().find(|s| s.id == app.deck.active) else {
            return true;
        };
        assert_eq!(PathBuf::from(&item.root), project);
        let owner = Owner::from_chat(item).unwrap();
        let quitting = app.quit_active();
        let clean = app.files.dirty_count() == 0;
        let shown = app.files.open;
        let view = app.files.open.then(|| app.files.workspace(&owner));
        let draft = view
            .as_ref()
            .and_then(|w| w.current())
            .map(|t| t.draft.as_str());
        let hit = match (self.step, self.answer_step) {
            (13, 0) | (32, 0) if app.deck.active == self.first => "Project files",
            (13, 1) | (32, 1) if view.as_ref().is_some_and(|w| w.listing.is_some()) => "File row 0",
            (13, 2) if draft == Some("# Field notes\n\n") => "Edit file",
            (13, 3) => {
                self.replace_editor(AMBER);
                ""
            }
            (13, 4) if draft == Some(AMBER) => {
                self.snapshot(ctx, "files");
                ""
            }
            (13, 5) if self.output.join("files.png").exists() => "Browse files",
            (13, 6) if draft.is_none() => "File row 0",
            (13, 7) if draft == Some(AMBER) => {
                assert_eq!(view.unwrap().tabs.len(), 1);
                "Hide right panel"
            }
            (13, 8) if app.manager.targets.contains_key("Show right panel") => {
                assert_eq!(draft, Some(AMBER));
                assert!(!app.manager.targets.contains_key("Edit file"));
                app.change(Some(&self.second));
                ""
            }
            (13, 9) if app.deck.active == self.second => {
                assert!(!shown && draft.is_none());
                "Project files"
            }
            (13, 10) if app.deck.active == self.second && draft.is_none() => "File row 0",
            (13, 11) if draft == Some("# Field notes\n\n") => "Edit file",
            (13, 12) => {
                self.replace_editor(INDIGO);
                ""
            }
            (13, 13) if draft == Some(INDIGO) => "Save file",
            (13, 14)
                if draft == Some(INDIGO) && !view.as_ref().unwrap().current().unwrap().dirty() =>
            {
                #[cfg(windows)]
                super::files_windows::verify_saved_listing(&project, view.as_ref().unwrap());
                assert_eq!(
                    fs::read_to_string(project.join("Notes 東京.md")).unwrap(),
                    INDIGO.replace('\n', "\r\n")
                );
                app.change(Some(&self.first));
                ""
            }
            (13, 15) if app.deck.active == self.first => {
                assert_eq!(draft, Some(AMBER));
                assert!(!app.manager.targets.contains_key("Edit file"));
                "Show right panel"
            }
            (13, 16) if app.deck.active == self.first && draft == Some(AMBER) => "Save file",
            (13, 17) if draft == Some(AMBER) && view.as_ref().unwrap().error.is_some() => {
                assert!(view.as_ref().unwrap().current().unwrap().dirty());
                assert_eq!(
                    fs::read_to_string(project.join("Notes 東京.md")).unwrap(),
                    INDIGO.replace('\n', "\r\n")
                );
                self.snapshot(ctx, "conflict");
                ""
            }
            (13, 18) if self.output.join("conflict.png").exists() => {
                for pressed in [true, false] {
                    self.input.push(Event::Key {
                        key: eframe::egui::Key::Q,
                        physical_key: None,
                        pressed,
                        repeat: false,
                        modifiers: Modifiers::COMMAND,
                    });
                }
                ""
            }
            (13, 19) => "Keep editing",
            (13, 20) if !quitting && draft == Some(AMBER) => "Close file",
            (13, 21) if view.as_ref().is_some_and(|w| w.confirming) => "Discard edits",
            (13, 22) if draft.is_none() && clean => "Hide files",
            (13, 23) if !shown => return false,
            (32, 2) if draft == Some(INDIGO) => "Hide files",
            (32, 3) if !shown => return false,
            _ => return true,
        };
        if !hit.is_empty() {
            let Some(&pos) = app.manager.targets.get(hit) else {
                return true;
            };
            if self.target.replace(pos) != Some(pos) {
                return true;
            }
            self.target = None;
            self.click(pos);
        }
        self.answer_step += 1;
        eprintln!("Native smoke step {} files {}", self.step, self.answer_step);
        true
    }
}
