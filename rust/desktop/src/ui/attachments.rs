use super::*;
#[cfg(test)]
mod detached_tests;
mod paste;
use crate::deck::attachments::{Chip, File, MAX_FILES};
use std::{
    path::PathBuf,
    sync::mpsc::{self, Receiver, Sender, TryRecvError},
};

type Selected = Result<Vec<File>, &'static str>;
struct Batch {
    epoch: u64,
    owner: String,
    files: Receiver<Selected>,
    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    project: Option<crate::workbench::Owner>,
}

#[derive(Default)]
pub(super) struct Picker {
    loading: Option<Batch>,
    #[cfg(any(windows, target_os = "linux", test))]
    local: Option<(u64, String, Box<directory::Browser>)>,
    pub(super) inline_directory: bool,
    pub(super) directory: Option<Box<crate::deck::mentions::Directory>>,
    #[cfg(target_os = "macos")]
    pub(super) tab_mentions: Option<mentions::tabs::Picker>,
    #[cfg(target_os = "macos")]
    pub(super) tab: Option<Box<tab_image::Review>>,
    pub(super) managed: Option<Box<tab_image::managed::Session>>,
    pub(super) managed_available: bool,
}

fn read_files(paths: Vec<PathBuf>, tx: Sender<Selected>, ctx: Context) {
    std::thread::spawn(move || {
        let files = if paths.len() > MAX_FILES {
            Err("Choose at most eight files.")
        } else {
            paths.iter().map(|p| File::load(p)).collect()
        };
        let _ = tx.send(files);
        ctx.request_repaint();
    });
}

pub(super) fn tool_row(ui: &mut Ui, icon: Icon, title: &str, enabled: bool) -> Response {
    let glyph = Atom::custom(IdSalt::new("tool icon"), Vec2::splat(16.));
    let hint = match title {
        "Mention a peer" => "@",
        "Open Peers" => "Inbox and messages",
        "Paste PNG image" => "⌘ V",
        _ => "",
    };
    let hit = ui
        .add_enabled(
            enabled,
            Button::new((
                glyph,
                RichText::new(title).size(13.),
                Atom::grow(),
                RichText::new(hint).monospace().size(11.).weak(),
            ))
            .gap(9.)
            .min_size(vec2(ui.available_width(), 33.)),
        )
        .on_hover_cursor(CursorIcon::PointingHand);
    symbol(
        ui.painter(),
        hit.rect.left_center() + vec2(17., 0.),
        icon,
        if hit.enabled() { SECONDARY } else { MUTED },
    );
    hit
}

impl Picker {
    pub(super) fn busy(&self) -> bool {
        self.loading.is_some() || self.reviewing()
    }

    pub(super) fn reviewing(&self) -> bool {
        #[cfg(target_os = "macos")]
        if self.tab.is_some() || self.tab_mentions.is_some() {
            return true;
        }
        #[cfg(any(windows, target_os = "linux", test))]
        if self.local.is_some() {
            return true;
        }
        self.managed.is_some() || (self.directory.is_some() && !self.inline_directory)
    }

    fn begin(&mut self, deck: &Deck) -> Option<Sender<Selected>> {
        if !deck.can_attach() || self.busy() {
            return None;
        }
        let (tx, files) = mpsc::channel();
        self.loading = Some(Batch {
            epoch: deck.epoch,
            owner: deck.active.clone(),
            #[cfg(any(target_os = "macos", target_os = "linux", windows))]
            project: None,
            files,
        });
        Some(tx)
    }

    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    pub(super) fn attach_project(
        &mut self,
        deck: &Deck,
        selected: crate::workbench::Selection,
        ctx: Context,
    ) {
        if !files::current(deck, &selected.owner) {
            return;
        }
        let Some(tx) = self.begin(deck) else {
            return;
        };
        if let Some(batch) = self.loading.as_mut() {
            batch.project = Some(selected.owner.clone());
        }
        let _ = std::thread::Builder::new()
            .name("project-attachment".into())
            .spawn(move || {
                let files = selected
                    .read()
                    .and_then(|data| File::from_bytes(selected.name(), data))
                    .map(|file| vec![file]);
                let _ = tx.send(files);
                ctx.request_repaint();
            });
    }

