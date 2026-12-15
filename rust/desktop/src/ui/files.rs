use super::{sidebar::Manager, *};
use crate::workbench::{Action, Owner, Workspace};
use std::path::Path;

impl Desktop {
    #[cfg(not(windows))]
    pub(super) fn confirm_quit(&mut self) -> bool {
        self.files.quitting =
            !self.files.allow_close && (self.files.busy() || self.files.dirty_count() > 0);
        self.files.quitting
    }

    #[cfg(not(windows))]
    pub(super) fn changes_owner(&self) -> Option<Owner> {
        if !self.files.changes.open || !self.deck.ready() {
            return None;
        }
        self.deck
            .sessions
            .iter()
            .find(|item| item.id == self.deck.active)
            .filter(|item| self.deck.local_project(item))
            .and_then(Owner::from_chat)
    }

    pub(super) fn poll_files(&mut self, ctx: &Context) {
        #[cfg(not(windows))]
        self.files
            .changes
            .poll(self.changes_owner().as_ref(), self.deck.epoch);
        self.files.poll();
        let busy = self.files.busy();
        #[cfg(not(windows))]
        let busy = busy || self.files.changes.busy();
        if busy {
            ctx.request_repaint_after(Duration::from_millis(24));
        }
        #[cfg(not(windows))]
        if ctx.input(|i| i.viewport().close_requested()) && self.confirm_quit() {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
        }
    }

    #[cfg(not(windows))]
    pub(super) fn quit_with_drafts(&mut self, ctx: &Context) {
        let count = self.files.dirty_count();
        let mut discard = false;
        let modal = Modal::new(Id::unique("quit-with-edits")).show(ctx, |ui| {
            ui.set_width(330.);
            if self.files.busy() {
                ui.heading("Finishing file operation…");
            } else if count > 0 {
                ui.heading("Discard unsaved edits?");
                ui.label(if count == 1 {
                    "One file has unsaved edits.".to_owned()
                } else {
                    format!("{count} files have unsaved edits across your chats.")
                });
            } else {
                discard = true;
            }
            ui.add_space(10.);
            ui.horizontal(|ui| {
                let keep = ui.button("Keep editing");
                self.manager.watch("Keep editing", &keep);
                if keep.clicked() {
                    self.files.quitting = false;
                }
                if !self.files.busy() && ui.button("Discard and quit").clicked() {
                    discard = true;
                }
            });
        });
        if discard {
            self.files.allow_close = true;
            self.files.quitting = false;
            ctx.send_viewport_cmd(ViewportCommand::Close);
        } else if modal.should_close() {
            self.files.quitting = false;
        }
    }

    pub(super) fn files_panel(&mut self, ui: &mut Ui, rect: Rect, review: bool) {
        let mut panel = sub(
            ui,
            rect.shrink2(vec2(12., 10.)),
            if review { "changes" } else { "files" },
        );
        let ui = &mut panel;
        let item = self
            .deck
            .sessions
            .iter()
            .find(|item| item.id == self.deck.active && !item.archived);
        let Some(item) = item.filter(|_| self.deck.ready()) else {
            ui.weak("Waiting for the current chat…");
            return;
        };
        let local = self.deck.local_project(item);
        let Some(owner) = local.then_some(item).and_then(Owner::from_chat) else {
            ui.add_space(12.);
            ui.weak(if local {
                "Choose a project for this chat to browse its files."
            } else {
                "Choose a project folder on this computer to browse this chat’s files."
            });
            if ui.button("Choose project folder").clicked() {
                self.deck.library.edit = Some(crate::library::Edit::new(item));
                #[cfg(windows)]
                {
                    self.manager.focus_path = true;
                }
            }
            return;
        };
        let project = Path::new(&item.root)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(&item.root);
        ui.add(Label::new(RichText::new(project).small().color(MUTED)).truncate())
            .on_hover_text(&item.root);
        ui.add_space(5.);
        ui.separator();
        if self.files.busy() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.weak("Working…");
            });
            ui.disable();
        }
        #[cfg(not(windows))]
        if review {
            ui.push_id(&owner, |ui| {
                super::changes::show(
                    ui,
                    &mut self.manager,
                    &mut self.files.changes,
                    &owner,
                    self.deck.epoch,
                )
            });
            return;
        }
        let state = self.files.workspace(&owner);
        let mut action = None;
        ui.push_id(&owner, |ui| {
            if let Some(error) = &state.error {
                ui.colored_label(Color32::from_rgb(255, 170, 153), error);
            }
            file_tabs(ui, &mut self.manager, state, &mut action);
            if let Some(index) = state.active {
                editor(ui, &mut self.manager, state, index, &mut action);
            } else {
                directory(ui, &mut self.manager, state, &mut action);
            }
        });
        if let Some(action) = action {
            self.files.start(&owner, action);
            ui.ctx().request_repaint();
        }
    }
}

