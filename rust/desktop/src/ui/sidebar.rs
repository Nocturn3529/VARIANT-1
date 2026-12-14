use super::*;
use crate::library::{Action, Edit};

#[derive(Default)]
pub(crate) struct Manager {
    pub(super) focus_path: bool,
    #[cfg(target_os = "macos")]
    picker: Option<std::sync::mpsc::Receiver<Option<String>>>,
    #[cfg(feature = "smoke")]
    pub targets: std::collections::HashMap<String, Pos2>,
}

impl Manager {
    pub(super) fn watch(&mut self, _name: &str, _response: &Response) {
        #[cfg(feature = "smoke")]
        if _response.enabled() && _response.interact_rect.contains(_response.rect.center()) {
            self.targets
                .insert(_name.to_owned(), _response.rect.center());
        }
    }
}

impl Desktop {
    pub(super) fn history(&mut self, ui: &mut Ui, r: Rect) {
        let p = ui.painter().clone();
        wordmark(&p, &self.logo, pos2(r.left() + 72., r.top() + 14.), 119.);
        let area = |y, h| Rect::from_min_size(r.min + vec2(10., y), vec2(r.width() - 20., h));
        let new = area(39., 31.);
        let response = ui.interact(new, Id::unique("new-chat"), Sense::click());
        if response.hovered() {
            p.rect_filled(new, 5., EDGE);
        }
        symbol(&p, new.left_center() + vec2(15., 0.), Icon::Plus, PAPER);
        label(
            &p,
            new.left_center() + vec2(31., 0.),
            "New chat",
            13.5,
            PAPER,
        );
        p.text(
            new.right_center() - vec2(9., 0.),
            Align2::RIGHT_CENTER,
            if cfg!(target_os = "macos") {
                "⌘ N"
            } else {
                "Ctrl N"
            },
            FontId::proportional(11.),
            MUTED,
        );
        if response.on_hover_cursor(CursorIcon::PointingHand).clicked() {
            self.change(None)
        }
        let jobs = area(73., 31.);
        let automation = ui.interact(jobs, Id::unique("automations"), Sense::click());
        if automation.hovered() || automation.has_focus() {
            p.rect_filled(jobs, 5., EDGE);
        }
        symbol(&p, jobs.left_center() + vec2(15., 0.), Icon::Clock, MUTED);
        label(
            &p,
            jobs.left_center() + vec2(31., 0.),
            "Automations",
            13.5,
            PAPER,
        );
        automation.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Automations"));
        #[cfg(feature = "smoke")]
        self.manager
            .targets
            .insert("Automations".into(), jobs.center());
        if automation
            .on_hover_cursor(CursorIcon::PointingHand)
            .clicked()
        {
            self.menu = false;
            self.settings = Default::default();
            self.tasks.open();
            ui.ctx().request_repaint();
        }
        let project = area(107., 31.);
        let current = self
            .deck
            .sessions
            .iter()
            .find(|item| item.id == self.deck.active);
        let choose = ui.interact(project, Id::unique("project-folder"), Sense::click());
        let folder = current.map_or("", |s| s.project.as_str());
        let title = if folder.is_empty() {
            "Choose project folder"
        } else {
            folder
        };
        if choose.hovered() {
            p.rect_filled(project, 5., EDGE);
        }
        symbol(
            &p,
            project.left_center() + vec2(15., 0.),
            Icon::Folder,
            MUTED,
        );
        fit(
            &p,
            Rect::from_min_max(project.min + vec2(31., 0.), project.max - vec2(7., 0.)),
            title,
            13.,
            PAPER,
        );
        choose.widget_info(|| WidgetInfo::labeled(Role::Button, current.is_some(), title));
        if let Some(item) = current
            && choose
                .on_hover_text(if folder.is_empty() {
                    "Set the project for this chat"
                } else {
                    &item.root
                })
                .on_hover_cursor(CursorIcon::PointingHand)
                .clicked()
        {
            self.deck.library.edit = Some(Edit::new(item));
            self.menu = false;
            self.manager.focus_path = true;
        }
        let search = area(149., 33.);
        p.rect_filled(search, 6., INK);
        symbol(
            &p,
            search.left_center() + vec2(15., 0.),
            Icon::Search,
            MUTED,
        );
        let field = ui.put(
            Rect::from_min_max(search.min + vec2(28., 6.), search.max - vec2(4., 4.)),
            TextEdit::singleline(&mut self.deck.library.query)
                .char_limit(300)
                .hint_text("Search conversations")
                .font(FontId::proportional(12.))
                .frame(Frame::NONE),
        );
        #[cfg(feature = "smoke")]
        self.manager
            .targets
            .insert("Search".into(), field.rect.center());
        if self.focus_search {
            field.request_focus();
            self.focus_search = false;
        }
        if field.changed() {
            let cmd = self.deck.library.tick(self.deck.epoch > 0);
            self.post(cmd);
            ui.ctx().request_repaint();
        }
        let mut panel = sub(
            ui,
            Rect::from_min_max(
                pos2(r.left() + 6., search.bottom() + 12.),
                r.max - vec2(6., 6.),
            ),
            "session-list",
        );
        let query = self.deck.library.query.trim();
        let groups = self.deck.library.groups(&self.deck.sessions);
        let mut select = None;
        let mut manage = None;
        let mut expand = self.deck.library.archived_open;
        ScrollArea::vertical()
            .id_salt(("history", query))
            .auto_shrink([false, false])
            .show(&mut panel, |ui| {
                if self.deck.library.searching() {
                    ui.weak("Searching messages…");
                } else if self.deck.library.search_error {
                    ui.weak("Message search unavailable");
                } else if groups.is_empty() && !query.is_empty() {
                    ui.weak("No conversations found");
                }
                ui.spacing_mut().item_spacing.y = 2.;
                for group in groups {
                    let archived = group.items[0].archived;
                    ui.add_space(6.);
                    let (section, head) = ui.allocate_exact_size(
                        vec2(ui.available_width(), 23.),
                        if archived {
                            Sense::click()
                        } else {
                            Sense::hover()
                        },
                    );
                    let label = if archived {
                        format!("ARCHIVED  {}", group.items.len())
                    } else {
                        group.title.to_uppercase()
                    };
                    let p = ui.painter();
                    fit(
                        p,
                        Rect::from_min_max(
                            section.min + vec2(10., 0.),
                            section.max - vec2(24., 0.),
                        ),
                        &label,
                        11.,
                        MUTED,
                    );
                    if archived && query.is_empty() {
                        if head.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                            expand = !expand;
                        }
                        if expand {
                            symbol(
                                p,
                                section.right_center() - vec2(13., 0.),
                                Icon::Chevron,
                                MUTED,
                            );
                        } else {
                            symbol(p, section.right_center() - vec2(13., 0.), Icon::Plus, MUTED);
                            continue;
                        }
                    } else if !group.items[0].pinned && !group.items[0].root.is_empty() {
                        head.on_hover_text(&group.items[0].root);
                    }
                    for session in group.items {
                        let snippet = self.deck.library.snippets.get(&session.id);
                        let height = if snippet.is_some() { 49. } else { 31. };
                        let (_, item) = ui.allocate_space(vec2(ui.available_width(), height));
                        let dots = Rect::from_center_size(
                            item.right_center() - vec2(15., 0.),
                            vec2(27., 25.),
                        );
                        let button = Rect::from_min_max(item.min, item.max - vec2(29., 0.));
                        let hit = ui.interact(
                            button,
                            Id::unique(("conversation", &session.id)),
                            Sense::click(),
                        );
                        let edit =
                            ui.interact(dots, Id::unique(("actions", &session.id)), Sense::click());
                        let selected = session.id == self.deck.active;
                        let hot =
                            hit.hovered() || edit.hovered() || edit.has_focus() || hit.has_focus();
                        let p = ui.painter();
                        if selected || hot {
                            p.rect_filled(
                                item,
                                4.,
                                Color32::from_gray(if selected { 35 } else { 29 }),
                            );
                        }
                        if selected {
                            p.rect_filled(
                                Rect::from_center_size(
                                    item.left_center() + vec2(1., 0.),
                                    vec2(2., 18.),
                                ),
                                1.,
                                PAPER,
                            );
                        }
                        let mut margin = 9.;
                        if selected || hot {
                            margin = 30.;
                            if edit.hovered() {
                                p.rect_filled(dots, 4., Color32::from_gray(49));
                            }
                            for offset in [-4., 0., 4.] {
                                p.circle_filled(dots.center() + vec2(offset, 0.), 1.1, PAPER);
                            }
                        }
                        let status = item.right_center() - vec2(margin + 5., 0.);
                        if self.windows.contains(&session.id) {
                            symbol(p, status, Icon::Detach, MUTED);
                            margin += 20.;
                        } else if self.deck.questions.pending(&session.id) {
                            p.text(
                                status,
                                Align2::CENTER_CENTER,
                                "?",
                                FontId::proportional(15.),
                                GREEN,
                            );
                            margin += 18.;
                        } else if self
                            .deck
                            .chats
                            .get(&session.id)
                            .is_some_and(|c| c.pending.is_some())
                        {
                            p.circle_filled(status, 3., GREEN);
                            margin += 16.;
                        }
                        let title = Rect::from_min_max(
                            item.min + vec2(10., 0.),
                            item.right_top() + vec2(-margin, 31.),
                        );
                        fit(
                            p,
                            title,
                            &session.title,
                            13.,
                            if selected {
                                PAPER
                            } else {
                                Color32::from_gray(195)
                            },
                        );
                        if let Some(text) = snippet {
                            fit(p, title.translate(vec2(0., 18.)), text, 11., MUTED);
                        }
                        hit.widget_info(|| WidgetInfo::labeled(Role::Button, true, &session.title));
                        edit.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Manage chat"));
                        #[cfg(feature = "smoke")]
                        self.manager
                            .targets
                            .insert(session.id.clone(), dots.center());
                        if hit.secondary_clicked()
                            || edit.secondary_clicked()
                            || edit
                                .on_hover_text("Manage chat")
                                .on_hover_cursor(CursorIcon::PointingHand)
                                .clicked()
                        {
                            manage = Some(Edit::new(session));
                        } else if hit
                            .on_hover_text(snippet.unwrap_or(&session.title))
                            .on_hover_cursor(CursorIcon::PointingHand)
                            .clicked()
                        {
                            select = Some(session.id.clone());
                        }
                    }
                }
            });
        self.deck.library.archived_open = expand;
        if let Some(edit) = manage {
            self.deck.library.edit = Some(edit);
            self.menu = false;
            self.manager.focus_path = false;
        } else if let Some(id) = select {
            self.change(Some(&id));
        }
    }

    pub(super) fn manage_chat(&mut self, ctx: &Context) {
        let Some(edit) = &mut self.deck.library.edit else {
            #[cfg(target_os = "macos")]
            {
                self.manager.picker = None;
            }
            return;
        };
        let id = &edit.original.id;
        let busy = self
            .deck
            .chats
            .get(id)
            .is_some_and(|chat| chat.pending.is_some())
            || self.deck.questions.pending(id);
        let mut action = None;
        let mut close = false;
        #[cfg(not(target_os = "macos"))]
        let picking = false;
        #[cfg(target_os = "macos")]
        let mut picking = false;
        #[cfg(target_os = "macos")]
        if let Some(rx) = &self.manager.picker {
            match rx.try_recv() {
                Ok(result) => {
                    if let Some(path) = result {
                        edit.root = path;
                    }
                    self.manager.picker = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => picking = true,
                Err(_) => self.manager.picker = None,
            }
        }
        let enabled = self.deck.epoch > 0 && !edit.busy() && !picking;
        #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
        let files_locked = self.files.locked(id);
        #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
        let files_locked = false;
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
        let modal = Modal::new(Id::unique(("manage-chat", id)))
            .frame(
                Frame::new()
                    .fill(PANEL)
                    .corner_radius(12.)
                    .inner_margin(18)
                    .stroke((1., EDGE)),
            )
            .show(ctx, |ui| {
                ui.set_width((ctx.content_rect().width() - 72.).clamp(280., 395.));
                let limit = (ctx.content_rect().height() - 112.).clamp(160., 276.);
                ui.set_height(limit);
                ScrollArea::vertical()
                    .max_height(limit)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.heading("Manage chat");
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                close = ui
                                    .add_enabled(
                                        !picking && !edit.busy(),
                                        Button::new("Close").frame(false),
                                    )
                                    .clicked();
                            });
                        });
                        ui.add_enabled_ui(enabled, |ui| {
                            ui.add_space(8.);
                            ui.weak("Chat name");
                            let width = ui.available_width();
                            ui.horizontal(|ui| {
                                let entry = ui.add_sized(
                                    [width - 88., 28.],
                                    TextEdit::singleline(&mut edit.title).char_limit(80),
                                );
                                let valid = !edit.title.trim().is_empty()
                                    && edit.title != edit.original.title;
                                let save = ui.add_enabled(valid, Button::new("Rename"));
                                #[cfg(feature = "smoke")]
                                {
                                    self.manager
                                        .targets
                                        .insert("Name".into(), entry.rect.center());
                                    self.manager
                                        .targets
                                        .insert("Rename".into(), save.rect.center());
                                }
                                if save.clicked()
                                    || (valid
                                        && entry.lost_focus()
                                        && ui.input(|i| i.key_pressed(Key::Enter)))
                                {
                                    action = Some(Action::Rename);
                                }
                            });
                            ui.add_space(10.);
                            ui.weak("Project folder");
                            ui.horizontal(|ui| {
                                let entry = ui.add_sized(
                                    [
                                        width - if cfg!(target_os = "macos") { 86. } else { 0. },
                                        28.,
                                    ],
                                    TextEdit::singleline(&mut edit.root)
                                        .hint_text("Full path to a folder"),
                                );
                                #[cfg(feature = "smoke")]
                                self.manager
                                    .targets
                                    .insert("Folder".into(), entry.rect.center());
                                if self.manager.focus_path {
                                    entry.request_focus();
                                    self.manager.focus_path = false;
                                }
                                #[cfg(target_os = "macos")]
                                if ui.button("Browse…").clicked() {
                                    self.manager.picker = Some(open_folder(ctx.clone()));
                                    picking = true;
                                }
                            });
                            let changed = edit.root != edit.original.root;
                            if changed {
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
                                    self.manager
                                        .targets
                                        .insert("Apply".into(), apply.rect.center());
                                    if apply.clicked() {
                                        action = Some(Action::Project);
                                    }
                                    if ui.button("Cancel change").clicked() {
                                        edit.root.clone_from(&edit.original.root)
                                    }
                                });
                            } else if !edit.root.is_empty()
                                && ui.small_button("Remove folder…").clicked()
                            {
                                edit.root.clear();
                            }
                            ui.add_space(10.);
                            ui.separator();
                            ui.horizontal(|ui| {
                                let pin =
                                    ui.button(if edit.original.pinned { "Unpin" } else { "Pin" });
                                let archive = ui
                                    .add_enabled(
                                        !files_locked,
                                        Button::new(if edit.original.archived {
                                            "Restore"
                                        } else {
                                            "Archive"
                                        }),
                                    )
                                    .on_disabled_hover_text(
                                        "Finish saving or discard file edits before archiving.",
                                    );
                                #[cfg(feature = "smoke")]
                                {
                                    self.manager.targets.insert("Pin".into(), pin.rect.center());
                                    self.manager
                                        .targets
                                        .insert("Archive".into(), archive.rect.center());
                                }
                                if pin.clicked() {
                                    action = Some(Action::Pin);
                                }
                                if archive.clicked() {
                                    action = Some(Action::Archive);
                                }
                            });
                        });
                        if !edit.error.is_empty() {
                            ui.colored_label(Color32::LIGHT_RED, &edit.error);
                        }
                        if edit.busy() {
                            ui.weak("Saving…");
                        }
                    });
            });
        if !edit.busy() && !picking && (close || modal.should_close()) {
            self.deck.library.edit = None;
        } else if enabled && let Some(choice) = action {
            let cmd = edit.submit(choice);
            self.post(cmd);
        }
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
