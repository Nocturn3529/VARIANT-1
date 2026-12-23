use super::*;

#[cfg(any(target_os = "linux", windows, test))]
use crate::ui::directory::{Browser, Decision};

#[cfg(any(target_os = "linux", windows, test))]
pub(super) struct Directory {
    target: Target,
    browser: Browser,
}

#[cfg(any(target_os = "linux", windows, test))]
#[derive(PartialEq)]
struct Target {
    editor: uuid::Uuid,
    chat: String,
    active: String,
    epoch: u64,
    main: bool,
    mode: Folder,
    revision: Option<i64>,
    saved: String,
    draft: String,
}

#[cfg(any(target_os = "linux", windows, test))]
impl Target {
    fn capture(edit: &Edit, active: &str, epoch: u64, mode: Folder, main: bool) -> Self {
        Self {
            editor: edit.editor_id,
            chat: edit.original.id.clone(),
            active: active.into(),
            epoch,
            main,
            mode,
            revision: edit.original.project_revision,
            saved: edit.original.root.clone(),
            draft: edit.root.clone(),
        }
    }
}

#[cfg(any(target_os = "linux", windows, test))]
impl Manager {
    pub(super) fn browse_directory(
        &mut self,
        edit: &Edit,
        active: &str,
        epoch: u64,
        mode: Folder,
        main: bool,
    ) {
        if epoch == 0 || edit.busy() || !matches!(mode, Folder::Standard | Folder::Select(_)) {
            return;
        }
        self.directory = Some(Directory {
            target: Target::capture(edit, active, epoch, mode, main),
            browser: Browser::new(&edit.root),
        });
    }

    pub(super) fn directory_dialog(
        &mut self,
        ctx: &Context,
        edit: &mut Edit,
        active: &str,
        epoch: u64,
        mode: Folder,
        main: bool,
    ) {
        let Some(mut pick) = self.directory.take() else {
            return;
        };
        if edit.busy() || pick.target != Target::capture(edit, active, epoch, mode, main) {
            return;
        }
        match pick.browser.show(ctx, "Choose a project folder", false) {
            Decision::Pending => self.directory = Some(pick),
            Decision::Cancel => (),
            Decision::Selected(path) => edit.root = path,
        }
    }
}

pub(super) enum FolderAction {
    Apply,
    Refresh,
    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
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
            result: crate::ui::folder::open(ctx.clone(), crate::ui::folder::Purpose::Project),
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
        _permitted: bool,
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
                    width
                        - if cfg!(any(target_os = "macos", target_os = "linux", windows)) {
                            86.
                        } else {
                            0.
                        },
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
            #[cfg(any(target_os = "linux", windows))]
            if ui
                .add_enabled(_permitted && !busy && !files_locked, Button::new("Browse…"))
                .on_disabled_hover_text(
                    "Wait for the chat to be ready and finish pending work first.",
                )
                .clicked()
            {
                action = FolderAction::Browse;
            }
        });
        if files_locked
            && (edit.root != edit.original.root || cfg!(any(target_os = "linux", windows)))
        {
            let message = if cfg!(target_os = "macos") {
                "Finish saving or discard file edits before changing folders."
            } else {
                "Wait for file operations to finish. Save or discard unsaved changes before switching folders."
            };
            ui.label(RichText::new(message).size(12.).color(MUTED));
        }
        if edit.root == edit.original.root {
            if mode == Folder::Standard
                && !edit.root.is_empty()
                && ui.small_button("Remove folder…").clicked()
            {
                edit.root.clear();
            }
            return action;
        }
        let folder_hint = if busy {
            "Finish the current turn before changing folders."
        } else {
            "Changing folders can restart this chat’s Python session and clear variables in memory."
        };

        if !files_locked {
            ui.label(RichText::new(folder_hint).size(12.).color(MUTED));
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deck::Summary;
    use serde_json::json;

    #[test]
    fn only_the_original_editor_and_target_receive_the_path() {
        let ctx = Context::default();
        for scenario in [
            "keep", "editor", "epoch", "chat", "mode", "draft", "binding", "revision", "owner",
            "active", "busy",
        ] {
            let mut manager = Manager::default();
            let mut edit = editor();
            let mut active = "a";
            let mut mode = Folder::Select(7);
            let mut epoch = 1;
            let mut main = true;
            manager.browse_directory(&edit, active, epoch, mode, main);
            manager.directory.as_mut().unwrap().browser = Browser::verified("Local selection");
            match scenario {
                "editor" => edit = editor(),
                "epoch" => epoch += 1,
                "chat" => edit.original.id = "b".into(),
                "mode" => mode = Folder::Select(8),
                "draft" => edit.root = "Replacement".into(),
                "binding" => edit.original.root = "Changed".into(),
                "revision" => edit.original.project_revision = Some(8),
                "owner" => main = false,
                "active" => active = "b",
                "busy" => {
                    assert!(edit.submit(Action::Pin).is_some());
                }
                _ => {}
            }
            let prior = edit.root.clone();
            let mut output = ctx.run_ui(RawInput::default(), |ui| {
                manager.directory_dialog(ui.ctx(), &mut edit, active, epoch, mode, main);
            });
            output.textures_delta.clear();
            assert!(manager.directory.is_none());
            assert_eq!(
                edit.root,
                if scenario == "keep" {
                    "Local selection"
                } else {
                    &prior
                },
                "{scenario}"
            );
            assert_eq!(edit.busy(), scenario == "busy");
        }
    }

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
                        let action =
                            manager.project_editor(ui, &mut edit, mode, false, false, true);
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