fn file_tabs(ui: &mut Ui, manager: &mut Manager, state: &Workspace, action: &mut Option<Action>) {
    if state.tabs.is_empty() {
        return;
    }
    ui.horizontal(|ui| {
        let files = ui.add(Button::new("Browse").selected(state.active.is_none()));
        manager.watch("Browse files", &files);
        if files.clicked() {
            *action = Some(Action::Select(None));
        }
        ScrollArea::horizontal()
            .id_salt("file tabs")
            .auto_shrink([false, true])
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    for (index, tab) in state.tabs.iter().enumerate() {
                        let active = state.active == Some(index);
                        let name = tab.path.file_name().unwrap_or_default().to_string_lossy();
                        let name = if tab.dirty() {
                            format!("• {name}")
                        } else {
                            name.into_owned()
                        };
                        let response = ui
                            .add(Button::new(name).selected(active))
                            .on_hover_text(tab.path.display().to_string());
                        if response.clicked() {
                            *action = Some(Action::Select(Some(index)));
                        }
                    }
                });
            });
    });
    ui.add_space(4.);
}

fn directory(ui: &mut Ui, _manager: &mut Manager, state: &Workspace, action: &mut Option<Action>) {
    #[cfg(windows)]
    ui.weak("Read only · UTF-8 text up to 512 KiB");
    let listing = state.listing.as_ref();
    let path = listing
        .map(|l| l.path.as_path())
        .unwrap_or_else(|| Path::new(""));
    ui.horizontal(|ui| {
        if ui
            .add_enabled(path.parent().is_some(), Button::new("Up"))
            .clicked()
        {
            *action = Some(Action::Up);
        }
        if ui.button("Refresh").clicked() {
            *action = Some(Action::Refresh);
        }
        let label = if path.as_os_str().is_empty() {
            "Project".to_owned()
        } else {
            path.display().to_string()
        };
        ui.add(Label::new(RichText::new(&label).color(MUTED).small()).truncate())
            .on_hover_text(label);
    });
    ui.add_space(5.);
    let Some(listing) = listing else {
        return;
    };
    if listing.omitted {
        ui.weak("Some entries are hidden or exceed the listing limit.");
    }
    if listing.entries.is_empty() {
        ui.weak("No files to show.");
        return;
    }
    ScrollArea::vertical().id_salt(("tree", path)).show_rows(
        ui,
        23.,
        listing.entries.len(),
        |ui, rows| {
            for index in rows {
                let entry = &listing.entries[index];
                let (row, hit) =
                    ui.allocate_exact_size(vec2(ui.available_width(), 23.), Sense::click());
                let p = ui.painter();
                if hit.hovered() || hit.has_focus() {
                    p.rect_filled(row, 4., EDGE);
                }
                if entry.folder {
                    symbol(p, row.left_center() + vec2(13., 0.), Icon::Folder, MUTED);
                } else {
                    p.rect_stroke(
                        Rect::from_center_size(row.left_center() + vec2(13., 0.), vec2(10., 13.)),
                        1.,
                        Stroke::new(1., MUTED),
                        StrokeKind::Inside,
                    );
                }
                fit(
                    p,
                    Rect::from_min_max(row.min + vec2(28., 0.), row.max - vec2(4., 0.)),
                    &entry.name,
                    13.,
                    PAPER,
                );
                hit.widget_info(|| WidgetInfo::labeled(Role::Button, hit.enabled(), &entry.name));
                #[cfg(feature = "smoke")]
                _manager.watch(&format!("File row {index}"), &hit);
                if hit
                    .on_hover_text(&entry.name)
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .clicked()
                {
                    *action = Some(Action::Open(index));
                }
            }
        },
    );
}

