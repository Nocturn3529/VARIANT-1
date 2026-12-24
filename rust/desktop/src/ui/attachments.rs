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
        self.managed.is_some() || self.directory.is_some()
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

pub(super) fn chips(ui: &mut Ui, items: &[Chip], width: f32, standalone: bool) {
    for item in items {
        ui.with_layout(Layout::right_to_left(Align::TOP), |ui| {
            Frame::NONE
                .fill(Color32::from_gray(27))
                .inner_margin(Margin::symmetric(10, 5))
                .show(ui, |ui| {
                    ui.set_max_width((width * 0.8 - 20.).max(1.));
                    let kind = if item.image { "Image" } else { "File" };
                    ui.add(
                        Label::new(
                            RichText::new(format!("{kind}  ·  {}", item.name))
                                .size(12.5)
                                .color(PAPER),
                        )
                        .wrap()
                        .selectable(true),
                    );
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
        let dropped = ui.input_mut(|i| std::mem::take(&mut i.raw.dropped_files));
        if dropped.is_empty()
            || !self
                .drop_position(ui)
                .map_or_else(|| !self.right_visible(), |p| rect.contains(p))
        {
            return;
        }
        if let Some(tx) = self.attachments.begin(&self.deck) {
            let paths = dropped
                .into_iter()
                .take(MAX_FILES + 1)
                .map(|f| f.path().to_path_buf())
                .collect();
            read_files(paths, tx, ui.ctx().clone());
        }
    }

    pub(super) fn attach_button(&mut self, ui: &mut Ui, rect: Rect) -> f32 {
        if !self
            .deck
            .current()
            .is_some_and(|c| c.inline_attachments && c.pending.is_none())
        {
            return 0.;
        }
        let bounds = Rect::from_center_size(rect.left_bottom() + vec2(29., -30.), Vec2::splat(31.));
        if self.attachments.busy() {
            ui.put(bounds, Spinner::new().size(15.).color(GREEN));
            return 38.;
        }
        let allowed = self.attachments_allowed();
        let plus = ui.interact(
            bounds,
            Id::unique(("attach", &self.deck.active)),
            if allowed {
                Sense::click()
            } else {
                Sense::hover()
            },
        );
        plus.widget_info(|| WidgetInfo::labeled(Role::Button, allowed, "Attach files"));
        let p = ui.painter();
        p.circle_filled(
            bounds.center(),
            15.5,
            Color32::from_gray(if plus.hovered() { 50 } else { 34 }),
        );
        p.circle_stroke(
            bounds.center(),
            15.5,
            Stroke::new(1., Color32::from_gray(54)),
        );
        symbol(
            p,
            bounds.center(),
            Icon::Plus,
            if allowed { PAPER } else { MUTED },
        );
        self.manager.watch("Attach files", &plus);
        if allowed {
            Popup::menu(&plus).show(|ui|{
                ui.set_max_width(250.);
                #[cfg(target_os="macos")]
                {
                    if ui.button("Choose files…").clicked() && let Some(tx)=self.attachments.begin(&self.deck){
                        pick(tx,ui.ctx().clone());
                    }
                    if ui.button("Paste PNG image").clicked() && let Some(tx)=self.attachments.begin(&self.deck){
                        paste(tx,ui.ctx().clone());
                    }
                    self.capture_tab_button(ui);
                    self.managed_tab_button(ui);
                    ui.separator();
                }
                #[cfg(any(windows,target_os="linux",test))]
                if !cfg!(target_os="macos") {
                    let capacity=self.deck.current().map_or(0,|chat|MAX_FILES.saturating_sub(chat.files.items().len()));
                    if ui.add_enabled(capacity>0, eframe::egui::Button::new("Choose files…")).clicked() {
                        ui.close();
                        let start=self.deck.sessions.iter().find(|item|item.id==self.deck.active && !item.root.is_empty()).map(|item|item.root.clone())
                            .or_else(||std::env::var(if cfg!(windows) {"USERPROFILE"}else{"HOME"}).ok()).unwrap_or_default();
                        self.attachments.local=Some((self.deck.epoch,self.deck.active.clone(),Box::new(directory::Browser::files(&start,capacity))));
                    }
                }
                self.mention_button(ui);
                ui.weak("Drop text, PNG or JPEG files into this chat. You can attach up to eight files, including four images.");
            });
            plus.on_hover_cursor(CursorIcon::PointingHand)
                .on_hover_text("Attach files");
        }
        38.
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
        let area = Rect::from_min_size(rect.min + vec2(13., 7.), vec2(rect.width() - 26., 50.));
        let mut strip = sub(ui, area, ("attachments", &self.deck.active));
        if chat.history_unavailable {
            strip.disable();
        }
        let mut remove = None;
        let mut row = sub(
            &mut strip,
            Rect::from_min_size(area.min, vec2(area.width(), 29.)),
            "chips",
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
                        let width = (name.chars().count() as f32 * 7. + 34.)
                            .clamp(80., 188.)
                            .min(area.width());
                        let (tile, hit) = ui.allocate_exact_size(vec2(width, 26.), Sense::click());
                        let p = ui.painter();
                        p.rect_filled(
                            tile,
                            6.,
                            Color32::from_gray(if hit.hovered() { 57 } else { 39 }),
                        );
                        fit(
                            p,
                            Rect::from_min_max(tile.min + vec2(8., 0.), tile.max - vec2(24., 0.)),
                            name,
                            12.,
                            PAPER,
                        );
                        symbol(p, tile.right_center() - vec2(13., 0.), Icon::Close, MUTED);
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
            Rect::from_min_max(area.min + vec2(0., 30.), area.max),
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