    pub(super) fn poll(&mut self, deck: &mut Deck) {
        let Some(batch) = &self.loading else {
            return;
        };
        if batch.epoch != deck.epoch || batch.owner != deck.active || !deck.can_attach() {
            self.loading = None;
            return;
        }
        #[cfg(any(target_os = "macos", target_os = "linux", windows))]
        if batch
            .project
            .as_ref()
            .is_some_and(|owner| !files::current(deck, owner))
        {
            self.loading = None;
            return;
        }
        let result = match batch.files.try_recv() {
            Ok(value) => value,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err("Could not prepare the selected files."),
        };
        self.loading = None;
        let chat = deck.chats.get_mut(&deck.active).unwrap();
        if let Err(message) = result.and_then(|files| {
            if !files.is_empty() {
                chat.files.add(files)?;
                #[cfg(any(target_os = "linux", windows, test))]
                if chat.notice == directory::FILE_REFUSED {
                    chat.notice.clear();
                }
            }
            Ok(())
        }) {
            chat.notice = message.into();
        }
    }
}

#[cfg(target_os = "macos")]
fn pick(tx: Sender<Selected>, ctx: Context) {
    use objc2_app_kit::{NSModalResponseOK, NSOpenPanel};
    let picker = NSOpenPanel::openPanel(objc2::MainThreadMarker::new().expect("Main thread"));
    picker.setCanChooseDirectories(false);
    picker.setCanChooseFiles(true);
    picker.setAllowsMultipleSelection(true);
    picker.setResolvesAliases(false);
    let selected = picker.clone();
    let done = block2::RcBlock::new(move |code| {
        if code != NSModalResponseOK {
            let _ = tx.send(Ok(Vec::new()));
            ctx.request_repaint();
            return;
        }
        let paths = selected.URLs();
        let count = paths.count();
        let files = (0..count.min(MAX_FILES + 1))
            .map(|i| {
                let url = paths.objectAtIndex(i);
                if !url.isFileURL() {
                    return None;
                }
                Some(PathBuf::from(url.path()?.to_string()))
            })
            .collect::<Option<Vec<_>>>();
        if let Some(files) = files {
            read_files(files, tx.clone(), ctx.clone());
        } else {
            let _ = tx.send(Err("Choose files stored on this computer."));
            ctx.request_repaint();
        }
    });
    picker.beginWithCompletionHandler(&done);
}

#[cfg(target_os = "macos")]
fn paste(tx: Sender<Selected>, ctx: Context) {
    let board = objc2_app_kit::NSPasteboard::generalPasteboard();
    let kind = objc2_foundation::NSString::from_str("public.png");
    let bytes = board
        .dataForType(&kind)
        .filter(|v| v.length() <= crate::deck::attachments::MAX_BYTES)
        .map(|data| data.to_vec());
    std::thread::spawn(move || {
        let result = bytes
            .filter(|b| b.starts_with(b"\x89PNG\r\n\x1a\n"))
            .ok_or("Copy a PNG image of up to 6 MB before pasting.")
            .and_then(|b| File::from_bytes("Pasted image.png", b))
            .map(|f| vec![f]);
        let _ = tx.send(result);
        ctx.request_repaint();
    });
}

fn file_size(bytes: usize) -> String {
    match bytes {
        0..1024 => format!("{bytes} B"),
        1024..1_048_576 => format!("{:.1} KiB", bytes as f64 / 1024.),
        _ => format!("{:.1} MiB", bytes as f64 / 1_048_576.),
    }
}

pub(super) fn chips(ui: &mut Ui, items: &[Chip], width: f32, standalone: bool) {
    for item in items {
        ui.with_layout(Layout::right_to_left(Align::TOP), |ui| {
            Frame::NONE
                .fill(PANEL)
                .stroke((1., EDGE))
                .inner_margin(Margin::symmetric(10, 6))
                .show(ui, |ui| {
                    ui.set_max_width((width * 0.8 - 20.).max(1.));
                    let kind = if item.image { "IMAGE" } else { "FILE" };
                    ui.horizontal_top(|ui| {
                        ui.label(RichText::new(kind).monospace().size(10.5).color(MUTED));
                        ui.add(
                            Label::new(RichText::new(&item.name).size(12.5).color(PAPER))
                                .wrap()
                                .selectable(true),
                        );
                    });
                });
        });
    }
    if !items.is_empty() {
        ui.add_space(if standalone { 18. } else { 3. });
    }
}