fn editor(
    ui: &mut Ui,
    manager: &mut Manager,
    state: &mut Workspace,
    index: usize,
    action: &mut Option<Action>,
) {
    let tab = &mut state.tabs[index];
    let dirty = tab.dirty();
    if tab.path.components().count() > 1 {
        let path = tab.path.display().to_string();
        ui.add(Label::new(RichText::new(&path).small().monospace().color(MUTED)).truncate())
            .on_hover_text(path);
    }
    ui.horizontal(|ui| {
        #[cfg(not(windows))]
        if state.confirming {
            let discard = ui.button("Discard edits");
            manager.watch("Discard edits", &discard);
            if discard.clicked() {
                *action = Some(Action::Discard);
            }
            if ui.button("Keep editing").clicked() {
                *action = Some(Action::Keep);
            }
            return;
        }
        #[cfg(not(windows))]
        {
            let save = ui.add_enabled(dirty, Button::new("Save"));
            manager.watch("Save file", &save);
            if save.clicked() {
                *action = Some(Action::Save);
            }
        }
        if ui.add_enabled(!dirty, Button::new("Reload")).clicked() {
            *action = Some(Action::Reload);
        }
        let close = ui.button("Close tab");
        manager.watch("Close file", &close);
        if close.clicked() {
            *action = Some(Action::Close);
        }
    });
    ui.add_space(5.);
    let id = Id::unique(("file-editor", tab.id));
    let height = (ui.available_height() - 24.).max(45.);
    Frame::new()
        .fill(INK)
        .corner_radius(5.)
        .inner_margin(8)
        .show(ui, |ui| {
            let height = (height - 16.).max(22.);
            ScrollArea::vertical()
                .id_salt(tab.id)
                .auto_shrink([false, false])
                .max_height(height)
                .show(ui, |ui| {
                    let width = ui.available_width();
                    #[cfg(windows)]
                    let mut text = tab.text();
                    #[cfg(windows)]
                    let buffer: &mut dyn TextBuffer = &mut text;
                    #[cfg(not(windows))]
                    let buffer: &mut dyn TextBuffer = &mut tab.draft;
                    let response = ui.add_sized(
                        [width, height],
                        TextEdit::multiline(buffer)
                            .id(id)
                            .code_editor()
                            .desired_width(width)
                            .font(TextStyle::Monospace)
                            .frame(Frame::NONE),
                    );
                    #[cfg(windows)]
                    manager.watch("Read file", &response);
                    #[cfg(not(windows))]
                    manager.watch("Edit file", &response);
                    #[cfg(not(windows))]
                    if response.has_focus()
                        && response.enabled()
                        && !state.confirming
                        && ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::S))
                    {
                        *action = Some(Action::Save);
                    }
                });
        });
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(if cfg!(windows) {
                "Read only"
            } else if tab.dirty() {
                "Unsaved changes"
            } else {
                "Saved"
            })
            .small()
            .color(if tab.dirty() { PAPER } else { MUTED }),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(RichText::new("UTF-8").small().color(MUTED));
        });
    });
}
