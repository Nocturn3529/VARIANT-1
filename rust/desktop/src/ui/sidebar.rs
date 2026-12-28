use super::*;
use crate::library::{Action, Edit, project::Folder};

mod deletion;
mod notebook;
mod project;
use project::FolderAction;

#[derive(Default)]
pub(crate) struct Manager {
    pub(super) focus_path: bool,
    focus_title: bool,
    #[cfg(target_os = "macos")]
    picker: Option<project::FolderPicker>,
    #[cfg(any(target_os = "linux", windows, test))]
    directory: Option<project::Directory>,
    #[cfg(feature = "smoke")]
    pub targets: std::collections::HashMap<String, Pos2>,
}

fn session_status(deck: &Deck, id: &str) -> Option<&'static str> {
    if deck.epoch == 0 && deck.active == id {
        return Some("Reconnecting");
    }
    if deck.questions.pending(id) {
        return Some("Needs input");
    }
    let chat = deck.chats.get(id)?;
    let pending = chat.pending.as_ref()?;
    Some(if pending.stopping {
        "Stopping"
    } else {
        match chat.controls.pause {
            Pause::Paused => "Paused",
            Pause::Pausing => "Pausing",
            Pause::Running => "Working",
        }
    })
}

fn compact_status(status: &str) -> &str {
    match status {
        "Working" => "●",
        "Needs input" => "?",
        "Reconnecting" => "…",
        "Stopping" => "■",
        "Paused" | "Pausing" => "Ⅱ",
        _ => status,
    }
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
    pub(super) fn history_drawer(&mut self, ui: &mut Ui, area: Rect) {
        let mut side = area;
        side.set_width(area.width().min(300.));
        let shade = Rect::from_min_max(side.right_top(), area.max);
        let p = ui.painter();
        p.rect_filled(shade, 0., Color32::from_black_alpha(96));
        p.rect_filled(side, 0., PANEL);
        p.vline(side.right(), side.y_range(), (1., EDGE));
        if ui
            .interact(shade, Id::unique("close history drawer"), Sense::click())
            .clicked()
            && !Popup::is_any_open(ui.ctx())
        {
            self.list_only = false;
        }
        self.history(ui, side);
    }

    pub(super) fn history(&mut self, ui: &mut Ui, r: Rect) {
        let p = ui.painter().clone();
        wordmark(&p, &self.logo, pos2(r.left() + 67., r.top() + 14.), 109.);
        let area = |y, h| Rect::from_min_size(r.min + vec2(10., y), vec2(r.width() - 20., h));
        let new = area(28., 28.);
        let response = ui.interact(new, Id::unique("new-chat"), Sense::click());
        p.rect_filled(
            new,
            0.,
            if response.hovered() || response.has_focus() {
                EDGE
            } else {
                RAISED
            },
        );
        symbol(&p, new.left_center() + vec2(15., 0.), Icon::Plus, GREEN);
        p.text(
            new.left_center() + vec2(31., 0.),
            Align2::LEFT_CENTER,
            "New chat",
            forms::strong(ui, 12.),
            PAPER,
        );
        response.widget_info(|| WidgetInfo::labeled(Role::Button, response.enabled(), "New chat"));
        let key = Rect::from_center_size(
            new.right_center() - vec2(24., 0.),
            vec2(if cfg!(target_os = "macos") { 32. } else { 43. }, 20.),
        );
        p.rect_stroke(
            key,
            0.,
            Stroke::new(1., Color32::from_gray(52)),
            StrokeKind::Inside,
        );
        p.text(
            key.center(),
            Align2::CENTER_CENTER,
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
        p.hline(
            new.shrink(3.).x_range(),
            new.bottom() + 2.,
            (1., Color32::from_gray(25)),
        );
        let jobs = area(61., 28.);
        let automation = ui.interact(jobs, Id::unique("automations"), Sense::click());
        if automation.hovered() || automation.has_focus() {
            p.rect_filled(jobs, 0., EDGE);
        }
        symbol(&p, jobs.left_center() + vec2(15., 0.), Icon::Clock, MUTED);
        label(
            &p,
            jobs.left_center() + vec2(31., 0.),
            "Automations",
            12.,
            SECONDARY,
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
            self.leave_settings();
            self.settings = Default::default();
            self.tasks.open();
            ui.ctx().request_repaint();
        }
        let project = area(91., 28.);
        let current = self
            .deck
            .sessions
            .iter()
            .find(|item| item.id == self.deck.active);
        let choose = ui.interact(project, Id::unique("project-folder"), Sense::click());
        let moved = current.is_some_and(|s| !self.deck.local_project(s));
        let folder = current
            .filter(|_| !moved)
            .map_or("", |s| s.project.as_str());
        let title = if moved {
            "Choose a local folder"
        } else if folder.is_empty() {
            "Choose project folder"
        } else {
            folder
        };
        if choose.hovered() {
            p.rect_filled(project, 0., EDGE);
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
            12.,
            SECONDARY,
        );
        choose.widget_info(|| WidgetInfo::labeled(Role::Button, current.is_some(), title));
        if let Some(item) = current
            && choose
                .on_hover_text(if moved {
                    "Choose a project folder on this computer"
                } else if folder.is_empty() {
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
        let tabs = self.project_owner() && self.deck.has_notebook();
        if tabs && self.project_tabs(ui, area(122., 26.)) {
            self.project_notes(
                ui,
                Rect::from_min_max(r.min + vec2(10., 154.), r.max - vec2(10., 6.)),
            );
            return;
        }
        let search = area(if tabs { 152. } else { 122. }, 28.);
        p.rect_filled(search, 0., INK);
        symbol(
            &p,
            search.left_center() + vec2(15., 0.),
            Icon::Search,
            MUTED,
        );
        let field = ui.put(
            Rect::from_min_max(search.min + vec2(30., 5.), search.max - vec2(4., 4.)),
            TextEdit::singleline(&mut self.deck.library.query)
                .char_limit(300)
                .hint_text(
                    RichText::new("Search conversations")
                        .size(11.5)
                        .color(MUTED),
                )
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
        p.hline(
            search.x_range(),
            search.bottom(),
            (1., if field.has_focus() { GREEN } else { EDGE }),
        );
        if field.changed() {
            let cmd = self.deck.library.tick(self.deck.epoch > 0);
            self.post(cmd);
            ui.ctx().request_repaint();
        }
        let mut panel = sub(
            ui,
            Rect::from_min_max(
                pos2(r.left() + 6., search.bottom() + 6.),
                r.max - vec2(6., 6.),
            ),
            "session-list",
        );
        let query = self.deck.library.query.trim();
        let groups = self.deck.library.groups(&self.deck.sessions);
        let mut select = None;
        let mut manage = None;
        let mut detach = None;
        let mut return_chat = None;
        let mut split = None;
        let mut quick = None;
        let mut rename = false;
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
                    ui.add_space(4.);
                    let (section, head) = ui.allocate_exact_size(
                        vec2(ui.available_width(), 21.),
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
                    fit_font(
                        p,
                        Rect::from_min_max(
                            section.min + vec2(10., 0.),
                            section.max - vec2(24., 0.),
                        ),
                        &label,
                        FontId::monospace(11.),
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
                                Icon::ChevronDown,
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
                        let height = if snippet.is_some() { 46. } else { 30. };
                        let (_, item) = ui.allocate_space(vec2(ui.available_width(), height));
                        let dots = Rect::from_center_size(
                            item.right_center() - vec2(15., 0.),
                            vec2(27., 25.),
                        );
                        let button = Rect::from_min_max(item.min, item.max - vec2(29., 0.));
                        let hit = ui.interact(
                            button,
                            Id::unique(("conversation", &session.id)),
                            Sense::click_and_drag(),
                        );
                        let movable = !session.archived
                            && self.windows.supported
                            && !self.windows.opening(&session.id)
                            && !self.pinned
                            && self.deck.ready()
                            && !ui.ctx().embed_viewports()
                            && !self.windows.has_inline()
                            && self.deck.active != session.id;
                        if movable {
                            hit.dnd_set_drag_payload(dock::ChatDrag::new(
                                &session.id,
                                self.deck.epoch,
                            ));
                        }
                        let edit =
                            ui.interact(dots, Id::unique(("actions", &session.id)), Sense::click());
                        let selected = session.id == self.deck.active;
                        let popover = Popup::menu(&edit);
                        let actions_open = popover.is_open();
                        let hot = actions_open
                            || hit.hovered()
                            || edit.hovered()
                            || edit.has_focus()
                            || hit.has_focus();
                        let p = ui.painter();
                        if selected || hot {
                            p.rect_filled(
                                item,
                                0.,
                                Color32::from_gray(if selected { 34 } else { 29 }),
                            );
                        }
                        if selected {
                            p.rect_filled(
                                Rect::from_center_size(
                                    item.left_center() + vec2(2., 0.),
                                    vec2(3., 15.),
                                ),
                                0.,
                                GREEN,
                            );
                        }
                        let mut margin = 9.;
                        if selected || hot {
                            margin = 30.;
                            if edit.hovered() {
                                p.rect_filled(dots, 0., Color32::from_gray(49));
                            }
                            for offset in [-4., 0., 4.] {
                                p.circle_filled(dots.center() + vec2(offset, 0.), 1.1, PAPER);
                            }
                        }
                        let status = item.right_center() - vec2(margin + 5., 0.);
                        let state = session_status(&self.deck, &session.id);
                        if self.windows.contains(&session.id) {
                            symbol(p, status, Icon::Detach, MUTED);
                            margin += 20.;
                        } else if let Some(text) = state {
                            let badge = if item.width() >= 195. {
                                text
                            } else {
                                compact_status(text)
                            };
                            let color = if matches!(text, "Needs input" | "Paused" | "Pausing") {
                                Color32::from_rgb(239, 194, 94)
                            } else {
                                GREEN
                            };
                            let galley =
                                p.layout_no_wrap(badge.into(), FontId::monospace(10.5), color);
                            margin += galley.size().x + 7.;
                            p.galley(
                                pos2(item.right() - margin + 4., status.y - galley.size().y / 2.),
                                galley,
                                color,
                            );
                        }
                        let title = Rect::from_min_max(
                            item.min + vec2(11., 0.),
                            item.right_top() + vec2(-margin, 30.),
                        );
                        fit_font(
                            p,
                            title,
                            &session.title,
                            if selected {
                                semibold(12.)
                            } else {
                                FontId::proportional(12.)
                            },
                            if selected { PAPER } else { SECONDARY },
                        );
                        if let Some(text) = snippet {
                            let matches = self.deck.library.match_position(&session.id);
                            let preview = match matches {
                                Some((i, n)) if n > 1 => format!("{} / {}  {text}", i + 1, n),
                                _ => text.clone(),
                            };
                            fit(p, title.translate(vec2(0., 16.)), &preview, 11., MUTED);
                        }
                        let summary = match state {
                            Some(text) => format!("{} · {text}", session.title),
                            None => session.title.clone(),
                        };
                        hit.widget_info(|| WidgetInfo::labeled(Role::Button, true, &summary));
                        edit.widget_info(|| {
                            WidgetInfo::labeled(
                                Role::Button,
                                edit.enabled(),
                                format!("Chat actions for {}", session.title),
                            )
                        });
                        #[cfg(feature = "smoke")]
                        if edit.enabled() && edit.interact_rect.contains(dots.center()) {
                            self.manager
                                .targets
                                .insert(session.id.clone(), dots.center());
                        }
                        popover.show(|ui| {
                            ui.set_min_width(156.);
                            let action = ui.button("Manage chat…");
                            self.manager.watch("Manage chat", &action);
                            if action.clicked() {
                                manage = Some(Edit::new(session));
                                ui.close();
                            }
                            if ui.button("Rename…").clicked() {
                                manage = Some(Edit::new(session));
                                rename = true;
                                ui.close();
                            }
                            let editable = !self.windows.opening(&session.id)
                                && self.deck.epoch > 0
                                && self.deck.switching.is_none()
                                && self.deck.library.edit.is_none();
                            let pin = if session.pinned { "Unpin" } else { "Pin" };
                            if ui.add_enabled(editable, Button::new(pin)).clicked() {
                                manage = Some(Edit::new(session));
                                quick = Some(Action::Pin);
                                ui.close();
                            }
                            let archive = if session.archived {
                                "Restore"
                            } else {
                                "Archive"
                            };
                            if ui
                                .add_enabled(
                                    editable
                                        && !self.files.locked(&session.id)
                                        && !self.deck.questions.pending(&session.id)
                                        && self
                                            .deck
                                            .chats
                                            .get(&session.id)
                                            .is_none_or(|c| c.pending.is_none()),
                                    Button::new(archive),
                                )
                                .clicked()
                            {
                                manage = Some(Edit::new(session));
                                quick = Some(Action::Archive);
                                ui.close();
                            }
                            if movable {
                                ui.separator();
                                for (name, below) in [("Open beside", false), ("Open below", true)]
                                {
                                    if ui.button(name).clicked() {
                                        split = Some((session.id.clone(), below));
                                        ui.close();
                                    }
                                }
                            }
                            if self.windows.supported
                                && !self.pinned
                                && !session.archived
                                && !ui.ctx().embed_viewports()
                            {
                                let open = self.windows.contains(&session.id);
                                let label = if open {
                                    "Focus chat window"
                                } else {
                                    "Detach chat"
                                };
                                let action =
                                    ui.add_enabled(open || self.deck.ready(), Button::new(label));
                                self.manager.watch(label, &action);
                                if action.clicked() {
                                    detach = Some(session.id.clone());
                                    ui.close();
                                }
                                if open
                                    && ui
                                        .add_enabled(
                                            self.windows.dockable(&session.id),
                                            Button::new("Dock chat"),
                                        )
                                        .clicked()
                                {
                                    return_chat = Some(session.id.clone());
                                    ui.close();
                                }
                            }
                        });
                        if hit.secondary_clicked() || edit.secondary_clicked() {
                            manage = Some(Edit::new(session));
                        } else if edit
                            .on_hover_text("Chat actions")
                            .on_hover_cursor(CursorIcon::PointingHand)
                            .clicked()
                        {
                            self.menu = false;
                        } else if hit
                            .on_hover_text(snippet.unwrap_or(&summary))
                            .on_hover_cursor(CursorIcon::PointingHand)
                            .clicked()
                        {
                            select = Some(session.id.clone());
                        }
                    }
                }
            });
        self.deck.library.archived_open = expand;
        if let Some(mut edit) = manage {
            let cmd = quick.and_then(|action| edit.submit(action));
            self.deck.library.edit = Some(edit);
            self.menu = false;
            self.manager.focus_path = false;
            self.manager.focus_title = rename;
            self.post(cmd);
        } else if let Some(id) = return_chat {
            self.windows.request_dock(&id);
            ui.ctx().request_repaint();
        } else if let Some((id, below)) = split {
            self.open_split_chat(ui.ctx(), &id, below);
        } else if let Some(id) = detach {
            self.detach_from_sidebar(ui.ctx(), &id);
        } else if let Some(id) = select {
            self.change(Some(&id));
        }
    }

    pub(super) fn project_owner(&self) -> bool {
        !self.pinned && !self.windows.contains(&self.deck.active)
    }

    pub(super) fn manage_chat(&mut self, ctx: &Context) {
        if self.deck.deletion.active() {
            #[cfg(any(target_os = "linux", windows, test))]
            {
                self.manager.directory = None;
            }
            self.delete_dialog(ctx);
            return;
        }
        let main = self.project_owner();
        let folder_mode = self.deck.folder_mode(main);
        #[cfg(not(any(target_os = "linux", windows, test)))]
        let permitted = true;
        #[cfg(any(target_os = "linux", windows, test))]
        let permitted = self.deck.ready()
            && self.deck.library.edit.as_ref().is_some_and(|e| {
                !self.files.locked(&e.original.id)
                    && !self.deck.questions.pending(&e.original.id)
                    && !self.windows.contains(&e.original.id)
                    && self
                        .deck
                        .chats
                        .get(&e.original.id)
                        .is_none_or(|c| c.pending.is_none())
            });
        #[cfg(any(target_os = "linux", windows, test))]
        if self.manager.directory.is_some() {
            if let Some(edit) = &mut self.deck.library.edit
                && permitted
            {
                self.manager.directory_dialog(
                    ctx,
                    edit,
                    &self.deck.active,
                    self.deck.epoch,
                    folder_mode,
                    main,
                );
            } else {
                self.manager.directory = None;
            }
            if self.manager.directory.is_none() {
                ctx.request_repaint();
            }
            return;
        }
        let show_delete = main
            && !self.trial_profile
            && self.deck.session_delete_review
            && self
                .deck
                .library
                .edit
                .as_ref()
                .is_some_and(|e| e.original.id == self.deck.active);
        let allow_delete = show_delete && self.deck.can_review_delete() && self.delete_clear();
        let refresh_due = self.deck.deletion.refresh_due();
        let mut review_delete = false;
        let mut refresh_folder = false;
        let Some(edit) = &mut self.deck.library.edit else {
            #[cfg(target_os = "macos")]
            {
                self.manager.picker = None;
            }
            return;
        };
        #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
        let picking = false;
        #[cfg(any(target_os = "linux", windows))]
        let mut picking = false;
        #[cfg(target_os = "macos")]
        let mut picking = self.manager.poll_folder(edit, self.deck.epoch, folder_mode);
        let id = &edit.original.id;
        let busy = self
            .deck
            .chats
            .get(id)
            .is_some_and(|chat| chat.pending.is_some())
            || self.deck.questions.pending(id);
        let mut action = None;
        let mut close = false;
        let enabled = self.deck.epoch > 0 && !edit.busy() && !picking;
        #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
        let files_locked = self.files.locked(id);
        #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
        let files_locked = false;
        let modal = Modal::new(Id::unique(("manage-chat", id)))
            .frame(
                Frame::new()
                    .fill(PANEL)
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
                                if std::mem::take(&mut self.manager.focus_title) {entry.request_focus();}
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
                            match self.manager.project_editor(
                                ui,
                                edit,
                                folder_mode,
                                busy,
                                files_locked,
                                permitted,
                            ) {
                                FolderAction::Apply => action = Some(Action::Project),
                                FolderAction::Refresh => refresh_folder = true,
                                #[cfg(target_os = "macos")]
                                FolderAction::Browse => {
                                    self.manager
                                        .pick_folder(ctx, &edit.original.id, self.deck.epoch, folder_mode);
                                    picking = true;
                                }
                                #[cfg(any(target_os="linux",windows))]
                                FolderAction::Browse => {
                                    self.manager.browse_directory(
                                        edit, &self.deck.active, self.deck.epoch, folder_mode, main,
                                    );
                                    picking = true;
                                }
                                FolderAction::None => {}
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
                            if show_delete {
                                ui.separator();
                                review_delete = ui
                                    .add_enabled(
                                        allow_delete || refresh_due,
                                        Button::new(if refresh_due { "Refresh chats" } else { "Review deletion…" }),
                                    )
                                    .on_disabled_hover_text("Resolve pending work, drafts and unsaved edits before reviewing deletion.")
                                    .clicked();
                            }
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
        } else if enabled && review_delete {
            let cmd = if refresh_due {
                self.deck.deletion.refresh()
            } else {
                self.deck.review_delete(allow_delete)
            };
            self.post(cmd);
        } else if enabled && refresh_folder {
            for cmd in self.deck.refresh_folder(main) {
                self.post(Some(cmd));
            }
        } else if enabled
            && action == Some(Action::Project)
            && matches!(folder_mode, Folder::Select(_))
        {
            let cmd = self.deck.choose_local_folder(main, files_locked);
            #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
            if cmd.is_some() {
                self.files.forget_project(&self.deck.active);
            }
            if cmd.is_some() {
                self.dock.follow_folder(&self.deck.active);
            }
            self.post(cmd);
        } else if enabled && let Some(choice) = action {
            let reveal = choice == Action::Project
                && edit.original.id == self.deck.active
                && !edit.root.is_empty();
            let cmd = edit.submit(choice);
            if reveal && cmd.is_some() {
                self.dock.follow_folder(&self.deck.active);
            }
            self.post(cmd);
        }
    }
}
