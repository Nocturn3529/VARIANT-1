use super::*;
use crate::{ui::folder, workbench::Files};
use std::sync::mpsc::{Receiver, TryRecvError};

// Deliberately separate from the project workspace. No editor, host
// command, file attachment or write action receives this folder.
#[derive(Default)]
pub(in crate::ui) struct Folders {
    pub(super) epoch: u64,
    choosing: Option<Receiver<Option<String>>>,
    tabs: Vec<Folder>,
    selected: Option<usize>,
    reader: Option<reader::Reader>,
}

struct Folder {
    path: String,
    owner: Owner,
    files: Files,
}

impl Folders {
    pub(in crate::ui) fn pick(&mut self, ctx: &Context, epoch: u64) {
        if self.choosing.is_none() {
            self.epoch = epoch;
            self.choosing = Some(folder::open(ctx.clone(), folder::Purpose::Preview));
        }
    }
    pub(in crate::ui) fn dismiss(&mut self) {
        self.selected = None;
        self.reader = None;
    }
    pub(super) fn reveal_preview(&mut self, chat: &str) -> bool {
        let Some(folder) = self.selected.and_then(|i| self.tabs.get_mut(i)) else {
            return false;
        };
        if !folder.matches(chat) {
            return false;
        }
        let state = folder.files.workspace(&folder.owner);
        self.reader
            .get_or_insert_default()
            .follow(state, &folder.owner);
        true
    }
    fn open(&mut self, chat: &str, path: String) {
        self.reader = None;
        if let Some(index) = self.tabs.iter().position(|t| t.path == path) {
            self.selected = Some(index);
        } else if let Some(owner) = Owner::preview(chat, (&path).into()) {
            if self.tabs.len() == 8 {
                self.tabs.remove(0);
            }
            self.selected = Some(self.tabs.len());
            self.tabs.push(Folder {
                path,
                owner,
                files: Files::default(),
            });
        }
    }
    pub(super) fn show(&mut self, ui: &mut Ui, chat: &str, rect: &mut Rect) -> bool {
        if let Some(choosing) = &self.choosing {
            match choosing.try_recv() {
                Err(TryRecvError::Empty) => {}
                Ok(Some(path)) => {
                    self.choosing = None;
                    self.open(chat, path);
                }
                _ => self.choosing = None,
            }
        }
        if self.tabs.is_empty() {
            return false;
        }
        let mut inner = sub(ui, *rect, "folder previews");
        let ui = &mut inner;
        let mut close = None;
        ScrollArea::horizontal().id_salt("folders").show(ui, |ui| {
            ui.horizontal(|ui| {
                for (i, t) in self.tabs.iter().enumerate() {
                    let title = Path::new(&t.path)
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("/");
                    ui.push_id(&t.owner, |ui| {
                        if ui
                            .add(Button::selectable(self.selected == Some(i), title).truncate())
                            .on_hover_text(&t.path)
                            .clicked()
                        {
                            if self.selected != Some(i) {
                                self.reader = None;
                            }
                            self.selected = Some(i);
                        }
                        if ui
                            .small_button("×")
                            .on_hover_text("Close folder preview")
                            .clicked()
                        {
                            close = Some(i);
                        }
                    });
                }
            });
        });
        if let Some(index) = close {
            self.tabs.remove(index);
            if self.selected == Some(index) {
                self.reader = None;
            }
            self.selected = self
                .selected
                .and_then(|i| (i != index).then(|| if i > index { i - 1 } else { i }));
            ui.ctx().request_repaint();
        }
        if let Some(folder) = self.selected.and_then(|i| self.tabs.get_mut(i)) {
            if folder.matches(chat) {
                ui.push_id(folder.owner.clone(), |ui| folder.show(ui, &mut self.reader));
            }
            return true;
        }
        rect.min.y = ui.next_widget_position().y;
        false
    }
}

impl Folder {
    fn matches(&self, chat: &str) -> bool {
        Owner::preview(chat, self.path.clone().into()).as_ref() == Some(&self.owner)
    }

    fn show(&mut self, ui: &mut Ui, reader: &mut Option<reader::Reader>) {
        self.files.poll();
        let state = self.files.workspace(&self.owner);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Read only").color(SECONDARY).size(11.));
            ui.add(
                Label::new(
                    RichText::new(&self.path)
                        .monospace()
                        .size(10.5)
                        .color(MUTED),
                )
                .truncate(),
            )
            .on_hover_text(&self.path);
        });
        if let Some(error) = &state.error {
            ui.weak(error);
        }
        // Reuse the browser and renderer, with a second, independent boundary
        // here: only folder navigation can reach the file task dispatcher.
        match tree::show(
            ui,
            state,
            Path::new(&self.path),
            tree::Access::ReadOnly,
            reader.as_mut(),
        ) {
            Some(Intent::Browse(action)) if tree::navigation(&action, state) => {
                self.files.start(&self.owner, action);
            }
            Some(Intent::Toggle) => {
                if reader.take().is_none() {
                    reader.get_or_insert_default().follow(state, &self.owner);
                }
            }
            Some(Intent::Preview(parent, i)) => {
                if let Some(file) = state.selection(&self.owner, parent, i) {
                    reader.get_or_insert_default().select(file, state);
                    ui.ctx().request_repaint();
                }
            }
            _ => {}
        }
        if self.files.busy() {
            ui.ctx().request_repaint_after(Duration::from_millis(32));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_previews_use_dedicated_read_only_sessions_and_do_not_follow_links() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let text = root.join("readme.txt");
        std::fs::write(&text, "private preview").unwrap();
        std::os::unix::fs::symlink(&text, root.join("alias")).unwrap();
        let path = root.to_string_lossy().into_owned();
        let mut folders = Folders::default();
        folders.open("", path.clone());
        folders.open("first", "relative".into());
        assert!(folders.tabs.is_empty());
        folders.open("first", path.clone());
        folders.dismiss();
        folders.open("first", path);
        assert_eq!(folders.tabs.len(), 1);
        assert_eq!(folders.selected, Some(0));
        let t = &mut folders.tabs[0];
        let wait = |t: &mut Folder| {
            let until = std::time::Instant::now() + Duration::from_secs(3);
            while t.files.busy() {
                assert!(std::time::Instant::now() < until);
                t.files.poll();
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        t.files.workspace(&t.owner);
        wait(t);
        let listing = t.files.workspace(&t.owner).listing.as_ref().unwrap();
        assert_eq!(listing.entries.len(), 1);
        assert_eq!(listing.entries[0].name, "readme.txt");
        t.files.start(&t.owner, Action::Open(0));
        wait(t);
        assert_eq!(t.files.workspace(&t.owner).tabs[0].draft, "private preview");
        t.files.start(&t.owner, Action::Close);
        assert!(!t.files.has_tabs(&t.owner));
        assert_eq!(std::fs::read_to_string(&text).unwrap(), "private preview");
    }
}
