use super::*;
#[cfg(target_os = "macos")]
use crate::workbench::Selection;
#[cfg(target_os = "macos")]
use std::sync::mpsc::{self, Receiver, TryRecvError};

enum State {
    Reader(Box<reader::Reader>),
    #[cfg(target_os = "macos")]
    Trash(Box<Selection>),
    #[cfg(target_os = "macos")]
    Error(&'static str),
    #[cfg(target_os = "macos")]
    Rename {
        selected: Box<Selection>,
        draft: String,
        focus: bool,
    },
    #[cfg(target_os = "macos")]
    Finder {
        path: Receiver<std::io::Result<std::path::PathBuf>>,
        start: std::time::Instant,
    },
}

pub(in crate::ui) struct Preview {
    pub(super) owner: Owner,
    pub(super) epoch: u64,
    #[cfg(target_os = "macos")]
    name: String,
    state: State,
}

impl Preview {
    pub(super) fn browse(owner: Owner, epoch: u64) -> Self {
        Self {
            #[cfg(target_os = "macos")]
            name: String::new(),
            owner,
            epoch,
            state: State::Reader(Box::default()),
        }
    }

    pub(super) fn browsing(&self) -> bool {
        matches!(self.state, State::Reader(_))
    }

    pub(super) fn reader(&mut self) -> Option<&mut reader::Reader> {
        match &mut self.state {
            State::Reader(reader) => Some(reader),
            #[cfg(target_os = "macos")]
            _ => None,
        }
    }

    #[cfg(target_os = "macos")]
    pub(super) fn trash(selected: Selection, epoch: u64) -> Self {
        Self {
            owner: selected.owner.clone(),
            epoch,
            name: selected.name().to_owned(),
            state: State::Trash(Box::new(selected)),
        }
    }

    #[cfg(target_os = "macos")]
    pub(super) fn rename(selected: Selection, epoch: u64) -> Self {
        let name = selected.name().to_owned();
        let owner = selected.owner.clone();
        let state = State::Rename {
            selected: Box::new(selected),
            draft: name.clone(),
            focus: true,
        };
        Self {
            owner,
            name,
            epoch,
            state,
        }
    }

    #[cfg(target_os = "macos")]
    pub(super) fn finder(selected: Selection, epoch: u64, ctx: Context) -> Self {
        let (send, path) = mpsc::channel();
        let name = selected.name().to_owned();
        let owner = selected.owner.clone();
        let _ = std::thread::Builder::new()
            .name("verify-selection".into())
            .spawn(move || {
                let _ = send.send(selected.verified_path());
                ctx.request_repaint();
            });
        Self {
            owner,
            name,
            epoch,
            state: State::Finder {
                path,
                start: std::time::Instant::now(),
            },
        }
    }

    #[cfg(target_os = "macos")]
    pub(super) fn needs_visible_files(&self) -> bool {
        matches!(self.state, State::Finder { .. } | State::Trash(_))
    }

    #[cfg(target_os = "macos")]
    pub(super) fn show(&mut self, ui: &mut Ui) -> Option<Action> {
        let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 26.), Sense::hover());
        let button = Rect::from_center_size(bar.right_center() - vec2(12., 0.), Vec2::splat(24.));
        if tool(ui, "Back to files", button, Icon::Close, false).clicked() {
            return Some(Action::Select(None));
        }
        fit(
            ui.painter(),
            Rect::from_min_max(bar.min, bar.max - vec2(28., 0.)),
            &self.name,
            12.,
            PAPER,
        );
        match &mut self.state {
            State::Reader(_) => return None,
            State::Error(error) => {
                ui.weak(*error);
            }
            #[cfg(target_os = "macos")]
            State::Trash(selected) => {
                ui.strong("Move this item to Trash?");
                ui.add(Label::new(selected.relative().display().to_string()).wrap());
                ui.label(
                    "Folders include all their contents. To restore the item, use Finder’s Trash.",
                );
                if ui.button("Cancel").clicked() {
                    return Some(Action::Select(None));
                }
                if ui.button("Move to Trash").clicked() {
                    return Some(Action::Trash(selected.clone()));
                }
            }
            #[cfg(target_os = "macos")]
            State::Rename {
                selected,
                draft,
                focus,
            } => {
                ui.label("New name");
                let input = ui.add(
                    TextEdit::singleline(draft)
                        .char_limit(255)
                        .desired_width(f32::INFINITY),
                );
                if std::mem::take(focus) {
                    input.request_focus();
                }
                let enter = input.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                let valid = !draft.is_empty()
                    && draft.len() <= 255
                    && draft.trim() == draft
                    && !matches!(draft.as_str(), "." | "..")
                    && !draft.contains(['/', '\\', ':'])
                    && !draft.chars().any(char::is_control);
                let enabled = valid && *draft != self.name;
                if !valid {
                    ui.weak("Enter one file or folder name of up to 255 bytes.");
                }
                return ui
                    .horizontal_wrapped(|ui| {
                        if ui.add_enabled(enabled, Button::new("Rename")).clicked()
                            || (ui.is_enabled() && enabled && enter)
                        {
                            Some(Action::Rename(selected.clone(), draft.clone()))
                        } else if ui.button("Cancel").clicked() {
                            Some(Action::Select(None))
                        } else {
                            None
                        }
                    })
                    .inner;
            }
            #[cfg(target_os = "macos")]
            State::Finder { path, start } => {
                use objc2_app_kit::NSWorkspace;
                use objc2_foundation::NSString;
                if !ui.is_enabled() || start.elapsed() > Duration::from_secs(3) {
                    return Some(Action::Select(None));
                }
                match path.try_recv() {
                    Err(TryRecvError::Empty) => {
                        ui.spinner();
                    }
                    result => {
                        if let Ok(Ok(path)) = result
                            && let Some(path) = path.to_str()
                            && NSWorkspace::sharedWorkspace().selectFile_inFileViewerRootedAtPath(
                                Some(&NSString::from_str(path)),
                                &NSString::from_str(""),
                            )
                        {
                            return Some(Action::Select(None));
                        }
                        self.state =
                            State::Error("Couldn’t reveal this item. Refresh Files and try again.");
                    }
                }
            }
        }
        None
    }
}
