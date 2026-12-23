pub(super) mod managed;
use super::*;
#[cfg(target_os = "macos")]
use crate::browser::manual::{Page, PendingImage};
use crate::deck::attachments::{File, Files, MAX_FILES};
use std::{
    sync::mpsc::{self, Receiver, TryRecvError},
    time::Instant,
};
use zeroize::Zeroizing;

const INVALID: &str = "The tab or chat changed. Capture the page again.";
const FAILED: &str =
    "Couldn’t capture this tab. Open a loaded page with a smaller viewport and try again.";
#[cfg(target_os = "macos")]
const EXPIRED: &str = "The tab image expired. Capture the page again.";
#[cfg(target_os = "macos")]
const LIFETIME: Duration = Duration::from_secs(60);

struct Prepared {
    file: File,
    size: [u32; 2],
    preview: ColorImage,
}

fn prepare(name: &str, bytes: &[u8]) -> Option<Prepared> {
    let (file, image) = File::tab_image(name, bytes).ok()?;
    let size = [image.width(), image.height()];
    let preview = if size[0] > 1280 || size[1] > 900 {
        image.thumbnail(1280, 900)
    } else {
        image
    }
    .into_rgba8();
    let dims = [preview.width() as usize, preview.height() as usize];
    Some(Prepared {
        file,
        size,
        preview: ColorImage::from_rgba_unmultiplied(dims, &preview),
    })
}

fn filename(files: &Files) -> Option<String> {
    if files.items().len() >= MAX_FILES
        || files.items().iter().filter(|f| f.chip.image).count() >= 4
    {
        return None;
    }
    (1..=MAX_FILES)
        .map(|n| format!("Tab image {n}.png"))
        .find(|name| {
            !files
                .items()
                .iter()
                .any(|f| f.chip.name.eq_ignore_ascii_case(name))
        })
}

enum Stage {
    #[cfg(target_os = "macos")]
    Taking(PendingImage),
    Preparing(Receiver<Option<Prepared>>),
    Ready {
        file: File,
        texture: TextureHandle,
        size: [u32; 2],
    },
}

#[cfg(target_os = "macos")]
pub(super) struct Review {
    owner: String,
    epoch: u64,
    page: Page,
    expires: Instant,
    stage: Stage,
}

#[cfg(target_os = "macos")]
impl Review {
    fn validate(&self, app: &Desktop, now: Instant) -> Result<(), &'static str> {
        if self.owner != app.deck.active
            || self.epoch != app.deck.epoch
            || !app.can_capture_tab()
            || !self.page.current(&app.browser, &self.owner)
        {
            return Err(INVALID);
        }
        if now >= self.expires {
            return Err(EXPIRED);
        }
        Ok(())
    }

    fn poll(&mut self, ctx: &Context, app: &Desktop) -> Result<(), &'static str> {
        self.validate(app, Instant::now())?;
        self.stage
            .poll(ctx, &app.deck.current().ok_or(INVALID)?.files)
    }
}

impl Stage {
    fn decoding(
        ctx: &Context,
        files: &Files,
        bytes: Zeroizing<Vec<u8>>,
        expected: Option<[u32; 2]>,
    ) -> Result<Self, &'static str> {
        let name = filename(files).ok_or(INVALID)?;
        let (tx, rx) = mpsc::channel();
        let wake = ctx.clone();
        std::thread::spawn(move || {
            let value =
                prepare(&name, &bytes).filter(|p| expected.is_none_or(|size| size == p.size));
            let _ = tx.send(value);
            wake.request_repaint();
        });
        Ok(Self::Preparing(rx))
    }

    fn poll(&mut self, ctx: &Context, _files: &Files) -> Result<(), &'static str> {
        match self {
            #[cfg(target_os = "macos")]
            Stage::Taking(image) => {
                if let Some(result) = image.get() {
                    let bytes = Zeroizing::new(result.as_ref().ok_or(FAILED)?.clone());
                    *self = Self::decoding(ctx, _files, bytes, None)?;
                }
            }
            Stage::Preparing(rx) => match rx.try_recv() {
                Ok(Some(Prepared {
                    file,
                    size,
                    preview,
                })) => {
                    let texture = ctx.load_texture("tab image", preview, TextureOptions::LINEAR);
                    *self = Stage::Ready {
                        file,
                        size,
                        texture,
                    };
                }
                Err(TryRecvError::Empty) => (),
                _ => return Err(FAILED),
            },
            Stage::Ready { .. } => (),
        }
        Ok(())
    }
}

enum Action {
    Add,
    Cancel,
}

