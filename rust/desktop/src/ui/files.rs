use super::{sidebar::Manager, *};
use crate::workbench::{Action, Owner, Workspace};
use std::path::Path;
mod editor;
#[cfg(target_os = "macos")]
mod folders;
#[cfg(target_os = "macos")]
pub(super) use folders::Folders;
mod pdf;
mod picture;
mod preview;
mod reader;
mod search;
mod tree;
use editor::editor;
pub(super) use preview::Preview;
use tree::Intent;

pub(super) fn current(deck: &Deck, owner: &Owner) -> bool {
    deck.ready()
        && deck
            .sessions
            .iter()
            .find(|s| s.id == deck.active)
            .filter(|s| deck.local_project(s))
            .and_then(Owner::from_chat)
            .as_ref()
            == Some(owner)
}

fn project_picker(ui: &mut Ui, local: bool) -> Response {
    let text = if local {
        "No project selected for this chat."
    } else {
        "Choose a project folder on this computer to browse this chat’s files."
    };
    let area = ui.available_rect_before_wrap();
    let width = (area.width() - 28.).max(1.);
    let mut job = text::LayoutJob::simple(text.into(), FontId::proportional(13.), SECONDARY, width);
    job.halign = Align::Center;
    let message = ui.painter().layout_job(job);
    let y = (area.center().y - (message.size().y + 8. + 29.) * 0.5).max(area.top());
    let body = Rect::from_min_max(pos2(area.left(), y), area.max);
    let mut content = sub(ui, body, "project picker");
    content
        .vertical_centered(|ui| {
            ui.spacing_mut().item_spacing.y = 8.;
            ui.spacing_mut().button_padding = vec2(10., 6.);
            ui.add(Label::new(message).halign(Align::Center));
            ui.add(
                Button::new(
                    RichText::new("Choose project folder")
                        .color(SECONDARY)
                        .size(13.),
                )
                .fill(Color32::from_white_alpha(10))
                .stroke((1., EDGE))
                .corner_radius(5),
            )
        })
        .inner
}

impl Desktop {
    pub(in crate::ui) fn show_file_preview(&mut self, ctx: &Context) {
        if !self.project_owner() || !self.deck.ready() {
            self.deck.notice =
                "Open this chat in the main window to preview a project file.".into();
            return;
        }
        if self.files.busy() || self.file_preview.as_ref().is_some_and(|p| !p.browsing()) {
            self.deck.notice = "Finish the pending file operation before opening Preview.".into();
            return;
        }
        #[cfg(target_os = "macos")]
        if self.files.changes.reviewing_change() {
            self.deck.notice = "Finish reviewing the change before opening Preview.".into();
            return;
        }
        self.files.open = true;
        self.list_only = false;
        self.dock.reveal(Pane::Files);
        ctx.request_repaint();
        #[cfg(target_os = "macos")]
        if self.dock.folders.reveal_preview(&self.deck.active) {
            return;
        }
        let Some(owner) = self.files_owner() else {
            self.deck.notice = "Choose a project folder in Files to preview a file.".into();
            return;
        };
        let state = self.files.workspace(&owner);
        if state.confirming {
            self.deck.notice = "Finish closing the current file before opening Preview.".into();
            return;
        }
        let mut preview = Preview::browse(owner.clone(), self.deck.epoch);
        if let Some(reader) = preview.reader() {
            reader.follow(state, &owner);
            if reader.selected().is_none() {
                self.deck.notice = "Select a file in Files to preview it.".into();
            }
        }
        self.file_preview = Some(preview);
        if state.active.is_some() {
            self.files.start(&owner, Action::Select(None));
        }
    }

    pub(in crate::ui) fn choose_folder_reference(&mut self) {
        if !self.project_owner() || !self.attachments_allowed() || self.files.busy() {
            return;
        }
        if !self.files.open {
            self.toggle_pane(Pane::Files);
        }
        self.list_only = false;
        self.dock.reveal(Pane::Files);
        if let Some(owner) = self
            .deck
            .sessions
            .iter()
            .find(|s| s.id == self.deck.active && self.deck.local_project(s))
            .and_then(Owner::from_chat)
        {
            self.file_preview = None;
            #[cfg(target_os = "macos")]
            self.dock.folders.dismiss();
            self.files.start(&owner, Action::Select(None));
            self.deck.notice =
                "Shift-click a folder in Files to add its path only to your draft.".into();
        } else {
            self.deck.notice = "Choose a project folder before adding a folder reference.".into();
        }
    }

