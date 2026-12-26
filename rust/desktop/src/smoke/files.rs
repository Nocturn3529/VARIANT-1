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
            // A newly assigned project opens its own Files pane automatically.
            // Exercise the manual toggle as well before opening the first draft.
            (13, 0) | (32, 0) if app.deck.active == self.first && shown => "Project files",
            (13, 1) | (32, 1) if !shown => "Project files",
            // Preview a saved document before allocating an editor, then find
            // the same line using the project search and return to the tree.
            (13, 2) if view.as_ref().is_some_and(|w| w.listing.is_some()) => "Toggle preview",
            (13, 3) if draft.is_none() => "File row 0",
            (13, 4)
                if draft.is_none()
                    && app.manager.targets.contains_key("Open preview in editor") =>
            {
                self.snapshot(ctx, "file-preview");
                ""
            }
            (13, 5) if draft.is_none() && self.output.join("file-preview.png").exists() => {
                "Open preview in editor"
            }
            (13, 6) if draft == Some("# Field notes\n\n") => "Browse files",
            (13, 7) if draft.is_none() => "Filter loaded files",
            (13, 8) => "Search project",
            (13, 9) => "Search file contents",
            (13, 10) => "Project query",
            (13, 11) => {
                self.input.push(Event::Text("Field notes".into()));
                ""
            }
            (13, 12) => "Run project search",
            (13, 13)
                if view
                    .as_ref()
                    .and_then(|w| w.search.as_ref())
                    .and_then(|q| q.results.as_ref())
                    .is_some_and(|r| r.hits.len() == 1 && r.hits[0].line == Some(1)) =>
            {
                "Project result 0"
            }
            (13, 14) if draft == Some("# Field notes\n\n") && clean => "Browse files",
            (13, 15) if draft.is_none() => "Back to file tree",
            (13, 16) => "Filter loaded files",
            (13, 17) | (32, 2) if view.as_ref().is_some_and(|w| w.listing.is_some()) => {
                "File row 0"
            }
            (13, 18) if draft == Some("# Field notes\n\n") => "Edit file",
            (13, 19) => {
                self.replace_editor(AMBER);
                ""
            }
            (13, 20) if draft == Some(AMBER) => {
                self.snapshot(ctx, "files");
                ""
            }
            (13, 21) if self.output.join("files.png").exists() => "Browse files",
            (13, 22) if draft.is_none() => "File row 0",
            (13, 23) if draft == Some(AMBER) => {
                assert_eq!(view.unwrap().tabs.len(), 1);
                "Hide right panel"
            }
            (13, 24) if app.manager.targets.contains_key("Show right panel") => {
                assert_eq!(draft, Some(AMBER));
                assert!(!app.manager.targets.contains_key("Edit file"));
                app.change(Some(&self.second));
                ""
            }
            (13, 25) if app.deck.active == self.second && shown => {
                assert!(draft.is_none());
                ""
            }
            (13, 26) if app.deck.active == self.second && draft.is_none() => "File row 0",
            (13, 27) if draft == Some("# Field notes\n\n") => "Edit file",
            (13, 28) => {
                self.replace_editor(INDIGO);
                ""
            }
            (13, 29) if draft == Some(INDIGO) => "Save file",
            (13, 30)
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
            (13, 31) if app.deck.active == self.first => {
                assert_eq!(draft, Some(AMBER));
                assert!(!app.manager.targets.contains_key("Edit file"));
                "Show right panel"
            }
            (13, 32) if app.deck.active == self.first && draft == Some(AMBER) => "Save file",
            (13, 33) if draft == Some(AMBER) && view.as_ref().unwrap().error.is_some() => {
                assert!(view.as_ref().unwrap().current().unwrap().dirty());
                assert_eq!(
                    fs::read_to_string(project.join("Notes 東京.md")).unwrap(),
                    INDIGO.replace('\n', "\r\n")
                );
                self.snapshot(ctx, "conflict");
                ""
            }
            (13, 34) if self.output.join("conflict.png").exists() => {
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
            (13, 35) => "Keep editing",
            (13, 36) if !quitting && draft == Some(AMBER) => "Close file",
            (13, 37) if view.as_ref().is_some_and(|w| w.confirming) => "Discard edits",
            (13, 38) if draft.is_none() && clean => "Hide files",
            (13, 39) if !shown => return false,
            (32, 3) if draft == Some(INDIGO) => "Hide files",
            (32, 4) if !shown => return false,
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
