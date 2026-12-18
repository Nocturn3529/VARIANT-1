use super::{sidebar::Manager, *};
use crate::workbench::{Action, Owner, Workspace};
use std::path::Path;
mod editor;
mod picture;
mod preview;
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

impl Desktop {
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
        self.files
            .changes
            .poll(self.changes_owner().as_ref(), self.deck.epoch);
        self.files.poll();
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
            .is_some_and(Preview::waiting_for_finder)
            && (!self.dock.visible(Pane::Files)
                || self.settings.open
                || self.menu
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
        let mut panel = sub(
            ui,
            Rect::from_min_max(
                rect.min + vec2(10., if review { 6. } else { 36. }),
                rect.max - vec2(10., 6.),
            ),
            if review { "changes" } else { "files" },
        );
        let strip = Rect::from_min_size(rect.min, vec2(rect.width(), 30.));
        let mut tabs = sub(ui, strip, "project tabs");
        if !review {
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
            if !review {
                file_tabs(
                    &mut tabs,
                    &mut self.manager,
                    &Workspace::default(),
                    &mut None,
                );
            }
            ui.add_space(12.);
            ui.weak(if local {
                "Choose a project for this chat to browse its files."
            } else {
                "Choose a project folder on this computer to browse this chat’s files."
            });
            if ui.button("Choose project folder").clicked() {
                self.deck.library.edit = Some(crate::library::Edit::new(item));
                self.manager.focus_path = true;
            }
            return;
        };
        if self.files.busy() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.weak("Working…");
            });
            ui.disable();
            tabs.disable();
        }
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
        if self.windows.contains(&self.deck.active) {
            ui.weak("Dock this chat to work with its files.");
            return;
        }
        let attach = self.attachments_allowed() && !self.attachments.busy();
        let project = Path::new(&item.root);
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
            tabs.push_id(&owner, |ui| {
                file_tabs(ui, &mut self.manager, state, &mut action)
            });
            if let Some(preview) = &mut self.file_preview {
                if action.is_none() {
                    action = preview.show(ui);
                }
            } else if let Some(index) = state.active {
                editor(ui, &mut self.manager, state, index, &mut action);
            } else {
                intent = tree::show(ui, &mut self.manager, state, project, changes, attach);
            }
        });
        if action.is_none()
            && let Some(intent) = intent
        {
            match intent {
                Intent::Browse(a) => action = Some(a),
                Intent::ChangeProject => {
                    self.deck.library.edit = Some(crate::library::Edit::new(item));
                    self.manager.focus_path = true;
                }
                Intent::Preview(parent, index) => {
                    if let Some(selected) = state.selection(&owner, parent, index) {
                        state.error = None;
                        self.file_preview =
                            Some(Preview::open(selected, self.deck.epoch, ui.ctx().clone()));
                    }
                }
                #[cfg(target_os = "macos")]
                Intent::Rename(parent, index) | Intent::Reveal(parent, index) => {
                    if !self.pinned
                        && !self.windows.contains(&self.deck.active)
                        && let Some(selected) = state.entry(&owner, parent, index)
                    {
                        state.error = None;
                        self.file_preview = Some(if matches!(intent, Intent::Rename(..)) {
                            Preview::rename(selected, self.deck.epoch)
                        } else {
                            Preview::finder(selected, self.deck.epoch, ui.ctx().clone())
                        });
                    }
                }
                Intent::Attach(parent, index) => {
                    if attach && let Some(selected) = state.selection(&owner, parent, index) {
                        self.attachments
                            .attach_project(&self.deck, selected, ui.ctx().clone());
                    }
                }
            }
        }
        if let Some(action) = action {
            self.file_preview = None;
            self.files.start(&owner, action);
            ui.ctx().request_repaint();
        }
    }
}

fn file_tabs(ui: &mut Ui, manager: &mut Manager, state: &Workspace, action: &mut Option<Action>) {
    ui.spacing_mut().item_spacing = Vec2::ZERO;
    ScrollArea::horizontal()
        .id_salt("open files")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                let mut tab =
                    |name: &str, index: Option<usize>, width: f32, icon: Icon, tip: &str| {
                        let (rect, hit) = ui.allocate_exact_size(vec2(width, 30.), Sense::click());
                        if index.is_none() {
                            manager.watch("Browse files", &hit);
                        }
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
                tab("Files", None, 70., Icon::Folder, "Browse project files");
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