impl Desktop {
    pub(super) fn attachments_allowed(&self) -> bool {
        self.deck.can_attach()
            && !self.dictating()
            && !self.menu
            && !self.settings.open
            && !self.tasks.open
            && self.deck.library.edit.is_none()
            && self.reviews.pending.is_none()
            && self.computer.pending.is_none()
    }

    fn drop_position(&self, ui: &Ui) -> Option<Pos2> {
        #[cfg(target_os = "macos")]
        {
            #[cfg(feature = "smoke")]
            if self.smoke.is_some() {
                return ui.input(|i| i.pointer.latest_pos());
            }
            let app =
                objc2_app_kit::NSApplication::sharedApplication(objc2::MainThreadMarker::new()?);
            let window = app.mainWindow()?;
            let view = window.contentView()?;
            let p = view.convertPoint_fromView(window.mouseLocationOutsideOfEventStream(), None);
            let bounds = view.bounds();
            let x = p.x - bounds.origin.x;
            let y = p.y - bounds.origin.y;
            let y = if view.isFlipped() {
                y
            } else {
                bounds.size.height - y
            };
            let zoom = ui.ctx().zoom_factor();
            Some(pos2(x as f32 / zoom, y as f32 / zoom))
        }
        #[cfg(not(target_os = "macos"))]
        ui.input(|i| i.pointer.latest_pos())
    }

    pub(super) fn attachment_input(&mut self, ui: &mut Ui, rect: Rect) {
        if !ui.is_enabled() || !self.attachments_allowed() || self.attachments.busy() {
            return;
        }
        if ui.input(|i| i.raw.dropped_files.is_empty())
            || !self.drop_position(ui).map_or_else(
                || {
                    !self.right_visible()
                        && !self.windows.has_inline()
                        && !(self.pinned && ui.ctx().viewport_id() == ViewportId::ROOT)
                },
                |p| rect.contains(p),
            )
        {
            return;
        }
        if let Some(tx) = self.attachments.begin(&self.deck) {
            let dropped = ui.input_mut(|i| std::mem::take(&mut i.raw.dropped_files));
            let paths = dropped
                .into_iter()
                .take(MAX_FILES + 1)
                .map(|f| f.path().to_path_buf())
                .collect();
            read_files(paths, tx, ui.ctx().clone());
        }
    }