    pub(super) fn changes_owner(&self) -> Option<Owner> {
        if !self.files.changes.open {
            return None;
        }
        self.files_owner()
    }
    pub(super) fn files_owner(&self) -> Option<Owner> {
        if !self.deck.ready() {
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
        self.files
            .changes
            .poll(self.changes_owner().as_ref(), self.deck.epoch);
        self.files.poll();
        let active = (self.files.open && self.project_owner() && self.dock.visible(Pane::Files))
            .then(|| self.files_owner())
            .flatten();
        self.files.keep_search(active.as_ref(), self.deck.epoch);
        #[cfg(target_os = "macos")]
        if !self.files.open
            || self.windows.contains(&self.deck.active)
            || self.dock.folders.epoch != self.deck.epoch
        {
            self.dock.folders = Folders::default();
        }
        if let Some(notice) = self.files.changes.notice.take() {
            self.deck.notice = notice.into();
        }
        #[cfg(target_os = "macos")]
        if self.files.changes.reviewing_change()
            && (!self.dock.visible(Pane::Changes)
                || self.files.busy()
                || self.list_only
                || self.pinned
                || self.trial_profile
                || self.windows.contains(&self.deck.active)
                || self.deck.library.edit.is_some()
                || self.settings.open
                || self.commands.is_some()
                || self.tasks.open
                || self.menu
                || self.quit_active())
        {
            self.files.changes.review_change(None);
        }
        if self.file_preview.as_ref().is_some_and(|p| {
            !self.files.open
                || p.epoch != self.deck.epoch
                || !current(&self.deck, &p.owner)
                || self.windows.contains(&self.deck.active)
        }) {
            self.file_preview = None;
        }
        #[cfg(target_os = "macos")]
        if self
            .file_preview
            .as_ref()
            .is_some_and(Preview::needs_visible_files)
            && (!self.dock.visible(Pane::Files)
                || self.list_only
                || self.settings.open
                || self.menu
                || self.commands.is_some()
                || self.tasks.open
                || self.deck.library.edit.is_some()
                || self.quit_active())
        {
            self.file_preview = None;
        }
        let busy = self.files.busy() || self.files.changes.busy();
        if busy {
            ctx.request_repaint_after(Duration::from_millis(24));
        }
    }

    pub(super) fn files_panel(&mut self, ui: &mut Ui, rect: Rect, review: bool) {
        #[cfg(target_os = "macos")]
        let mut rect = rect;
        #[cfg(target_os = "macos")]
        if !review && self.dock.folders.show(ui, &self.deck.active, &mut rect) {
            self.files.keep_search(None, self.deck.epoch);
            self.file_preview = None;
            return;
        }
        let editor_tabs = !review && self.files_owner().is_some_and(|o| self.files.has_tabs(&o));
        let mut panel = sub(
            ui,
            Rect::from_min_max(
                rect.min + vec2(10., if editor_tabs { 36. } else { 6. }),
                rect.max - vec2(10., 6.),
            ),
            if review { "changes" } else { "files" },
        );
        let strip = Rect::from_min_size(rect.min, vec2(rect.width(), 30.));
        let mut tabs = sub(ui, strip, "project tabs");
        if editor_tabs {
            ui.painter()
                .hline(strip.x_range(), strip.bottom() - 0.5, (1., EDGE));
        }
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
            let choose = project_picker(ui, local || item.root.is_empty());
            self.manager.watch("Choose project folder", &choose);
            if choose.clicked() {
                self.deck.library.edit = Some(crate::library::Edit::new(item));
                self.manager.focus_path = true;
            }
            return;
        };
        if !self.windows.contains(&self.deck.active)
            && ui.is_enabled()
            && !self.quit_active()
            && !self.settings.open
            && !self.tasks.open
            && !Popup::is_any_open(ui.ctx())
        {
            if review {
                self.files.changes.observe(&owner, self.deck.epoch);
            } else if self.file_preview.as_ref().is_none_or(Preview::browsing) {
                self.files.observe(&owner, self.deck.epoch);
            }
            ui.ctx().request_repaint_after(Duration::from_millis(450));
        }
        if self.files.busy() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.weak("Working…");
            });
            ui.disable();
            tabs.disable();
        }
        if review {
            #[cfg(target_os = "macos")]
            let locked = self.pinned
                || self.trial_profile
                || !current(&self.deck, &owner)
                || self.windows.contains(&self.deck.active)
                || !self.files.changes.active(&owner, self.deck.epoch)
                || self.files.locks_review(&owner);
            ui.push_id(&owner, |ui| {
                super::changes::show(
                    ui,
                    &mut self.manager,
                    &mut self.files.changes,
                    &owner,
                    self.deck.epoch,
                    #[cfg(target_os = "macos")]
                    locked,
                )
            });
            if let Some(target) = self.files.changes.live.jump.take()
                && self.files.changes.active(&owner, self.deck.epoch)
                && !self.windows.contains(&self.deck.active)
                && !self.files.busy()
            {
                self.files.open = true;
                #[cfg(target_os = "macos")]
                self.dock.folders.dismiss();
                self.file_preview = None;
                self.dock.reveal(Pane::Files);
                self.files.start(&owner, Action::Jump(target));
                ui.ctx().request_repaint();
            }
            return;
        }
        if self.windows.contains(&self.deck.active) {
            ui.weak("Dock this chat to work with its files.");
            return;
        }
        let attach = self.attachments_allowed() && !self.attachments.busy();
        let project = Path::new(&item.root);
        let back_to_review = self.files.changes.active(&owner, self.deck.epoch)
            && self.files.changes.patch.is_some()
            && !self.dock.visible(Pane::Changes);
        let (state, changes) = self.files.file_view(&owner, self.deck.epoch);
        let mut action = None;
        let mut intent = None;
        if self
            .file_preview
            .as_ref()
            .is_some_and(|p| p.owner != owner || p.epoch != self.deck.epoch)
        {
            self.file_preview = None;
        }
        ui.push_id(&owner, |ui| {
            if let Some(error) = &state.error {
                ui.colored_label(Color32::from_rgb(255, 170, 153), error);
            }
            if editor_tabs {
                tabs.push_id(&owner, |ui| file_tabs(ui, state, &mut action));
            }
            #[cfg(target_os = "macos")]
            if let Some(preview) = &mut self.file_preview
                && !preview.browsing()
            {
                if action.is_none() {
                    action = preview.show(ui);
                }
                return;
            }
            if let Some(index) = state.active {
                if state.search.is_some() && ui.small_button("Back to results").clicked() {
                    action = Some(Action::Select(None));
                }
                if back_to_review && ui.small_button("Back to Review").clicked() {
                    self.dock.reveal(Pane::Changes);
                    ui.ctx().request_repaint();
                }
                editor(ui, &mut self.manager, state, index, &mut action);
            } else {
                let reader = self.file_preview.as_mut().and_then(Preview::reader);
                intent = tree::show(
                    ui,
                    state,
                    project,
                    tree::Access::Project {
                        manager: &mut self.manager,
                        changes,
                        attach,
                    },
                    reader,
                );
            }
        });
        if action.is_none()
            && let Some(intent) = intent
        {
            match intent {
                Intent::Search => {
                    self.file_preview = None;
                    if state.search.take().is_none() {
                        state.search_project(self.deck.epoch);
                    }
                    ui.ctx().request_repaint();
                }
                Intent::Submit => {
                    self.file_preview = None;
                    if let Some(search) = &mut state.search {
                        search.submit(&owner);
                    }
                    ui.ctx().request_repaint();
                }
                Intent::Browse(Action::SearchHit(hit)) if tree::media(hit.file.relative()) => {
                    let preview = self
                        .file_preview
                        .get_or_insert_with(|| Preview::browse(owner.clone(), self.deck.epoch));
                    if let Some(reader) = preview.reader() {
                        reader.select(hit.file, state);
                        ui.ctx().request_repaint();
                    }
                }
                Intent::Browse(a) => action = Some(a),
                Intent::Toggle => {
                    if self.file_preview.take().is_none() {
                        let mut preview = Preview::browse(owner.clone(), self.deck.epoch);
                        if let Some(reader) = preview.reader() {
                            reader.follow(state, &owner);
                        }
                        self.file_preview = Some(preview);
                    }
                    ui.ctx().request_repaint();
                }
                Intent::ChangeProject => {
                    self.deck.library.edit = Some(crate::library::Edit::new(item));
                    self.manager.focus_path = true;
                }
                Intent::Preview(parent, index) => {
                    if let Some(selected) = state.selection(&owner, parent, index) {
                        state.error = None;
                        let preview = self
                            .file_preview
                            .get_or_insert_with(|| Preview::browse(owner.clone(), self.deck.epoch));
                        if let Some(reader) = preview.reader() {
                            reader.select(selected, state);
                            ui.ctx().request_repaint();
                        }
                    }
                }
                #[cfg(target_os = "macos")]
                Intent::Rename(parent, index)
                | Intent::Reveal(parent, index)
                | Intent::Trash(parent, index) => {
                    if !self.pinned
                        && !self.windows.contains(&self.deck.active)
                        && let Some(selected) = state.entry(&owner, parent, index)
                    {
                        state.error = None;
                        if matches!(intent, Intent::Trash(..) | Intent::Rename(..))
                            && self.deck.sessions.iter().any(|chat| {
                                self.deck.local_project(chat)
                                    && selected.contains_project(Path::new(&chat.root))
                            })
                        {
                            state.error =
                                Some("This folder contains a project assigned to a chat.".into());
                            return;
                        }
                        if matches!(intent, Intent::Trash(..)) && self.trial_profile {
                            state.error =
                                Some("Moving files to Trash is unavailable in a trial.".into());
                            return;
                        }
                        self.file_preview = Some(if matches!(intent, Intent::Trash(..)) {
                            Preview::trash(selected, self.deck.epoch)
                        } else if matches!(intent, Intent::Rename(..)) {
                            Preview::rename(selected, self.deck.epoch)
                        } else {
                            Preview::finder(selected, self.deck.epoch, ui.ctx().clone())
                        });
                    }
                }
                Intent::Attach(parent, index) => {
                    if attach
                        && let Some(selected) = state.entry(&owner, parent, index)
                        && let Some(reference) = selected.folder_reference()
                        && let Some(chat) = self.deck.chats.get_mut(&self.deck.active)
                    {
                        if !chat.draft.is_empty() && !chat.draft.ends_with('\n') {
                            chat.draft.push('\n');
                        }
                        chat.draft.push_str(&reference);
                        chat.draft.push('\n');
                        chat.goals.draft_edited();
                        ui.memory_mut(|m| {
                            m.request_focus(Id::unique(("draft", &self.deck.active)))
                        });
                    } else if attach && let Some(selected) = state.selection(&owner, parent, index)
                    {
                        self.attachments
                            .attach_project(&self.deck, selected, ui.ctx().clone());
                    }
                }
            }
        }
        #[cfg(target_os = "macos")]
        if let Some(Action::Trash(selected)) = &action
            && (self.trial_profile
                || self.pinned
                || self.deck.sessions.iter().any(|chat| {
                    self.deck.local_project(chat)
                        && selected.contains_project(Path::new(&chat.root))
                }))
        {
            self.file_preview = None;
            state.error = Some("Check the active project before moving files to Trash.".into());
            return;
        }
        if let Some(action) = action {
            if !tree::navigation(&action, state) {
                self.file_preview = None;
            }
            self.files.start(&owner, action);
            ui.ctx().request_repaint();
        }
    }
}

