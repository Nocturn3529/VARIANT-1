use super::*;
use crate::workbench::Owner;
use eframe::egui::Key;

const ORIGINAL: &str = "# Field notes\n\n";

fn local_project(expected: PathBuf) -> PathBuf {
    let absolute = expected.canonicalize().unwrap();
    assert_eq!(absolute, expected);
    let raw = absolute.to_str().unwrap();
    let drive = raw.strip_prefix(r"\\?\").unwrap_or(raw);
    assert!(matches!(drive.as_bytes(),[letter,b':',b'\\',..] if letter.is_ascii_alphabetic()));
    let project = PathBuf::from(drive);
    assert_eq!(project.canonicalize().unwrap(), absolute);
    project
}

impl Smoke {
    fn try_file_edit(&mut self) {
        self.input.push(Event::Text("attempted edit".into()));
        self.input.push(Event::Paste("attempted paste".into()));
        for pressed in [true, false] {
            self.input.push(Event::Key {
                key: Key::S,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: Modifiers {
                    ctrl: true,
                    command: true,
                    ..Modifiers::NONE
                },
            });
        }
    }

    pub(super) fn files(&mut self, app: &mut Desktop, ctx: &Context) -> bool {
        let project = local_project(self.fixture_root().join("Field notes"));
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
        let shown = app.files.open;
        let view = shown.then(|| app.files.workspace(&owner));
        let tab = view.as_ref().and_then(|w| w.current());
        if let Some(file) = tab {
            assert_eq!(file.path, PathBuf::from("Notes 東京.md"));
            assert_eq!(file.text(), ORIGINAL);
            assert!(!file.dirty());
            for name in ["Edit file", "Save file", "Discard edits", "Review changes"] {
                assert!(!app.manager.targets.contains_key(name));
            }
        }
        let hit = match (self.step, self.answer_step) {
            (13 | 32, 0) if app.deck.active == self.first => "Project files",
            (13 | 32, 1) if view.as_ref().is_some_and(|w| w.listing.is_some()) => "File row 0",
            (13, 2) if tab.is_some() => "Read file",
            (13, 3) if tab.is_some() => {
                self.try_file_edit();
                ""
            }
            (13, 4) if tab.is_some() && self.input.is_empty() => {
                self.snapshot(ctx, "files");
                ""
            }
            (13, 5) if self.output.join("files.png").exists() => "Close file",
            (13, 6) if view.as_ref().is_some_and(|w| w.tabs.is_empty()) => {
                app.change(Some(&self.second));
                ""
            }
            (13, 7)
                if app.deck.active == self.second
                    && view
                        .as_ref()
                        .is_some_and(|w| w.listing.is_some() && w.tabs.is_empty()) =>
            {
                "File row 0"
            }
            (13, 8) if app.deck.active == self.second && tab.is_some() => {
                app.change(Some(&self.first));
                ""
            }
            (13, 9)
                if app.deck.active == self.first
                    && view.as_ref().is_some_and(|w| w.tabs.is_empty()) =>
            {
                "Hide files"
            }
            (32, 2) if tab.is_some() => "Hide files",
            (13, 10) | (32, 3) if !shown => return false,
            _ => return true,
        };
        if !hit.is_empty() {
            let Some(&at) = app.manager.targets.get(hit) else {
                return true;
            };
            if self.target.replace(at) != Some(at) {
                return true;
            }
            self.target = None;
            self.click(at);
        }
        self.answer_step += 1;
        eprintln!("Native smoke step {} files {}", self.step, self.answer_step);
        true
    }
}
