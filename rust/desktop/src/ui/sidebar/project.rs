use super::*;

pub(super) enum FolderAction {
    Apply,
    Refresh,
    #[cfg(target_os = "macos")]
    Browse,
    None,
}

#[cfg(target_os = "macos")]
pub(super) struct FolderPicker {
    chat: String,
    epoch: u64,
    mode: Folder,
    result: std::sync::mpsc::Receiver<Option<String>>,
}

impl Manager {
    #[cfg(target_os = "macos")]
    pub(super) fn pick_folder(&mut self, ctx: &Context, chat: &str, epoch: u64, mode: Folder) {
        self.picker = Some(FolderPicker {
            chat: chat.into(),
            epoch,
            mode,
            result: open_folder(ctx.clone()),
        });
    }

    #[cfg(target_os = "macos")]
    pub(super) fn poll_folder(&mut self, edit: &mut Edit, epoch: u64, mode: Folder) -> bool {
        let Some(picker) = &self.picker else {
            return false;
        };
        if picker.chat != edit.original.id
            || picker.epoch != epoch
            || picker.mode != mode
            || edit.busy()
        {
            self.picker = None;
            return false;
        }
        match picker.result.try_recv() {
            Err(std::sync::mpsc::TryRecvError::Empty) => return true,
            Ok(Some(path)) => edit.root = path,
            _ => {}
        }
        self.picker = None;
        false
    }

    pub(super) fn project_editor(
        &mut self,
        ui: &mut Ui,
        edit: &mut Edit,
        mode: Folder,
        busy: bool,
        files_locked: bool,
    ) -> FolderAction {
        ui.weak("Project folder");
        match mode {
            Folder::Blocked(hint) => {
                ui.label(hint);
                return FolderAction::None;
            }
            Folder::Refresh => {
                if !edit.busy() {
                    ui.label("Refresh this chat’s folder before changing it.");
                    if ui.button("Refresh project").clicked() {
                        return FolderAction::Refresh;
                    }
                }
                return FolderAction::None;
            }
            Folder::Select(_) => {
                ui.label("The saved folder is on another platform. Choose its replacement on this computer.");
            }
            Folder::Standard => {}
        }
        let width = ui.available_width();
        let mut action = FolderAction::None;
        ui.horizontal(|ui| {
            let entry = ui.add_sized(
                [
                    width - if cfg!(target_os = "macos") { 86. } else { 0. },
                    28.,
                ],
                TextEdit::singleline(&mut edit.root).hint_text("Full path to a folder"),
            );
            #[cfg(feature = "smoke")]
            self.targets.insert("Folder".into(), entry.rect.center());
            if self.focus_path {
                entry.request_focus();
                self.focus_path = false;
            }
            #[cfg(target_os = "macos")]
            if ui.button("Browse…").clicked() {
                action = FolderAction::Browse;
            }
        });
        if edit.root == edit.original.root {
            if mode == Folder::Standard
                && !edit.root.is_empty()
                && ui.small_button("Remove folder…").clicked()
            {
                edit.root.clear();
            }
            return action;
        }
        let folder_hint = if files_locked {
            if cfg!(target_os = "windows") {
                "Wait for the project files to load before changing folders."
            } else {
                "Finish saving or discard file edits before changing folders."
            }
        } else if busy {
            "Finish the current turn before changing folders."
        } else {
            "Changing folders can restart this chat’s Python session and clear variables in memory."
        };

        ui.label(RichText::new(folder_hint).size(12.).color(MUTED));
        ui.horizontal(|ui| {
            let apply = ui.add_enabled(
                !busy && !files_locked,
                Button::new(if edit.root.is_empty() {
                    "Remove folder"
                } else {
                    "Apply folder"
                }),
            );
            #[cfg(feature = "smoke")]
            self.targets.insert("Apply".into(), apply.rect.center());
            if apply.clicked() {
                action = FolderAction::Apply;
            }
            if ui.button("Cancel change").clicked() {
                edit.root.clone_from(&edit.original.root)
            }
        });
        action
    }
}