fn review(
    ui: &mut Ui,
    stage: &Stage,
    origin: &str,
    expires: Instant,
    chat: &str,
    manager: &mut sidebar::Manager,
) -> Option<Action> {
    let Stage::Ready {
        file,
        size,
        texture,
    } = stage
    else {
        return None;
    };
    ui.horizontal(|ui| {
        ui.strong("Review tab image");
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.weak(format!("{} × {} px", size[0], size[1]));
        });
    });
    ui.separator();
    let height = (ui.ctx().content_rect().height() - 176.).clamp(100., 520.);
    ScrollArea::vertical()
        .max_height(height)
        .id_salt("review image")
        .show(ui, |ui| {
            ui.add(Label::new(RichText::new(origin).monospace()).wrap());
            ui.horizontal(|ui| {
                ui.weak("Chat");
                ui.add(Label::new(chat).truncate());
            });
            let natural = texture.resolution_vec2();
            let scale = (ui.available_width() / natural.x)
                .min((height - 120.).max(100.) / natural.y)
                .min(1.);
            ui.vertical_centered(|ui| {
                ui.image((texture.id(), natural * scale));
            });
            ui.weak(format!("{}   ·   Visible page only",file.chip.name));
            ui.label("Check for private information. The selected model receives the image when you send the message.");
        });
    ui.separator();
    let mut next = None;
    ui.horizontal_wrapped(|ui| {
        let cancel = ui.add(Button::new("Cancel"));
        manager.watch("Cancel tab image", &cancel);
        if cancel.clicked() {
            next = Some(Action::Cancel);
        }
        let add = ui.add(Button::new("Add to draft"));
        manager.watch("Add tab image", &add);
        if add.clicked() {
            next = Some(Action::Add);
        }
        let seconds = expires
            .saturating_duration_since(Instant::now())
            .as_millis()
            .div_ceil(1000);
        ui.weak(format!("Expires in {seconds} s"));
    });
    next
}

#[cfg(target_os = "macos")]
impl Desktop {
    fn can_capture_tab(&self) -> bool {
        !self.pinned
            && !self.windows.contains(&self.deck.active)
            && self.attachments_allowed()
            && !self.dock.dragging()
            && self.dock.visible(Pane::Browser)
            && self.dock.visible(Pane::Chat)
    }

    pub(super) fn capture_available(&self) -> bool {
        self.can_capture_tab()
            && self.browser.visible_page(&self.deck.active).is_some()
            && self
                .deck
                .current()
                .is_some_and(|chat| filename(&chat.files).is_some())
    }

    pub(super) fn capture_tab_button(&mut self, ui: &mut Ui) {
        if !self.can_capture_tab() {
            return;
        }
        let Some(page) = self.browser.visible_page(&self.deck.active) else {
            return;
        };
        let available = self
            .deck
            .current()
            .is_some_and(|c| filename(&c.files).is_some());
        let button = ui
            .add_enabled(available, Button::new("Capture visible tab…"))
            .on_hover_text(&page.origin)
            .on_disabled_hover_text("Remove an attachment to make room.");
        self.manager.watch("Capture visible tab", &button);
        if button.clicked() {
            self.start_tab_capture(ui.ctx());
            ui.close();
        }
    }

    pub(super) fn start_tab_capture(&mut self, ctx: &Context) {
        if self.capture_available()
            && let Some(page) = self.browser.visible_page(&self.deck.active)
            && let Some(image) = page.capture(&self.browser, ctx)
        {
            if let Some(chat) = self.deck.chats.get_mut(&self.deck.active)
                && matches!(chat.notice.as_str(), FAILED | INVALID | EXPIRED)
            {
                chat.notice.clear();
            }
            self.attachments.tab = Some(Box::new(Review {
                owner: self.deck.active.clone(),
                epoch: self.deck.epoch,
                page,
                expires: Instant::now() + LIFETIME,
                stage: Stage::Taking(image),
            }));
        }
    }

    pub(super) fn hide_for_image(&self) -> bool {
        self.attachments.directory.is_some()
            || self.attachments.tab_mentions.is_some()
            || self.attachments.managed.is_some()
            || self
                .attachments
                .tab
                .as_ref()
                .is_some_and(|p| matches!(p.stage, Stage::Ready { .. }))
    }

    pub(super) fn tab_image_modal(&mut self, ctx: &Context, blocked: bool) {
        let Some(mut state) = self.attachments.tab.take() else {
            return;
        };
        if blocked || self.deck.active != state.owner || self.deck.epoch != state.epoch {
            return;
        }
        let result = state.poll(ctx, self).and_then(|()| {
            ctx.request_repaint_after(Duration::from_millis(150));
            if !matches!(state.stage, Stage::Ready { .. }) {
                if !ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
                    self.attachments.tab = Some(state);
                }
                return Ok(());
            }
            self.browser.hide();
            let modal = Modal::new(Id::unique("review tab image"))
                .frame(Frame::new().fill(PANEL).inner_margin(16).stroke((1., EDGE)))
                .show(ctx, |ui| {
                    ui.set_width((ctx.content_rect().width() - 72.).clamp(248., 620.));
                    review(
                        ui,
                        &state.stage,
                        &state.page.origin,
                        state.expires,
                        self.deck.title(),
                        &mut self.manager,
                    )
                });
            if modal.should_close() {
                return Ok(());
            }
            match modal.inner {
                Some(Action::Cancel) => (),
                Some(Action::Add) => {
                    state.validate(self, Instant::now())?;
                    let Stage::Ready { file, .. } = state.stage else {
                        return Err(INVALID);
                    };
                    self.deck
                        .chats
                        .get_mut(&state.owner)
                        .ok_or(INVALID)?
                        .files
                        .add(vec![file])?;
                }
                None => self.attachments.tab = Some(state),
            }
            Ok(())
        });
        if let Err(error) = result
            && let Some(chat) = self.deck.chats.get_mut(&self.deck.active)
        {
            chat.notice = error.into();
        }
    }
}

#[cfg(test)]
mod tests;