    pub(super) fn attach_button(&mut self, ui: &mut Ui, rect: Rect) -> f32 {
        let can_attach = self.attachments_allowed();
        let can_compose = !self.pinned
            && self.deck.ready()
            && self
                .deck
                .current()
                .is_some_and(|chat| !chat.history_unavailable)
            && !self.tasks.open
            && !self.settings.open
            && !self.menu
            && !self.dictating()
            && self.reviews.pending.is_none()
            && self.computer.pending.is_none()
            && self.deck.library.edit.is_none()
            && !self.deck.deletion.active();
        if !can_compose && !self.deck.current().is_some_and(|c| c.inline_attachments) {
            return 0.;
        }
        let bounds = Rect::from_center_size(rect.left_bottom() + vec2(29., -30.), Vec2::splat(31.));
        if self.attachments.busy() {
            ui.put(bounds, Spinner::new().size(15.).color(GREEN));
            return 38.;
        }
        let allowed = can_compose || can_attach;
        let plus = ui.interact(
            bounds,
            Id::unique(("attach", &self.deck.active, self.deck.epoch)),
            if allowed {
                Sense::click()
            } else {
                Sense::hover()
            },
        );
        plus.widget_info(|| WidgetInfo::labeled(Role::Button, allowed, "Attach files"));
        let p = ui.painter();
        let opened = Popup::is_id_open(ui.ctx(), Popup::default_response_id(&plus));
        p.rect(
            bounds,
            0.,
            if plus.hovered() || opened {
                EDGE
            } else {
                SOFT_LINE
            },
            (
                1.,
                if plus.has_focus() || opened {
                    SECONDARY
                } else {
                    Color32::from_gray(53)
                },
            ),
            StrokeKind::Inside,
        );
        symbol(
            p,
            bounds.center(),
            Icon::Plus,
            if allowed { PAPER } else { MUTED },
        );
        self.manager.watch("Attach files", &plus);
        if allowed {
            let width = (ui.ctx().content_rect().width() - 38.).clamp(190., 268.);
            let height = (bounds.top() - 40.).max(116.);
            Popup::menu(&plus)
                .align(RectAlign::TOP_START)
                .gap(8.)
                .width(width)
                .frame(composer::popup_frame(6))
                .show(|ui| {
                    ui.set_width(width);
                    let style = ui.style_mut();
                    style.override_font_id = Some(FontId::proportional(13.));
                    style.spacing.item_spacing = vec2(8., 2.);
                    style.spacing.button_padding = vec2(9., 5.);
                    style.spacing.interact_size.y = 33.;
                    let widgets = &mut style.visuals.widgets;
                    widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
                    widgets.hovered.weak_bg_fill = Color32::from_gray(47);
                    for state in [
                        &mut widgets.inactive,
                        &mut widgets.hovered,
                        &mut widgets.active,
                    ] {
                        state.bg_stroke = Stroke::NONE;
                        state.corner_radius = CornerRadius::ZERO;
                    }
                    ScrollArea::vertical()
                        .id_salt("message-tools")
                        .max_height(height)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            ui.with_layout(Layout::top_down_justified(Align::Min), |ui| {
                                self.message_tools(ui, can_attach, can_compose)
                            });
                        });
                });
            plus.on_hover_cursor(CursorIcon::PointingHand)
                .on_hover_text("Attach files");
        }
        38.
    }

    fn message_tools(&mut self, ui: &mut Ui, can_attach: bool, can_compose: bool) {
        let chat = self.deck.current();
        let goal = chat.is_some_and(|c| crate::goals::shortcut(&c.draft).is_some());
        let count = chat.map_or(0, |c| c.files.items().len());
        let (header, _) = ui.allocate_exact_size(vec2(ui.available_width(), 27.), Sense::hover());
        ui.painter()
            .hline(header.x_range(), header.bottom(), (1., EDGE));
        ui.painter().text(
            header.left_center() + vec2(9., -1.),
            Align2::LEFT_CENTER,
            if can_attach && !goal {
                "ADD TO MESSAGE"
            } else {
                "MESSAGE TOOLS"
            },
            FontId::monospace(11.),
            SECONDARY,
        );
        if can_attach && !goal {
            if count > 0 {
                ui.painter().text(
                    header.right_center() - vec2(9., 0.),
                    Align2::RIGHT_CENTER,
                    format!("{count} / {MAX_FILES}"),
                    FontId::monospace(11.),
                    MUTED,
                );
            }
            let capacity = MAX_FILES.saturating_sub(count);
            #[cfg(any(target_os = "macos", windows, target_os = "linux"))]
            if tool_row(ui, Icon::Clip, "Attach files", capacity > 0)
                .on_hover_text(
                    "Choose text, PNG or JPEG files. Up to eight files, including four images.",
                )
                .on_disabled_hover_text("Remove an attachment to make room.")
                .clicked()
            {
                ui.close();
                #[cfg(target_os = "macos")]
                if let Some(tx) = self.attachments.begin(&self.deck) {
                    pick(tx, ui.ctx().clone());
                }
                #[cfg(any(windows, target_os = "linux"))]
                {
                    let start = self
                        .deck
                        .sessions
                        .iter()
                        .find(|item| item.id == self.deck.active && !item.root.is_empty())
                        .map(|item| item.root.clone())
                        .or_else(|| {
                            std::env::var(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).ok()
                        })
                        .unwrap_or_default();
                    let chooser = directory::Browser::files(&start, capacity);
                    self.attachments.local =
                        Some((self.deck.epoch, self.deck.active.clone(), Box::new(chooser)));
                }
            }
            #[cfg(any(target_os = "macos", target_os = "linux", windows))]
            if tool_row(
                ui,
                Icon::Folder,
                "Add folder reference",
                self.project_owner(),
            )
            .on_hover_text("Choose a folder in this project to insert its relative path.")
            .on_disabled_hover_text("Open a project folder first.")
            .clicked()
            {
                ui.close();
                self.choose_folder_reference();
            }
            #[cfg(target_os = "macos")]
            if tool_row(ui, Icon::Image, "Paste PNG image", capacity > 0).clicked()
                && let Some(tx) = self.attachments.begin(&self.deck)
            {
                ui.close();
                paste(tx, ui.ctx().clone());
            }
            self.mention_button(ui);
            #[cfg(target_os = "macos")]
            {
                self.capture_tab_button(ui);
                self.managed_tab_button(ui);
            }
        } else {
            ui.add(
                Label::new(
                    RichText::new(if goal {
                        "Leave goal mode to attach context."
                    } else {
                        "Files and mentions need an idle chat."
                    })
                    .small()
                    .weak(),
                )
                .wrap(),
            );
        }
        if can_compose {
            self.command_tools(ui);
            if !self.pinned
                && !self.trial_profile
                && !self.windows.contains(&self.deck.active)
                && settings::Page::Peers.enabled(&self.deck)
                && tool_row(ui, Icon::People, "Open Peers", true).clicked()
            {
                ui.close();
                let query = self.settings_page(settings::Page::Peers);
                self.post(query);
            }
        }
    }

    #[cfg(any(windows, target_os = "linux", test))]
    pub(super) fn attachment_modal(&mut self, ctx: &Context, blocked: bool) {
        let Some((epoch, chat, mut chooser)) = self.attachments.local.take() else {
            return;
        };
        if blocked
            || self.deck.epoch != epoch
            || self.deck.active != chat
            || !self.attachments_allowed()
        {
            return;
        }
        match chooser.show(ctx, "Choose files", false) {
            directory::Decision::Pending => self.attachments.local = Some((epoch, chat, chooser)),
            directory::Decision::Cancel => {}
            directory::Decision::Selected(_) => {
                if let Some(files) = chooser.selection()
                    && let Some(tx) = self.attachments.begin(&self.deck)
                {
                    let repaint = ctx.clone();
                    let _ = std::thread::Builder::new().spawn(move || {
                        let _ = tx.send(files.read());
                        repaint.request_repaint();
                    });
                }
            }
        }
    }

    pub(super) fn draft_files(&mut self, ui: &mut Ui, rect: Rect) {
        let Some(chat) = self.deck.chats.get_mut(&self.deck.active) else {
            return;
        };
        let area = Rect::from_min_size(rect.min + vec2(14., 8.), vec2(rect.width() - 28., 56.));
        let mut strip = sub(ui, area, ("attachments", &self.deck.active));
        if chat.history_unavailable || self.attachments.busy() {
            strip.disable();
        }
        let mut remove = None;
        let mut row = sub(
            &mut strip,
            Rect::from_min_size(area.min, vec2(area.width(), 38.)),
            ("chips", &self.deck.active),
        );
        ScrollArea::horizontal()
            .id_salt("files")
            .auto_shrink([false, true])
            .show(&mut row, |ui| {
                ui.horizontal(|ui| {
                    let files = chat
                        .files
                        .items()
                        .iter()
                        .map(|file| (&file.chip.name, None));
                    let mentions = chat
                        .mentions
                        .items()
                        .iter()
                        .map(|item| (&item.label, Some(&item.detail)));
                    for (index, (name, detail)) in files.chain(mentions).enumerate() {
                        let file = chat.files.items().get(index);
                        let thumbnail = file
                            .and_then(|f| f.thumbnail.as_ref())
                            .map(|t| t.texture(ui.ctx()));
                        let info = file.map_or_else(
                            || "MENTION".into(),
                            |f| {
                                format!("{}  {}", f.kind().to_ascii_uppercase(), file_size(f.bytes))
                            },
                        );
                        let title_font = semibold(12.);
                        let width = (ui
                            .painter()
                            .layout_no_wrap(name.clone(), title_font.clone(), PAPER)
                            .size()
                            .x
                            + 67.)
                            .clamp(154., 224.)
                            .min(area.width());
                        let (tile, hit) = ui.allocate_exact_size(vec2(width, 37.), Sense::click());
                        let p = ui.painter();
                        let on = hit.hovered() || hit.has_focus();
                        p.rect(
                            tile,
                            0.,
                            if on { RAISED } else { INK },
                            (
                                1.,
                                if on {
                                    SECONDARY
                                } else {
                                    Color32::from_gray(54)
                                },
                            ),
                            StrokeKind::Inside,
                        );
                        let at = tile.left_center() + vec2(19., 0.);
                        if let Some(t) = thumbnail {
                            let size = t.resolution_vec2();
                            p.image(
                                t.id(),
                                Rect::from_center_size(at, size * (28. / size.max_elem())),
                                Rect::from_min_max(Pos2::ZERO, pos2(1., 1.)),
                                Color32::WHITE,
                            );
                        } else if file.is_some() {
                            symbol_at(p, at, Icon::Clip, SECONDARY, 16.);
                        } else {
                            p.text(
                                at,
                                Align2::CENTER_CENTER,
                                "@",
                                FontId::monospace(16.),
                                SECONDARY,
                            );
                        }
                        let title_area = Rect::from_min_max(
                            tile.min + vec2(38., 2.),
                            tile.right_center() - vec2(24., 0.),
                        );
                        fit_font(p, title_area, name, title_font, PAPER);
                        fit_font(
                            p,
                            title_area.translate(vec2(0., 15.)),
                            &info,
                            FontId::monospace(10.5),
                            MUTED,
                        );
                        symbol_at(
                            p,
                            tile.right_center() - vec2(13., 0.),
                            Icon::Close,
                            if on { PAPER } else { MUTED },
                            14.,
                        );
                        let title = match detail {
                            Some(id) => format!("Remove {name}\n{id}"),
                            None => format!("Remove {name}"),
                        };
                        hit.widget_info(|| WidgetInfo::labeled(Role::Button, true, &title));
                        self.manager.watch(&title, &hit);
                        if hit
                            .on_hover_text(title)
                            .on_hover_cursor(CursorIcon::PointingHand)
                            .clicked()
                        {
                            remove = Some(index);
                        }
                    }
                });
            });
        let hint = if chat.mentions.stale() {
            "Remove old mentions to send."
        } else if !chat.mentions.is_empty() {
            "Files and mentions go to the model."
        } else if chat.inline_attachments {
            "Files go to the selected model."
        } else {
            "Remove files to use this host."
        };
        fit(
            strip.painter(),
            Rect::from_min_max(area.min + vec2(0., 39.), area.max),
            hint,
            11.5,
            MUTED,
        );
        if let Some(i) = remove {
            let count = chat.files.items().len();
            if i < count {
                chat.files.remove(i);
            } else {
                chat.mentions.remove(i - count);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    #[test]
    fn project_file_is_discarded_when_the_project_changes_during_loading() {
        let mut deck = Deck::default();
        deck.recovery.native = true;
        deck.online(1);
        let path = if cfg!(windows) {
            r"C:\project"
        } else {
            "/project"
        };
        let item = json!({"id":"a","project":{"root":path},"messages":[]});
        deck.ingest(json!({"type":"chat:sessions","active_id":"a","items":[item]}));
        deck.ingest(json!({"type":"chat:session","inline_attachments":true,"session":item}));
        let owner = crate::workbench::Owner::from_chat(&deck.sessions[0]).unwrap();
        assert!(files::current(&deck, &owner));
        let mut picker = Picker::default();
        let tx = picker.begin(&deck).unwrap();
        picker.loading.as_mut().unwrap().project = Some(owner);
        let file = File::from_bytes("readme.txt", b"fixture".to_vec()).unwrap();
        assert!(tx.send(Ok(vec![file])).is_ok());
        deck.sessions[0].root.push_str("-changed");
        picker.poll(&mut deck);
        assert!(!picker.busy());
        assert!(deck.chats["a"].files.is_empty());
    }

    #[test]
    fn preparing_another_attachment_blocks_keyboard_chip_removal() {
        let ctx = Context::default();
        let tmp = tempfile::tempdir().unwrap();
        let mut app = Desktop::surface(
            Config::fixture(tmp.path()),
            Link::disconnected(),
            logo(&ctx),
            false,
        );
        app.deck = attachment_deck();
        let file = |name| File::from_bytes(name, b"contents".to_vec()).unwrap();
        app.deck
            .chats
            .get_mut("a")
            .unwrap()
            .files
            .add(vec![file("first.txt")])
            .unwrap();
        let tx = app.attachments.begin(&app.deck).unwrap();
        ctx.memory_mut(|m| m.request_focus(Id::unique(("draft", "a"))));
        let mut frame = ctx.run_ui(
            RawInput {
                events: vec![Event::Key {
                    key: Key::Backspace,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: Modifiers::NONE,
                }],
                ..Default::default()
            },
            |ui| {
                app.render_composer(
                    ui,
                    Rect::from_min_size(pos2(16., 120.), vec2(530., 164.)),
                    56.,
                );
            },
        );
        frame.textures_delta.clear();
        assert_eq!(app.deck.chats["a"].files.items().len(), 1);
        assert!(tx.send(Ok(vec![file("second.txt")])).is_ok());
        app.attachments.poll(&mut app.deck);
        assert_eq!(app.deck.chats["a"].files.items().len(), 2);
    }

    #[test]
    fn delayed_picker_results_cannot_land_after_a_switch_or_reconnect() {
        let mut deck = attachment_deck();
        let switch = |deck: &mut Deck, id: &str| {
            let req = deck.navigate(Some(id)).unwrap();
            deck.ingest(json!({"type":"chat:session","navigation":{"request_id":req["request_id"],"effective_id":id},"inline_attachments":true,"session":{"id":id,"messages":[],"runtime":{"active_run_id":""}}}));
            assert_eq!(deck.active, id);
            assert!(deck.can_attach());
        };
        switch(&mut deck, "b");
        switch(&mut deck, "a");
        let mut picker = Picker::default();
        for step in 0..3 {
            let tx = picker.begin(&deck).unwrap();
            assert!(picker.begin(&deck).is_none());
            let file = File::from_bytes("new.txt", b"fixture".to_vec()).unwrap();
            assert!(tx.send(Ok(vec![file])).is_ok());
            match step {
                0 => deck.epoch += 1,
                1 => switch(&mut deck, "b"),
                _ => {}
            }
            picker.poll(&mut deck);
            assert!(!picker.busy());
            assert_eq!(deck.chats["a"].files.items().len(), usize::from(step == 2));
            assert!(deck.chats["b"].files.is_empty());
            if step == 1 {
                switch(&mut deck, "a");
            }
        }
    }

    pub(super) fn attachment_deck() -> Deck {
        let mut deck = Deck::default();
        deck.recovery.native = true;
        deck.online(1);
        deck.ingest(
            json!({"type":"chat:sessions","active_id":"a","items":[{"id":"a"},{"id":"b"}]}),
        );
        deck.ingest(json!({"type":"chat:session","inline_attachments":true,"session":{"id":"a","messages":[],"runtime":{"active_run_id":""}}}));
        deck
    }

    #[test]
    fn a_retry_clears_only_the_stale_selection_notice_after_files_are_added() {
        let mut deck = attachment_deck();
        let mut picker = Picker::default();
        let mut finish = |deck: &mut Deck, result: Selected| {
            assert!(picker.begin(deck).unwrap().send(result).is_ok());
            picker.poll(deck);
        };
        finish(&mut deck, Err(directory::FILE_REFUSED));
        assert_eq!(deck.chats["a"].notice, directory::FILE_REFUSED);
        finish(&mut deck, Ok(vec![]));
        assert_eq!(deck.chats["a"].notice, directory::FILE_REFUSED);
        let file = |name| File::from_bytes(name, b"fixture".to_vec()).unwrap();
        finish(&mut deck, Ok(vec![file("one.txt")]));
        assert!(deck.chats["a"].notice.is_empty());
        deck.chats.get_mut("a").unwrap().notice = "Another operation failed".into();
        finish(&mut deck, Ok(vec![file("two.txt")]));
        assert_eq!(deck.chats["a"].notice, "Another operation failed");
        assert_eq!(deck.chats["a"].files.items().len(), 2);
    }
}