#[cfg(target_os = "macos")]
fn open_folder(ctx: Context) -> std::sync::mpsc::Receiver<Option<String>> {
    use objc2_app_kit::{NSModalResponseOK, NSOpenPanel};
    let panel = NSOpenPanel::openPanel(objc2::MainThreadMarker::new().expect("Main thread"));
    panel.setCanChooseDirectories(true);
    panel.setCanChooseFiles(false);
    panel.setAllowsMultipleSelection(false);
    let (tx, rx) = std::sync::mpsc::channel();
    let selected = panel.clone();
    let done = block2::RcBlock::new(move |response| {
        let folder = if response == NSModalResponseOK {
            selected.URL().and_then(|v| v.path()).map(|v| v.to_string())
        } else {
            None
        };
        let _ = tx.send(folder);
        ctx.request_repaint();
    });
    panel.beginWithCompletionHandler(&done);
    rx
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deck::Summary;
    use serde_json::json;

    fn editor() -> Edit {
        Edit::new(&Summary::from_list(
            &json!({"id":"a","project_rebind_required":true,
            "project_revision":7,"project":null}),
        ))
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn late_picker_results_cannot_move_between_chats_connections_or_revisions() {
        for (chat, epoch, mode, keep) in [
            ("a", 1, Folder::Select(7), true),
            ("b", 1, Folder::Select(7), false),
            ("a", 2, Folder::Select(7), false),
            ("a", 1, Folder::Select(8), false),
            ("a", 1, Folder::Refresh, false),
            ("a", 1, Folder::Standard, false),
        ] {
            let mut edit = editor();
            let (tx, result) = std::sync::mpsc::channel();
            let mut manager = Manager {
                picker: Some(FolderPicker {
                    chat: chat.into(),
                    epoch,
                    mode,
                    result,
                }),
                ..Default::default()
            };
            tx.send(Some("/New project".into())).unwrap();
            assert!(!manager.poll_folder(&mut edit, 1, Folder::Select(7)));
            assert_eq!(edit.root, if keep { "/New project" } else { "" });
            assert!(manager.picker.is_none());
        }
    }

    #[test]
    fn moved_folder_shows_one_explicit_action_and_no_unbind_or_stale_path() {
        for width in [280., 340., 395.] {
            for mode in [Folder::Select(7), Folder::Refresh] {
                let ctx = Context::default();
                let mut manager = Manager::default();
                let mut edit = editor();
                edit.root = "/Local project".into();
                let mut click = None;
                let mut acted = false;
                for _ in 0..2 {
                    let mut input = RawInput {
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 400.))),
                        ..Default::default()
                    };
                    if let Some(pos) = click {
                        input.events.push(Event::PointerMoved(pos));
                        for pressed in [true, false] {
                            input.events.push(Event::PointerButton {
                                pos,
                                button: PointerButton::Primary,
                                pressed,
                                modifiers: Modifiers::NONE,
                            });
                        }
                    }
                    let mut output = ctx.run_ui(input, |ui| {
                        let action = manager.project_editor(ui, &mut edit, mode, false, false);
                        if !matches!(action, FolderAction::None) {
                            assert!(click.is_some());
                            assert!(matches!(
                                (action, mode),
                                (FolderAction::Apply, Folder::Select(7))
                                    | (FolderAction::Refresh, Folder::Refresh)
                            ));
                            assert!(!acted);
                            acted = true;
                        }
                    });
                    output.textures_delta.clear();
                    let button = if mode == Folder::Refresh {
                        "Refresh project"
                    } else {
                        "Apply folder"
                    };
                    for shape in output.shapes {
                        if let Shape::Text(text) = shape.shape {
                            let label = text.galley.text();
                            assert!(!label.contains("Remove folder"));
                            if mode == Folder::Refresh {
                                assert!(
                                    !label.contains("/Local project") && label != "Apply folder"
                                );
                            }
                            if label == button {
                                let pos = text.visual_bounding_rect().center();
                                assert!(shape.clip_rect.contains(pos) && pos.x < width);
                                click = Some(pos);
                            }
                        }
                    }
                    assert!(click.is_some());
                }
                assert!(acted);
            }
        }
    }
}