fn file_tabs(ui: &mut Ui, state: &Workspace, action: &mut Option<Action>) {
    ui.spacing_mut().item_spacing = Vec2::ZERO;
    ScrollArea::horizontal()
        .id_salt("open files")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                let mut tab =
                    |name: &str, index: Option<usize>, width: f32, icon: Icon, tip: &str| {
                        let (rect, hit) = ui.allocate_exact_size(vec2(width, 30.), Sense::click());
                        let p = ui.painter();
                        let selected = state.active == index;
                        if hit.hovered() || hit.has_focus() {
                            p.rect_filled(rect.shrink(2.), 0., RAISED);
                        }
                        let tint = if selected { PAPER } else { MUTED };
                        symbol(p, rect.left_center() + vec2(18., 0.), icon, tint);
                        fit(
                            p,
                            Rect::from_min_max(rect.min + vec2(32., 0.), rect.max - vec2(8., 0.)),
                            name,
                            11.5,
                            tint,
                        );
                        if selected {
                            p.hline(rect.shrink(8.).x_range(), rect.bottom() - 1., (2., PAPER));
                        }
                        hit.widget_info(|| WidgetInfo::labeled(Role::Button, hit.enabled(), name));
                        if hit
                            .on_hover_text(tip)
                            .on_hover_cursor(CursorIcon::PointingHand)
                            .clicked()
                        {
                            *action = Some(Action::Select(index));
                        }
                    };
                for (index, file) in state.tabs.iter().enumerate() {
                    let mut name = file
                        .path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned();
                    if file.dirty() {
                        name.insert_str(0, "• ");
                    }
                    tab(
                        &name,
                        Some(index),
                        (name.chars().count() as f32 * 6.4 + 44.).clamp(84., 162.),
                        Icon::File,
                        &file.path.display().to_string(),
                    );
                }
            });
        });
}

#[test]
fn empty_files_centers_the_project_prompt_at_narrow_and_wide_widths() {
    let ctx = Context::default();
    ctx.set_fonts(crate::art::desktop_fonts());
    for width in [160., 335., 600.] {
        let area = Rect::from_min_size(Pos2::ZERO, vec2(width, 540.));
        let mut out = ctx.run_ui(
            RawInput {
                screen_rect: Some(area),
                ..Default::default()
            },
            |ui| {
                let response = project_picker(ui, true);
                assert!(!response.clicked());
                assert!((response.rect.center().x - area.center().x).abs() < 2.);
                assert!((response.rect.center().y - area.center().y).abs() < 42.);
                assert!(area.expand(1.).contains_rect(response.rect));
            },
        );
        out.textures_delta.clear();
        for label in [
            "No project selected for this chat.",
            "Choose project folder",
        ] {
            assert!(
                out.shapes.iter().any(
                    |shape| matches!(&shape.shape, Shape::Text(t) if t.galley.text() == label)
                )
            );
        }
        assert!(out.platform_output.commands.is_empty());
    }
}
